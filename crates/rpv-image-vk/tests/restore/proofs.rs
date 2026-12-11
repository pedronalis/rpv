use super::*;

fn model() -> restore::grain::Model {
    let mut g = restore::grain::empty();
    g.num_y_points = 2;
    g.point_y_value[..2].copy_from_slice(&[0, 255]);
    g.point_y_scaling[..2].copy_from_slice(&[24, 24]);
    g.flags.set_overlap_flag(1);
    g
}

#[test]
#[ignore = "GPU proof; run only through placa.sh run"]
fn every_switch_combination_records_cpu_gpu_and_retained_at_both_depths() {
    let Some(ctx) = guarded_device(
        "proofs::every_switch_combination_records_cpu_gpu_and_retained_at_both_depths",
    ) else {
        return;
    };
    let g = model();
    for depth in [8, 10] {
        let (_, bytes) = fixture([48, 32], depth);
        for mask in 0..64 {
            let mut s = settings([48, 32], depth, mask & 1 != 0);
            s.clean = mask & 2 != 0;
            s.chroma_guided = mask & 4 != 0;
            s.dering = mask & 16 != 0;
            s.denoise = mask & 32 != 0;
            let grain = (if mask & 8 != 0 { Some(&g) } else { None }, false);
            let q = Some(restore::level::Quantizer::h26x(
                restore::level::Codec::Hevc,
                40,
            ));
            let (_, cpu, retained) =
                run_grained(ctx.clone(), s.clone(), &bytes, 42, false, q, grain);
            assert_eq!(cpu, retained);
            let (_, gpu, retained) = run_grained(ctx.clone(), s, &bytes, 42, true, q, grain);
            assert_eq!(cpu, gpu, "mask={mask}, depth={depth}");
            assert_eq!(cpu, retained);
        }
    }
    println!("all 64 switch combinations: CPU/GPU/retained, 8/10 bits, validation clean");
}

fn timed(
    ctx: &Device,
    p: &mut Pipeline,
    queries: vk::QueryPool,
    legacy: Option<&super::legacy::Legacy>,
) -> [f64; 3] {
    unsafe {
        submit(ctx, |cb| {
            ctx.device.cmd_reset_query_pool(cb, queries, 0, 7);
            p.record_video_timed(cb, Some(queries)).unwrap();
            if let Some(legacy) = legacy {
                legacy.record(cb);
            } else {
                p.record_encode(cb).unwrap();
            }
            ctx.device
                .cmd_write_timestamp2(cb, vk::PipelineStageFlags2::ALL_COMMANDS, queries, 5);
        });
        let mut ticks = [0_u64; 6];
        ctx.device
            .get_query_pool_results(
                queries,
                0,
                &mut ticks,
                vk::QueryResultFlags::TYPE_64 | vk::QueryResultFlags::WAIT,
            )
            .unwrap();
        let period = f64::from(ctx.limits().timestamp_period) / 1_000_000.0;
        [
            (ticks[1] - ticks[0]) as f64 * period,
            (ticks[5] - ticks[0]) as f64 * period,
            (ticks[5] - ticks[4]) as f64 * period,
        ]
    }
}

#[test]
#[ignore = "GPU proof; run only through placa.sh run"]
fn warmed_restore_cost_is_at_most_three_ms_and_idle_cost_is_recorded() {
    let Some(ctx) =
        guarded_device("proofs::warmed_restore_cost_is_at_most_three_ms_and_idle_cost_is_recorded")
    else {
        return;
    };
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/restauro");
    std::fs::create_dir_all(&root).unwrap();
    let queries = unsafe {
        ctx.device
            .create_query_pool(
                &vk::QueryPoolCreateInfo::default()
                    .query_type(vk::QueryType::TIMESTAMP)
                    .query_count(7),
                None,
            )
            .unwrap()
    };
    let g = model();
    let mut rows = vec![];
    for extent in [[1920, 1080], [3840, 2160]] {
        let (_, bytes) = fixture(extent, 10);
        let mut base = 0.0;
        let mut front = serde_json::Map::new();
        for (label, mask) in [
            ("baseline", 0),
            ("deband", 1),
            ("deblock", 128),
            ("clean", 2),
            ("chroma_guided", 4),
            ("grain", 8),
            ("all", 15),
            ("contour", 16),
            ("all_contour", 31),
            ("restaurada", 223),
            ("denoise", 32),
            ("all_denoise", 63),
            ("clean_contour", 18),
            ("clean_contour_guard", 82),
            ("all_denoise_guard", 127),
        ] {
            let mut s = settings(extent, 10, mask & 1 != 0);
            s.clean = mask & 2 != 0;
            s.chroma_guided = mask & 4 != 0;
            s.dering = mask & 16 != 0;
            s.denoise = mask & 32 != 0;
            s.guard = mask & 64 != 0;
            s.deblock = mask & 128 != 0;
            let mut p = Pipeline::new(
                ctx.clone(),
                Plan::new(s, bytes.len() as u64).unwrap(),
                bytes.len() as u64,
            )
            .unwrap();
            if mask & 64 != 0 {
                p.set_guard_floor(&[1.0; 8]);
            }
            unsafe {
                p.prepare_frame(
                    Input::Cpu(&bytes),
                    42,
                    Some(restore::level::Quantizer::h26x(
                        restore::level::Codec::Hevc,
                        40,
                    )),
                    0.0,
                    false,
                )
                .unwrap();
                p.set_grain(mask & 8 != 0, Some(&g), false).unwrap();
            }
            let legacy = (mask == 0).then(|| super::legacy::Legacy::new(ctx.clone(), &p, true, 42));
            let start = std::time::Instant::now();
            while start.elapsed().as_secs_f64() < 0.6 {
                // A continuous batch avoids cooling/clock changes between short host submits.
                submit(&ctx, |cb| unsafe {
                    for _ in 0..16 {
                        p.record_video(cb).unwrap();
                        if let Some(legacy) = legacy.as_ref() {
                            legacy.record(cb);
                        } else {
                            p.record_encode(cb).unwrap();
                        }
                    }
                });
            }
            let mut samples: Vec<_> = (0..40)
                .map(|_| timed(&ctx, &mut p, queries, legacy.as_ref()))
                .collect();
            samples.sort_by(|a, b| a[0].total_cmp(&b[0]));
            let median = samples[samples.len() / 2];
            if mask == 0 {
                base = median[0];
            }
            let added = (median[0] - base).max(0.0);
            let mut row = serde_json::json!({"conversion_restore_ms": median[0], "pipeline_ms":median[1], "encode_ms":median[2], "added_restore_ms":added, "samples":samples});
            if mask == 0 || mask == 15 || mask == 223 {
                std::thread::sleep(std::time::Duration::from_secs(2));
                let idle = timed(&ctx, &mut p, queries, legacy.as_ref());
                row["after_idle_2s"] =
                    serde_json::json!({"conversion_restore_ms":idle[0], "pipeline_ms":idle[1]});
            }
            println!(
                "restore cost {extent:?}, {label}: added={added:.6} ms, pipeline={:.6} ms",
                median[1]
            );
            front.insert(label.into(), row);
        }
        let cold_base = front["baseline"]["after_idle_2s"]["conversion_restore_ms"]
            .as_f64()
            .unwrap();
        for key in ["all", "restaurada"] {
            let cold = front[key]["after_idle_2s"]["conversion_restore_ms"]
                .as_f64()
                .unwrap();
            front.get_mut(key).unwrap()["after_idle_2s"]["added_restore_ms"] =
                serde_json::json!((cold - cold_base).max(0.0));
        }
        rows.push(serde_json::json!({"source":extent,"depth":10,"warmup_seconds":0.6,"warm_samples":40,"fronts":front}));
    }
    let properties = unsafe { ctx.instance.get_physical_device_properties(ctx.physical) };
    let gpu = unsafe { CStr::from_ptr(properties.device_name.as_ptr()) }
        .to_str()
        .unwrap();
    let report = serde_json::json!({"schema":1,"units":"ms","gpu":gpu,"timestamp_period_ns":properties.limits.timestamp_period,"method":"Vulkan timestamps; source-size conversion+restore increment against disabled source path; median of 40 after >=0.6s of continuous 16-frame batches. Full legacy pipeline includes frozen old image-deband. Idle increments compare first submissions after separate 2s queue idle stretches. Decode, presentation and host grain preparation excluded.", "measurements":rows});
    std::fs::write(
        root.join("custo.json"),
        serde_json::to_string_pretty(&report).unwrap() + "\n",
    )
    .unwrap();
    unsafe {
        ctx.device.destroy_query_pool(queries, None);
    }
    assert!(
        rows[0]["fronts"]["all"]["added_restore_ms"]
            .as_f64()
            .unwrap()
            <= 3.0,
        "1080p warmed restore exceeds 3.0 ms; see custo.json"
    );
    assert!(
        rows[0]["fronts"]["all_contour"]["added_restore_ms"]
            .as_f64()
            .unwrap()
            <= 3.0,
        "1080p warmed restore with the contour exceeds 3.0 ms; see custo.json"
    );
    assert!(
        rows[0]["fronts"]["restaurada"]["added_restore_ms"]
            .as_f64()
            .unwrap()
            <= 3.0,
        "1080p warmed Restaurada preset (deblock+clean+dering+guard+deband+chroma_guided+grain) exceeds 3.0 ms; see custo.json"
    );
}

#[test]
#[ignore = "GPU proof; run only through placa.sh run"]
fn all_switches_at_zero_compression_without_a_model_are_byte_exact() {
    let Some(ctx) =
        guarded_device("proofs::all_switches_at_zero_compression_without_a_model_are_byte_exact")
    else {
        return;
    };
    for depth in [8, 10] {
        let extent = [48, 32];
        let (_, bytes) = fixture(extent, depth);
        for native in [false, true] {
            let off = settings(extent, depth, false);
            let (_, expected, _) = run(ctx.clone(), off.clone(), &bytes, 42, native);
            let mut on = off;
            // Deband and dering run independent of the quantizer (8-bit Blu-ray / HW-decoded
            // frames without QP metadata still need sky debanding); quantizer-gated cleanup
            // and guided chroma must stay byte-exact when strength is zero.
            on.deband.enabled = false;
            on.clean = true;
            on.chroma_guided = true;
            for quantizer in [
                None,
                Some(restore::level::Quantizer::h26x(
                    restore::level::Codec::Hevc,
                    0,
                )),
            ] {
                for model in [None, Some(&restore::grain::empty())] {
                    let (_, actual, retained) = run_grained(
                        ctx.clone(),
                        on.clone(),
                        &bytes,
                        42,
                        native,
                        quantizer,
                        (model, false),
                    );
                    assert_eq!(
                        actual, expected,
                        "depth={depth}, native={native}, quantizer={quantizer:?}"
                    );
                    assert_eq!(actual, retained);
                }
            }
        }
    }
}
