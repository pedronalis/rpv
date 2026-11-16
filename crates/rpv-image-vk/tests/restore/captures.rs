use super::*;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn grain_description(g: &restore::grain::Model) -> Value {
    json!({"format":"rpv measured AV1 model v1", "empty":restore::grain::is_empty(g),
        "canonical_bytes":restore::grain::encode(g),
        "y_points":g.point_y_value.iter().zip(&g.point_y_scaling).take(g.num_y_points as usize).map(|(x,y)|[*x,*y]).collect::<Vec<_>>(),
        "cb_points":g.point_cb_value.iter().zip(&g.point_cb_scaling).take(g.num_cb_points as usize).map(|(x,y)|[*x,*y]).collect::<Vec<_>>(),
        "cr_points":g.point_cr_value.iter().zip(&g.point_cr_scaling).take(g.num_cr_points as usize).map(|(x,y)|[*x,*y]).collect::<Vec<_>>()})
}

fn png(path: &Path, rgba: &[u8], width: u32, height: u32) {
    assert_eq!(rgba.len(), (width * height * 4) as usize);
    let mut scanlines = Vec::new();
    for row in rgba.chunks_exact(width as usize * 4) {
        scanlines.push(0);
        scanlines.extend_from_slice(row);
    }
    // PNG with stored DEFLATE blocks: lossless, no image-library dependency.
    let mut zlib = vec![0x78, 0x01];
    let count = scanlines.len().div_ceil(65535);
    for (i, chunk) in scanlines.chunks(65535).enumerate() {
        zlib.push(u8::from(i + 1 == count));
        let size = chunk.len() as u16;
        zlib.extend_from_slice(&size.to_le_bytes());
        zlib.extend_from_slice(&(!size).to_le_bytes());
        zlib.extend_from_slice(chunk);
    }
    let (mut a, mut b) = (1_u32, 0_u32);
    for &v in &scanlines {
        a = (a + u32::from(v)) % 65521;
        b = (b + a) % 65521;
    }
    zlib.extend_from_slice(&((b << 16) | a).to_be_bytes());
    let mut bytes = b"\x89PNG\r\n\x1a\n".to_vec();
    let mut chunk = |kind: &[u8; 4], data: &[u8]| {
        bytes.extend_from_slice(&(data.len() as u32).to_be_bytes());
        bytes.extend_from_slice(kind);
        bytes.extend_from_slice(data);
        let mut crc = !0_u32;
        for &v in kind.iter().chain(data) {
            crc ^= u32::from(v);
            for _ in 0..8 {
                crc = (crc >> 1) ^ (0xedb88320 & (0_u32.wrapping_sub(crc & 1)));
            }
        }
        bytes.extend_from_slice(&(!crc).to_be_bytes());
    };
    let mut ihdr = vec![];
    ihdr.extend_from_slice(&width.to_be_bytes());
    ihdr.extend_from_slice(&height.to_be_bytes());
    ihdr.extend_from_slice(&[8, 6, 0, 0, 0]);
    chunk(b"IHDR", &ihdr);
    chunk(b"IDAT", &zlib);
    chunk(b"IEND", &[]);
    std::fs::write(path, bytes).unwrap();
}

fn read_image(
    ctx: &Arc<Device>,
    image: vk::Image,
    extent: [u32; 2],
    record: impl FnOnce(vk::CommandBuffer),
) -> Vec<u8> {
    let output = Buffer::new(ctx.clone(), u64::from(extent[0] * extent[1]) * 4);
    submit(ctx, |cb| unsafe {
        record(cb);
        ctx.device.cmd_pipeline_barrier2(
            cb,
            &vk::DependencyInfo::default().memory_barriers(&[vk::MemoryBarrier2::default()
                .src_stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS)
                .src_access_mask(vk::AccessFlags2::MEMORY_WRITE)
                .dst_stage_mask(vk::PipelineStageFlags2::TRANSFER)
                .dst_access_mask(vk::AccessFlags2::TRANSFER_READ)]),
        );
        ctx.device.cmd_copy_image_to_buffer(
            cb,
            image,
            vk::ImageLayout::GENERAL,
            output.handle,
            &[vk::BufferImageCopy::default()
                .image_subresource(
                    vk::ImageSubresourceLayers::default()
                        .aspect_mask(vk::ImageAspectFlags::COLOR)
                        .layer_count(1),
                )
                .image_extent(vk::Extent3D {
                    width: extent[0],
                    height: extent[1],
                    depth: 1,
                })],
        );
        ctx.device.cmd_pipeline_barrier2(
            cb,
            &vk::DependencyInfo::default().memory_barriers(&[vk::MemoryBarrier2::default()
                .src_stage_mask(vk::PipelineStageFlags2::TRANSFER)
                .src_access_mask(vk::AccessFlags2::TRANSFER_WRITE)
                .dst_stage_mask(vk::PipelineStageFlags2::HOST)
                .dst_access_mask(vk::AccessFlags2::HOST_READ)]),
        );
    });
    output.bytes()
}

#[test]
#[ignore = "GPU proof; run only through placa.sh run"]
fn legacy_gpu_encode_matches_disabled_production_and_cpu_cross_filter() {
    let Some(ctx) = guarded_device(
        "captures::legacy_gpu_encode_matches_disabled_production_and_cpu_cross_filter",
    ) else {
        return;
    };
    let extent = [48, 32];
    let (_, bytes) = fixture(extent, 8);
    let s = settings(extent, 8, false);
    let mut p = Pipeline::new(
        ctx.clone(),
        Plan::new(s, bytes.len() as u64).unwrap(),
        bytes.len() as u64,
    )
    .unwrap();
    unsafe {
        p.prepare(Input::Cpu(&bytes), 42).unwrap();
    }
    let expected = read_image(&ctx, p.encoded().0, extent, |cb| unsafe {
        p.record_video(cb).unwrap();
        p.record_encode(cb).unwrap();
    });
    let legacy = super::legacy::Legacy::new(ctx.clone(), &p, false, 42);
    let actual = read_image(&ctx, legacy.image.handle, extent, |cb| unsafe {
        p.record_video(cb).unwrap();
        legacy.record(cb);
    });
    assert_eq!(
        actual, expected,
        "SDR transfer/quantization must match production byte-for-byte"
    );
    // Read the actual GPU tone output, then independently encode/filter on CPU.
    let linear = Buffer::new(ctx.clone(), u64::from(extent[0] * extent[1]) * 16);
    submit(&ctx, |cb| unsafe {
        ctx.device.cmd_copy_image_to_buffer(
            cb,
            p.linear().0,
            vk::ImageLayout::GENERAL,
            linear.handle,
            &[vk::BufferImageCopy::default()
                .image_subresource(
                    vk::ImageSubresourceLayers::default()
                        .aspect_mask(vk::ImageAspectFlags::COLOR)
                        .layer_count(1),
                )
                .image_extent(vk::Extent3D {
                    width: extent[0],
                    height: extent[1],
                    depth: 1,
                })],
        );
    });
    let rgb: Vec<[f64; 3]> = linear
        .bytes()
        .as_chunks::<16>()
        .0
        .iter()
        .map(|pixel| {
            std::array::from_fn(|c| {
                (f64::from(f32::from_le_bytes(
                    pixel[c * 4..c * 4 + 4].try_into().unwrap(),
                )) / 203.0)
                    .max(0.0)
                    .powf(1.0 / 2.4)
                    .clamp(0.0, 1.0)
            })
        })
        .collect();
    let filtered = rpv_image::noise::deband(
        &rgb,
        extent[0],
        extent[1],
        rpv_image::noise::Deband {
            enabled: true,
            ..Default::default()
        },
    )
    .unwrap();
    let legacy = super::legacy::Legacy::new(ctx.clone(), &p, true, 42);
    let actual = read_image(&ctx, legacy.image.handle, extent, |cb| unsafe {
        p.record_video(cb).unwrap();
        legacy.record(cb);
    });
    for (i, pixel) in actual.as_chunks::<4>().0.iter().enumerate() {
        for c in 0..3 {
            assert!((f64::from(pixel[c]) - (filtered[i][c] * 255.0).round()).abs() <= 1.0);
        }
    }
}

#[test]
#[ignore = "GPU proof; run only through placa.sh run"]
fn real_software_frames_produce_eighteen_shader_crops() {
    let Some(ctx) = guarded_device("captures::real_software_frames_produce_eighteen_shader_crops")
    else {
        return;
    };
    let manifest: Value = serde_json::from_slice(
        &std::fs::read(root().join("target/restauro/capture-manifest.json"))
            .expect("prepare nine selected real scenes before placa.sh run"),
    )
    .unwrap();
    let scenes = manifest.as_array().unwrap();
    assert_eq!(scenes.len(), 9);
    let out = root().join("target/restauro/capturas");
    std::fs::create_dir_all(&out).unwrap();
    let mut index = vec![];
    for scene in scenes {
        let width = scene["width"].as_u64().unwrap() as u32;
        let height = scene["height"].as_u64().unwrap() as u32;
        let depth = scene["depth"].as_u64().unwrap() as u8;
        let seed = scene["pts"].as_u64().unwrap();
        let q = restore::level::Quantizer {
            codec: if scene["codec"] == "H264" {
                restore::level::Codec::H264
            } else {
                restore::level::Codec::Hevc
            },
            step: scene["step"].as_f64().unwrap(),
        };
        let bytes = std::fs::read(root().join(scene["raw"].as_str().unwrap())).unwrap();
        let measured = scene["grain_model"].as_str().map(|path| {
            restore::grain::decode(&std::fs::read(root().join(path)).unwrap()).unwrap()
        });
        let mut outputs = vec![];
        for on in [false, true] {
            let mut s = settings([width, height], depth, on);
            s.clean = on;
            s.chroma_guided = on;
            s.dither = true;
            let ratio = (2560.0 / f64::from(width)).min(1440.0 / f64::from(height));
            s.output = [
                (f64::from(width) * ratio).round() as u32,
                (f64::from(height) * ratio).round() as u32,
            ];
            s.canvas = [2560, 1440];
            s.origin = [(2560 - s.output[0]) / 2, (1440 - s.output[1]) / 2];
            let mut p = Pipeline::new(
                ctx.clone(),
                Plan::new(s, bytes.len() as u64).unwrap(),
                bytes.len() as u64,
            )
            .unwrap();
            unsafe {
                p.prepare_frame(Input::Cpu(&bytes), seed, Some(q), 0.0, false)
                    .unwrap();
            }
            let strength = p.compression_strength();
            assert_eq!(
                strength,
                scene["smoothed_force"].as_f64().unwrap(),
                "native quantizer/smoothing snapshot"
            );
            if scene["slug"] == "the-third-man" {
                assert_eq!(strength, 0.0);
            }
            let effective = measured
                .as_ref()
                .map(|g| restore::grain::missing(g, strength, 1.0));
            unsafe {
                p.set_grain(on, effective.as_ref(), false).unwrap();
            }
            let pixels = if on {
                read_image(&ctx, p.encoded().0, [2560, 1440], |cb| unsafe {
                    p.record_video(cb).unwrap();
                    p.record_encode(cb).unwrap();
                })
            } else {
                let legacy = super::legacy::Legacy::new(ctx.clone(), &p, true, seed);
                read_image(&ctx, legacy.image.handle, [2560, 1440], |cb| unsafe {
                    p.record_video(cb).unwrap();
                    legacy.record(cb);
                })
            };
            let x = scene["crop"][0].as_u64().unwrap() as usize;
            let y = scene["crop"][1].as_u64().unwrap() as usize;
            assert!(x + 640 <= 2560 && y + 360 <= 1440);
            let crop: Vec<_> = (y..y + 360)
                .flat_map(|row| {
                    pixels[(row * 2560 + x) * 4..(row * 2560 + x + 640) * 4]
                        .iter()
                        .copied()
                })
                .collect();
            let suffix = if on { "ligado" } else { "desligado" };
            let name = format!(
                "{}-{}-{suffix}.png",
                scene["slug"].as_str().unwrap(),
                scene["scene"].as_str().unwrap()
            );
            png(&out.join(&name), &crop, 640, 360);
            outputs.push(json!({"file":name,"on":on,"clean_strength":if on{strength}else{0.0},"grain_enabled":on,"grain_effective":if on {effective.as_ref().map(grain_description)} else {None}}));
            // Full output retained for choosing/rechecking the crop; excluded from the 18 PNG folder.
            let full = root().join("target/restauro/full");
            std::fs::create_dir_all(&full).unwrap();
            std::fs::write(
                full.join(format!(
                    "{}-{}-{suffix}.rgba",
                    scene["slug"].as_str().unwrap(),
                    scene["scene"].as_str().unwrap()
                )),
                pixels,
            )
            .unwrap();
        }
        let mut row = scene.clone();
        row["output"] = json!([2560, 1440]);
        row["crop_size"] = json!([640, 360]);
        row["scale"] = json!("1:1 output pixels");
        row["grain_measured"] = json!(measured.as_ref().map(grain_description));
        row["grain_ramp"] = json!(1.0);
        row["versions"] = json!(outputs);
        row["renderer"] = json!(
            "restore_gpu production Vulkan shader; off = frozen legacy SDR image-deband encode pass"
        );
        index.push(row);
    }
    std::fs::write(
        out.join("indice.json"),
        serde_json::to_string_pretty(&index).unwrap() + "\n",
    )
    .unwrap();
    assert_eq!(
        std::fs::read_dir(&out)
            .unwrap()
            .filter(|p| p
                .as_ref()
                .unwrap()
                .path()
                .extension()
                .is_some_and(|e| e == "png"))
            .count(),
        18
    );
    println!(
        "18 shader crops written: 9 exact software-decoded PTS, 640x360 at 1:1 from 2560x1440, legacy off/all on, remux strength=0"
    );
}

/// Off/on pair for the contour cleanup from the engine, for any file and timestamp:
/// `scripts/restauro-captures-prepare.py --contour` writes the manifest read here.
/// Without a manifest the test passes without doing anything, so `placa.sh run` is unaffected.
#[test]
#[ignore = "GPU proof; run only through placa.sh run"]
fn contour_off_on_pair_is_dumped_from_the_engine() {
    let manifest = root().join("target/restauro2/contour/manifest.json");
    if !manifest.exists() {
        println!("no contour manifest; nothing to dump");
        return;
    }
    let Some(ctx) = guarded_device("captures::contour_off_on_pair_is_dumped_from_the_engine")
    else {
        return;
    };
    let scenes: Value = serde_json::from_slice(&std::fs::read(manifest).unwrap()).unwrap();
    let out = root().join("target/restauro2/contour/capturas");
    std::fs::create_dir_all(&out).unwrap();
    for scene in scenes.as_array().unwrap() {
        let width = scene["width"].as_u64().unwrap() as u32;
        let height = scene["height"].as_u64().unwrap() as u32;
        let depth = scene["depth"].as_u64().unwrap() as u8;
        let slug = scene["slug"].as_str().unwrap();
        let bytes = std::fs::read(root().join(scene["raw"].as_str().unwrap())).unwrap();
        let measured = scene["grain_model"].as_str().map(|path| {
            restore::grain::decode(&std::fs::read(root().join(path)).unwrap()).unwrap()
        });
        for on in [false, true] {
            // Everything else equal: only the contour switch differs. No quantizer is
            // given, like a file whose cleanup stays off.
            let mut s = settings([width, height], depth, false);
            s.dering = on;
            s.dither = true;
            let ratio = (2560.0 / f64::from(width)).min(1440.0 / f64::from(height));
            s.output = [
                (f64::from(width) * ratio).round() as u32,
                (f64::from(height) * ratio).round() as u32,
            ];
            s.canvas = [2560, 1440];
            s.origin = [(2560 - s.output[0]) / 2, (1440 - s.output[1]) / 2];
            let mut p = Pipeline::new(
                ctx.clone(),
                Plan::new(s, bytes.len() as u64).unwrap(),
                bytes.len() as u64,
            )
            .unwrap();
            unsafe {
                p.prepare_frame(Input::Cpu(&bytes), 1, None, 0.0, measured.is_some())
                    .unwrap();
                p.set_grain(false, None, false).unwrap();
            }
            assert_eq!(p.compression_strength(), 0.0);
            let pixels = read_image(&ctx, p.encoded().0, [2560, 1440], |cb| unsafe {
                p.record_video(cb).unwrap();
                p.record_encode(cb).unwrap();
            });
            let x = scene["crop"][0].as_u64().unwrap() as usize;
            let y = scene["crop"][1].as_u64().unwrap() as usize;
            assert!(x + 640 <= 2560 && y + 360 <= 1440);
            let crop: Vec<_> = (y..y + 360)
                .flat_map(|row| {
                    pixels[(row * 2560 + x) * 4..(row * 2560 + x + 640) * 4]
                        .iter()
                        .copied()
                })
                .collect();
            let suffix = if on { "ligado" } else { "desligado" };
            png(
                &out.join(format!("{slug}-contorno-{suffix}.png")),
                &crop,
                640,
                360,
            );
            std::fs::write(out.join(format!("{slug}-contorno-{suffix}.rgba")), pixels).unwrap();
        }
    }
}

/// Off/on pair for the noise reducer from the engine, on the same frames as the contour
/// pair and with the contour cleanup on in both: only the noise switch differs.
/// `target/restauro2/denoise/manifest.json` has the same shape as the contour manifest.
/// Without a manifest the test passes without doing anything.
#[test]
#[ignore = "GPU proof; run only through placa.sh run"]
fn denoise_off_on_pair_is_dumped_from_the_engine() {
    let manifest = root().join("target/restauro2/denoise/manifest.json");
    if !manifest.exists() {
        println!("no denoise manifest; nothing to dump");
        return;
    }
    let Some(ctx) = guarded_device("captures::denoise_off_on_pair_is_dumped_from_the_engine")
    else {
        return;
    };
    let scenes: Value = serde_json::from_slice(&std::fs::read(manifest).unwrap()).unwrap();
    let out = root().join("target/restauro2/denoise/capturas");
    std::fs::create_dir_all(&out).unwrap();
    for scene in scenes.as_array().unwrap() {
        let width = scene["width"].as_u64().unwrap() as u32;
        let height = scene["height"].as_u64().unwrap() as u32;
        let depth = scene["depth"].as_u64().unwrap() as u8;
        let slug = scene["slug"].as_str().unwrap();
        let bytes = std::fs::read(root().join(scene["raw"].as_str().unwrap())).unwrap();
        let measured = scene["grain_model"].as_str().map(|path| {
            restore::grain::decode(&std::fs::read(root().join(path)).unwrap()).unwrap()
        });
        for on in [false, true] {
            let mut s = settings([width, height], depth, false);
            s.dering = true;
            s.denoise = on;
            s.dither = true;
            let ratio = (2560.0 / f64::from(width)).min(1440.0 / f64::from(height));
            s.output = [
                (f64::from(width) * ratio).round() as u32,
                (f64::from(height) * ratio).round() as u32,
            ];
            s.canvas = [2560, 1440];
            s.origin = [(2560 - s.output[0]) / 2, (1440 - s.output[1]) / 2];
            let mut p = Pipeline::new(
                ctx.clone(),
                Plan::new(s, bytes.len() as u64).unwrap(),
                bytes.len() as u64,
            )
            .unwrap();
            unsafe {
                p.prepare_frame(Input::Cpu(&bytes), 1, None, 0.0, measured.is_some())
                    .unwrap();
                p.set_grain(false, None, false).unwrap();
            }
            assert_eq!(p.compression_strength(), 0.0);
            let pixels = read_image(&ctx, p.encoded().0, [2560, 1440], |cb| unsafe {
                p.record_video(cb).unwrap();
                p.record_encode(cb).unwrap();
            });
            let x = scene["crop"][0].as_u64().unwrap() as usize;
            let y = scene["crop"][1].as_u64().unwrap() as usize;
            assert!(x + 640 <= 2560 && y + 360 <= 1440);
            let crop: Vec<_> = (y..y + 360)
                .flat_map(|row| {
                    pixels[(row * 2560 + x) * 4..(row * 2560 + x + 640) * 4]
                        .iter()
                        .copied()
                })
                .collect();
            let suffix = if on { "ligado" } else { "desligado" };
            png(
                &out.join(format!("{slug}-chuvisco-{suffix}.png")),
                &crop,
                640,
                360,
            );
            std::fs::write(out.join(format!("{slug}-chuvisco-{suffix}.rgba")), pixels).unwrap();
        }
    }
}

/// Off/on pair for the edge-directed 2x stage from the engine, on the same frames as the
/// contour pair with the contour cleanup on in both: only the edge switch differs.
/// `target/restauro2/edi/manifest.json` has the shape of the contour manifest (slug, width,
/// height, depth, raw, crop). Without a manifest the test passes without doing anything.
#[test]
#[ignore = "GPU proof; run only through placa.sh run"]
fn edge_off_on_pair_is_dumped_from_the_engine() {
    let manifest = root().join("target/restauro2/edi/manifest.json");
    if !manifest.exists() {
        println!("no edge manifest; nothing to dump");
        return;
    }
    let Some(ctx) = guarded_device("captures::edge_off_on_pair_is_dumped_from_the_engine") else {
        return;
    };
    let scenes: Value = serde_json::from_slice(&std::fs::read(manifest).unwrap()).unwrap();
    let out = root().join("target/restauro2/edi/capturas");
    std::fs::create_dir_all(&out).unwrap();
    for scene in scenes.as_array().unwrap() {
        let width = scene["width"].as_u64().unwrap() as u32;
        let height = scene["height"].as_u64().unwrap() as u32;
        let depth = scene["depth"].as_u64().unwrap() as u8;
        let slug = scene["slug"].as_str().unwrap();
        let bytes = std::fs::read(root().join(scene["raw"].as_str().unwrap())).unwrap();
        let mut crops = vec![];
        for on in [false, true] {
            let mut s = settings([width, height], depth, false);
            s.dering = true;
            // Guided chroma on in both, as in the owner's settings: only the edge switch differs.
            s.chroma_guided = true;
            s.edge = on;
            s.dither = true;
            let ratio = (2560.0 / f64::from(width)).min(1440.0 / f64::from(height));
            s.output = [
                (f64::from(width) * ratio).round() as u32,
                (f64::from(height) * ratio).round() as u32,
            ];
            s.canvas = [2560, 1440];
            s.origin = [(2560 - s.output[0]) / 2, (1440 - s.output[1]) / 2];
            let mut p = Pipeline::new(
                ctx.clone(),
                Plan::new(s, bytes.len() as u64).unwrap(),
                bytes.len() as u64,
            )
            .unwrap();
            unsafe {
                p.prepare_frame(Input::Cpu(&bytes), 1, None, 0.0, false)
                    .unwrap();
                p.set_grain(false, None, false).unwrap();
            }
            let pixels = read_image(&ctx, p.encoded().0, [2560, 1440], |cb| unsafe {
                p.record_video(cb).unwrap();
                p.record_encode(cb).unwrap();
            });
            let x = scene["crop"][0].as_u64().unwrap() as usize;
            let y = scene["crop"][1].as_u64().unwrap() as usize;
            assert!(x + 640 <= 2560 && y + 360 <= 1440);
            let crop: Vec<_> = (y..y + 360)
                .flat_map(|row| {
                    pixels[(row * 2560 + x) * 4..(row * 2560 + x + 640) * 4]
                        .iter()
                        .copied()
                })
                .collect();
            let suffix = if on { "ligada" } else { "desligada" };
            png(
                &out.join(format!("{slug}-ampliacao-{suffix}.png")),
                &crop,
                640,
                360,
            );
            crops.push(crop);
        }
        assert_ne!(crops[0], crops[1], "{slug}: the stage changed nothing");
    }
}
