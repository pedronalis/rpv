//! CPU measurement of tightly packed planar 4:2:0 through the public reference.
use std::{env, fs};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<_> = env::args().collect();
    if args.len() != 8 {
        return Err("usage: restore-clean WIDTH HEIGHT DEPTH STEP STRENGTH INPUT OUTPUT".into());
    }
    let w: u32 = args[1].parse()?;
    let h: u32 = args[2].parse()?;
    let depth: u8 = args[3].parse()?;
    let step: f64 = args[4].parse()?;
    let strength: f64 = args[5].parse()?;
    let bytes = fs::read(&args[6])?;
    let component = if depth == 8 { 1 } else { 2 };
    let count = w as usize * h as usize + 2 * w.div_ceil(2) as usize * h.div_ceil(2) as usize;
    if bytes.len() != count * component {
        return Err("wrong planar byte count".into());
    }
    let input: Vec<f64> = if depth == 8 {
        bytes.iter().map(|&b| f64::from(b)).collect()
    } else {
        bytes
            .as_chunks::<2>()
            .0
            .iter()
            .map(|b| f64::from(u16::from_le_bytes([b[0], b[1]])))
            .collect()
    };
    let mut offset = 0;
    let mut output = Vec::with_capacity(bytes.len());
    for (plane, [width, height]) in [
        [w, h],
        [w.div_ceil(2), h.div_ceil(2)],
        [w.div_ceil(2), h.div_ceil(2)],
    ]
    .into_iter()
    .enumerate()
    {
        let size = width as usize * height as usize;
        let source = &input[offset..offset + size];
        let clean = rpv_image::restore::clean(source, width, height, depth, step, strength)?;
        let changed = source
            .iter()
            .zip(&clean)
            .filter(|(a, b)| a.to_bits() != b.to_bits())
            .count();
        let maximum = source
            .iter()
            .zip(&clean)
            .map(|(a, b)| (a - b).abs())
            .fold(0.0, f64::max);
        let bound = 0.25 * step * strength * f64::from(1_u32 << (depth - 8));
        assert!(maximum <= bound + 1e-10);
        println!(
            "{{\"plane\":{plane},\"samples\":{size},\"changed\":{changed},\"max_delta\":{maximum:.12},\"bound\":{bound:.12},\"depth\":{depth},\"step\":{step},\"strength\":{strength}}}"
        );
        for sample in clean {
            if depth == 8 {
                output.push(sample.round() as u8);
            } else {
                output.extend((sample.round() as u16).to_le_bytes());
            }
        }
        offset += size;
    }
    fs::write(&args[7], output)?;
    Ok(())
}
