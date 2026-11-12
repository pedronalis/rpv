//! Real pictures against live reference decoders (opt-in; nothing is committed):
//!
//! ```text
//! RPV_STILL_DIR=/path/to/pictures python3 scripts/cpu-proof-guard.py --heavy -- \
//!     cargo test -j 4 --release -p rpv-still --test real -- --ignored --nocapture
//! ```
//!
//! Every `.jpg` must match FFmpeg's planes within the IDCT tolerance of `oracle.rs` (YCbCr and
//! grey) and libjpeg-turbo's RGBA (through ImageMagick) within 3 levels; every `.png` must
//! match FFmpeg's `rgba` exactly (`rgba64be` narrowed with rounding for 16-bit pictures).
use rpv_still::{Limits, jpeg};
use std::process::Command;

fn run(args: &[&str]) -> Vec<u8> {
    let output = Command::new(args[0]).args(&args[1..]).output().unwrap();
    assert!(output.status.success(), "{args:?}");
    output.stdout
}

fn max_diff(a: &[u8], b: &[u8]) -> u8 {
    assert_eq!(a.len(), b.len());
    a.iter()
        .zip(b)
        .map(|(x, y)| x.abs_diff(*y))
        .max()
        .unwrap_or(0)
}

#[test]
#[ignore]
fn real_pictures_match_the_reference_decoders() {
    let dir = std::env::var("RPV_STILL_DIR").expect("RPV_STILL_DIR");
    let mut names: Vec<_> = std::fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect();
    names.sort();
    let (mut jpegs, mut pngs, mut failures) = (0, 0, Vec::new());
    let mut histogram = [0usize; 4];
    // Time of the player's whole path (decode, fit to 4096, YCbCr planes), slowest picture.
    let (mut total, mut slowest) = (
        std::time::Duration::ZERO,
        (std::time::Duration::ZERO, String::new()),
    );
    for path in names {
        let file = path.to_str().unwrap();
        let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");
        let data = std::fs::read(&path).unwrap();
        let start = std::time::Instant::now();
        let shown = rpv_still::picture(&data, 4096);
        let took = start.elapsed();
        total += took;
        if took > slowest.0 {
            slowest = (took, file.to_owned());
        }
        if let Err(error) = shown {
            failures.push(format!("{file}: player path failed: {error}"));
        }
        let base = [
            "/usr/bin/ffmpeg",
            "-v",
            "error",
            "-nostdin",
            "-threads",
            "1",
            "-noautorotate",
            "-i",
            file,
            "-f",
            "rawvideo",
            "-pix_fmt",
        ];
        let probe = String::from_utf8(run(&[
            "/usr/bin/ffprobe",
            "-v",
            "error",
            "-select_streams",
            "v:0",
            "-show_entries",
            "stream=pix_fmt",
            "-of",
            "csv=p=0",
            file,
        ]))
        .unwrap();
        let format = probe.trim();
        match ext {
            "jpg" => {
                jpegs += 1;
                let raw = jpeg::decode_raw(&data, &Limits::default()).unwrap();
                if format.starts_with("yuvj") || format == "gray" {
                    let ours: Vec<u8> = raw.planes.iter().flat_map(|p| p.data.clone()).collect();
                    let theirs = run(&[base.as_slice(), &[format, "-"]].concat());
                    let max = max_diff(&ours, &theirs);
                    histogram[usize::from(max.min(3))] += 1;
                    if max > 2 {
                        failures.push(format!("{file}: planes max {max}"));
                    }
                }
                let image = rpv_still::decode(&data, &Limits::default()).unwrap();
                if raw.orientation == 1 {
                    let libjpeg = run(&[
                        "/usr/bin/magick",
                        "-limit",
                        "thread",
                        "1",
                        file,
                        "-depth",
                        "8",
                        "rgba:-",
                    ]);
                    let max = max_diff(&image.rgba(), &libjpeg);
                    if max > 3 {
                        failures.push(format!("{file}: rgba max {max} against libjpeg"));
                    }
                }
            }
            "png" => {
                pngs += 1;
                let image = rpv_still::decode(&data, &Limits::default())
                    .unwrap_or_else(|e| panic!("{file}: {e}"));
                let wide = format.contains("16") || format.contains("48") || format.contains("64");
                let expected: Vec<u8> = if wide {
                    run(&[base.as_slice(), &["rgba64be", "-"]].concat())
                        .as_chunks::<2>()
                        .0
                        .iter()
                        .map(|&v| ((u32::from(u16::from_be_bytes(v)) * 255 + 32895) >> 16) as u8)
                        .collect()
                } else {
                    run(&[base.as_slice(), &["rgba", "-"]].concat())
                };
                if image.rgba() != expected {
                    let max = max_diff(&image.rgba(), &expected);
                    failures.push(format!("{file} ({format}): rgba max {max}"));
                }
            }
            _ => {}
        }
    }
    println!(
        "{jpegs} JPEG, {pngs} PNG; JPEG planes max difference 0/1/2/>2: {histogram:?}; \
         {} failures",
        failures.len()
    );
    println!(
        "player path: {:.1} ms on average, slowest {:.1} ms ({})",
        total.as_secs_f64() * 1000.0 / (jpegs + pngs).max(1) as f64,
        slowest.0.as_secs_f64() * 1000.0,
        slowest.1
    );
    for failure in &failures {
        println!("  {failure}");
    }
    assert!(failures.is_empty());
}
