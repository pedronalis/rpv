//! Reproducible native software scan, without a window, GPU or personal cache.
use rpv_image::restore::grain;
use std::{env, fs, path::Path, sync::atomic::AtomicBool};
fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<_> = env::args().collect();
    if args.len() != 3 {
        return Err("usage: grain-measure INPUT OUTPUT.grain".into());
    }
    let report = rpv::grain_scan::scan(Path::new(&args[1]), &AtomicBool::new(false))?;
    let g = &report.model;
    fs::write(&args[2], grain::encode(g))?;
    let mut planes = vec![];
    for (n, x, y, coeff) in [
        (
            g.num_y_points,
            &g.point_y_value[..],
            &g.point_y_scaling[..],
            &g.ar_coeffs_y_plus_128[..],
        ),
        (
            g.num_cb_points,
            &g.point_cb_value[..],
            &g.point_cb_scaling[..],
            &g.ar_coeffs_cb_plus_128[..],
        ),
        (
            g.num_cr_points,
            &g.point_cr_value[..],
            &g.point_cr_scaling[..],
            &g.ar_coeffs_cr_plus_128[..],
        ),
    ] {
        planes.push(serde_json::json!({"points":x.iter().zip(y).take(n as usize).map(|(x,y)|[*x,*y]).collect::<Vec<_>>(),"ar":coeff[..if coeff.len()==24 {4} else {5}].iter().map(|v|*v as u8 as i16-128).collect::<Vec<_>>()}));
    }
    println!(
        "{}",
        serde_json::json!({"seconds":report.elapsed.as_secs_f64(),"keyframes":report.timestamps,"planes":planes})
    );
    Ok(())
}
