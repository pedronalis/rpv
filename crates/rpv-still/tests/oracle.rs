//! Comparison with reference decoders on the committed fixtures (`tests/data/generate.py`).
//!
//! PNG must match FFmpeg 8.1.3's `-pix_fmt rgba` exactly (16-bit PNG: `rgba64be`, narrowed
//! with rounding, because FFmpeg dithers when it narrows to `rgba` itself).
//!
//! JPEG is judged twice. The component planes, before upsampling and colour conversion, must
//! match FFmpeg's planes in the decoder's own pixel format, where only the inverse DCT may
//! differ (`JPEG_PLANE_MAX`). The final RGBA must match libjpeg-turbo's (through ImageMagick),
//! which upsamples chroma with the same triangle filter; FFmpeg's `rgba` is not the target
//! there, because its bicubic chroma interpolation differs by tens of levels at hard colour
//! edges, a choice of filter rather than an error.
use rpv_still::{Image, Limits, Pixels, jpeg};
use std::path::PathBuf;

/// Largest difference allowed between our JPEG planes and FFmpeg's. Both inverse DCTs meet
/// IEEE 1180 (peak error 1 per sample against the exact transform), so two can differ by 2.
const JPEG_PLANE_MAX: u8 = 2;
const JPEG_PLANE_PSNR: f64 = 45.0;
/// Against libjpeg's RGBA, a 1-level IDCT difference in Y, Cb and Cr can reach 3 levels in a
/// colour channel after conversion (R = Y + 1.402 Cr, B = Y + 1.772 Cb).
const JPEG_RGBA_MAX: u8 = 3;
const JPEG_RGBA_PSNR: f64 = 45.0;

fn data() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/data")
}

fn fixtures(extension: &str) -> Vec<PathBuf> {
    let mut names: Vec<PathBuf> = std::fs::read_dir(data())
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|e| e == extension))
        .collect();
    names.sort();
    names
}

/// Maximum absolute difference and PSNR (dB) of two equal-length sample runs.
fn compare(a: &[u8], b: &[u8]) -> (u8, f64) {
    assert_eq!(a.len(), b.len());
    let max = a
        .iter()
        .zip(b)
        .map(|(x, y)| x.abs_diff(*y))
        .max()
        .unwrap_or(0);
    let mse = a
        .iter()
        .zip(b)
        .map(|(x, y)| f64::from(x.abs_diff(*y)).powi(2))
        .sum::<f64>()
        / a.len() as f64;
    let psnr = if mse == 0.0 {
        f64::INFINITY
    } else {
        10.0 * (255.0f64 * 255.0 / mse).log10()
    };
    (max, psnr)
}

fn orientation(name: &str) -> u8 {
    name.split_once("exif-")
        .and_then(|(_, n)| n.parse().ok())
        .unwrap_or(1)
}

/// FFmpeg's (unrotated) reference turned upright the way the picture asks.
fn reference(path: &std::path::Path, width: u32, height: u32) -> Vec<u8> {
    let rgba = match std::fs::read(format!("{}.rgba64", path.display())) {
        Ok(wide) => wide
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&v| ((u32::from(u16::from_be_bytes(v)) * 255 + 32895) >> 16) as u8)
            .collect(),
        Err(_) => std::fs::read(format!("{}.rgba", path.display())).unwrap(),
    };
    let name = path.file_stem().unwrap().to_str().unwrap();
    let o = orientation(name);
    let (w, h) = if o >= 5 {
        (height, width)
    } else {
        (width, height)
    };
    let image = Image {
        width: w,
        height: h,
        pixels: Pixels::Rgba(rgba),
    }
    .orient(o);
    assert_eq!((image.width, image.height), (width, height), "{name}");
    image.rgba()
}

#[test]
fn png_matches_ffmpeg_exactly() {
    let names = fixtures("png");
    assert!(names.len() >= 30);
    for path in names {
        let name = path.file_stem().unwrap().to_str().unwrap().to_owned();
        let image = rpv_still::decode(&std::fs::read(&path).unwrap(), &Limits::default())
            .unwrap_or_else(|e| panic!("{name}: {e}"));
        let expected = reference(&path, image.width, image.height);
        let got = image.rgba();
        let first = got.iter().zip(&expected).position(|(a, b)| a != b);
        assert!(
            first.is_none(),
            "{name}: first difference at byte {first:?} ({} x {})",
            image.width,
            image.height
        );
    }
}

#[test]
fn jpeg_planes_match_ffmpeg_within_the_idct_tolerance() {
    let formats = std::fs::read_to_string(data().join("formats.txt")).unwrap();
    let mut checked = 0;
    for line in formats.lines() {
        let (name, format) = line.split_once(' ').unwrap();
        // FFmpeg converts CMYK and YCCK itself; those are judged on RGBA below.
        let order: &[usize] = match format {
            "gray" => &[0],
            "gbrp" => &[1, 2, 0],
            f if f.starts_with("yuvj") => &[0, 1, 2],
            _ => continue,
        };
        let path = data().join(format!("{name}.jpg"));
        let raw = jpeg::decode_raw(&std::fs::read(&path).unwrap(), &Limits::default())
            .unwrap_or_else(|e| panic!("{name}: {e}"));
        let ours: Vec<u8> = order
            .iter()
            .flat_map(|&i| raw.planes[i].data.clone())
            .collect();
        let theirs = std::fs::read(format!("{}.planes", path.display())).unwrap();
        let (max, psnr) = compare(&ours, &theirs);
        println!("{name:24} planes  max {max}  PSNR {psnr:.1} dB");
        assert!(
            max <= JPEG_PLANE_MAX && psnr >= JPEG_PLANE_PSNR,
            "{name}: max {max}, PSNR {psnr:.1}"
        );
        checked += 1;
    }
    assert!(checked >= 21, "{checked}");
}

#[test]
fn jpeg_rgba_matches_libjpeg_within_the_idct_tolerance() {
    let names = fixtures("jpg");
    assert!(names.len() >= 20);
    for path in names {
        let name = path.file_stem().unwrap().to_str().unwrap().to_owned();
        let image = rpv_still::decode(&std::fs::read(&path).unwrap(), &Limits::default())
            .unwrap_or_else(|e| panic!("{name}: {e}"));
        let expected = reference(&path, image.width, image.height);
        let (max, psnr) = compare(&image.rgba(), &expected);
        println!("{name:24} rgba    max {max}  PSNR {psnr:.1} dB");
        assert!(
            max <= JPEG_RGBA_MAX && psnr >= JPEG_RGBA_PSNR,
            "{name}: max {max}, PSNR {psnr:.1}"
        );
    }
}

#[test]
fn exif_orientation_only_turns_the_picture() {
    let upright = rpv_still::decode(
        &std::fs::read(data().join("baseline-420.jpg")).unwrap(),
        &Limits::default(),
    )
    .unwrap();
    for o in [3u8, 6, 8] {
        let turned = rpv_still::decode(
            &std::fs::read(data().join(format!("exif-{o}.jpg"))).unwrap(),
            &Limits::default(),
        )
        .unwrap();
        let expected = Image {
            width: upright.width,
            height: upright.height,
            pixels: Pixels::Rgba(upright.rgba()),
        }
        .orient(o);
        assert_eq!(
            (turned.width, turned.height),
            (expected.width, expected.height)
        );
        assert_eq!(turned.rgba(), expected.rgba(), "exif-{o}");
    }
}
