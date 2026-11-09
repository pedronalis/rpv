//! Diagnostic only: isolate rounding at each shared PQ kernel boundary.
use rpv_image::{Target, ToneMap, color::Transform, tone::Curve};
use rpv_image_vk::{Context, Engine, Job, Permit};

fn errors(actual: &[f32], expected: &[f64], inputs: &[[f32; 3]]) -> serde_json::Value {
    let mut rows: Vec<_> = actual.iter().zip(expected).enumerate().map(|(i, (&a, &e))| {
        let error = (f64::from(a) - e).abs();
        let limit = if e.abs() <= 0.01 { 1e-6 } else { 1e-4 * e.abs() };
        (error / limit, serde_json::json!({"index":i,"input":inputs[i/3],"channel":i%3,"gpu":a,"cpu":e,"absolute":error,"limit":limit}))
    }).collect();
    rows.sort_by(|a, b| b.0.total_cmp(&a.0));
    serde_json::json!({"different":rows.iter().filter(|r|r.0>1.0).count(),"worst":rows.iter().take(8).map(|r|&r.1).collect::<Vec<_>>()})
}
fn run() -> Result<(), Box<dyn std::error::Error>> {
    let ctx = Context::new(Permit::from_env()?)?;
    let mut engine = Engine::new(ctx.clone())?;
    let mut spec = rpv_image::metadata::sdr_preset(8);
    spec.matrix = 9;
    spec.primaries = 9;
    spec.transfer = 16;
    let target = Target::sdr(203.0);
    let t = Transform::new(spec, target)?;
    let curve = Curve::new(ToneMap::Bt2390, 1000.0, target)?;
    let mut codes = vec![];
    for y in [32, 64, 96, 128, 160, 192, 220] {
        for u in 112..144 {
            for v in (112..144).step_by(4) {
                codes.push([y as f32, u as f32, v as f32]);
            }
        }
    }
    let ideal_rgb: Vec<_> = codes
        .iter()
        .map(|v| t.ycbcr_to_rgb(v.map(f64::from)))
        .collect();
    let rgb = engine.run(&Job::ycbcr(&codes, spec)?)?;
    let rgb3: Vec<_> = rgb.as_chunks::<3>().0.to_vec();
    let linear = engine.run(&Job::color(&rgb3, &t, false)?)?;
    let linear_same: Vec<_> = rgb3
        .iter()
        .flat_map(|v| t.decode_rgb(v.map(f64::from)))
        .collect();
    let linear_ideal: Vec<_> = ideal_rgb.iter().flat_map(|&v| t.decode_rgb(v)).collect();
    let tone = engine.run(&Job::tone(&linear, &curve)?)?;
    let tone_same: Vec<_> = linear
        .iter()
        .map(|&v| curve.map_nits(f64::from(v)))
        .collect();
    let tone_ideal: Vec<_> = linear_ideal.iter().map(|&v| curve.map_nits(v)).collect();
    let mut source_target = target;
    source_target.primaries = 9;
    let neutral = Transform::new(spec, source_target)?;
    let pq = engine.run(&Job::color(&rgb3, &neutral, false)?)?;
    let pq_same: Vec<_> = rgb3
        .iter()
        .flat_map(|v| neutral.decode_rgb(v.map(f64::from)))
        .collect();
    let gamut_same: Vec<_> = pq
        .as_chunks::<3>()
        .0
        .iter()
        .flat_map(|v| {
            t.gamut_matrix().map(|row| {
                row.into_iter()
                    .zip(v)
                    .map(|(k, &n)| k * f64::from(n))
                    .sum::<f64>()
            })
        })
        .collect();
    let mut probe_values: Vec<f32> = (1..=4096).map(|n| n as f32 / 4096.0).collect();
    probe_values.extend((0..=512).map(|n| 10.0f32.powf(-6.0 + n as f32 * 6.0 / 512.0)));
    probe_values.push(0.312_632_56);
    let probe = engine.run(&Job::wide_probe(&probe_values)?)?;
    let probe = probe.as_chunks::<10>().0.iter().zip(probe_values.iter().copied()).map(|(v,x)|{
        let x64=f64::from(x);
        serde_json::json!({"input":x,"div3_gpu":f64::from(v[6])+f64::from(v[7]),"div3_cpu":x64/3.0,"z_gpu":f64::from(v[8])+f64::from(v[9]),"z_cpu":(x64-1.0)/(x64+1.0),"log_gpu":f64::from(v[0])+f64::from(v[1]),"log_cpu":x64.ln(),
            "exp_gpu":f64::from(v[2])+f64::from(v[3]),"exp_cpu":x64.exp(),
            "pq_gpu":f64::from(v[4])+f64::from(v[5]),"pq_cpu":rpv_image::color::pq_decode(x64)})
    }).collect::<Vec<_>>();
    let mut arithmetic_different = 0;
    let mut arithmetic_max_relative = 0.0f64;
    for row in &probe {
        for key in ["log", "exp", "pq", "div3", "z"] {
            let actual = row[format!("{key}_gpu")].as_f64().unwrap();
            let expected = row[format!("{key}_cpu")].as_f64().unwrap();
            let relative = (actual - expected).abs() / expected.abs().max(1.0);
            arithmetic_max_relative = arithmetic_max_relative.max(relative);
            arithmetic_different += usize::from(!actual.is_finite() || relative > 1e-10);
        }
    }
    let trace = engine.run(&Job::wide_trace(&[0.5, 0.312_632_56])?)?;
    let report = serde_json::json!({"diagnostic_only":true,"shader_fma":{"enabled":ctx.shader_fma_enabled()},"arithmetic_different":arithmetic_different,"arithmetic_max_relative":arithmetic_max_relative,"division_trace":trace,"arithmetic":probe,"pixels":codes.len(),
        "pq_only_same_inputs":errors(&pq,&pq_same,&rgb3),
        "gamut_rounded_pq":errors(&linear,&gamut_same,&rgb3),
        "matrix":errors(&rgb,&ideal_rgb.into_iter().flatten().collect::<Vec<_>>(),&codes),
        "decode_same_inputs":errors(&linear,&linear_same,&rgb3),
        "decode_chained":errors(&linear,&linear_ideal,&codes),
        "tone_same_inputs":errors(&tone,&tone_same,&rgb3),
        "tone_chained":errors(&tone,&tone_ideal,&codes)});
    drop(engine);
    ctx.check()?;
    let output = std::env::args_os().nth(1).ok_or("report path required")?;
    use std::io::Write;
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(output)?
        .write_all(serde_json::to_string_pretty(&report)?.as_bytes())?;
    println!(
        "diagnostic completed: {} pixels, {} arithmetic cases, {arithmetic_different} arithmetic differences, error{arithmetic_max_relative}",
        codes.len(),
        probe_values.len() * 5
    );
    if arithmetic_different > 0 {
        return Err("compensated arithmetic differs".into());
    }
    Ok(())
}
fn main() {
    if let Err(error) = run() {
        eprintln!("PQ diagnostic failed: {error}");
        std::process::exit(1);
    }
}
