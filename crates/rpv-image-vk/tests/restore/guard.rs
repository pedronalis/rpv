use super::contour::{pack, planes, unorm};
use super::*;

/// Rises across the eight brightness bins, so the interpolation between bin centres is used.
const FLOOR: [f64; 8] = [1.0, 1.4, 1.8, 2.2, 2.6, 3.0, 3.4, 3.8];

#[test]
#[ignore = "GPU proof; run only through placa.sh run"]
fn guard_matches_cpu_in_native_code_units_after_every_earlier_stage_with_and_without_deband() {
    let Some(ctx) = guarded_device(
        "guard::guard_matches_cpu_in_native_code_units_after_every_earlier_stage_with_and_without_deband",
    ) else {
        return;
    };
    let seed = 0x123456789;
    let q = restore::level::Quantizer::h26x(restore::level::Codec::Hevc, 40);
    let (step, strength) = (64.0, 1.0);
    for depth in [8, 10] {
        let max = f64::from((1_u32 << depth) - 1);
        let scale = f64::from(1_u32 << (depth - 8));
        for extent in [[192_u32, 96_u32], [191, 65]] {
            let planes = planes(extent, depth);
            let bytes = pack(&planes, depth);
            // Every combination with at least one earlier luma stage; deband may follow.
            for mask in 1..16_u32 {
                let (clean, dering, denoise, deband) =
                    (mask & 1 != 0, mask & 2 != 0, mask & 4 != 0, mask & 8 != 0);
                if !(clean || dering || denoise) {
                    continue;
                }
                let mut s = settings(extent, depth, deband);
                s.guard = true;
                s.clean = clean;
                s.dering = dering;
                s.denoise = denoise;
                let (packed, output, retained) = run_floored(
                    ctx.clone(),
                    s,
                    &bytes,
                    seed,
                    false,
                    Some(q),
                    (None, false),
                    &FLOOR,
                );
                assert_eq!(output, retained);
                let packed = packed.unwrap();
                // Each stage reads the one before through UNORM16 storage and may land one step
                // (0.0156 codes10) from the f64 reference; cleanup adds its own cap.
                let tolerance = if clean {
                    0.1
                } else if deband || (dering && denoise) {
                    0.05
                } else {
                    0.032
                };
                let mut luma_guide = planes[0].clone();
                if clean {
                    luma_guide =
                        restore::clean(&planes[0], extent[0], extent[1], depth, step, strength)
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
                        reference = restore::clean(plane, w, h, depth, step, strength).unwrap();
                        unorm(&mut reference, max);
                        let limit = 0.25 * step * strength * scale;
                        for (v, &p) in reference.iter_mut().zip(plane) {
                            *v = v.clamp(p - limit, p + limit);
                        }
                    }
                    if c == 0 {
                        if dering {
                            reference = restore::dering(&reference, w, h, depth, false).unwrap();
                            unorm(&mut reference, max);
                        }
                        if denoise {
                            if clean && !dering {
                                unorm(&mut reference, max);
                            }
                            reference = restore::denoise(&reference, w, h, depth).unwrap();
                            unorm(&mut reference, max);
                        }
                        let before = reference.clone();
                        reference = restore::guard(plane, &reference, w, h, depth, &FLOOR).unwrap();
                        assert!(
                            reference.iter().zip(&before).any(|(a, b)| a != b),
                            "the guard changed nothing on a real compressed picture"
                        );
                        unorm(&mut reference, max);
                    } else {
                        if dering {
                            reference = restore::dering_chroma(
                                &reference,
                                &luma_guide,
                                extent[0],
                                extent[1],
                                depth,
                                false,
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
                            grain: Deband::for_transfer(1).grain,
                            ..Deband::for_transfer(1)
                        };
                        reference = if c == 0 {
                            restore::deband_guarded(&reference, w, h, depth, seed, db, &FLOOR)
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
                                &FLOOR,
                            )
                        }
                        .unwrap();
                    }
                    let Some(reg) = (if c == 0 {
                        Some(0)
                    } else {
                        crate::restored_chroma_region([false, clean, dering, denoise, true, deband])
                    }) else {
                        continue;
                    };
                    let row_words = extent[0].div_ceil(2) as usize;
                    let compact_words = row_words * (extent[1] + extent[1].div_ceil(2)) as usize;
                    let uv_offset = row_words * extent[1] as usize;
                    let mut worst = 0.0_f64;
                    for (i, &expected) in reference.iter().enumerate() {
                        let (word, lane) = if c == 0 {
                            (
                                (i / w as usize) * w.div_ceil(2) as usize + (i % w as usize) / 2,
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
                            "depth {depth}, extent {extent:?}, clean {clean}, contour {dering}, noise reducer {denoise}, deband {deband}, plane {c}, pixel {i}: {error} codes10",
                        );
                    }
                    println!(
                        "depth {depth} {extent:?} clean {clean} contour {dering} reducer {denoise} deband {deband} plane {c}: worst {worst:.5} codes10"
                    );
                }
            }
        }
    }
}

#[test]
#[ignore = "GPU proof; run only through placa.sh run"]
fn key_off_or_a_zero_floor_gives_exactly_the_bytes_of_the_stages_without_the_guard() {
    let Some(ctx) = guarded_device(
        "guard::key_off_or_a_zero_floor_gives_exactly_the_bytes_of_the_stages_without_the_guard",
    ) else {
        return;
    };
    let q = restore::level::Quantizer::h26x(restore::level::Codec::Hevc, 40);
    for depth in [8, 10] {
        let extent = [96_u32, 64_u32];
        let bytes = pack(&planes(extent, depth), depth);
        for (clean, dering, denoise, deband) in [
            (true, false, false, false),
            (false, true, true, true),
            (true, true, true, false),
        ] {
            let run = |guard: bool, floor: &[f64; 8]| {
                let mut s = settings(extent, depth, deband);
                s.guard = guard;
                s.clean = clean;
                s.dering = dering;
                s.denoise = denoise;
                run_floored(
                    ctx.clone(),
                    s,
                    &bytes,
                    1,
                    false,
                    Some(q),
                    (None, false),
                    floor,
                )
            };
            let base = run(false, &[0.0; 8]);
            assert_eq!(run(false, &FLOOR), base, "key off, floor present");
            // The key reserves the second region for a floor that may arrive later, so the
            // readback can be longer; its shared prefix and both pictures are the same bytes.
            let idle = run(true, &[0.0; 8]);
            let (a, b) = (idle.0.as_ref().unwrap(), base.0.as_ref().unwrap());
            assert_eq!(a[..b.len()], b[..], "key on, zero floor: restored region");
            assert_eq!((&idle.1, &idle.2), (&base.1, &base.2), "key on, zero floor");
            let guarded = run(true, &FLOOR);
            assert_ne!(guarded.1, base.1, "the guard must change the picture here");
        }
    }
}

#[test]
#[ignore = "GPU proof; run only through placa.sh run"]
fn gpu_input_downscale_letterbox_with_guard_matches_cpu_across_frames() {
    let Some(ctx) =
        guarded_device("guard::gpu_input_downscale_letterbox_with_guard_matches_cpu_across_frames")
    else {
        return;
    };
    let q = restore::level::Quantizer::h26x(restore::level::Codec::Hevc, 40);
    let extent = [192_u32, 96_u32];
    for depth in [8, 10] {
        let bytes = pack(&planes(extent, depth), depth);
        // Downscale + letterbox puts linear_index == 0 (`images[0]`), where any stale dummy
        // descriptor on mode 17 (grain guard) would feed the previous frame's linear canvas back
        // into the guard pass.
        let mut s = settings(extent, depth, true);
        s.output = [128, 64];
        s.canvas = [128, 128];
        s.origin = [0, 32];
        s.clean = true;
        s.dering = true;
        s.denoise = true;
        s.guard = true;
        s.chroma_guided = true;
        let (_, cpu_out, cpu_ret) = run_floored(
            ctx.clone(),
            s.clone(),
            &bytes,
            0x1234_5678,
            false,
            Some(q),
            (None, false),
            &FLOOR,
        );
        let (_, gpu_out, gpu_ret) = run_floored(
            ctx.clone(),
            s,
            &bytes,
            0x1234_5678,
            true,
            Some(q),
            (None, false),
            &FLOOR,
        );
        assert_eq!(cpu_out, cpu_ret, "depth {depth}: CPU retained mismatch");
        assert_eq!(
            gpu_out, cpu_out,
            "depth {depth}: Input::Gpu first frame diverged from Input::Cpu on downscaled guard"
        );
        assert_eq!(
            gpu_ret, cpu_out,
            "depth {depth}: Input::Gpu second frame fed previous canvas back into guard"
        );
    }
}
