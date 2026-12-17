use super::contour::{pack, unorm};
use super::*;

const FLOOR: [f64; 8] = [0.6, 0.8, 1.0, 1.2, 1.4, 1.2, 0.9, 0.7];

fn blocky_planes(extent: [u32; 2], depth: u8) -> [Vec<f64>; 3] {
    let [w, h] = extent;
    let [cw, ch] = extent.map(|v| v.div_ceil(2));
    let scale = f64::from(1_u32 << (depth - 8));
    let mut seed = 0x51a7_2026_u32;
    let mut next = || {
        seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
        (f64::from(seed >> 8) / 16777215.0 - 0.5) * 1.4
    };
    let mut luma = Vec::with_capacity((w * h) as usize);
    for y in 0..h {
        for x in 0..w {
            let block = 96.0 + 4.0 * f64::from(((x / 8) + (y / 8)) % 2);
            // Add a sharp stroke near x=40 so edge protection is exercised alongside 8x8 blocks.
            let base = if (39..=41).contains(&x) { 24.0 } else { block };
            luma.push(((base + next()).clamp(0.0, 255.0) * scale).round());
        }
    }
    let mut cb = Vec::with_capacity((cw * ch) as usize);
    let mut cr = Vec::with_capacity((cw * ch) as usize);
    for y in 0..ch {
        for x in 0..cw {
            let b = 124.0 + 3.0 * f64::from(((x / 4) + (y / 4)) % 2);
            cb.push(((b + next() * 0.5).clamp(0.0, 255.0) * scale).round());
            cr.push(((132.0 - (b - 124.0) + next() * 0.5).clamp(0.0, 255.0) * scale).round());
        }
    }
    [luma, cb, cr]
}

#[test]
#[ignore = "GPU proof; run only through phase7-offscreen-guard.py"]
fn deblock_matches_cpu_at_both_depths_and_composes_with_later_stages() {
    let Some(ctx) = guarded_device(
        "deblock::deblock_matches_cpu_at_both_depths_and_composes_with_later_stages",
    ) else {
        return;
    };
    let seed = 0x123456789;
    let q = restore::level::Quantizer::h26x(restore::level::Codec::Hevc, 40);
    let (step, strength) = (64.0, 1.0);
    for depth in [8_u8, 10] {
        let max = f64::from((1_u32 << depth) - 1);
        for extent in [[192_u32, 96_u32], [191, 65]] {
            let planes = blocky_planes(extent, depth);
            let bytes = pack(&planes, depth);
            for native in [false, true] {
                if native && extent.iter().any(|n| n % 2 != 0) {
                    continue;
                }
                for (clean, dering, guard, deband) in [
                    (false, false, false, false),
                    (false, false, true, false),
                    (true, false, false, false),
                    (false, false, false, true),
                    (true, true, true, false),
                    (false, true, true, true),
                    (true, true, true, true),
                ] {
                    let mut s = settings(extent, depth, deband);
                    s.deblock = true;
                    s.clean = clean;
                    s.dering = dering;
                    s.guard = guard;
                    let floor = if guard { FLOOR } else { [0.0; 8] };
                    let (packed, output, retained) = run_floored(
                        ctx.clone(),
                        s,
                        &bytes,
                        seed,
                        native,
                        if clean { Some(q) } else { None },
                        (None, false),
                        &floor,
                    );
                    assert_eq!(output, retained);
                    let packed = packed.unwrap();
                    let tolerance = if deband { 0.1 } else { 0.025 };

                    let mut luma =
                        restore::deblock_luma(&planes[0], extent[0], extent[1], depth, &floor)
                            .unwrap();
                    assert!(
                        luma.iter()
                            .zip(&planes[0])
                            .any(|(a, b)| (a - b).abs() > 0.5),
                        "deblock changed nothing on a blocky picture"
                    );
                    unorm(&mut luma, max);
                    let mut cb = restore::deblock_chroma(
                        &planes[1],
                        extent[0].div_ceil(2),
                        extent[1].div_ceil(2),
                        depth,
                    )
                    .unwrap();
                    unorm(&mut cb, max);
                    let mut cr = restore::deblock_chroma(
                        &planes[2],
                        extent[0].div_ceil(2),
                        extent[1].div_ceil(2),
                        depth,
                    )
                    .unwrap();
                    unorm(&mut cr, max);

                    let mut luma_guide = luma.clone();
                    if clean {
                        let base_y = luma.clone();
                        luma = restore::clean(&base_y, extent[0], extent[1], depth, step, strength)
                            .unwrap();
                        unorm(&mut luma, max);
                        luma_guide = luma.clone();
                        for c in [&mut cb, &mut cr] {
                            let base_c = c.clone();
                            *c = restore::clean(
                                &base_c,
                                extent[0].div_ceil(2),
                                extent[1].div_ceil(2),
                                depth,
                                step,
                                strength,
                            )
                            .unwrap();
                            unorm(c, max);
                        }
                    }
                    if dering {
                        luma = restore::dering(&luma, extent[0], extent[1], depth, false).unwrap();
                        unorm(&mut luma, max);
                        cb = restore::dering_chroma(
                            &cb,
                            &luma_guide,
                            extent[0],
                            extent[1],
                            depth,
                            false,
                        )
                        .unwrap();
                        unorm(&mut cb, max);
                        cr = restore::dering_chroma(
                            &cr,
                            &luma_guide,
                            extent[0],
                            extent[1],
                            depth,
                            false,
                        )
                        .unwrap();
                        unorm(&mut cr, max);
                    }
                    if guard {
                        luma =
                            restore::guard(&planes[0], &luma, extent[0], extent[1], depth, &floor)
                                .unwrap();
                        unorm(&mut luma, max);
                    }
                    if deband {
                        let db = Deband::for_transfer(1);
                        let luma_in = luma.clone();
                        luma = restore::deband_guarded(
                            &luma, extent[0], extent[1], depth, seed, db, &floor,
                        )
                        .unwrap();
                        cb = restore::deband_guarded_chroma_guided(
                            &cb,
                            extent[0].div_ceil(2),
                            extent[1].div_ceil(2),
                            &luma_in,
                            extent[0],
                            extent[1],
                            depth,
                            seed,
                            db,
                            &floor,
                        )
                        .unwrap();
                        cr = restore::deband_guarded_chroma_guided(
                            &cr,
                            extent[0].div_ceil(2),
                            extent[1].div_ceil(2),
                            &luma_in,
                            extent[0],
                            extent[1],
                            depth,
                            seed,
                            db,
                            &floor,
                        )
                        .unwrap();
                    }

                    let refs = [luma, cb, cr];
                    let chroma_reg =
                        crate::restored_chroma_region([true, clean, dering, false, guard, deband]);
                    let row_words = extent[0].div_ceil(2) as usize;
                    let compact_words = row_words * (extent[1] + extent[1].div_ceil(2)) as usize;
                    let uv_offset = row_words * extent[1] as usize;
                    for (c, reference) in refs.iter().enumerate() {
                        let [w, _h] = if c == 0 {
                            extent
                        } else {
                            extent.map(|v| v.div_ceil(2))
                        };
                        let reg = if c == 0 {
                            0
                        } else {
                            let Some(r) = chroma_reg else { continue };
                            r
                        };
                        let mut worst = 0.0_f64;
                        for (i, &expected) in reference.iter().enumerate() {
                            let (word, lane) = if c == 0 {
                                (
                                    (i / w as usize) * w.div_ceil(2) as usize
                                        + (i % w as usize) / 2,
                                    (i % w as usize) % 2,
                                )
                            } else {
                                (reg * compact_words + uv_offset + i, c - 1)
                            };
                            let actual =
                                f64::from((packed[word] >> (16 * lane)) & 65535) / 65535.0 * max;
                            let error = (actual - expected).abs() * 1023.0 / max;
                            worst = worst.max(error);
                            assert!(
                                error <= tolerance,
                                "depth {depth} {extent:?} native {native} c={clean} d={dering} g={guard} b={deband} plane {c} px {i}: {error:.5} > {tolerance}"
                            );
                        }
                        println!(
                            "deblock depth {depth} {extent:?} native {native} c={clean} d={dering} g={guard} b={deband} plane {c}: worst {worst:.5} codes10"
                        );
                    }
                }
            }
        }
    }
}
