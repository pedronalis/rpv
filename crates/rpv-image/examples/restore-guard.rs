//! CPU reference of the grain guard on real 8-bit luma frames, for measuring what it keeps:
//! the floor comes from frame 0 (`grain::floor`), the guard runs on frame INDEX against a
//! proposed luma read as little-endian f32 codes, or against `restore::denoise` of that frame.
//! Prints the floor; writes the guarded luma (and, for `denoise`, the unguarded one) as f32.
use rpv_image::restore::{denoise, grain, guard};
use std::{env, fs};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<_> = env::args().collect();
    if args.len() != 7 {
        return Err(
            "usage: restore-guard WIDTH HEIGHT LUMA.y8 INDEX PROPOSED.f32|denoise OUTPUT.f32"
                .into(),
        );
    }
    let (w, h): (u32, u32) = (args[1].parse()?, args[2].parse()?);
    let size = w as usize * h as usize;
    let bytes = fs::read(&args[3])?;
    let index: usize = args[4].parse()?;
    if size == 0 || bytes.len() < size * (index + 1) {
        return Err("LUMA.y8 does not hold frame INDEX".into());
    }
    let luma = |i: usize| -> Vec<f64> {
        bytes[i * size..][..size]
            .iter()
            .map(|&v| v.into())
            .collect()
    };
    let first = luma(0);
    let chroma = vec![128.0; w.div_ceil(2) as usize * h.div_ceil(2) as usize];
    let plane = |data, width: u32, height: u32| grain::Plane {
        data,
        width: width as usize,
        height: height as usize,
    };
    let half = plane(&chroma, w.div_ceil(2), h.div_ceil(2));
    let floor = grain::floor(&[grain::Frame {
        planes: [plane(&first, w, h), half, half],
        depth: 8,
        quantizer_step: None,
    }])?;
    println!("floor {floor:?}");
    let source = luma(index);
    let f32s = |v: &[f64]| {
        v.iter()
            .flat_map(|x| (*x as f32).to_le_bytes())
            .collect::<Vec<u8>>()
    };
    let proposed: Vec<f64> = if args[5] == "denoise" {
        let d = denoise(&source, w, h, 8)?;
        fs::write(format!("{}.unguarded", args[6]), f32s(&d))?;
        d
    } else {
        let p = fs::read(&args[5])?;
        if p.len() != size * 4 {
            return Err("PROPOSED.f32 is not one frame".into());
        }
        p.as_chunks::<4>()
            .0
            .iter()
            .map(|b| f32::from_le_bytes(*b).into())
            .collect()
    };
    fs::write(&args[6], f32s(&guard(&source, &proposed, w, h, 8, &floor)?))?;
    Ok(())
}
