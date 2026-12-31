mod shader_source;
fn compile(source: &str, name: &str) {
    compile_one(source, name, false);
    if name.starts_with("production") || name == "kernels" {
        compile_one(
            &shader_source::native_source(source),
            &format!("{name}-fma"),
            true,
        );
    }
}
fn compile_one(source: &str, name: &str, fused: bool) {
    let mut module = naga::front::wgsl::parse_str(source).unwrap();
    let pruned = [
        "production-convert-",
        "production-pass-",
        "production-encode-",
        "production-edge-convert-",
        "production-neural-convert-",
    ]
    .iter()
    .any(|p| name.starts_with(p));
    if pruned {
        shader_source::without_dead_branches(&mut module);
    }
    // Only a pruned stage may be left without the precise helpers (its live pass calls none).
    let wide = module
        .functions
        .iter()
        .any(|(_, f)| f.name.as_deref().is_some_and(|n| n.starts_with("wide_")));
    let precise = name.starts_with("production") || name.starts_with("kernels");
    assert!(
        wide || pruned || !precise,
        "{name} lost its precise helpers"
    );
    let info = naga::valid::Validator::new(
        naga::valid::ValidationFlags::all(),
        naga::valid::Capabilities::all(),
    )
    .validate(&module)
    .unwrap();
    let words = naga::back::spv::write_vec(
        &module,
        &info,
        &naga::back::spv::Options {
            lang_version: (1, 3),
            flags: naga::back::spv::Options::default().flags | naga::back::spv::WriterFlags::DEBUG,
            bounds_check_policies: naga::proc::BoundsCheckPolicies {
                index: naga::proc::BoundsCheckPolicy::Unchecked,
                buffer: naga::proc::BoundsCheckPolicy::Unchecked,
                image_load: naga::proc::BoundsCheckPolicy::Unchecked,
                binding_array: naga::proc::BoundsCheckPolicy::Unchecked,
            },
            zero_initialize_workgroup_memory:
                naga::back::spv::ZeroInitializeWorkgroupMemoryMode::None,
            force_loop_bounding: false,
            ..Default::default()
        },
        Some(&naga::back::spv::PipelineOptions {
            shader_stage: naga::ShaderStage::Compute,
            entry_point: "main".into(),
        }),
    )
    .unwrap();
    let words = shader_source::workgroup_layout(&words);
    let words = if precise && wide {
        shader_source::precise_pairs(&words)
    } else {
        words
    };
    let words = if fused {
        shader_source::native_fma(&words)
    } else {
        words
    };
    let words = shader_source::strip_debug_info(&words);
    let bytes: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
    let out_dir = std::path::PathBuf::from(std::env::var_os("OUT_DIR").unwrap());
    if name.starts_with("production-legacy-restore-oracle") {
        std::fs::write(out_dir.join(format!("{name}.spv")), bytes).unwrap();
    } else {
        let compressed = miniz_oxide::deflate::compress_to_vec(&bytes, 7);
        std::fs::write(out_dir.join(format!("{name}.spv.z")), compressed).unwrap();
    }
}

fn main() {
    println!("cargo:rerun-if-changed=tests/restore/legacy.wgsl");
    compile(
        &shader_source::specialized(
            &shader_source::production(
                &std::fs::read_to_string("src/kernels.wgsl").unwrap(),
                include_str!("tests/restore/legacy.wgsl"),
            ),
            4,
            1,
        )
        .replace("FORMAT", "rgba8unorm"),
        "production-legacy-restore-oracle",
    );
    println!("cargo:rerun-if-changed=src/kernels.wgsl");
    println!("cargo:rerun-if-changed=src/store.wgsl");
    compile(
        &std::fs::read_to_string("src/kernels.wgsl").unwrap(),
        "kernels",
    );
    println!("cargo:rerun-if-changed=src/production.wgsl");
    println!("cargo:rerun-if-changed=src/scale_tile.wgsl");
    println!("cargo:rerun-if-changed=shader_source.rs");
    println!("cargo:rerun-if-changed=../rpv-vkvideo/src/grain.wgsl");
    let kernels = std::fs::read_to_string("src/kernels.wgsl").unwrap();
    let production = shader_source::production(
        &kernels,
        &std::fs::read_to_string("src/production.wgsl").unwrap(),
    );
    for (name, format) in [
        ("production32", "rgba32float"),
        ("production8", "rgba8unorm"),
        ("production16", "rgba16unorm"),
    ] {
        compile(&production.replace("FORMAT", format), name);
    }
    for transfer in [1, 4, 5, 6, 8, 13, 14, 15, 16, 18] {
        let source =
            shader_source::specialized(&production, 0, transfer).replace("FORMAT", "rgba32float");
        let encode_source =
            shader_source::specialized(&production, 22, transfer).replace("FORMAT", "rgba8unorm");
        for (name, guided) in [("plain", false), ("guided", true)] {
            compile(
                &shader_source::with_guided_chroma(&source, guided),
                &format!("production-convert-{name}-{transfer}"),
            );
            compile(
                &shader_source::with_guided_chroma(&encode_source, guided),
                &format!("production-convert-encode-{name}-{transfer}"),
            );
        }
    }
    compile(
        &shader_source::specialized_pass1_sep(&production).replace("FORMAT", "rgba32float"),
        "production-pass-1",
    );
    compile(
        &shader_source::specialized_pass1_polar(&production).replace("FORMAT", "rgba32float"),
        "production-pass-1-polar",
    );
    compile(
        &shader_source::specialized_pass1_polar_encode(&production).replace("FORMAT", "rgba8unorm"),
        "production-pass-1-polar-encode",
    );
    compile(
        &shader_source::specialized_pass2(&production).replace("FORMAT", "rgba32float"),
        "production-pass-2",
    );
    compile(
        &shader_source::specialized_pass2_encode(&production).replace("FORMAT", "rgba8unorm"),
        "production-pass-2-encode",
    );
    compile(
        &shader_source::specialized(&production, 26, 1).replace("FORMAT", "rgba8unorm"),
        "production-pass-3-encode",
    );
    for mode in [3, 5, 6, 7, 8, 9, 10] {
        compile(
            &shader_source::specialized(&production, mode, 1).replace("FORMAT", "rgba32float"),
            &format!("production-pass-{mode}"),
        );
    }
    println!("cargo:rerun-if-changed=src/deblock.wgsl");
    let deblock = shader_source::with_deblock(&production);
    compile(
        &shader_source::specialized(&deblock, 20, 1).replace("FORMAT", "rgba32float"),
        "production-pass-20",
    );
    println!("cargo:rerun-if-changed=src/denoise.wgsl");
    let denoise = shader_source::with_denoise(&production);
    for mode in [11, 12, 17] {
        compile(
            &shader_source::specialized(&denoise, mode, 1).replace("FORMAT", "rgba32float"),
            &format!("production-pass-{mode}"),
        );
    }
    println!("cargo:rerun-if-changed=src/edge.wgsl");
    let edge = shader_source::with_edge(&production);
    compile(
        &shader_source::specialized(&edge, 13, 1).replace("FORMAT", "rgba32float"),
        "production-pass-13",
    );
    // The edge stage serves SDR only.
    for transfer in [1, 4, 5, 6, 8, 13, 14, 15] {
        compile(
            &shader_source::specialized(&edge, 14, transfer).replace("FORMAT", "rgba32float"),
            &format!("production-edge-convert-{transfer}"),
        );
    }
    println!("cargo:rerun-if-changed=src/neural.wgsl");
    let neural = shader_source::with_neural(&production);
    compile(
        &shader_source::specialized_neural_pre(&neural).replace("FORMAT", "rgba32float"),
        "production-pass-15",
    );
    compile(
        &shader_source::specialized(&neural, 16, 1).replace("FORMAT", "rgba32float"),
        "production-pass-16",
    );
    println!("cargo:rerun-if-changed=src/neural_upscale.wgsl");
    let upscale = shader_source::with_neural_upscale(&shader_source::with_neural(&edge));
    for transfer in [1, 4, 5, 6, 8, 13, 14, 15] {
        compile(
            &shader_source::specialized(&upscale, 14, transfer).replace("FORMAT", "rgba32float"),
            &format!("production-neural-convert-{transfer}"),
        );
        compile(
            &shader_source::specialized(&upscale, 21, transfer).replace("FORMAT", "rgba32float"),
            &format!("production-neural-convert-scale-h-{transfer}"),
        );
    }
    for (depth, format) in [(8, "rgba8unorm"), (16, "rgba16unorm")] {
        for transfer in [1, 4, 5, 6, 8, 13, 14, 15] {
            compile(
                &shader_source::specialized(&upscale, 19, transfer).replace("FORMAT", format),
                &format!("production-neural-convert-encode-{depth}-{transfer}"),
            );
        }
    }
    for (depth, format) in [(8, "rgba8unorm"), (16, "rgba16unorm")] {
        compile(
            &shader_source::specialized(&production, 4, 1).replace("FORMAT", format),
            &format!("production-encode-{depth}"),
        );
        compile(
            &shader_source::specialized(&production, 29, 1).replace("FORMAT", format),
            &format!("production-encode-steady-{depth}"),
        );
    }
    compile(
        &shader_source::specialized(&production, 28, 1).replace("FORMAT", "rgba32float"),
        "production-pass-28",
    );
    let source = std::fs::read_to_string("src/store.wgsl").unwrap();
    for (name, format) in [("store16", "rgba16float"), ("store32", "rgba32float")] {
        compile(&source.replace("FORMAT", format), name);
    }
}
