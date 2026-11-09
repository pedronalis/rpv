//! Numerical proof of the production image's finite FP32 residual carrier.
use rpv_image_vk::{Context, Engine, Job, Permit};
fn run() -> Result<(), Box<dyn std::error::Error>> {
    let ctx = Context::new(Permit::from_env()?)?;
    let mut engine = Engine::new(ctx.clone())?;
    let mut inputs = vec![];
    for exponent in [-83i32, -60, -30, -10, 0, 10, 30, 60, 100] {
        for sign in [0u32, 1] {
            for index in 0u32..=1024 {
                inputs.push(std::array::from_fn::<_, 3, _>(|c| {
                    let mantissa =
                        index.wrapping_mul(747796405).wrapping_add(c as u32 * 37) & 0x7fffff;
                    let hi =
                        f32::from_bits((sign << 31) | (((exponent + 127) as u32) << 23) | mantissa);
                    let q = ((index + c as u32 * 337) % 1025) as i32 - 512;
                    let low = (f64::from(q) / 1024.0 * 2.0f64.powi(exponent - 23)) as f32;
                    [hi, low]
                }));
            }
        }
    }
    let actual = engine.run(&Job::pair_carrier_probe(&inputs)?)?;
    let mut different = 0;
    let mut equal = 0;
    let mut maximum_ulp = 0.0f64;
    for (input, output) in inputs.iter().zip(actual.as_chunks::<7>().0) {
        for c in 0..3 {
            let hi = input[c][0];
            let lo = input[c][1];
            let exponent = ((hi.to_bits() >> 23) & 255) as i32 - 150;
            let error = ((f64::from(output[2 * c]) + f64::from(output[2 * c + 1]))
                - (f64::from(hi) + f64::from(lo)))
            .abs()
                / 2.0f64.powi(exponent);
            maximum_ulp = maximum_ulp.max(error);
            for valid in [
                output[2 * c].to_bits() == hi.to_bits(),
                error <= 1.0 / 1024.0,
            ] {
                if valid {
                    equal += 1;
                } else {
                    different += 1;
                }
            }
        }
        if output[6].is_normal() && output[6] > 0.0 {
            equal += 1;
        } else {
            different += 1;
        }
    }
    drop(engine);
    ctx.check()?;
    let report = serde_json::json!({"shader_fma":{"enabled":ctx.shader_fma_enabled()},"pixels":inputs.len(),"equal":equal,"different":different,"max_error_ulp":maximum_ulp});
    use std::io::Write;
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(std::env::args_os().nth(1).ok_or("report path required")?)?
        .write_all(serde_json::to_string_pretty(&report)?.as_bytes())?;
    println!("carrier: {equal} equal, {different} different, error{maximum_ulp}ULP");
    if different > 0 {
        return Err("residual carrier differs".into());
    }
    Ok(())
}
fn main() {
    if let Err(error) = run() {
        eprintln!("carrier proof failed: {error}");
        std::process::exit(1);
    }
}
