use super::contour::{grain_model, pack, planes, unorm};
use super::*;

#[test]
#[ignore = "GPU proof; run only through placa.sh run"]
fn noise_reducer_matches_cpu_in_native_code_units_alone_and_in_every_stage_order() {
    let Some(ctx) = guarded_device(
        "denoise::noise_reducer_matches_cpu_in_native_code_units_alone_and_in_every_stage_order",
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
                for mask in 0..8_u32 {
                    let (clean, dering, deband) = (mask & 1 != 0, mask & 2 != 0, mask & 4 != 0);
                    // The grain model only changes the contour limits.
                    for model in if dering {
                        vec![None, Some(&g)]
                    } else {
                        vec![None]
                    } {
                        let mut s = settings(extent, depth, deband);
                        s.denoise = true;
                        s.dering = dering;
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
                        // Cleanup and 2-pass deband feed through UNORM16 up to the 0.1 codes10
                        // budget. Without them, dering -> NLM denoise can shift by just over one
                        // UNORM16 step through exp() weights (0.032), while denoise alone stays
                        // within 0.02 codes10.
                        let tolerance = if clean || deband {
                            0.1
                        } else if dering {
                            0.032
                        } else {
                            0.02
                        };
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
                                let mut staged = clean;
                                if dering {
                                    reference =
                                        restore::dering(&reference, w, h, depth, model.is_some())
                                            .unwrap();
                                    staged = true;
                                }
                                // A stage reads the previous one through UNORM16 storage.
                                if staged {
                                    unorm(&mut reference, max);
                                }
                                let before = reference.clone();
                                reference = restore::denoise(&reference, w, h, depth).unwrap();
                                assert!(
                                    reference.iter().zip(&before).any(|(a, b)| a != b),
                                    "the noise reducer changed nothing on a real compressed picture"
                                );
                            } else {
                                if dering {
                                    reference = restore::dering_chroma(
                                        &reference,
                                        &luma_guide,
                                        extent[0],
                                        extent[1],
                                        depth,
                                        model.is_some(),
                                    )
                                    .unwrap();
                                }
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
                            let Some(reg) = (if c == 0 {
                                Some(0)
                            } else {
                                crate::restored_chroma_region([
                                    false, clean, dering, true, false, deband,
                                ])
                            }) else {
                                continue;
                            };
                            let row_words = extent[0].div_ceil(2) as usize;
                            let compact_words =
                                row_words * (extent[1] + extent[1].div_ceil(2)) as usize;
                            let uv_offset = row_words * extent[1] as usize;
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
                                let actual = f64::from((packed[word] >> (16 * lane)) & 65535)
                                    / 65535.0
                                    * max;
                                let error = (actual - expected).abs() * 1023.0 / max;
                                worst = worst.max(error);
                                assert!(
                                    error <= tolerance,
                                    "depth {depth}, extent {extent:?}, native {native}, clean {clean}, contour {dering}, deband {deband}, model {}, plane {c}, pixel {i}: {error} codes10",
                                    model.is_some()
                                );
                            }
                            println!(
                                "depth {depth} {extent:?} native {native} clean {clean} contour {dering} deband {deband} model {} plane {c}: worst {worst:.5} codes10",
                                model.is_some()
                            );
                        }
                    }
                }
            }
        }
    }
}
