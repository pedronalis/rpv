use rpv_image::{
    ChromaLocation, Filter, Range, Target, ToneDomain, ToneMap,
    color::Transform,
    filter::{self, Axis},
    restore::level::{Codec, Quantizer},
    tone::Curve,
};
use rpv_image_vk::{
    Context, Permit,
    graph::{Packing, Plan, Settings, Source},
    production_proof,
};
fn context() -> rpv_image_vk::Result<std::sync::Arc<Context>> {
    let no = std::env::args().any(|a| a == "--no-fma");
    let require = std::env::args().any(|a| a == "--require-fma");
    if no && require {
        return Err(rpv_image_vk::Error::Invalid("conflicting FMA controls"));
    }
    let permit = Permit::from_env()?;
    let ctx = if no {
        Context::new_without_fma(permit)?
    } else {
        Context::new(permit)?
    };
    if require && !ctx.shader_fma_enabled() {
        return Err(rpv_image_vk::Error::Invalid(
            "required FMA float32/RTE32 was not enabled",
        ));
    }
    Ok(ctx)
}
const ID: u64 = 0x12345678abcdef01;
fn settings(src: [u32; 2], output: [u32; 2], packing: Packing, depth: u8, kind: u8) -> Settings {
    let mut color = rpv_image::metadata::sdr_preset(depth);
    color.chroma_location = Some(ChromaLocation::Left);
    if kind == 1 {
        color.matrix = 6;
        color.primaries = 6;
        color.range = Range::Full;
    }
    if kind >= 2 {
        color.matrix = 9;
        color.primaries = 9;
        color.transfer = if kind == 2 { 16 } else { 18 };
    }
    if packing == Packing::Gbr {
        color.matrix = 0;
        color.range = Range::Full;
    }
    Settings {
        source: Source {
            extent: src,
            crop: [0, 0],
            visible: src,
            subsampling: if packing == Packing::Gbr {
                [0, 0]
            } else {
                [1, 1]
            },
            packing,
            depth,
        },
        output,
        canvas: output,
        origin: [0, 0],
        color,
        target: Target::sdr(203.0),
        source_peak_nits: if kind >= 2 { 1000.0 } else { 203.0 },
        filter: Filter::CatmullRom,
        tone: ToneMap::Bt2390,
        tone_domain: ToneDomain::Channel,
        antiring: 1.0,
        dither: false,
        deband: Default::default(),
        deblock: false,
        clean: false,
        dering: false,
        denoise: false,
        guard: false,
        edge: false,
        neural: false,
        chroma_guided: false,
        measure_peak: false,
        linear_fp16: false,
    }
}
/// The player's image path: polar upscaling (sigmoid/PQ domain) and IPT tone.
fn player_settings(
    src: [u32; 2],
    output: [u32; 2],
    packing: Packing,
    depth: u8,
    kind: u8,
) -> Settings {
    let mut s = settings(src, output, packing, depth, kind);
    s.filter = Filter::PolarCubic;
    s.antiring = 1.0;
    s.tone_domain = ToneDomain::Ipt;
    s
}
fn polar_scale(s: &Settings) -> bool {
    let [vw, vh] = s.source.visible;
    let [dw, dh] = s.output;
    s.filter == Filter::PolarCubic && [vw, vh] != [dw, dh] && dw >= vw && dh >= vh
}
fn target_cases() -> Vec<(Settings, bool)> {
    use rpv_image::OutputTransfer;
    let mut cases = vec![];
    for peak in [100.0, 203.0, 600.0, 1000.0] {
        for black in [0.0, 0.05] {
            for tone in [ToneMap::Bt2390, ToneMap::Spline] {
                for transfer in [
                    OutputTransfer::Bt1886,
                    OutputTransfer::H273(16),
                    OutputTransfer::H273(18),
                ] {
                    if transfer == OutputTransfer::H273(18) && (peak < 400.0 || black != 0.0) {
                        continue;
                    }
                    let mut s = settings([33, 25], [65, 49], Packing::P010, 10, 2);
                    s.target = Target {
                        primaries: if transfer == OutputTransfer::Bt1886 {
                            1
                        } else {
                            9
                        },
                        transfer,
                        black_nits: black,
                        peak_nits: peak,
                        bit_depth: 10,
                    };
                    s.tone = tone;
                    cases.push((s, false));
                }
            }
        }
    }
    cases
}
fn fixture(s: &Settings, flat: bool) -> ([Vec<f64>; 3], Vec<u8>) {
    fixture_pattern(s, flat, false)
}
fn fixture_pattern(s: &Settings, flat: bool, stress: bool) -> ([Vec<f64>; 3], Vec<u8>) {
    let src = s.source;
    let [w, h] = src.extent;
    let cw = w.div_ceil(1 << src.subsampling[0]);
    let ch = h.div_ceil(1 << src.subsampling[1]);
    let dims = [[w, h], [cw, ch], [cw, ch]];
    let codes = std::array::from_fn(|c| {
        (0..dims[c][0] * dims[c][1])
            .map(|i| {
                if stress {
                    let maximum = if src.depth == 8 { 255 } else { 65535 };
                    return f64::from(match (i + c as u32 * 3) % 5 {
                        0 => 0,
                        1 => maximum,
                        _ => (i * 131 + c as u32 * 3331) % maximum,
                    });
                }
                let code = if flat {
                    128
                } else if s.deband.enabled {
                    if c == 0 {
                        96 + (((i % w) / 4 + (i / w) / 4) % 16) * 8
                    } else {
                        128
                    }
                } else if src.packing == Packing::Gbr {
                    32 + (i * 13 + c as u32 * 37) % 192
                } else if c == 0 {
                    32 + (i * 13) % 192
                } else {
                    112 + (i * 7 + c as u32 * 11) % 32
                };
                f64::from(code << u32::from(src.depth - 8))
            })
            .collect::<Vec<_>>()
    });
    let mut bytes = vec![];
    let mut write = |value: f64| {
        let v = (value as u16) << if src.packing == Packing::P010 { 6 } else { 0 };
        if src.depth > 8 {
            bytes.extend_from_slice(&v.to_le_bytes());
        } else {
            bytes.push(v as u8);
        }
    };
    for &v in &codes[0] {
        write(v);
    }
    if matches!(src.packing, Packing::Nv12 | Packing::P010) {
        for (&u, &v) in codes[1].iter().zip(&codes[2]) {
            write(u);
            write(v);
        }
    } else {
        for plane in &codes[1..] {
            for &v in plane {
                write(v);
            }
        }
    }
    (codes, bytes)
}
struct Oracle {
    linear: Vec<[f64; 3]>,
    histogram: Option<[u32; 256]>,
    peak: Option<f64>,
}
fn finish_reference(s: &Settings, linear: Vec<[f64; 3]>, flat: bool) -> Oracle {
    let mut histogram = None;
    let mut peak = None;
    let source = if s.measure_peak {
        let (_, luma) = Transform::new(s.color, s.target)
            .unwrap()
            .luma_coefficients();
        let mut bins = [0u32; 256];
        for rgb in &linear {
            let n = rgb
                .iter()
                .zip(luma)
                .map(|(v, w)| v * w)
                .sum::<f64>()
                .clamp(0.0, 10000.0);
            let bin = (0..255)
                .find(|&b| n < rpv_image::color::pq_decode((b + 1) as f64 / 256.0))
                .unwrap_or(255);
            bins[bin] += if flat { s.output[0] * s.output[1] } else { 1 };
        }
        let value = rpv_image::tone::PeakState::new(Default::default())
            .unwrap()
            .update(&bins, 0, true)
            .unwrap()
            .nits;
        histogram = Some(bins);
        peak = Some(value);
        value
    } else {
        s.source_peak_nits
    };
    let curve = Curve::new(s.tone, source, s.target).unwrap();
    let ipt = rpv_image::tone::Ipt::new(s.target.primaries).unwrap();
    Oracle {
        linear: linear
            .into_iter()
            .map(|rgb| {
                if s.tone_domain == ToneDomain::Ipt {
                    curve.map_ipt(rgb, &ipt)
                } else {
                    rgb.map(|v| curve.map_nits(v))
                }
            })
            .collect(),
        histogram,
        peak,
    }
}
fn reference(s: &Settings, codes: &[Vec<f64>; 3], flat: bool) -> Oracle {
    let t = Transform::new(s.color, s.target).unwrap();
    let antiring = f64::from(s.antiring);
    if flat {
        return finish_reference(
            s,
            vec![t.decode_rgb(t.ycbcr_to_rgb([codes[0][0], codes[1][0], codes[2][0]]))],
            true,
        );
    }
    let src = s.source;
    let [w, h] = src.extent;
    let [vw, vh] = src.visible;
    let [dw, dh] = s.output;
    let mut chroma = [Vec::new(), Vec::new()];
    let polar = rpv_image::filter::Polar::default();
    if s.filter == Filter::PolarCubic && src.subsampling == [1, 1] {
        let cw = w.div_ceil(2);
        let ch = h.div_ceil(2);
        let siting = s.color.chroma_location.unwrap().offset([1, 1]).unwrap();
        for c in 0..2 {
            for y in 0..h {
                for x in 0..w {
                    let center = [
                        (f64::from(x) - siting[0]) * 0.5,
                        (f64::from(y) - siting[1]) * 0.5,
                    ];
                    chroma[c].push(
                        polar
                            .sample(&codes[c + 1], [cw, ch], center, antiring)
                            .unwrap(),
                    );
                }
            }
        }
    } else if src.packing != Packing::Gbr {
        let cw = w.div_ceil(1 << src.subsampling[0]);
        let ch = h.div_ceil(1 << src.subsampling[1]);
        let wx = filter::chroma_weights(
            s.filter.separable(),
            w,
            src.subsampling[0],
            s.color.chroma_location.unwrap(),
            Axis::Horizontal,
        )
        .unwrap();
        let wy = filter::chroma_weights(
            s.filter.separable(),
            h,
            src.subsampling[1],
            s.color.chroma_location.unwrap(),
            Axis::Vertical,
        )
        .unwrap();
        for c in 0..2 {
            let mut horizontal = vec![];
            for row in codes[c + 1].chunks(cw as usize) {
                for x in 0..w {
                    horizontal.push(wx.sample(x as usize, row, antiring).unwrap());
                }
            }
            for y in 0..h {
                for x in 0..w {
                    let column = (0..ch)
                        .map(|r| horizontal[(r * w + x) as usize])
                        .collect::<Vec<_>>();
                    chroma[c].push(wy.sample(y as usize, &column, antiring).unwrap());
                }
            }
        }
    }
    let mut linear = vec![];
    for y in 0..vh {
        for x in 0..vw {
            let i = ((y + src.crop[1]) * w + x + src.crop[0]) as usize;
            let code = if src.packing == Packing::Gbr {
                [codes[2][i], codes[0][i], codes[1][i]]
            } else {
                [codes[0][i], chroma[0][i], chroma[1][i]]
            };
            linear.push(t.decode_rgb(t.ycbcr_to_rgb(code)));
        }
    }
    // The production plan's scaling domain, encoding source primaries as mpv.
    let domain = Plan::new(s.clone(), 0).unwrap().scale_domain();
    let gamut = t.gamut_matrix();
    let to_source = rpv_image::color::inverse(gamut);
    let linear: Vec<[f64; 3]> = if domain == filter::Domain::Linear {
        linear
    } else {
        linear
            .iter()
            .map(|&v| rpv_image::color::apply(to_source, v).map(|c| domain.forward(c)))
            .collect()
    };
    let back = |v: [f64; 3]| {
        if domain == filter::Domain::Linear {
            v
        } else {
            rpv_image::color::apply(gamut, v.map(|c| domain.inverse(c)))
        }
    };
    if polar_scale(s) {
        let planes: [Vec<f64>; 3] = std::array::from_fn(|c| linear.iter().map(|v| v[c]).collect());
        let mut out = vec![];
        for y in 0..dh {
            for x in 0..dw {
                let center = [
                    filter::polar_center(x, vw, dw),
                    filter::polar_center(y, vh, dh),
                ];
                out.push(back(std::array::from_fn(|c| {
                    polar
                        .sample(&planes[c], [vw, vh], center, antiring)
                        .unwrap()
                })));
            }
        }
        return finish_reference(s, out, false);
    }
    let wx = filter::weights(
        if dw < vw {
            Filter::Lanczos3
        } else {
            s.filter.separable()
        },
        vw,
        dw,
        0.0,
    )
    .unwrap();
    let wy = filter::weights(
        if dh < vh {
            Filter::Lanczos3
        } else {
            s.filter.separable()
        },
        vh,
        dh,
        0.0,
    )
    .unwrap();
    let mut horizontal = vec![];
    for row in linear.chunks(vw as usize) {
        for x in 0..dw {
            horizontal.push(std::array::from_fn::<_, 3, _>(|c| {
                wx.sample(
                    x as usize,
                    &row.iter().map(|v| v[c]).collect::<Vec<_>>(),
                    antiring,
                )
                .unwrap()
            }));
        }
    }
    let mut out = vec![];
    for y in 0..dh {
        for x in 0..dw {
            out.push(back(std::array::from_fn(|c| {
                wy.sample(
                    y as usize,
                    &(0..vh)
                        .map(|r| horizontal[(r * dw + x) as usize][c])
                        .collect::<Vec<_>>(),
                    antiring,
                )
                .unwrap()
            })));
        }
    }
    finish_reference(s, out, false)
}
fn history_check(
    ctx: std::sync::Arc<Context>,
) -> std::result::Result<serde_json::Value, Box<dyn std::error::Error>> {
    let fma_enabled = ctx.shader_fma_enabled();
    let mut s = settings([66, 50], [65, 49], Packing::Planar, 10, 2);
    s.measure_peak = true;
    let sequence = [
        (64u16, 1u64, 0.0, true),
        (66, 2, 0.04, false),
        (70, 3, 0.04, false),
        (70, 3, 0.0, false),
        (220, 4, 0.04, false),
        (218, 5, 0.04, false),
        (120, 6, 0.0, true),
        (122, 7, 0.04, false),
        (124, 8, 2.0, false),
        (125, 9, 0.0, false),
        (0, 10, 0.04, false),
        (250, 11, 0.0, true),
    ];
    let data = sequence
        .iter()
        .map(|&(gray, _, _, _)| {
            let (mut codes, mut bytes) = fixture(&s, true);
            codes[0].fill(f64::from(gray << 2));
            for p in bytes[..66 * 50 * 2].as_chunks_mut::<2>().0 {
                *p = (gray << 2).to_le_bytes();
            }
            (codes, bytes)
        })
        .collect::<Vec<_>>();
    let frames = sequence
        .iter()
        .zip(&data)
        .map(
            |(&(_, source_id, delta_seconds, reset), (_, bytes))| production_proof::HistoryFrame {
                bytes,
                source_id,
                quantizer: None,
                delta_seconds,
                reset,
                overlay: None,
            },
        )
        .collect::<Vec<_>>();
    let positions = (0..49)
        .flat_map(|y| (0..65).map(move |x| [x, y]))
        .collect::<Vec<_>>();
    let actual = production_proof::run_history(
        ctx,
        Plan::new(s.clone(), data[0].1.len() as u64)?,
        &frames,
        &positions,
    )?;
    let mut state = rpv_image::tone::PeakState::new(Default::default())?;
    let mut pts = 0i64;
    let mut equal = 0;
    let mut different = 0;
    let mut reports = vec![];
    let transform = Transform::new(s.color, s.target)?;
    for (index, ((a, (codes, _)), &(_, _, dt, reset))) in
        actual.iter().zip(&data).zip(&sequence).enumerate()
    {
        pts = pts.saturating_add((dt * 1e9f64).round() as i64);
        let first = finish_reference(
            &s,
            vec![transform.decode_rgb(transform.ycbcr_to_rgb([
                codes[0][0],
                codes[1][0],
                codes[2][0],
            ]))],
            true,
        );
        let bins = first.histogram.unwrap();
        let peak = state.update(&bins, pts, reset)?;
        for (&got, expected) in a
            .histogram
            .as_ref()
            .ok_or("history histogram missing")?
            .iter()
            .zip(bins)
        {
            if got == expected {
                equal += 1;
            } else {
                different += 1;
            }
        }
        for (got, expected) in a
            .peak
            .ok_or("history peak missing")?
            .into_iter()
            .zip([peak.nits, peak.measured_nits])
        {
            if got.is_finite() && (f64::from(got) - expected).abs() <= 1e-4 * expected {
                equal += 1;
            } else {
                different += 1;
                eprintln!("history{index} peak GPU{got} CPU{expected}");
            }
        }
        let expected = transform
            .decode_rgb(transform.ycbcr_to_rgb([codes[0][0], codes[1][0], codes[2][0]]))
            .map(|v| Curve::new(s.tone, peak.nits, s.target).unwrap().map_nits(v));
        let quantized = transform
            .encode_rgb(expected)
            .map(|v| (v.clamp(0.0, 1.0) * 255.0 + 0.5).floor());
        for (rgb, q) in a.linear.iter().zip(&a.encoded) {
            for valid in [rgb[3] == 1.0, q[3] == 255] {
                if valid {
                    equal += 1;
                } else {
                    different += 1;
                }
            }
            for c in 0..3 {
                let error = (f64::from(rgb[c]) - expected[c]).abs();
                let limit = if expected[c].abs() <= 0.01 {
                    1e-6
                } else {
                    1e-4 * expected[c].abs()
                };
                if rgb[c].is_finite() && error <= limit {
                    equal += 1;
                } else {
                    different += 1;
                    if different < 12 {
                        eprintln!("history{index} linear GPU{} CPU{}", rgb[c], expected[c]);
                    }
                }
                if (f64::from(q[c]) - quantized[c]).abs() <= 1.0 {
                    equal += 1;
                } else {
                    different += 1;
                }
            }
        }
        reports.push(serde_json::json!({"frame":index,"source_id":sequence[index].1,"pts_ns":pts,"reset":reset,"expected_peak":peak.nits,"actual_peak":a.peak,"stage_ns":a.stage_ns,"production_bytes":a.production_bytes,"oracle_bytes":a.oracle_bytes}));
    }
    Ok(
        serde_json::json!({"mode":"history","shader_fma":{"enabled":fma_enabled},"equal":equal,"different":different,"frames":reports}),
    )
}
fn checked_warm_bytes(
    bytes: &[u8],
    expected: &str,
    size: usize,
) -> Result<String, Box<dyn std::error::Error>> {
    use std::io::Write;
    use std::process::{Command, Stdio};
    if bytes.len() != size || expected.len() != 64 {
        return Err("warm raw payload size/hash".into());
    }
    let mut child = Command::new("/usr/bin/sha256sum")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()?;
    let mut input = child.stdin.take().expect("piped SHA input");
    let written = input.write_all(bytes);
    drop(input);
    let output = child.wait_with_output()?;
    written?;
    if !output.status.success() {
        return Err("warm SHA tool failed".into());
    }
    let digest = std::str::from_utf8(&output.stdout)?
        .split_whitespace()
        .next()
        .ok_or("missing warm hash")?;
    if digest != expected {
        return Err("warm raw bytes changed".into());
    }
    Ok(digest.to_owned())
}
fn timing_stats(samples: &[[f64; 7]]) -> serde_json::Value {
    assert!(!samples.is_empty());
    fn summary(mut values: Vec<f64>) -> serde_json::Value {
        assert!(values.iter().all(|x| x.is_finite() && *x >= 0.0));
        values.sort_by(f64::total_cmp);
        let at = |p: f64| values[((values.len() as f64 * p).ceil() as usize).saturating_sub(1)];
        serde_json::json!({"minimum":values[0],"median":at(0.5),"p95":at(0.95),"maximum":at(1.0),"mean":values.iter().sum::<f64>()/values.len() as f64})
    }
    serde_json::json!({"total_ns":summary(samples.iter().map(|r|r[..6].iter().sum()).collect()),"stages_ns":(0..7).map(|c|summary(samples.iter().map(|r|r[c]).collect())).collect::<Vec<_>>()})
}
/// Windowless, real-pixel source-frame timings; this does not measure WSI/audio.
fn warm_check(path: &str, native: bool) -> Result<serde_json::Value, Box<dyn std::error::Error>> {
    let config: serde_json::Value = serde_json::from_slice(&std::fs::read(path)?)?;
    let cases = config["cases"].as_array().ok_or("missing warm cases")?;
    if cases.len() != 2 {
        return Err("expected both real source frames".into());
    }
    let mut prepared = vec![];
    // Bind all input bytes before creating a Vulkan instance/device.
    for row in cases {
        let dims = row["source_extent"]
            .as_array()
            .ok_or("missing source extent")?;
        if dims.len() != 2 {
            return Err("source extent length".into());
        }
        let extent = [
            u32::try_from(dims[0].as_u64().ok_or("width")?)?,
            u32::try_from(dims[1].as_u64().ok_or("height")?)?,
        ];
        if extent.iter().any(|n| *n == 0 || *n > 8192 || n % 2 != 0) {
            return Err("warm coded extent".into());
        }
        let (packing, depth, kind) = match row["packing"].as_str() {
            Some("nv12") => (Packing::Nv12, 8, 0),
            Some("p010le") => (Packing::P010, 10, 2),
            _ => return Err("unsupported warm packing".into()),
        };
        let scale = (2560.0 / f64::from(extent[0])).min(1440.0 / f64::from(extent[1]));
        let output = extent.map(|n| (f64::from(n) * scale).round() as u32);
        let mut s = settings(extent, output, packing, depth, kind);
        s.canvas = [2560, 1440];
        s.origin = [(2560 - output[0]) / 2, (1440 - output[1]) / 2];
        s.dither = true;
        s.measure_peak = kind >= 2;
        let expected =
            u64::from(extent[0]) * u64::from(extent[1]) * 3 / 2 * if depth > 8 { 2 } else { 1 };
        Plan::new(s.clone(), expected)?; // Reject huge geometry before reading any payload.
        let raw = row["path"].as_str().ok_or("missing warm raw path")?;
        if std::fs::metadata(raw)?.len() != expected {
            return Err("warm raw payload size".into());
        }
        use std::io::Read;
        let mut bytes = Vec::with_capacity(usize::try_from(expected)?);
        std::fs::File::open(raw)?
            .take(expected + 1)
            .read_to_end(&mut bytes)?;
        let raw_sha256 = checked_warm_bytes(
            &bytes,
            row["raw_sha256"].as_str().ok_or("missing raw hash")?,
            usize::try_from(expected)?,
        )?;
        prepared.push((row, s, expected, bytes, raw_sha256));
    }
    let ctx = context()?;
    let mut reports = vec![];
    let mut equal = 0u64;
    let mut different = 0u64;
    for (case, (row, s, expected, bytes, raw_sha256)) in prepared.into_iter().enumerate() {
        let extent = s.source.extent;
        let output = s.output;
        let positions = (0..17)
            .flat_map(|y| (0..19).map(move |x| [x * 2559 / 18, y * 1439 / 16]))
            .collect::<Vec<_>>();
        let mut samples = vec![];
        let mut batches = vec![];
        let mut baseline = None;
        let mut production_bytes = 0;
        let mut oracle_bytes = 0;
        for round in 0..8 {
            let frames = (0..64)
                .map(|i| production_proof::HistoryFrame {
                    bytes: &bytes,
                    source_id: ID + ((case * 8 + round) * 64 + i) as u64,
                    quantizer: None,
                    delta_seconds: 1.0 / 24.0,
                    reset: i == 0,
                    overlay: None,
                })
                .collect::<Vec<_>>();
            let begin = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)?
                .as_nanos();
            let graph = Plan::new(s.clone(), if native { 4 } else { expected })?;
            let actual = if native {
                production_proof::run_native_history(ctx.clone(), graph, &frames, &positions)?
            } else {
                production_proof::run_history(ctx.clone(), graph, &frames, &positions)?
            };
            let end = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)?
                .as_nanos();
            let mut memory_types = actual
                .iter()
                .map(|a| a.buffer_memory_types.clone())
                .collect::<Vec<_>>();
            memory_types.sort();
            memory_types.dedup();
            batches.push(serde_json::json!({"round":round,"start_unix_ns":begin,"end_unix_ns":end,"buffer_memory_types":memory_types}));
            for a in actual {
                if a.stage_ns.iter().any(|x| !x.is_finite() || *x < 0.0) {
                    return Err("invalid warm GPU timestamp".into());
                }
                let (linear, encoded) =
                    baseline.get_or_insert_with(|| (a.linear.clone(), a.encoded.clone()));
                for ((got, reference), (codes, original)) in a
                    .linear
                    .iter()
                    .zip(linear.iter())
                    .zip(a.encoded.iter().zip(encoded.iter()))
                {
                    for c in 0..4 {
                        let valid = if c == 3 {
                            got[c] == 1.0
                        } else {
                            got[c].is_finite() && got[c].to_bits() == reference[c].to_bits()
                        };
                        if valid {
                            equal += 1;
                        } else {
                            different += 1;
                        }
                        let valid = if c == 3 {
                            codes[c] == 255
                        } else {
                            codes[c].abs_diff(original[c]) <= 1
                        };
                        if valid {
                            equal += 1;
                        } else {
                            different += 1;
                        }
                    }
                }
                production_bytes = production_bytes.max(a.production_bytes);
                oracle_bytes = oracle_bytes.max(a.oracle_bytes);
                samples.push(a.stage_ns);
            }
        }
        reports.push(serde_json::json!({"name":row["name"],"source":row["source"],"raw_sha256":raw_sha256,"input_path":if native {"Real NV12/P010 sampled image uploaded once before graph timing; not a decoder"} else {"CPU packed NV12/P010 storage buffer"},"source_extent":extent,"output":output,"canvas":s.canvas,"dither":s.dither,"measure_peak":s.measure_peak,"production_bytes":production_bytes,"oracle_bytes":oracle_bytes,"frames":samples.len(),"discarded_warmup_frames":256,"steady":timing_stats(&samples[256..]),"all_stage_ns":samples,"batches":batches}));
    }
    ctx.check()?;
    Ok(
        serde_json::json!({"mode":"warm","shader_fma":{"enabled":ctx.shader_fma_enabled()},"equal":equal,"different":different,"cases":reports,"validation":true,"gate":"Repeat stability only; absolute CPU/GPU precision is the separate16-mode suite. GPU graph excludes input staging, QA readback and WSI; no presentation/timing acceptance."}),
    )
}
fn publish(report: &serde_json::Value) -> std::result::Result<(), Box<dyn std::error::Error>> {
    let text = serde_json::to_string_pretty(report)?;
    if let Some(path) = std::env::args().nth(2) {
        write_report(path, &text)?;
    } else {
        println!("{text}");
    }
    if report["different"].as_u64() != Some(0) {
        return Err("production oracle found differences".into());
    }
    Ok(())
}
// The recorder's resources must be destroyed before the final validation gate.
fn checked_history(
    work: impl FnOnce() -> Result<serde_json::Value, Box<dyn std::error::Error>>,
    final_check: impl FnOnce() -> Result<(), Box<dyn std::error::Error>>,
) -> Result<serde_json::Value, Box<dyn std::error::Error>> {
    let report = work()?;
    final_check()?;
    Ok(report)
}
/// Offscreen crop proof: one capture source through the player's settings
/// (polar kernel, light domain, IPT tone) into the 2560x1440 canvas the player fits it
/// into, reading back only the requested crops as 8-bit RGB (no dither).
/// Spec JSON: yuv, width, height, depth, sampling ("420"|"444"), matrix,
/// primaries, transfer (H.273 codes), full_range, chroma ("left"|"topleft"),
/// crops [[x0,y0,x1,y1],...] and out (raw RGB, crops concatenated).
fn render_crops(spec: &str) -> std::result::Result<(), Box<dyn std::error::Error>> {
    let j: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(spec)?)?;
    let u = |k: &str| j[k].as_u64().ok_or(format!("spec {k}"));
    let (w, h, depth) = (u("width")? as u32, u("height")? as u32, u("depth")? as u8);
    let canvas = [2560u32, 1440];
    let scale = (f64::from(canvas[0]) / f64::from(w)).min(f64::from(canvas[1]) / f64::from(h));
    let output = [w, h].map(|n| (f64::from(n) * scale).round() as u32);
    let mut s = player_settings([w, h], output, Packing::Planar, depth, 0);
    s.source.subsampling = match j["sampling"].as_str() {
        Some("444") => [0, 0],
        Some("422") => [1, 0],
        _ => [1, 1],
    };
    s.canvas = canvas;
    s.origin = [(canvas[0] - output[0]) / 2, (canvas[1] - output[1]) / 2];
    s.color.matrix = u("matrix")? as u16;
    s.color.primaries = u("primaries")? as u16;
    s.color.transfer = u("transfer")? as u16;
    s.color.range = if j["full_range"] == true {
        Range::Full
    } else {
        Range::Limited
    };
    s.color.chroma_location = Some(if j["chroma"] == "topleft" {
        ChromaLocation::TopLeft
    } else {
        ChromaLocation::Left
    });
    s.target.bit_depth = 8;
    s.dither = false;
    // Player defaults (crates/rpv image_quality): no metadata in these clips.
    let fallback = match s.color.transfer {
        16 => 10000.0,
        18 => 1000.0,
        _ => 203.0,
    };
    s.source_peak_nits = j["peak"].as_f64().unwrap_or(fallback);
    s.measure_peak = j["measure"].as_bool().unwrap_or(false);
    let bytes = std::fs::read(j["yuv"].as_str().ok_or("spec yuv")?)?;
    let ctx = context()?;
    let mut out = vec![];
    for crop in j["crops"].as_array().ok_or("spec crops")? {
        let c: Vec<u32> = crop
            .as_array()
            .ok_or("crop")?
            .iter()
            .map(|v| v.as_u64().unwrap_or(0) as u32)
            .collect();
        let positions: Vec<[u32; 2]> = (c[1]..c[3])
            .flat_map(|y| (c[0]..c[2]).map(move |x| [x, y]))
            .collect();
        let plan = Plan::new(s.clone(), bytes.len() as u64)?;
        let actual = production_proof::run(ctx.clone(), plan, &bytes, ID, None, &positions)?;
        for px in &actual.encoded {
            out.extend(px[..3].iter().map(|&v| v as u8));
        }
    }
    std::fs::write(j["out"].as_str().ok_or("spec out")?, out)?;
    ctx.check()?;
    Ok(())
}
fn run() -> std::result::Result<(), Box<dyn std::error::Error>> {
    let mode = std::env::args().nth(1).unwrap_or_else(|| "tiny".into());

    if let Some(path) = mode.strip_prefix("warm:") {
        return publish(&warm_check(path, false)?);
    }
    if let Some(path) = mode.strip_prefix("warm-native:") {
        return publish(&warm_check(path, true)?);
    }
    if let Some(path) = mode.strip_prefix("render:") {
        return render_crops(path);
    }
    if mode == "history" {
        let ctx = context()?;
        return publish(&checked_history(
            || history_check(ctx.clone()),
            || Ok(ctx.check()?),
        )?);
    }
    let mut cases = vec![];
    let family = mode.split(':').nth(1).and_then(|v| v.parse::<usize>().ok());
    let native = mode == "native";
    match mode.split(':').next().unwrap() {
        "tiny" => cases.push((settings([8, 8], [8, 8], Packing::Planar, 8, 0), false)),
        "matrix" => {
            for (family_index, (packing, depth)) in [
                (Packing::Planar, 8),
                (Packing::Nv12, 8),
                (Packing::P010, 10),
                (Packing::Planar, 12),
                (Packing::Gbr, 12),
            ]
            .into_iter()
            .enumerate()
            {
                if family.is_some_and(|f| f != family_index) {
                    continue;
                }
                for (src, dst) in [
                    ([33, 25], [65, 49]),
                    ([65, 49], [33, 25]),
                    ([33, 25], [33, 49]),
                    ([33, 25], [65, 25]),
                    ([33, 25], [33, 25]),
                ] {
                    for kind in 0..4 {
                        if packing == Packing::Gbr && kind != 0 {
                            continue;
                        }
                        let mut s = settings(src, dst, packing, depth, kind);
                        s.dither = kind == 3;
                        if kind == 2 {
                            s.target.bit_depth = 10;
                        }
                        if kind == 1 {
                            s.source.crop = [1, 1];
                            s.source.visible = [src[0] - 2, src[1] - 2];
                        }
                        cases.push((s, false));
                    }
                }
            }
        }
        "rgb-planar" => {
            for depth in [8, 10, 12] {
                for range in [Range::Full, Range::Limited] {
                    for flat in [true, true, false] {
                        let extent = if flat { [1, 1] } else { [33, 25] };
                        let mut s = settings(extent, extent, Packing::Planar, depth, 0);
                        s.source.subsampling = [0, 0];
                        s.color.matrix = 0;
                        s.color.transfer = 8;
                        s.color.range = range;
                        cases.push((s, flat));
                    }
                }
            }
        }
        "transfers" => {
            for transfer in [1, 4, 5, 6, 8, 13, 14, 15, 16, 18] {
                for (packing, depth, full) in [
                    (Packing::Nv12, 8, false),
                    (Packing::Planar, 12, true),
                    (Packing::P010, 10, false),
                    (Packing::Gbr, 12, true),
                ] {
                    let mut s = settings([33, 25], [65, 49], packing, depth, 0);
                    s.color.transfer = transfer;
                    if full {
                        s.color.range = Range::Full;
                    }
                    if matches!(transfer, 16 | 18) {
                        s.source_peak_nits = 1000.0;
                    }
                    // YCbCr13 includes negative/extended RGB after its matrix;
                    // the signed out-of-domain branch must remain analytic.
                    cases.push((s, false));
                }
            }
        }
        "native" => {
            for (packing, depth) in [(Packing::Nv12, 8), (Packing::P010, 10)] {
                for kind in [0, 2] {
                    let mut s = settings([66, 50], [129, 95], packing, depth, kind);
                    s.source.crop = [1, 1];
                    s.source.visible = [63, 47];
                    cases.push((s, false));
                }
            }
        }
        "letterbox" => {
            for (src, dst) in [
                ([33, 25], [33, 25]),
                ([33, 25], [53, 25]),
                ([33, 25], [33, 37]),
                ([65, 49], [53, 37]),
            ] {
                let mut s = settings(src, dst, Packing::Planar, 8, 0);
                s.canvas = [65, 49];
                s.origin = [(65 - dst[0]) / 2, (49 - dst[1]) / 2];
                cases.push((s, false));
            }
        }
        "overlay" => {
            for kind in [0, 2] {
                for _ in 0..3 {
                    let mut s = settings([65, 49], [65, 49], Packing::Planar, 10, kind);
                    s.canvas = [87, 61];
                    s.origin = [11, 6];
                    cases.push((s, false));
                }
            }
        }
        "sampling" => {
            for depth in [8, 10, 12] {
                for subsampling in [[1, 0], [0, 1], [0, 0]] {
                    let mut s = settings([65, 49], [129, 95], Packing::Planar, depth, 0);
                    s.source.subsampling = subsampling;
                    cases.push((s, false));
                }
            }
            cases.push((settings([65, 49], [33, 25], Packing::Gbr, 10, 0), false));
        }
        "locations" => {
            for location in [
                ChromaLocation::Left,
                ChromaLocation::Center,
                ChromaLocation::TopLeft,
                ChromaLocation::Top,
                ChromaLocation::BottomLeft,
                ChromaLocation::Bottom,
            ] {
                let mut s = settings([66, 50], [129, 95], Packing::Planar, 10, 0);
                s.source.crop = [1, 1];
                s.source.visible = [63, 47];
                s.color.chroma_location = Some(location);
                cases.push((s, false));
            }
        }
        "peak" => {
            for kind in [0, 2, 3] {
                let mut s = settings([66, 50], [65, 49], Packing::Planar, 10, kind);
                s.measure_peak = true;
                cases.push((s, true));
            }
        }
        "deband" => {
            for strength in [0.0, 0.5, 1.0] {
                let mut s = settings([65, 49], [65, 49], Packing::Planar, 10, 0);
                s.target.bit_depth = 10;
                s.deband = rpv_image::noise::Deband {
                    enabled: true,
                    radius: 1,
                    threshold: 0.05,
                    strength,
                };
                cases.push((s, false));
            }
        }
        "fixed" => {
            for depth in [8, 10, 12] {
                for location in [
                    ChromaLocation::Left,
                    ChromaLocation::Center,
                    ChromaLocation::TopLeft,
                    ChromaLocation::Top,
                    ChromaLocation::BottomLeft,
                    ChromaLocation::Bottom,
                ] {
                    for filter in [Filter::Bilinear, Filter::CatmullRom] {
                        for antiring in [0.0, 1.0] {
                            let mut s = settings([66, 50], [65, 49], Packing::Planar, depth, 2);
                            s.source.crop = [1, 1];
                            s.source.visible = [63, 47];
                            s.filter = filter;
                            s.antiring = antiring;
                            s.color.chroma_location = Some(location);
                            cases.push((s, false));
                        }
                    }
                }
                for (filter, antiring) in [(Filter::Lanczos3, 1.0), (Filter::CatmullRom, 0.5)] {
                    let mut s = settings([66, 50], [65, 49], Packing::Planar, depth, 2);
                    s.filter = filter;
                    s.antiring = antiring;
                    cases.push((s, false));
                }
            }
        }
        "targets" => cases.extend(target_cases()),
        "polar" => {
            // Accuracy: polar chroma and RGB upscaling (sigmoid SDR, PQ HDR) and IPT tone.
            for (src, dst, packing, depth, kind) in [
                ([33, 25], [65, 49], Packing::Planar, 8, 0),
                ([31, 23], [100, 75], Packing::Nv12, 8, 1),
                ([33, 25], [65, 49], Packing::P010, 10, 2),
                ([33, 25], [65, 49], Packing::Planar, 12, 3),
                ([33, 25], [33, 25], Packing::P010, 10, 2),
                ([65, 49], [33, 25], Packing::Planar, 10, 2),
                ([33, 25], [65, 49], Packing::Gbr, 12, 0),
            ] {
                let mut s = player_settings(src, dst, packing, depth, kind);
                if kind >= 2 {
                    s.target.bit_depth = 10;
                }
                cases.push((s, false));
            }
            let mut s = player_settings([33, 25], [65, 49], Packing::Planar, 10, 2);
            s.measure_peak = true;
            cases.push((s, false));
            let mut s = player_settings([33, 25], [65, 49], Packing::Planar, 10, 0);
            s.source.subsampling = [1, 0];
            cases.push((s, false));
            let mut s = player_settings([33, 25], [53, 37], Packing::Planar, 8, 0);
            s.canvas = [65, 49];
            s.origin = [6, 6];
            cases.push((s, false));
            let mut s = player_settings([66, 50], [129, 95], Packing::Planar, 10, 2);
            s.source.crop = [1, 1];
            s.source.visible = [63, 47];
            s.color.chroma_location = Some(ChromaLocation::TopLeft);
            cases.push((s, false));
            // Cost: the polar pass against the separable one at player sizes, twice each.
            for (src, packing) in [([1920, 1080], Packing::Nv12), ([854, 480], Packing::Planar)] {
                for polar in [true, false, true, false] {
                    let s = if polar {
                        player_settings(src, [2560, 1440], packing, 8, 0)
                    } else {
                        settings(src, [2560, 1440], packing, 8, 0)
                    };
                    cases.push((s, true));
                }
            }
        }
        "4k" => {
            for (src, dst) in [
                ([3840, 2160], [2560, 1440]),
                ([1920, 1080], [3840, 2160]),
                ([3840, 2160], [3840, 2160]),
            ] {
                cases.push((settings(src, dst, Packing::P010, 10, 2), true));
            }
        }
        _ => return Err("expected tiny, matrix or 4k".into()),
    }
    if cases.is_empty() {
        return Err("empty production oracle coverage".into());
    }
    let ctx = context()?;
    let mut equal = 0;
    let mut different = 0;
    let mut max_abs = 0f64;
    let mut max_relative = 0f64;
    let mut max_lsb = 0f64;
    let mut quant_reach = 0u64;
    let mut reports = vec![];
    for (index, (s, flat)) in cases.into_iter().enumerate() {
        let (mut codes, mut bytes) = fixture_pattern(&s, flat, mode == "fixed");
        if mode == "rgb-planar" && index % 3 == 1 {
            let black = if s.color.range == Range::Full {
                0
            } else {
                16u16 << (s.source.depth - 8)
            };
            for plane in &mut codes {
                plane.fill(f64::from(black));
            }
            if s.source.depth == 8 {
                bytes.fill(black as u8);
            } else {
                for word in bytes.as_chunks_mut::<2>().0 {
                    word.copy_from_slice(&black.to_le_bytes());
                }
            }
        }
        // Synthetic deband cases require full restoration, independently of output depth.
        let quantizer = (mode == "deband").then(|| Quantizer::h26x(Codec::Hevc, 40));
        let restored_codes;
        let reference_codes = if Plan::new(s.clone(), 0)?.restore_bytes() != 0 {
            let src = s.source;
            restored_codes = std::array::from_fn(|c| {
                let [w, h] = if c == 0 {
                    src.extent
                } else {
                    src.extent.map(|n| n.div_ceil(2))
                };
                let maximum = f64::from((1u32 << src.depth) - 1);
                rpv_image::restore::deband(
                    &codes[c],
                    w,
                    h,
                    src.depth,
                    ID,
                    rpv_image::restore::Deband::for_transfer(s.color.transfer),
                )
                .unwrap()
                .into_iter()
                .map(|v| (v / maximum * 65535.0 + 0.5).floor() / 65535.0 * maximum)
                .collect()
            });
            &restored_codes
        } else {
            &codes
        };
        let expected = reference(&s, reference_codes, flat);
        let [w, h] = s.canvas;
        let positions = if flat {
            (0..17)
                .flat_map(|y| (0..19).map(move |x| [x * (w - 1) / 18, y * (h - 1) / 16]))
                .collect::<Vec<_>>()
        } else {
            (0..h).flat_map(|y| (0..w).map(move |x| [x, y])).collect()
        };
        let runner = if native {
            production_proof::run_native
        } else {
            production_proof::run
        };
        let overlay = if mode == "overlay" {
            Some([203.0f32, 100.0, 50.0, [0.0, 0.5, 1.0][index % 3]])
        } else {
            None
        };
        let plan = Plan::new(s.clone(), if native { 0 } else { bytes.len() as u64 })?;
        let actual = if let Some(rgba) = overlay {
            production_proof::run_overlay(
                ctx.clone(),
                plan,
                &bytes,
                ID,
                quantizer,
                &positions,
                rgba,
            )?
        } else {
            runner(ctx.clone(), plan, &bytes, ID, quantizer, &positions)?
        };
        let t = Transform::new(s.color, s.target)?;
        let levels = f64::from((1u32 << s.target.bit_depth) - 1);
        let storage = if s.target.bit_depth > 8 {
            65535.0
        } else {
            255.0
        };
        let before = different;
        if let Some(expected_bins) = expected.histogram {
            let bins = actual
                .histogram
                .as_ref()
                .ok_or("missing production histogram")?;
            for (&a, e) in bins.iter().zip(expected_bins) {
                if a == e {
                    equal += 1;
                } else {
                    different += 1;
                }
            }
            let a = f64::from(actual.peak.ok_or("missing production peak")?[0]);
            let e = expected.peak.unwrap();
            let error = (a - e).abs();
            if a.is_finite() && error <= 1e-4 * e {
                equal += 1;
            } else {
                different += 1;
                eprintln!("peak GPU{a} CPU{e}");
            }
        }
        let blend = |rgb: [f64; 3]| {
            if let Some(o) = overlay {
                std::array::from_fn(|c| {
                    rgb[c] * (1.0 - f64::from(o[3])) + f64::from(o[c]) * f64::from(o[3])
                })
            } else {
                rgb
            }
        };
        let encoded_reference = if !flat {
            let mut canvas = vec![[s.target.black_nits; 3]; (w * h) as usize];
            for y in 0..s.output[1] {
                for x in 0..s.output[0] {
                    canvas[((y + s.origin[1]) * w + x + s.origin[0]) as usize] =
                        expected.linear[(y * s.output[0] + x) as usize];
                }
            }
            let canvas = canvas
                .into_iter()
                .map(|rgb| t.encode_rgb(blend(rgb)))
                .collect::<Vec<_>>();
            Some(canvas)
        } else {
            None
        };
        for (i, &[x, y]) in positions.iter().enumerate() {
            let inside = x >= s.origin[0]
                && y >= s.origin[1]
                && x < s.origin[0] + s.output[0]
                && y < s.origin[1] + s.output[1];
            let e = if !inside {
                [s.target.black_nits; 3]
            } else {
                expected.linear[if flat {
                    0
                } else {
                    ((y - s.origin[1]) * s.output[0] + x - s.origin[0]) as usize
                }]
            };
            let e = blend(e);
            let encoded = encoded_reference
                .as_ref()
                .map_or_else(|| t.encode_rgb(e), |all| all[(y * w + x) as usize]);
            for valid in [
                actual.linear[i][3] == 1.0,
                actual.encoded[i][3] == if s.target.bit_depth > 8 { 65535 } else { 255 },
            ] {
                if valid {
                    equal += 1;
                } else {
                    different += 1;
                }
            }
            for c in 0..3 {
                let a = f64::from(actual.linear[i][c]);
                let error = (a - e[c]).abs();
                max_abs = max_abs.max(error);
                if e[c].abs() > 0.01 {
                    max_relative = max_relative.max(error / e[c].abs());
                }
                let mut limit = if e[c].abs() <= 0.01 {
                    1e-6
                } else {
                    1e-4 * e[c].abs()
                };
                if mode == "polar" {
                    // FP32 polar accumulation: 1e-5 of the full scale it sums in.
                    // RGB sums run in source light (up to the source peak, before
                    // tone mapping); 1e-5 of either scale is far below 1 LSB.
                    limit = limit.max(1e-5 * s.target.peak_nits.max(s.source_peak_nits));
                }
                if a.is_finite() && error <= limit {
                    equal += 1;
                } else {
                    different += 1;
                    if different - before < 12 {
                        eprintln!(
                            "case{index} linear {x},{y}/{c}: GPU {a} CPU {} error{error} limit{limit}",
                            e[c]
                        );
                    }
                }
                let noise = if s.dither {
                    rpv_image::noise::dither(x, y, ID, s.target.bit_depth) * levels
                } else {
                    0.0
                };
                let q = (encoded[c].clamp(0.0, 1.0) * levels + noise + 0.5)
                    .floor()
                    .clamp(0.0, levels);
                let a = (f64::from(actual.encoded[i][c]) / storage * levels).round();
                let error = (a - q).abs();
                max_lsb = max_lsb.max(error);
                // Polar mode: the code may also lie anywhere the linear tolerance
                // reaches through the encoder (+-1 LSB). Near black the BT.1886
                // slope turns ~1e-4 nit of FP32 LMS->RGB cancellation into a few
                // LSB of an invisible level; the linear check above stays strict.
                let reach = mode == "polar" && error > 1.0 && {
                    let code = |delta: f64| {
                        let mut rgb = e;
                        rgb[c] += delta;
                        (t.encode_rgb(rgb)[c].clamp(0.0, 1.0) * levels + noise + 0.5)
                            .floor()
                            .clamp(0.0, levels)
                    };
                    let (low, high) = (code(-limit), code(limit));
                    a >= low.min(high) - 1.0 && a <= low.max(high) + 1.0
                };
                if reach {
                    quant_reach += 1;
                }
                if error <= 1.0 || reach {
                    equal += 1;
                } else {
                    different += 1;
                    if different - before < 12 {
                        eprintln!("case{index} quant {x},{y}/{c}: GPU {a} CPU {q}");
                    }
                }
            }
        }
        reports.push(serde_json::json!({"case":index,"filter":format!("{:?}",s.filter),"tone_domain":format!("{:?}",s.tone_domain),"packing":format!("{:?}",s.source.packing),"source":s.source.visible,"output":s.output,"transfer":s.color.transfer,"depth":s.source.depth,"different":different-before,"production_bytes":actual.production_bytes,"buffer_memory_types":actual.buffer_memory_types,"oracle_bytes":actual.oracle_bytes,"stage_ns":actual.stage_ns}));
    }
    let report = serde_json::to_string_pretty(
        &serde_json::json!({"mode":mode,"shader_fma":{"enabled":ctx.shader_fma_enabled()},"equal":equal,"different":different,"max_abs_nits":max_abs,"max_relative":max_relative,"max_lsb":max_lsb,"quant_within_linear_reach":quant_reach,"stages":["conversion","horizontal","vertical","tone","overlay","encode","readback"],"cases":reports}),
    )?;
    if let Some(path) = std::env::args().nth(2) {
        write_report(path, &report)?;
    } else {
        println!("{report}");
    }
    if different > 0 {
        return Err(format!("{different} components differ").into());
    }
    ctx.check()?;
    Ok(())
}

fn write_report(path: String, text: &str) -> std::io::Result<()> {
    use std::io::Write;
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)?
        .write_all(text.as_bytes())
}
fn main() -> std::process::ExitCode {
    match run() {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error}");
            std::process::ExitCode::from(
                if matches!(
                    error.downcast_ref::<rpv_image_vk::Error>(),
                    Some(rpv_image_vk::Error::Guard(_))
                ) {
                    75
                } else {
                    1
                },
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    #[cfg(unix)]
    fn warm_raw_hash_rejects_a_same_size_byte_mutation_before_vulkan() {
        let hash = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        assert_eq!(checked_warm_bytes(b"abc", hash, 3).unwrap(), hash);
        assert!(
            checked_warm_bytes(b"abd", hash, 3).is_err(),
            "raw hash was only copied from configuration"
        );
        assert!(checked_warm_bytes(b"abc", hash, 2).is_err());
    }
    #[test]
    fn gpu_timing_summary_excludes_qa_readback_and_uses_nearest_rank() {
        let mut values = vec![[1e6; 7], [2e6; 7], [3e6; 7]];
        for row in &mut values {
            row[6] = 1e9;
        }
        let summary = timing_stats(&values);
        assert_eq!(summary["total_ns"]["median"], 12e6);
        assert_eq!(summary["total_ns"]["p95"], 18e6);
        assert_eq!(summary["total_ns"]["maximum"], 18e6);
    }
    #[test]
    fn reference_uses_the_requested_antiring_in_chroma_and_rgb_scaling() {
        let mut chroma = settings([66, 50], [63, 47], Packing::Planar, 8, 2);
        chroma.source.crop = [1, 1];
        chroma.source.visible = [63, 47];
        let rgb = settings([33, 25], [65, 49], Packing::Gbr, 8, 0);
        for mut s in [chroma, rgb] {
            let (codes, _) = fixture_pattern(&s, false, true);
            s.antiring = 0.0;
            let unclamped = reference(&s, &codes, false).linear;
            s.antiring = 1.0;
            let clamped = reference(&s, &codes, false).linear;
            assert!(
                unclamped
                    .iter()
                    .flatten()
                    .zip(clamped.iter().flatten())
                    .filter(|(a, b)| (**a - **b).abs() > 1e-6)
                    .count()
                    > 100,
                "CPU oracle ignored the requested antiring"
            );
        }
    }
    #[test]
    fn destination_coverage_includes_black_peak_transfer_and_both_tone_curves() {
        let cases = target_cases();
        assert_eq!(cases.len(), 36, "missing production destination oracles");
        for (settings, flat) in &cases {
            assert!(!flat);
            Plan::new(settings.clone(), 0).unwrap();
        }
        for peak in [100.0, 203.0, 600.0, 1000.0] {
            for black in [0.0, 0.05] {
                for tone in [ToneMap::Bt2390, ToneMap::Spline] {
                    for transfer in [
                        rpv_image::OutputTransfer::Bt1886,
                        rpv_image::OutputTransfer::H273(16),
                    ] {
                        assert_eq!(
                            cases
                                .iter()
                                .filter(|(s, _)| s.target.peak_nits == peak
                                    && s.target.black_nits == black
                                    && s.tone == tone
                                    && s.target.transfer == transfer)
                                .count(),
                            1
                        );
                    }
                }
            }
        }
        assert_eq!(
            cases
                .iter()
                .filter(|(s, _)| s.target.transfer == rpv_image::OutputTransfer::H273(18))
                .count(),
            4
        );
    }
    #[test]
    fn history_validation_after_recorder_cleanup_is_terminal() {
        let error = std::cell::Cell::new(false);
        let result = checked_history(
            || {
                error.set(true);
                Ok(serde_json::json!({"different":0}))
            },
            || {
                if error.get() {
                    Err("validation during resource cleanup".into())
                } else {
                    Ok(())
                }
            },
        );
        assert!(result.is_err(), "teardown validation was silently accepted");
    }
    #[test]
    fn optional_deband_fixture_detects_skipping_the_filter_beyond_one_lsb() {
        let mut s = settings([65, 49], [65, 49], Packing::Planar, 10, 0);
        s.target.bit_depth = 10;
        s.deband = rpv_image::noise::Deband {
            enabled: true,
            radius: 1,
            threshold: 0.05,
            strength: 1.0,
        };
        let (codes, _) = fixture(&s, false);
        let oracle = reference(&s, &codes, false);
        let transform = Transform::new(s.color, s.target).unwrap();
        let encoded = oracle
            .linear
            .into_iter()
            .map(|v| transform.encode_rgb(v))
            .collect::<Vec<_>>();
        let filtered = rpv_image::noise::deband(&encoded, 65, 49, s.deband).unwrap();
        let differences = encoded
            .iter()
            .flatten()
            .zip(filtered.iter().flatten())
            .filter(|(a, b)| {
                ((*a * 1023.0 + 0.5).floor() - (*b * 1023.0 + 0.5).floor()).abs() > 1.0
            })
            .count();
        assert!(
            differences > 50,
            "fixture only exercises bypass/unchanged pixels: {differences}"
        );
    }
    #[test]
    fn all_upload_layouts_include_the_final_unaligned_byte() {
        for (packing, depth) in [
            (Packing::Planar, 8),
            (Packing::Nv12, 8),
            (Packing::P010, 10),
            (Packing::Planar, 12),
            (Packing::Gbr, 12),
        ] {
            let s = settings([33, 25], [33, 25], packing, depth, 0);
            let (codes, bytes) = fixture(&s, false);
            let components = codes.iter().map(Vec::len).sum::<usize>();
            assert_eq!(bytes.len(), components * if depth > 8 { 2 } else { 1 });
            let last = codes[2].last().unwrap();
            let expected = (*last as u16) << if packing == Packing::P010 { 6 } else { 0 };
            if depth > 8 {
                assert_eq!(&bytes[bytes.len() - 2..], &expected.to_le_bytes());
            } else {
                assert_eq!(*bytes.last().unwrap(), expected as u8);
            }
        }
    }
}
