//! CPU reference for the player's classic restore, applied to 8-bit planar 4:2:0 frames:
//! `restore::clean` on every plane at the strength the player picks for the quantizer,
//! then `restore::dering` on luma. Used by the lab evaluation (`lab/nn/eval.py`).
//! With a STEPS file (one measured quantizer step per frame, from `rpv-compression-probe`) every frame
//! uses its own step, like the player; without it the QP argument stands for the whole clip.
use rpv_image::restore::{
    clean, dering,
    level::{Codec, Quantizer, force},
};
use std::{env, fs};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<_> = env::args().collect();
    if !(7..=8).contains(&args.len()) {
        return Err("usage: restore-classic WIDTH HEIGHT x264|x265 QP INPUT OUTPUT [STEPS]".into());
    }
    let w: u32 = args[1].parse()?;
    let h: u32 = args[2].parse()?;
    let codec = match args[3].as_str() {
        "x264" => Codec::H264,
        "x265" => Codec::Hevc,
        _ => return Err("codec must be x264 or x265".into()),
    };
    let qp: i32 = args[4].parse()?;
    // The player's steady state for a constant quantizer: the force, rounded to eighths.
    let strength_of = |q: Quantizer| (force(Some(q)) * 8.0).round() / 8.0;
    let steps: Option<Vec<f64>> = match args.get(7) {
        Some(path) => Some(
            fs::read_to_string(path)?
                .lines()
                .filter(|l| !l.trim().is_empty())
                .map(str::parse)
                .collect::<Result<_, _>>()?,
        ),
        None => None,
    };
    let fixed = Quantizer::h26x(codec, qp);
    let bytes = fs::read(&args[5])?;
    let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
    let frame = w as usize * h as usize + 2 * cw as usize * ch as usize;
    if bytes.is_empty() || bytes.len() % frame != 0 {
        return Err("input is not a whole number of yuv420p frames".into());
    }
    if let Some(steps) = &steps
        && steps.len() != bytes.len() / frame
    {
        return Err("STEPS needs one line per frame".into());
    }
    let mut output = Vec::with_capacity(bytes.len());
    let mut used = Vec::new();
    for (index, picture) in bytes.chunks_exact(frame).enumerate() {
        let quantizer = steps.as_ref().map_or(fixed, |s| Quantizer {
            codec,
            step: s[index],
        });
        let strength = strength_of(quantizer);
        used.push(format!("[{},{strength}]", quantizer.step));
        let mut offset = 0;
        for (plane, [width, height]) in [[w, h], [cw, ch], [cw, ch]].into_iter().enumerate() {
            let size = width as usize * height as usize;
            let source: Vec<f64> = picture[offset..offset + size]
                .iter()
                .map(|&b| f64::from(b))
                .collect();
            let mut result = clean(&source, width, height, 8, quantizer.step, strength)?;
            if plane == 0 {
                result = dering(&result, width, height, 8, false)?;
            }
            output.extend(result.iter().map(|v| v.round() as u8));
            offset += size;
        }
    }
    // One [step,strength] pair per frame.
    eprintln!("[{}]", used.join(","));
    fs::write(&args[6], output)?;
    Ok(())
}
