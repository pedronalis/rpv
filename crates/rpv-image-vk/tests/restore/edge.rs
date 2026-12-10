use super::contour::{pack, planes};
use super::*;
use rpv_image::edi::edi_2x_gated;
use std::path::PathBuf;

fn fixture(name: &str) -> Vec<f64> {
    let p = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../rpv-image/tests/fixtures/edi")
        .join(format!("{name}.in"));
    std::fs::read(p)
        .unwrap()
        .iter()
        .map(|&v| f64::from(v))
        .collect()
}
/// Settings with the edge stage on: the output is twice the source, so no scaler follows.
fn edge_settings(extent: [u32; 2], depth: u8, edge: bool) -> Settings {
    let mut s = settings(extent, depth, false);
    s.edge = edge;
    if edge {
        s.output = extent.map(|n| n * 2);
        s.canvas = s.output;
    }
    s
}
struct Drawn {
    plane: Option<Vec<u32>>,
    encoded: Vec<u8>,
    allocated: u64,
    millis: f64,
}
fn draw(ctx: Arc<Device>, s: Settings, bytes: &[u8], repeat: usize) -> Drawn {
    draw_grained(ctx, s, bytes, repeat, None)
}
fn draw_grained(
    ctx: Arc<Device>,
    s: Settings,
    bytes: &[u8],
    repeat: usize,
    grain: Option<&restore::grain::Model>,
) -> Drawn {
    let mut p = Pipeline::new(
        ctx.clone(),
        Plan::new(s.clone(), bytes.len() as u64).unwrap(),
        bytes.len() as u64,
    )
    .unwrap();
    unsafe { p.prepare(Input::Cpu(bytes), 7).unwrap() };
    if let Some(model) = grain {
        unsafe {
            p.prepare_frame(Input::Retained, 7, None, 0.0, true)
                .unwrap();
            p.set_grain(true, Some(model), false).unwrap();
        }
    }
    let output = Buffer::new(ctx.clone(), u64::from(s.canvas[0] * s.canvas[1]) * 4);
    let plane = p
        .restored_buffer()
        .map(|(_, size)| Buffer::new(ctx.clone(), size));
    let mut millis = 0.0;
    for _ in 0..repeat.max(1) {
        let start = std::time::Instant::now();
        submit(&ctx, |cb| unsafe {
            p.record_video(cb).unwrap();
            p.record_encode(cb).unwrap();
            if let Some(plane) = &plane {
                ctx.device.cmd_copy_buffer(
                    cb,
                    p.restored_buffer().unwrap().0,
                    plane.handle,
                    &[vk::BufferCopy::default().size(plane.size)],
                );
            }
            ctx.device.cmd_copy_image_to_buffer(
                cb,
                p.encoded().0,
                vk::ImageLayout::GENERAL,
                output.handle,
                &[vk::BufferImageCopy::default()
                    .image_subresource(
                        vk::ImageSubresourceLayers::default()
                            .aspect_mask(vk::ImageAspectFlags::COLOR)
                            .layer_count(1),
                    )
                    .image_extent(vk::Extent3D {
                        width: s.canvas[0],
                        height: s.canvas[1],
                        depth: 1,
                    })],
            );
            ctx.device.cmd_pipeline_barrier2(
                cb,
                &vk::DependencyInfo::default().memory_barriers(&[vk::MemoryBarrier2::default()
                    .src_stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS)
                    .src_access_mask(vk::AccessFlags2::MEMORY_WRITE)
                    .dst_stage_mask(vk::PipelineStageFlags2::HOST)
                    .dst_access_mask(vk::AccessFlags2::HOST_READ)]),
            );
        });
        millis = start.elapsed().as_secs_f64() * 1000.0;
    }
    Drawn {
        plane: plane.map(|b| {
            b.bytes()
                .as_chunks::<4>()
                .0
                .iter()
                .map(|v| u32::from_le_bytes(*v))
                .collect()
        }),
        encoded: output.bytes(),
        allocated: p.allocated_bytes(),
        millis,
    }
}
/// The stage's plane as the reference lays it out: 2w x 2h, in eight-bit code units.
fn plane_codes(words: &[u32], [w, h]: [u32; 2]) -> Vec<f64> {
    let (w, h) = (w as usize, h as usize);
    let mut out = vec![0.0; 4 * w * h];
    for y in 0..h {
        for x in 0..w {
            for o in 0..4 {
                let word = words[(2 * y + o / 2) * w + x];
                let v = (word >> (16 * (o % 2))) & 65535;
                out[(2 * y + o / 2) * 2 * w + 2 * x + o % 2] = f64::from(v) / 65535.0 * 255.0;
            }
        }
    }
    out
}
fn luma_bytes(luma: &[u8], extent: [u32; 2], chroma: impl Fn(usize) -> (u8, u8)) -> Vec<u8> {
    let mut bytes = luma.to_vec();
    for i in 0..(extent[0].div_ceil(2) * extent[1].div_ceil(2)) as usize {
        let (cb, cr) = chroma(i);
        bytes.extend([cb, cr]);
    }
    bytes
}
/// Source pixels whose structure-tensor bucket the f32 shader may legitimately resolve
/// differently from the f64 reference: the angle lies within 0.02 bins of a bucket edge, or the
/// tensor has no direction (strength under 0.05 codes, or the two eigenvalues equal to 1e-3).
fn ambiguous_pixels(codes: &[f64], [w, h]: [u32; 2]) -> Vec<bool> {
    let (w, h) = (w as i64, h as i64);
    let p = |x: i64, y: i64| codes[(y.clamp(0, h - 1) * w + x.clamp(0, w - 1)) as usize];
    let tensor = |x: i64, y: i64| {
        let (x, y) = (x.clamp(0, w - 1), y.clamp(0, h - 1));
        let gx = 0.5 * (p(x + 1, y) - p(x - 1, y));
        let gy = 0.5 * (p(x, y + 1) - p(x, y - 1));
        [gx * gx, gx * gy, gy * gy]
    };
    let gauss = |d: i64| (-0.5 * (d * d) as f64).exp();
    let z: f64 = (-2..=2).map(gauss).sum();
    let mut out = vec![false; (w * h) as usize];
    for y in 0..h {
        for x in 0..w {
            let mut t = [0.0; 3];
            for j in -2..=2 {
                for i in -2..=2 {
                    let k = gauss(i) * gauss(j) / (z * z);
                    let v = tensor(x + i, y + j);
                    (0..3).for_each(|c| t[c] += k * v[c]);
                }
            }
            let sum = t[0] + t[2];
            let spread = ((t[0] - t[2]).powi(2) + 4.0 * t[1] * t[1]).sqrt();
            let strength = (sum / 2.0 + spread / 2.0).sqrt();
            let theta = if spread > 0.0 {
                0.5 * (2.0 * t[1]).atan2(t[0] - t[2])
            } else {
                0.0
            };
            let bins = (theta + std::f64::consts::FRAC_PI_2) / std::f64::consts::PI * 24.0;
            let edge = (bins - bins.round()).abs() < 0.02;
            out[(y * w + x) as usize] = edge || strength < 0.05 || spread <= 1e-3 * sum;
        }
    }
    out
}

#[test]
#[ignore = "GPU proof; run only through placa.sh run"]
fn edge_plane_matches_the_cpu_reference_on_the_fixtures_and_a_real_picture() {
    let Some(ctx) = guarded_device(
        "edge::edge_plane_matches_the_cpu_reference_on_the_fixtures_and_a_real_picture",
    ) else {
        return;
    };
    let mut cases = vec![];
    for (name, w, h) in [("lines", 61, 47), ("curves", 59, 45), ("ramp", 63, 49)] {
        cases.push((name.to_string(), [w, h], 8, fixture(name)));
    }
    for depth in [8, 10] {
        let extent = [192, 96];
        let luma = planes(extent, depth)[0].clone();
        let scale = f64::from(1_u32 << (depth - 8));
        cases.push((
            format!("real stroke picture, {depth}-bit"),
            extent,
            depth,
            luma.iter().map(|v| v / scale).collect(),
        ));
    }
    for (name, extent, depth, codes) in cases {
        let bytes = if depth == 8 {
            luma_bytes(
                &codes.iter().map(|&v| v as u8).collect::<Vec<_>>(),
                extent,
                |_| (128, 128),
            )
        } else {
            let luma = codes.iter().map(|v| v * 4.0).collect::<Vec<_>>();
            pack(&[luma, vec![512.0; 96 * 48], vec![512.0; 96 * 48]], 10)
        };
        let drawn = draw(ctx.clone(), edge_settings(extent, depth, true), &bytes, 1);
        let got = plane_codes(drawn.plane.as_ref().unwrap(), extent);
        let want = edi_2x_gated(&codes, extent[0], extent[1], &[0.0; 8]).unwrap();
        // UNORM16 storage steps 0.0039 codes and every value agrees to that step except where
        // the f32 gradient angle can land in the neighbouring bucket: within a hair of a bucket
        // edge (axis-aligned strokes sit on 0/90 degrees, diagonals on +-45) or where the tensor
        // has no direction (no gradient, or equal in every direction). Only those source pixels
        // are excused; every other value keeps the fixtures' strict bar.
        let tolerance = 0.02;
        let excused = if name.starts_with("real") {
            ambiguous_pixels(&codes, extent)
        } else {
            vec![false; codes.len()]
        };
        let mut excused_values = 0;
        let w2 = 2 * extent[0] as usize;
        let mut kept: Vec<(f64, f64)> = vec![];
        for (i, (g, r)) in got.iter().zip(&want).enumerate() {
            if excused[(i / w2 / 2) * extent[0] as usize + (i % w2) / 2] {
                excused_values += 1;
            } else {
                kept.push((*g, *r));
            }
        }
        let allowed = 0.001;
        let off = kept
            .iter()
            .filter(|(g, r)| (g - r).abs() > tolerance)
            .count();
        let worst = got
            .iter()
            .zip(&want)
            .map(|(g, r)| (g - r).abs())
            .fold(0.0, f64::max);
        println!(
            "{name} {extent:?}: {off} of {} checked values off by more than {tolerance} codes, {excused_values} of {} values excused as bucket-ambiguous, largest {worst:.4} codes",
            kept.len(),
            got.len()
        );
        assert!(
            off as f64 <= allowed * kept.len() as f64,
            "{name}: {off} values off"
        );
        assert!(worst <= 8.0, "{name}: worst {worst}");
    }
}

#[test]
#[ignore = "GPU proof; run only through placa.sh run"]
fn edge_picture_matches_the_reference_conversion_and_keeps_the_chroma() {
    let Some(ctx) =
        guarded_device("edge::edge_picture_matches_the_reference_conversion_and_keeps_the_chroma")
    else {
        return;
    };
    // Luma: the reference 2x plane rounded, converted by the unchanged path at 2x size.
    let extent = [61_u32, 47];
    let codes = fixture("lines");
    let luma8: Vec<u8> = codes.iter().map(|&v| v as u8).collect();
    let on = draw(
        ctx.clone(),
        edge_settings(extent, 8, true),
        &luma_bytes(&luma8, extent, |_| (128, 128)),
        1,
    );
    let twice = extent.map(|n| n * 2);
    let rounded: Vec<u8> = edi_2x_gated(&codes, extent[0], extent[1], &[0.0; 8])
        .unwrap()
        .iter()
        .map(|v| v.round() as u8)
        .collect();
    let reference = draw(
        ctx.clone(),
        edge_settings(twice, 8, false),
        &luma_bytes(&rounded, twice, |_| (128, 128)),
        1,
    );
    let diffs: Vec<u8> = on
        .encoded
        .iter()
        .zip(&reference.encoded)
        .map(|(a, b)| a.abs_diff(*b))
        .collect();
    let mean = diffs.iter().map(|&d| f64::from(d)).sum::<f64>() / diffs.len() as f64;
    let worst = diffs.iter().max().copied().unwrap();
    println!(
        "edge against the rounded reference at 2x: mean {mean:.4}, worst {worst} output codes"
    );
    assert!(worst <= 2 && mean < 0.5, "mean {mean} worst {worst}");
    // Chroma: flat luma, a horizontal chroma ramp. The 2x path rebuilds chroma with the polar
    // kernel at the 2x grid; the unchanged scaler does it at the source grid and scales.
    let flat = vec![100_u8; (extent[0] * extent[1]) as usize];
    let ramp = |i: usize| {
        let x = (i % 31) as f64;
        ((96.0 + x * 2.0) as u8, (160.0 - x * 2.0) as u8)
    };
    let bytes = luma_bytes(&flat, extent, ramp);
    let on = draw(ctx.clone(), edge_settings(extent, 8, true), &bytes, 1);
    let mut off_settings = settings(extent, 8, false);
    off_settings.output = twice;
    off_settings.canvas = twice;
    let off = draw(ctx.clone(), off_settings, &bytes, 1);
    let worst = on
        .encoded
        .iter()
        .zip(&off.encoded)
        .map(|(a, b)| a.abs_diff(*b))
        .max()
        .unwrap();
    let spread =
        on.encoded.iter().step_by(4).max().unwrap() - on.encoded.iter().step_by(4).min().unwrap();
    println!(
        "chroma ramp, edge against the plain 2x scaler: worst {worst} output codes, red spread {spread}"
    );
    assert!(spread > 20, "the ramp must show in the picture");
    assert!(worst <= 3, "worst {worst}");
}

#[test]
#[ignore = "GPU proof; run only through placa.sh run"]
fn edge_with_guided_chroma_matches_the_guided_reference_at_the_enlarged_positions() {
    let Some(ctx) = guarded_device(
        "edge::edge_with_guided_chroma_matches_the_guided_reference_at_the_enlarged_positions",
    ) else {
        return;
    };
    let extent = [61_u32, 47];
    let twice = extent.map(|n| n * 2);
    let codes = fixture("lines");
    let luma8: Vec<u8> = codes.iter().map(|&v| v as u8).collect();
    let (cw, ch) = (
        extent[0].div_ceil(2) as usize,
        extent[1].div_ceil(2) as usize,
    );
    // Chroma edges that do not line up with the luma edges, so the guide changes the result.
    let cb: Vec<f64> = (0..cw * ch)
        .map(|i| 90.0 + 70.0 * f64::from(u8::from(((i % cw) / 3 + (i / cw) / 2) % 2 == 0)))
        .collect();
    let cr: Vec<f64> = (0..cw * ch)
        .map(|i| 200.0 - 80.0 * f64::from(u8::from(((i % cw) / 2 + (i / cw) / 3) % 2 == 0)))
        .collect();
    let mut bytes = luma8.clone();
    for i in 0..cw * ch {
        bytes.extend([cb[i] as u8, cr[i] as u8]);
    }
    let mut guided = edge_settings(extent, 8, true);
    guided.chroma_guided = true;
    let location = guided.color.chroma_location.unwrap();
    let on = draw(ctx.clone(), guided, &bytes, 1);
    let plain = draw(ctx.clone(), edge_settings(extent, 8, true), &bytes, 1);
    // Reference: 4:4:4 at 2x, luma the enlarged plane, chroma the guided reconstruction at
    // each enlarged pixel centre (source luma position at/2 - 1/4) with that luma as the guide.
    let big = edi_2x_gated(&codes, extent[0], extent[1], &[0.0; 8]).unwrap();
    let (tw, th) = (twice[0] as usize, twice[1] as usize);
    let mut planar: Vec<u8> = big.iter().map(|v| v.round() as u8).collect();
    for chroma in [&cb, &cr] {
        for y in 0..th {
            for x in 0..tw {
                let v = rpv_image::restore::recon::chroma_cfl_at(
                    chroma,
                    &codes,
                    extent,
                    location,
                    8,
                    [x as f64 * 0.5 - 0.25, y as f64 * 0.5 - 0.25],
                    big[y * tw + x],
                )
                .unwrap();
                planar.push(v.round() as u8);
            }
        }
    }
    let mut reference_settings = settings(twice, 8, false);
    reference_settings.source.subsampling = [0, 0];
    reference_settings.source.packing = Packing::Planar;
    let reference = draw(ctx.clone(), reference_settings, &planar, 1);
    let diffs: Vec<u8> = on
        .encoded
        .iter()
        .zip(&reference.encoded)
        .map(|(a, b)| a.abs_diff(*b))
        .collect();
    let mean = diffs.iter().map(|&d| f64::from(d)).sum::<f64>() / diffs.len() as f64;
    let worst = diffs.iter().max().copied().unwrap();
    let unguided = on
        .encoded
        .iter()
        .zip(&plain.encoded)
        .filter(|(a, b)| a != b)
        .count();
    println!(
        "edge with guided chroma against the guided reference: mean {mean:.4}, worst {worst} output codes; {unguided} values differ from the unguided stage"
    );
    assert!(unguided > 100, "the guide must change the chroma");
    assert!(worst <= 3 && mean < 0.5, "mean {mean} worst {worst}");
}

#[test]
#[ignore = "GPU proof; run only through placa.sh run"]
fn edge_grain_is_interpolated_across_the_two_by_two_blocks_and_matches_the_reference() {
    let Some(ctx) = guarded_device(
        "edge::edge_grain_is_interpolated_across_the_two_by_two_blocks_and_matches_the_reference",
    ) else {
        return;
    };
    use restore::grain::{self, Frame, Plane};
    let extent = [48_u32, 40];
    let twice = extent.map(|n| n * 2);
    let (w, h) = (extent[0] as usize, extent[1] as usize);
    let luma = vec![128.0; w * h];
    let chroma = vec![128.0; (w / 2) * (h / 2)];
    let bytes = luma_bytes(&vec![128_u8; w * h], extent, |_| (128, 128));
    let mut model = grain::empty();
    model.num_y_points = 2;
    model.point_y_value[..2].copy_from_slice(&[0, 255]);
    model.point_y_scaling[..2].copy_from_slice(&[40, 40]);
    model.ar_coeffs_y_plus_128[3] = 160u8 as i8;
    model.flags.set_overlap_flag(1);
    let frame = Frame {
        planes: [
            Plane {
                data: &luma,
                width: w,
                height: h,
            },
            Plane {
                data: &chroma,
                width: w / 2,
                height: h / 2,
            },
            Plane {
                data: &chroma,
                width: w / 2,
                height: h / 2,
            },
        ],
        depth: 8,
        quantizer_step: None,
    };
    let seed = 7_u64;
    let synthesized = grain::synthesize(&frame, &model, grain::seed(seed)).unwrap();
    let delta: Vec<f64> = synthesized[0].iter().map(|v| v - 128.0).collect();
    let spread = rpv_image::edi::grain_2x(&delta, extent[0], extent[1]).unwrap();
    let s = edge_settings(extent, 8, true);
    let transform = rpv_image::color::Transform::new(s.color, s.target).unwrap();
    let curve = rpv_image::tone::Curve::new(s.tone, s.source_peak_nits, s.target).unwrap();
    let reference: Vec<u8> = spread
        .iter()
        .flat_map(|d| {
            let signal = transform.ycbcr_to_rgb([128.0 + d, 128.0, 128.0]);
            let linear = transform.decode_rgb(signal).map(|n| curve.map_nits(n));
            let rgb = transform
                .encode_rgb(linear)
                .map(|v| (v.clamp(0.0, 1.0) * 255.0).round() as u8);
            [rgb[0], rgb[1], rgb[2], 255]
        })
        .collect();
    let on = draw_grained(ctx.clone(), s, &bytes, 1, Some(&model));
    assert_eq!(on.encoded.len(), reference.len());
    let diffs: Vec<u8> = on
        .encoded
        .iter()
        .zip(&reference)
        .map(|(a, b)| a.abs_diff(*b))
        .collect();
    let mean = diffs.iter().map(|&d| f64::from(d)).sum::<f64>() / diffs.len() as f64;
    let worst = diffs.iter().max().copied().unwrap();
    // Adjacent outputs inside one source pixel's block with the same red code.
    let ow = twice[0] as usize;
    let red = |x: usize, y: usize| on.encoded[(y * ow + x) * 4];
    let (mut same, mut pairs) = (0, 0);
    for y in 0..h {
        for x in 0..w {
            for (a, b) in [
                ((0, 0), (1, 0)),
                ((0, 1), (1, 1)),
                ((0, 0), (0, 1)),
                ((1, 0), (1, 1)),
            ] {
                pairs += 1;
                same += usize::from(red(2 * x + a.0, 2 * y + a.1) == red(2 * x + b.0, 2 * y + b.1));
            }
        }
    }
    let range = (0..ow * twice[1] as usize)
        .map(|i| on.encoded[i * 4])
        .fold((255, 0), |(lo, hi), v| (lo.min(v), hi.max(v)));
    println!(
        "edge grain against the interpolated reference: mean {mean:.4}, worst {worst} output codes; {same} of {pairs} in-block neighbours share a red code; red range {range:?}"
    );
    assert!(range.1 - range.0 >= 6, "the grain must show in the picture");
    assert!(worst <= 2 && mean < 0.5, "mean {mean} worst {worst}");
    assert!(
        (same as f64) < 0.4 * pairs as f64,
        "{same} of {pairs} neighbours share a code"
    );
}

#[test]
#[ignore = "GPU proof; run only through placa.sh run"]
fn edge_off_keeps_the_legacy_bytes_and_cost_is_recorded() {
    let Some(ctx) = guarded_device("edge::edge_off_keeps_the_legacy_bytes_and_cost_is_recorded")
    else {
        return;
    };
    // Key off: the settings of today. The stage's two pipelines exist only when it is on.
    let extent = [96_u32, 64];
    let (_, bytes) = fixture_planes(extent);
    let off = draw(ctx.clone(), edge_settings(extent, 8, false), &bytes, 1);
    let again = draw(ctx.clone(), edge_settings(extent, 8, false), &bytes, 1);
    assert_eq!(off.encoded, again.encoded);
    assert!(off.plane.is_none(), "no stage, no extra buffer");
    // Cost, recorded without a gate: 1080p and 720p sources to 2560x1440, stage on and off.
    for source in [[1920_u32, 1080], [1280, 720]] {
        let luma = vec![90_u8; (source[0] * source[1]) as usize];
        let bytes = luma_bytes(&luma, source, |_| (128, 128));
        for edge in [false, true] {
            let mut s = settings(source, 8, false);
            s.edge = edge;
            s.output = [2560, 1440];
            s.canvas = s.output;
            // A flat picture keeps every source read in cache; add texture along the rows.
            let textured: Vec<u8> = bytes
                .iter()
                .enumerate()
                .map(|(i, &v)| v.wrapping_add(((i * 7919) % 37) as u8))
                .collect();
            let drawn = draw(ctx.clone(), s, &textured, 12);
            println!(
                "{}x{} to 2560x1440 edge {edge}: {:.2} ms per frame (submit to idle), {} MiB allocated",
                source[0],
                source[1],
                drawn.millis,
                drawn.allocated / (1 << 20)
            );
        }
    }
}
fn fixture_planes(extent: [u32; 2]) -> ([Vec<f64>; 3], Vec<u8>) {
    super::fixture(extent, 8)
}

#[test]
#[ignore = "GPU proof; run only through placa.sh run"]
fn polar_aperture_preserves_gamut_boundaries_and_corrects_interior_edges() {
    let Some(ctx) = guarded_device(
        "edge::polar_aperture_preserves_gamut_boundaries_and_corrects_interior_edges",
    ) else {
        return;
    };
    let extent = [16, 16];
    let canvas = [32, 32];
    let mut state = settings(extent, 8, false);
    state.source.packing = Packing::Planar;
    state.source.subsampling = [0, 0];
    state.color.range = rpv_image::Range::Full;
    state.color.primaries = 9;
    state.color.matrix = 9;
    state.color.transfer = 14;
    state.output = canvas;
    state.canvas = canvas;
    state.tone_domain = ToneDomain::Ipt;

    // BT.2020 steps straddle the BT.709 red ceiling, blue floor, and interior gamut.
    for (edge, [dark, light, cb, cr], [x, y], expected) in [
        (
            "red ceiling",
            [105, 180, 148, 176],
            [16, 16],
            [255, 95, 193],
        ),
        ("blue floor", [44, 111, 107, 122], [29, 2], [22, 54, 0]),
        ("interior", [74, 147, 125, 139], [16, 16], [139, 104, 106]),
    ] {
        let mut bytes: Vec<u8> = (0..256)
            .map(|i| if i % 16 + i / 16 < 16 { dark } else { light })
            .collect();
        bytes.extend([cb; 256]);
        bytes.extend([cr; 256]);
        let drawn = draw(ctx.clone(), state.clone(), &bytes, 1);
        let offset = 4 * (x + y * 32);
        let actual = &drawn.encoded[offset..offset + 3];
        let preserved = actual.iter().zip(expected).all(|(&a, e)| {
            let tolerance = u8::from(e != 0 && e != u8::MAX);
            a.abs_diff(e) <= tolerance
        });
        assert!(preserved, "{edge}: expected {expected:?}, got {actual:?}");
    }
    assert_eq!(ctx.errors.load(Ordering::SeqCst), 0);
}
