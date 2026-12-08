//! Renders one crop of one frame through the CPU reference of the player's picture path.
//!
//! `rpv-image-variants --frame <quadro.yuv> --size WxH --depth 8|10 --out 2560x1440
//!  --crop x,y,w,h --picture <n> [--set key=value]... --output <recorte.rgb>`
//!
//! "Today's picture" is whatever the `--set` keys name, in the player's order
//! (`rpv-image-vk` `record_video`, `production.wgsl`): cleanup, contour, [descale],
//! noise reducer, grain guard, deband, guided chroma, [grain], edge 2x stage for a marked
//! enlarged master, scaling to the output in the scaling domain, tone map, output encoding
//! and dither to 8 bits. Source-resolution stages run on the whole frame; scaling, tone and
//! dither are evaluated only for the crop rectangle. Output: raw rgb24, 8 bits.
use rpv_image::{
    ChromaLocation, Filter, OutputTransfer, Target, ToneMap, color, descale, edi,
    filter::{self, Domain, EwaLanczosSharp, Polar},
    master, metadata, noise,
    restore::{self, clean_qp::clean_qp, grain, level},
    tone::{Curve, Ipt},
};
use std::collections::BTreeMap;

type Fail = Box<dyn std::error::Error>;

struct Args {
    frame: String,
    size: [u32; 2],
    depth: u8,
    out: [u32; 2],
    crop: [u32; 4],
    picture: u64,
    set: BTreeMap<String, String>,
    output: String,
}

fn pair(text: &str, sep: char) -> Result<[u32; 2], Fail> {
    let (a, b) = text.split_once(sep).ok_or("expected AxB")?;
    Ok([a.parse()?, b.parse()?])
}
fn parse() -> Result<Args, Fail> {
    let mut it = std::env::args().skip(1);
    let (mut frame, mut size, mut depth, mut out, mut crop, mut picture, mut output) =
        (None, None, None, None, None, None, None);
    let mut set = BTreeMap::new();
    while let Some(flag) = it.next() {
        let mut value = || it.next().ok_or_else(|| format!("{flag} needs a value"));
        match flag.as_str() {
            "--frame" => frame = Some(value()?),
            "--size" => size = Some(pair(&value()?, 'x')?),
            "--depth" => depth = Some(value()?.parse::<u8>()?),
            "--out" => out = Some(pair(&value()?, 'x')?),
            "--crop" => {
                let v = value()?;
                let p: Vec<u32> = v.split(',').map(str::parse).collect::<Result<_, _>>()?;
                crop = Some(<[u32; 4]>::try_from(p).map_err(|_| "--crop x,y,w,h")?);
            }
            "--picture" => picture = Some(value()?.parse::<u64>()?),
            "--set" => {
                let v = value()?;
                let (k, val) = v.split_once('=').ok_or("--set key=value")?;
                if set.insert(k.to_string(), val.to_string()).is_some() {
                    return Err(format!("--set {k} given twice").into());
                }
            }
            "--output" => output = Some(value()?),
            other => return Err(format!("unknown argument {other}").into()),
        }
    }
    let need = |name: &str| format!("missing {name}");
    Ok(Args {
        frame: frame.ok_or_else(|| need("--frame"))?,
        size: size.ok_or_else(|| need("--size"))?,
        depth: depth.ok_or_else(|| need("--depth"))?,
        out: out.ok_or_else(|| need("--out"))?,
        crop: crop.ok_or_else(|| need("--crop"))?,
        picture: picture.ok_or_else(|| need("--picture"))?,
        set,
        output: output.ok_or_else(|| need("--output"))?,
    })
}

fn flag(set: &BTreeMap<String, String>, key: &str) -> Result<bool, Fail> {
    match set.get(key).map(String::as_str) {
        None | Some("no" | "off" | "false" | "0") => Ok(false),
        Some("yes" | "on" | "true" | "1") => Ok(true),
        Some(v) => Err(format!("{key}={v}: expected yes or no").into()),
    }
}
#[allow(dead_code)]
fn not_merged(key: &str) -> Fail {
    format!("{key}: not merged yet (the stage arrives from another slice)").into()
}

/// Keys the binary knows. Anything else is an error: an ignored key would render as today.
const KNOWN: &[&str] = &[
    "image-quality",
    "image-clean",
    "image-dering",
    "image-denoise",
    "image-grain-guard",
    "image-deband",
    "image-chroma-guided",
    "image-grain",
    "image-edge-upscale",
    "image-scaler",
    "image-clean-qp",
    // Vote-only inputs the player gets from the file instead of the command line.
    "quantizer",      // h264:<slice qp> | hevc:<slice qp>
    "quantizer-step", // h264|hevc|av1|vp9:<step>, as the player's reader reports it; wins over quantizer
    "strength",       // 0..1, replaces the strength computed from the quantizer
    "master",         // yes | no | auto (measured on this frame)
    // Sibling stages: accepted only switched off until their slice is merged.
    "image-descale",
    "image-deband-detail",
    "image-dither",
    "image-chroma-dering",
    "image-chroma-recon",
];

struct Planes {
    y: Vec<f64>,
    u: Vec<f64>,
    v: Vec<f64>,
}

fn load(a: &Args) -> Result<Planes, Fail> {
    let [w, h] = a.size;
    let (cw, ch) = (w.div_ceil(2) as usize, h.div_ceil(2) as usize);
    let counts = [(w * h) as usize, cw * ch, cw * ch];
    let bytes = std::fs::read(&a.frame)?;
    let per = if a.depth == 8 { 1 } else { 2 };
    if bytes.len() != counts.iter().sum::<usize>() * per {
        return Err(format!(
            "frame has {} bytes, expected {}",
            bytes.len(),
            counts.iter().sum::<usize>() * per
        )
        .into());
    }
    let mut at = 0;
    let mut plane = |n: usize| -> Vec<f64> {
        let v = (0..n)
            .map(|i| {
                if per == 1 {
                    f64::from(bytes[at + i])
                } else {
                    f64::from(u16::from_le_bytes([
                        bytes[at + 2 * i],
                        bytes[at + 2 * i + 1],
                    ]))
                }
            })
            .collect();
        at += n * per;
        v
    };
    Ok(Planes {
        y: plane(counts[0]),
        u: plane(counts[1]),
        v: plane(counts[2]),
    })
}

/// A map of QP per codec block: magic "RPVQ", u32 columns, rows, block size, then f32 QPs
/// (the SliceQPY scale, without the bit-depth offset), row-major, little endian.
fn read_map(path: &str) -> Result<([u32; 2], u32, Vec<f64>), Fail> {
    let b = std::fs::read(path)?;
    if b.len() < 16 || &b[..4] != b"RPVQ" {
        return Err("qp map: bad magic".into());
    }
    let u = |o: usize| u32::from_le_bytes(b[o..o + 4].try_into().unwrap());
    let (cols, rows, block) = (u(4), u(8), u(12));
    if b.len() != 16 + 4 * (cols as usize) * (rows as usize) {
        return Err("qp map: wrong size".into());
    }
    let qp = (0..(cols * rows) as usize)
        .map(|i| {
            f64::from(f32::from_le_bytes(
                b[16 + 4 * i..20 + 4 * i].try_into().unwrap(),
            ))
        })
        .collect();
    Ok(([cols, rows], block, qp))
}

fn quantizer(set: &BTreeMap<String, String>) -> Result<Option<level::Quantizer>, Fail> {
    if let Some(v) = set.get("quantizer-step") {
        let (codec, step) = v
            .split_once(':')
            .ok_or("quantizer-step=<h264|hevc|av1|vp9>:<step>")?;
        let codec = match codec {
            "h264" => level::Codec::H264,
            "hevc" => level::Codec::Hevc,
            "av1" => level::Codec::Av1,
            "vp9" => level::Codec::Vp9,
            _ => return Err("quantizer-step codec must be h264, hevc, av1 or vp9".into()),
        };
        let step: f64 = step.parse()?;
        if !step.is_finite() || step < 0.0 {
            return Err("quantizer-step must be a finite step of zero or more".into());
        }
        return Ok(Some(level::Quantizer { codec, step }));
    }
    let Some(v) = set.get("quantizer") else {
        return Ok(None);
    };
    let (codec, qp) = v.split_once(':').ok_or("quantizer=<h264|hevc>:<qp>")?;
    let codec = match codec {
        "h264" => level::Codec::H264,
        "hevc" => level::Codec::Hevc,
        _ => return Err("quantizer codec must be h264 or hevc".into()),
    };
    Ok(Some(level::Quantizer::h26x(codec, qp.parse()?)))
}

fn run() -> Result<(), Fail> {
    let a = parse()?;
    for k in a.set.keys() {
        if !KNOWN.contains(&k.as_str()) {
            return Err(format!("unknown key {k}").into());
        }
    }
    let set = &a.set;
    let [w, h] = a.size;
    let [dw, dh] = a.out;
    let [cx, cy, cwid, chei] = a.crop;
    if !matches!(a.depth, 8 | 10)
        || w < 2
        || h < 2
        || cwid == 0
        || chei == 0
        || cx + cwid > dw
        || cy + chei > dh
    {
        return Err("size, depth or crop out of range".into());
    }
    // image-quality gates every other key, as in the player.
    match set.get("image-quality").map(String::as_str) {
        Some("yes") => {}
        _ => return Err("image-quality=yes is required".into()),
    }
    // Sibling stages: only the switched-off value is accepted until the merge.
    // image-descale=<height>:<bilinear|bicubic>:<polar|edi>, luma only (vote-only).
    let descale_spec = match set.get("image-descale").map(String::as_str) {
        None | Some("off") => None,
        Some(v) => {
            let parts: Vec<&str> = v.split(':').collect();
            let [height, kernel, path] = parts[..] else {
                return Err("image-descale=<height>:<bilinear|bicubic>:<polar|edi>".into());
            };
            let kernel = descale::Kernel::parse(kernel).ok_or("image-descale kernel")?;
            let edi = match path {
                "polar" => false,
                "edi" => true,
                _ => return Err("image-descale path must be polar or edi".into()),
            };
            Some((
                descale::Native {
                    height: height.parse()?,
                    kernel,
                },
                edi,
            ))
        }
    };
    let deband_detail = flag(set, "image-deband-detail")?;
    let blue = match set.get("image-dither").map(String::as_str) {
        None | Some("white") => false,
        Some("blue") => true,
        Some(v) => return Err(format!("image-dither={v}").into()),
    };
    let chroma_dering = flag(set, "image-chroma-dering")?;
    if chroma_dering && !flag(set, "image-dering")? {
        return Err("image-chroma-dering needs image-dering".into());
    }
    let recon = match set.get("image-chroma-recon").map(String::as_str) {
        None | Some("joint") => "joint",
        Some(v @ ("cfl" | "krig")) => v,
        Some(v) => return Err(format!("image-chroma-recon={v}").into()),
    };
    let scaler = set.get("image-scaler").map_or("polar", String::as_str);
    if !matches!(scaler, "polar" | "ewa-lanczossharp" | "lanczos3") {
        return Err(format!("image-scaler={scaler}").into());
    }
    if descale_spec.is_some() && (recon != "joint" || scaler != "polar") {
        return Err(
            "image-descale is not combined with image-chroma-recon or image-scaler in the vote"
                .into(),
        );
    }
    if flag(set, "image-grain")? {
        eprintln!("note: image-grain left out (it needs the scan's measured grain model)");
    }

    let depth = a.depth;
    let scale8 = f64::from(1u32 << (depth - 8));
    let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
    let source = load(&a)?;
    let full_hd = u64::from(w) * u64::from(h) <= 1920 * 1088;
    let q = quantizer(set)?;
    let mut strength = 0.0;
    if let Some(q) = q {
        strength = level::State::default().update(a.picture, Some(q), 0.0);
    }
    if let Some(v) = set.get("strength") {
        strength = v.parse()?;
        if !(0.0..=1.0).contains(&strength) {
            return Err("strength must be within 0..1".into());
        }
    }
    let (mut y, mut u, mut v) = (source.y.clone(), source.u.clone(), source.v.clone());

    // 1. Cleanup (Y, U, V), needs the quantizer and a positive strength.
    let clean_qp_map = set.get("image-clean-qp");
    if flag(set, "image-clean")? && clean_qp_map.is_some() {
        return Err("image-clean and image-clean-qp are alternatives".into());
    }
    let mut luma_stage = false;
    let mut guard_floor: Option<[f64; 8]> = None;
    if let Some(path) = clean_qp_map {
        // The map is H.264 only. Each block carries the player's strength for its own quantizer
        // and the cleanup runs whenever the map exists, whatever the frame strength.
        let (map, block, qps) = read_map(path)?;
        let steps: Vec<f64> = qps
            .iter()
            .map(|&p| level::Quantizer::h26x(level::Codec::H264, p.round() as i32).step)
            .collect();
        let strengths: Vec<f64> = steps
            .iter()
            .map(|&step| {
                let q = level::Quantizer {
                    codec: level::Codec::H264,
                    step,
                };
                (level::force(Some(q)) * 8.0).round() / 8.0
            })
            .collect();
        y = clean_qp(&y, w, h, depth, &steps, map, block, &strengths)?;
        u = clean_qp(&u, cw, ch, depth, &steps, map, block / 2, &strengths)?;
        v = clean_qp(&v, cw, ch, depth, &steps, map, block / 2, &strengths)?;
        luma_stage = strengths.iter().any(|&s| s > 0.0);
    } else if flag(set, "image-clean")? {
        // An unknown quantizer means strength 0: the cleanup is skipped, as in the player.
        if let Some(q) = q
            && strength > 0.0
            && q.step > 0.0
        {
            y = restore::clean(&y, w, h, depth, q.step, strength)?;
            u = restore::clean(&u, cw, ch, depth, q.step, strength)?;
            v = restore::clean(&v, cw, ch, depth, q.step, strength)?;
            luma_stage = true;
        }
    }
    // 2. Contour (luma only), whenever set.
    if flag(set, "image-dering")? {
        if chroma_dering {
            // Steered by the luma as it enters the contour stage.
            u = restore::dering_chroma(&u, &y, w, h, depth, false)?;
            v = restore::dering_chroma(&v, &y, w, h, depth, false)?;
        }
        y = restore::dering(&y, w, h, depth, false)?;
        luma_stage = true;
    }
    // 3. Descale (luma only, vote): picture A stays the normal chain; the descaled luma B is
    //    built after the remaining luma stages and mixed in at the end (see below).
    let y_contour = descale_spec.map(|_| y.clone());
    // 4. Noise reducer (luma only), 1080p-class pictures.
    if flag(set, "image-denoise")? && full_hd {
        y = restore::denoise(&y, w, h, depth)?;
        luma_stage = true;
    }
    // 5. Grain guard: needs a floor and an earlier luma stage in this very frame. The
    //    player's floor comes from the background scan over the file; here it is measured
    //    on this one frame (an estimate, listed in the README).
    if flag(set, "image-grain-guard")? && full_hd && luma_stage {
        fn plane(data: &[f64], width: u32, height: u32) -> grain::Plane<'_> {
            grain::Plane {
                data,
                width: width as usize,
                height: height as usize,
            }
        }
        let frame = grain::Frame {
            planes: [
                plane(&source.y, w, h),
                plane(&source.u, cw, ch),
                plane(&source.v, cw, ch),
            ],
            depth,
            quantizer_step: q.map(|q| q.step),
        };
        let floor = grain::floor(&[frame])?;
        guard_floor = Some(floor);
        y = restore::guard(&source.y, &y, w, h, depth, &floor)?;
        // The blend can overshoot the code range at black or white; the player's textures clamp it.
        let max = f64::from((1u32 << depth) - 1);
        y.iter_mut().for_each(|v| *v = v.clamp(0.0, max));
    }
    // 6. Deband (Y, U, V, same frame seed), only while the compression strength is positive.
    if flag(set, "image-deband")? && strength > 0.0 {
        let params = restore::Deband::for_transfer(1);
        if deband_detail {
            // Mask from the luma as it enters deband; U and V use the carried mask.
            let mask = restore::detail_mask(&y, w, h, depth)?;
            let cmask = restore::detail_mask_chroma(&mask, w, h)?;
            y = restore::deband_masked(&y, w, h, depth, a.picture, params, &mask)?;
            u = restore::deband_masked(&u, cw, ch, depth, a.picture, params, &cmask)?;
            v = restore::deband_masked(&v, cw, ch, depth, a.picture, params, &cmask)?;
        } else {
            y = restore::deband(&y, w, h, depth, a.picture, params)?;
            u = restore::deband(&u, cw, ch, depth, a.picture, params)?;
            v = restore::deband(&v, cw, ch, depth, a.picture, params)?;
        }
    }
    // 7. Chroma: guided joint bilateral on the restored luma, else the polar value.
    let color_spec = {
        let mut c = metadata::sdr_preset(depth);
        c.chroma_location = Some(ChromaLocation::Left);
        c
    };
    let location = ChromaLocation::Left;
    let siting = location.offset([1, 1])?;
    let guided = flag(set, "image-chroma-guided")?;
    let polar = Polar::default();
    let (gu, gv) = if recon == "cfl" {
        (
            Some(restore::recon::chroma_cfl(&u, &y, [w, h], location, depth)?),
            Some(restore::recon::chroma_cfl(&v, &y, [w, h], location, depth)?),
        )
    } else if recon == "krig" {
        (
            Some(restore::recon::chroma_krig(
                &u,
                &y,
                [w, h],
                location,
                depth,
            )?),
            Some(restore::recon::chroma_krig(
                &v,
                &y,
                [w, h],
                location,
                depth,
            )?),
        )
    } else if guided {
        (
            Some(restore::chroma_guided(&u, &y, [w, h], location, depth)?),
            Some(restore::chroma_guided(&v, &y, [w, h], location, depth)?),
        )
    } else {
        (None, None)
    };
    // 8. [grain would add the measured grain here]

    let transform = color::Transform::new(color_spec, Target::sdr(203.0))?;
    let curve = Curve::new(ToneMap::Bt2390, 203.0, Target::sdr(203.0))?;
    let ipt = Ipt::new(1)?;
    let gamut = transform.gamut_matrix();
    let to_source = color::inverse(gamut);

    // The edge 2x stage runs only for a marked enlarged master (see `wants_edge`).
    let master_mark = match set.get("master").map(String::as_str) {
        Some("yes") => true,
        Some("no") | None => false,
        Some("auto") => {
            let eight: Vec<f64> = source.y.iter().map(|v| v / scale8).collect();
            master::high_band_db(&eight, w as usize, h as usize)?.is_some_and(|d| d < -19.1)
        }
        Some(v) => return Err(format!("master={v}").into()),
    };
    let enlarged = dw > w && dh > h;
    let one_and_a_half = dw * 2 >= w * 3 && dh * 2 >= h * 3;
    let one_and_a_fifth = dw * 5 >= w * 6 && dh * 5 >= h * 6;
    let edge = flag(set, "image-edge-upscale")?
        && enlarged
        && (one_and_a_half || master_mark && one_and_a_fifth);
    if edge && recon != "joint" {
        return Err("image-chroma-recon=cfl|krig is not defined for the edge 2x stage".into());
    }
    let (vw, vh) = if edge { (w * 2, h * 2) } else { (w, h) };
    let polar_scale = !edge && [vw, vh] != [dw, dh] && dw >= vw && dh >= vh;
    let domain = if polar_scale {
        Domain::Gamma {
            white: transform.reference().sdr_white_nits,
        }
    } else {
        Domain::Linear
    };

    // Rows of the (possibly doubled) scaled source the crop needs, with a margin.
    let src_row = |out: u32| filter::polar_center(out, vh, dh);
    let r0 = (src_row(cy).floor() as i64 - 8).max(0) as u32;
    let r1 = ((src_row(cy + chei - 1).ceil() as i64) + 9).min(i64::from(vh) - 1) as u32;
    let rows = (r1 - r0 + 1) as usize;

    // Picture rows [r0, r1] of the scaled source, in the scaling domain: [row][column] RGB.
    let mut rgb: Vec<[f64; 3]> = Vec::with_capacity(rows * vw as usize);
    let mut edge_luma: Option<Vec<f64>> = None;
    if edge {
        let eight: Vec<f64> = y.iter().map(|v| v / scale8).collect();
        edge_luma = Some(
            edi::edi_2x(&eight, w, h)?
                .into_iter()
                .map(|v| v * scale8)
                .collect(),
        );
    }
    for sy in r0..=r1 {
        for sx in 0..vw {
            let (luma, c) = if let Some(big) = &edge_luma {
                let luma = big[(sy * vw + sx) as usize];
                // Chroma at the enlarged pixel: source position x/2 - 1/4.
                let pos = [f64::from(sx) * 0.5 - 0.25, f64::from(sy) * 0.5 - 0.25];
                let one = |p: &[f64]| {
                    if guided {
                        restore::chroma_guided_at(p, &y, [w, h], location, depth, pos, luma)
                    } else {
                        let center = [(pos[0] - siting[0]) * 0.5, (pos[1] - siting[1]) * 0.5];
                        polar.sample(p, [cw, ch], center, 1.0)
                    }
                };
                (luma, [one(&u)?, one(&v)?])
            } else {
                let i = (sy * w + sx) as usize;
                let c = if let (Some(gu), Some(gv)) = (&gu, &gv) {
                    [gu[i], gv[i]]
                } else {
                    let center = [
                        (f64::from(sx) - siting[0]) * 0.5,
                        (f64::from(sy) - siting[1]) * 0.5,
                    ];
                    [
                        polar.sample(&u, [cw, ch], center, 1.0)?,
                        polar.sample(&v, [cw, ch], center, 1.0)?,
                    ]
                };
                (y[i], c)
            };
            let lin = transform.decode_rgb(transform.ycbcr_to_rgb([luma, c[0], c[1]]));
            rgb.push(if domain == Domain::Linear {
                lin
            } else {
                color::apply(to_source, lin).map(|c| domain.forward(c))
            });
        }
    }
    let back = |p: [f64; 3]| {
        if domain == Domain::Linear {
            p
        } else {
            color::apply(gamut, p.map(|c| domain.inverse(c)))
        }
    };

    // Scaling for the crop only.
    let mut scaled: Vec<[f64; 3]> = Vec::with_capacity((cwid * chei) as usize);
    let rgb_at = |row: u32, x: u32| rgb[((row - r0) * vw + x) as usize];
    if polar_scale && scaler != "lanczos3" {
        let planes: [Vec<f64>; 3] = std::array::from_fn(|c| rgb.iter().map(|p| p[c]).collect());
        let ewa = EwaLanczosSharp::default();
        for oy in cy..cy + chei {
            for ox in cx..cx + cwid {
                let center = [
                    filter::polar_center(ox, vw, dw),
                    filter::polar_center(oy, vh, dh) - f64::from(r0),
                ];
                let mut px = [0.0; 3];
                for c in 0..3 {
                    px[c] = if scaler == "ewa-lanczossharp" {
                        ewa.sample(
                            &planes[c],
                            [vw, rows as u32],
                            center,
                            filter::EWA_LANCZOS_ANTIRING,
                        )?
                    } else {
                        polar.sample(&planes[c], [vw, rows as u32], center, 1.0)?
                    };
                }
                scaled.push(back(px));
            }
        }
    } else {
        // Separable: Lanczos3 when reducing, else Catmull-Rom (today's non-polar path); the
        // lanczos3 rival uses Lanczos3 for the enlargement, in the same gamma domain.
        let pick = |reduce: bool| {
            if reduce || (scaler == "lanczos3" && polar_scale) {
                Filter::Lanczos3
            } else {
                Filter::PolarCubic.separable()
            }
        };
        let antiring = if scaler == "lanczos3" && polar_scale {
            0.6
        } else {
            1.0
        };
        let wx = filter::weights(pick(dw < vw), vw, dw, 0.0)?;
        let wy = filter::weights(pick(dh < vh), vh, dh, 0.0)?;
        // Horizontal pass on the needed rows, then the vertical pass per output column.
        let mut horizontal = vec![[0.0; 3]; rows * cwid as usize];
        for row in r0..=r1 {
            let line: [Vec<f64>; 3] =
                std::array::from_fn(|c| (0..vw).map(|x| rgb_at(row, x)[c]).collect());
            for ox in cx..cx + cwid {
                for c in 0..3 {
                    horizontal[(row - r0) as usize * cwid as usize + (ox - cx) as usize][c] =
                        wx.sample(ox as usize, &line[c], antiring)?;
                }
            }
        }
        let mut columns = vec![[0.0; 3]; (cwid * chei) as usize];
        for ox in cx..cx + cwid {
            let mut column = vec![vec![0.0; vh as usize]; 3];
            for row in r0..=r1 {
                let hv = horizontal[(row - r0) as usize * cwid as usize + (ox - cx) as usize];
                for c in 0..3 {
                    column[c][row as usize] = hv[c];
                }
            }
            for oy in cy..cy + chei {
                for c in 0..3 {
                    columns[((oy - cy) * cwid + (ox - cx)) as usize][c] =
                        wy.sample(oy as usize, &column[c], antiring)?;
                }
            }
        }
        scaled.extend(columns.into_iter().map(back));
    }

    // Descale mix, in linear RGB after scaling and before the tone map (the colour path scales
    // RGB, so luma alone is not available at the output size): out = keep * A + (1 - keep) * B,
    // B being the picture with the descaled luma and the normal chain's chroma.
    if let (Some((native, use_edi)), Some(y_contour)) = (descale_spec, &y_contour) {
        let max = f64::from((1u32 << depth) - 1);
        let keep = descale::keep_source(y_contour, w, h, depth, native)?;
        let d = descale::descale(y_contour, w, h, depth, native)?;
        let (nw, nh, span) = (d.width, d.height, d.span);
        let mut yb: Vec<f64> = d.plane.iter().map(|v| v.clamp(0.0, max)).collect();
        if flag(set, "image-denoise")? && full_hd {
            yb = restore::denoise(&yb, nw, nh, depth)?;
        }
        if let Some(floor) = guard_floor {
            let native_source: Vec<f64> = descale::descale(&source.y, w, h, depth, native)?
                .plane
                .iter()
                .map(|v| v.clamp(0.0, max))
                .collect();
            yb = restore::guard(&native_source, &yb, nw, nh, depth, &floor)?;
            yb.iter_mut().for_each(|v| *v = v.clamp(0.0, max));
        }
        if flag(set, "image-deband")? && strength > 0.0 {
            let params = restore::Deband::for_transfer(1);
            yb = if deband_detail {
                let mask = restore::detail_mask(&yb, nw, nh, depth)?;
                restore::deband_masked(&yb, nw, nh, depth, a.picture, params, &mask)?
            } else {
                restore::deband(&yb, nw, nh, depth, a.picture, params)?
            };
        }
        // Chroma of the normal chain at a source position (x, y in source pixels).
        let chroma_at = |xs: f64, ys: f64| -> Result<[f64; 2], Fail> {
            Ok(if let (Some(gu), Some(gv)) = (&gu, &gv) {
                [
                    polar.sample(gu, [w, h], [xs, ys], 1.0)?,
                    polar.sample(gv, [w, h], [xs, ys], 1.0)?,
                ]
            } else {
                let c = [(xs - siting[0]) * 0.5, (ys - siting[1]) * 0.5];
                [
                    polar.sample(&u, [cw, ch], c, 1.0)?,
                    polar.sample(&v, [cw, ch], c, 1.0)?,
                ]
            })
        };
        let to_linear = |luma: f64, c: [f64; 2]| {
            transform.decode_rgb(transform.ycbcr_to_rgb([luma, c[0], c[1]]))
        };
        let src_x = |ox: u32| (f64::from(ox) + 0.5) * f64::from(w) / f64::from(dw) - 0.5;
        let src_y = |oy: u32| (f64::from(oy) + 0.5) * f64::from(h) / f64::from(dh) - 0.5;
        let mut b: Vec<[f64; 3]> = Vec::with_capacity(scaled.len());
        if !use_edi {
            for oy in cy..cy + chei {
                for ox in cx..cx + cwid {
                    let nat = [
                        (f64::from(ox) + 0.5) * span / f64::from(dw) + (f64::from(nw) - span) / 2.0
                            - 0.5,
                        (f64::from(oy) + 0.5) * f64::from(nh) / f64::from(dh) - 0.5,
                    ];
                    let luma = polar.sample(&yb, [nw, nh], nat, 1.0)?;
                    b.push(to_linear(luma, chroma_at(src_x(ox), src_y(oy))?));
                }
            }
        } else {
            let eight: Vec<f64> = yb.iter().map(|v| v / scale8).collect();
            let big: Vec<f64> = edi::edi_2x(&eight, nw, nh)?
                .into_iter()
                .map(|v| v * scale8)
                .collect();
            let (gw, gh) = (nw * 2, nh * 2);
            let gspan = span * 2.0;
            let xcenter = |ox: u32| {
                (f64::from(ox) + 0.5) * gspan / f64::from(dw) + (f64::from(gw) - gspan) / 2.0 - 0.5
            };
            let ycenter = |oy: u32| (f64::from(oy) + 0.5) * f64::from(gh) / f64::from(dh) - 0.5;
            let (sxr, syr) = (gspan / f64::from(dw), f64::from(gh) / f64::from(dh));
            let xt: Vec<Vec<(usize, f64)>> = (cx..cx + cwid)
                .map(|ox| lanczos3_taps(gw as usize, xcenter(ox), sxr))
                .collect();
            let yt: Vec<Vec<(usize, f64)>> = (cy..cy + chei)
                .map(|oy| lanczos3_taps(gh as usize, ycenter(oy), syr))
                .collect();
            let rows_of = |t: &Vec<Vec<(usize, f64)>>| {
                (
                    t.iter().flatten().map(|p| p.0).min().unwrap(),
                    t.iter().flatten().map(|p| p.0).max().unwrap(),
                )
            };
            let (gx0, gx1) = rows_of(&xt);
            let (gy0, gy1) = rows_of(&yt);
            let bw = gx1 - gx0 + 1;
            let mut grid = Vec::with_capacity(bw * (gy1 - gy0 + 1));
            for gy in gy0..=gy1 {
                let ys = (gy as f64 + 0.5) * f64::from(h) / f64::from(gh) - 0.5;
                for gx in gx0..=gx1 {
                    let xs = ((gx as f64 + 0.5) - (f64::from(gw) - gspan) / 2.0) * f64::from(w)
                        / gspan
                        - 0.5;
                    grid.push(to_linear(big[gy * gw as usize + gx], chroma_at(xs, ys)?));
                }
            }
            // Horizontal pass on the needed rows, then vertical, in linear light.
            let mut horiz = vec![[0.0; 3]; (gy1 - gy0 + 1) * cwid as usize];
            for r in 0..=(gy1 - gy0) {
                for (i, taps) in xt.iter().enumerate() {
                    for (idx, wgt) in taps {
                        let px = grid[r * bw + (idx - gx0)];
                        for c in 0..3 {
                            horiz[r * cwid as usize + i][c] += wgt * px[c];
                        }
                    }
                }
            }
            for taps in &yt {
                for i in 0..cwid as usize {
                    let mut px = [0.0; 3];
                    for (idx, wgt) in taps {
                        for c in 0..3 {
                            px[c] += wgt * horiz[(idx - gy0) * cwid as usize + i][c];
                        }
                    }
                    b.push(px);
                }
            }
        }
        let mut below = 0usize;
        for (i, px) in scaled.iter_mut().enumerate() {
            let (ox, oy) = (cx + i as u32 % cwid, cy + i as u32 / cwid);
            let k = bilinear(&keep, w, h, src_x(ox), src_y(oy));
            below += usize::from(k < 0.5);
            for c in 0..3 {
                px[c] = k * px[c] + (1.0 - k) * b[i][c];
            }
        }
        eprintln!(
            "descale: keep<0.5 share={:.6}",
            below as f64 / scaled.len() as f64
        );
    }

    // Tone map (identity-like for SDR to SDR), output encoding, dither to 8 bits.
    let _ = OutputTransfer::Bt1886;
    let mut bytes = Vec::with_capacity(scaled.len() * 3);
    for (i, p) in scaled.iter().enumerate() {
        let (ox, oy) = (cx + i as u32 % cwid, cy + i as u32 / cwid);
        let mapped = curve.map_ipt(*p, &ipt);
        let encoded = transform.encode_rgb(mapped);
        for (k, c) in encoded.into_iter().enumerate() {
            bytes.push(if blue {
                noise::quantize_blue(c, ox, oy, k, 8)?
            } else {
                noise::quantize(c, ox, oy, a.picture, 8)?
            } as u8);
        }
    }
    std::fs::write(&a.output, bytes)?;
    Ok(())
}

/// Lanczos3 taps (index, weight) around `center`, widened by `scale` when reducing,
/// normalised, indices clamped to the plane.
fn lanczos3_taps(len: usize, center: f64, scale: f64) -> Vec<(usize, f64)> {
    fn sinc(x: f64) -> f64 {
        if x == 0.0 {
            1.0
        } else {
            (std::f64::consts::PI * x).sin() / (std::f64::consts::PI * x)
        }
    }
    let s = scale.max(1.0);
    let r = 3.0 * s;
    let mut taps: Vec<(usize, f64)> = Vec::new();
    let mut total = 0.0;
    for i in (center - r).ceil() as i64..=(center + r).floor() as i64 {
        let x = (i as f64 - center) / s;
        let wgt = if x.abs() < 3.0 {
            sinc(x) * sinc(x / 3.0)
        } else {
            0.0
        };
        let idx = i.clamp(0, len as i64 - 1) as usize;
        match taps.iter_mut().find(|t| t.0 == idx) {
            Some(t) => t.1 += wgt,
            None => taps.push((idx, wgt)),
        }
        total += wgt;
    }
    taps.iter_mut().for_each(|t| t.1 /= total);
    taps
}

/// Bilinear sample of a `w` x `h` plane at pixel-centre coordinates, clamped at the edges.
fn bilinear(plane: &[f64], w: u32, h: u32, x: f64, y: f64) -> f64 {
    let (x, y) = (
        x.clamp(0.0, f64::from(w - 1)),
        y.clamp(0.0, f64::from(h - 1)),
    );
    let (x0, y0) = (x.floor() as usize, y.floor() as usize);
    let (x1, y1) = ((x0 + 1).min(w as usize - 1), (y0 + 1).min(h as usize - 1));
    let (fx, fy) = (x - x0 as f64, y - y0 as f64);
    let at = |xx: usize, yy: usize| plane[yy * w as usize + xx];
    let top = at(x0, y0) + fx * (at(x1, y0) - at(x0, y0));
    let bottom = at(x0, y1) + fx * (at(x1, y1) - at(x0, y1));
    top + fy * (bottom - top)
}

/// `--high-band-db <luma file> <width> <height> <depth>`: the master measure of one frame's
/// native luma plane (8-bit bytes or 16-bit little endian), `none` when it has no texture.
#[allow(clippy::chunks_exact_to_as_chunks)]
fn high_band(args: &[String]) -> Result<(), Fail> {
    let [file, w, h, depth] = args else {
        return Err("--high-band-db <luma file> <width> <height> <depth>".into());
    };
    let (w, h, depth): (usize, usize, u32) = (w.parse()?, h.parse()?, depth.parse()?);
    let bytes = std::fs::read(file)?;
    let scale = f64::from(1u32 << (depth - 8));
    let luma: Vec<f64> = if depth == 8 {
        bytes.iter().map(|&b| f64::from(b)).collect()
    } else {
        bytes
            .chunks_exact(2)
            .map(|c| f64::from(u16::from_le_bytes([c[0], c[1]])) / scale)
            .collect()
    };
    match master::high_band_db(&luma, w, h)? {
        Some(db) => println!("{db}"),
        None => println!("none"),
    }
    Ok(())
}

fn main() -> std::process::ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let result = match args.first().map(String::as_str) {
        Some("--high-band-db") => high_band(&args[1..]),
        _ => run(),
    };
    match result {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("rpv-image-variants: {e}");
            std::process::ExitCode::FAILURE
        }
    }
}
