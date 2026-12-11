use super::*;

pub(super) fn grain_model() -> restore::grain::Model {
    let mut g = restore::grain::empty();
    g.num_y_points = 1;
    g.point_y_scaling[0] = 24;
    g
}
const DECODED: &[u8] = include_bytes!("../../../rpv-image/tests/fixtures/clean/decoded.y8");

/// Real x265 stroke picture cropped to `extent`, in native code units, flat chroma.
pub(super) fn planes(extent: [u32; 2], depth: u8) -> [Vec<f64>; 3] {
    let [w, h] = extent;
    let shift = depth - 8;
    let luma = (0..h)
        .flat_map(|y| {
            (0..w).map(move |x| f64::from(u32::from(DECODED[(y * 192 + x) as usize]) << shift))
        })
        .collect();
    let chroma = vec![f64::from(128_u32 << shift); (w.div_ceil(2) * h.div_ceil(2)) as usize];
    [luma, chroma.clone(), chroma]
}
pub(super) fn pack(planes: &[Vec<f64>; 3], depth: u8) -> Vec<u8> {
    let mut bytes = vec![];
    let mut put = |v: f64| {
        if depth == 8 {
            bytes.push(v as u8)
        } else {
            bytes.extend_from_slice(&((v as u16) << 6).to_le_bytes())
        }
    };
    planes[0].iter().for_each(|&v| put(v));
    for (&cb, &cr) in planes[1].iter().zip(&planes[2]) {
        put(cb);
        put(cr);
    }
    bytes
}
pub(super) fn unorm(values: &mut [f64], max: f64) {
    for v in values {
        *v = (*v / max * 65535.0).round() / 65535.0 * max;
    }
}

#[test]
#[ignore = "GPU proof; run only through placa.sh run"]
fn contour_matches_cpu_in_native_code_units_in_every_stage_order_and_off_is_byte_exact() {
    let Some(ctx) = guarded_device(
        "contour::contour_matches_cpu_in_native_code_units_in_every_stage_order_and_off_is_byte_exact",
    ) else {
        return;
    };
    let g = grain_model();
    let seed = 0x123456789;
    let q = restore::level::Quantizer::h26x(restore::level::Codec::Hevc, 40);
    // Cleanup at qp 40: step 64, strength 1 (the values the cleanup proof uses).
    let (step, strength) = (64.0, 1.0);
    for depth in [8, 10] {
        let max = f64::from((1_u32 << depth) - 1);
        let scale = f64::from(1_u32 << (depth - 8));
        for extent in [[192_u32, 96_u32], [191, 65]] {
            let planes = planes(extent, depth);
            let bytes = pack(&planes, depth);
            for native in [false, true] {
                if native && extent.iter().any(|n| n % 2 != 0) {
                    continue;
                }
                for (clean, deband) in [(false, false), (false, true), (true, false), (true, true)]
                {
                    for model in [None, Some(&g)] {
                        let mut s = settings(extent, depth, deband);
                        s.dering = true;
                        s.clean = clean;
                        let (packed, output, retained) = run_grained(
                            ctx.clone(),
                            s,
                            &bytes,
                            seed,
                            native,
                            Some(q),
                            (model, false),
                        );
                        assert_eq!(output, retained);
                        let packed = packed.unwrap();
                        // Cleanup and 2-pass continuous-variance deband feed through UNORM16.
                        let tolerance = if clean || deband { 0.1 } else { 0.0081 };
                        let mut luma_guide = planes[0].clone();
                        if clean {
                            luma_guide = restore::clean(
                                &planes[0], extent[0], extent[1], depth, step, strength,
                            )
                            .unwrap();
                            unorm(&mut luma_guide, max);
                            let limit = 0.25 * step * strength * scale;
                            for (v, &p) in luma_guide.iter_mut().zip(&planes[0]) {
                                *v = v.clamp(p - limit, p + limit);
                            }
                        }
                        let mut deband_luma = luma_guide.clone();
                        for (c, plane) in planes.iter().enumerate() {
                            let [w, h] = if c == 0 {
                                extent
                            } else {
                                extent.map(|v| v.div_ceil(2))
                            };
                            let mut reference = plane.clone();
                            if clean {
                                reference =
                                    restore::clean(plane, w, h, depth, step, strength).unwrap();
                                unorm(&mut reference, max);
                                let limit = 0.25 * step * strength * scale;
                                for (v, &p) in reference.iter_mut().zip(plane) {
                                    *v = v.clamp(p - limit, p + limit);
                                }
                            }
                            if c == 0 {
                                reference =
                                    restore::dering(&reference, w, h, depth, model.is_some())
                                        .unwrap();
                                assert!(
                                    reference.iter().zip(plane).any(|(a, b)| a != b),
                                    "the contour changed nothing on a real stroke picture"
                                );
                            } else {
                                reference = restore::dering_chroma(
                                    &reference,
                                    &luma_guide,
                                    extent[0],
                                    extent[1],
                                    depth,
                                    model.is_some(),
                                )
                                .unwrap();
                                unorm(&mut reference, max);
                            }
                            if deband {
                                unorm(&mut reference, max);
                                if c == 0 {
                                    deband_luma = reference.clone();
                                }
                                let db = Deband {
                                    // A measured model replaces the generic grain.
                                    grain: if model.is_some() {
                                        0.0
                                    } else {
                                        Deband::for_transfer(1).grain
                                    },
                                    ..Deband::for_transfer(1)
                                };
                                reference = if c == 0 {
                                    restore::deband_guarded(
                                        &reference, w, h, depth, seed, db, &[0.0; 8],
                                    )
                                } else {
                                    restore::deband_guarded_chroma_guided(
                                        &reference,
                                        w,
                                        h,
                                        &deband_luma,
                                        extent[0],
                                        extent[1],
                                        depth,
                                        seed,
                                        db,
                                        &[0.0; 8],
                                    )
                                }
                                .unwrap();
                            }
                            let mut worst = 0.0_f64;
                            for (i, &expected) in reference.iter().enumerate() {
                                let (word, lane) = if c == 0 {
                                    (
                                        (i / w as usize) * w.div_ceil(2) as usize
                                            + (i % w as usize) / 2,
                                        (i % w as usize) % 2,
                                    )
                                } else {
                                    ((extent[0].div_ceil(2) * extent[1]) as usize + i, c - 1)
                                };
                                let actual = f64::from((packed[word] >> (16 * lane)) & 65535)
                                    / 65535.0
                                    * max;
                                let error = (actual - expected).abs() * 1023.0 / max;
                                worst = worst.max(error);
                                assert!(
                                    error <= tolerance,
                                    "depth {depth}, extent {extent:?}, native {native}, clean {clean}, deband {deband}, model {}, plane {c}, pixel {i}: {error} codes10",
                                    model.is_some()
                                );
                            }
                            println!(
                                "depth {depth} {extent:?} native {native} clean {clean} deband {deband} model {} plane {c}: worst {worst:.5} codes10",
                                model.is_some()
                            );
                        }
                    }
                }
            }
        }
    }
}
