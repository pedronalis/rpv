#[allow(dead_code)]
#[path = "../rpv-image-vk/shader_source.rs"]
mod shader_source;

fn compile(source: &str, prefix: &str, entries: &[&str]) {
    let module = naga::front::wgsl::parse_str(source)
        .unwrap_or_else(|e| panic!("{}", e.emit_to_string(source)));
    let info = naga::valid::Validator::new(
        naga::valid::ValidationFlags::all(),
        naga::valid::Capabilities::all(),
    )
    .validate(&module)
    .unwrap_or_else(|e| panic!("{}", e.emit_to_string(source)));
    for entry in entries {
        let words = naga::back::spv::write_vec(
            &module,
            &info,
            &Default::default(),
            Some(&naga::back::spv::PipelineOptions {
                shader_stage: naga::ShaderStage::Compute,
                entry_point: (*entry).into(),
            }),
        )
        .unwrap();
        let words = shader_source::workgroup_layout(&words);
        std::fs::write(
            std::path::PathBuf::from(std::env::var_os("OUT_DIR").unwrap())
                .join(format!("{prefix}-{entry}.spv")),
            words
                .iter()
                .flat_map(|w| w.to_le_bytes())
                .collect::<Vec<_>>(),
        )
        .unwrap();
    }
}

fn main() {
    println!("cargo:rerun-if-changed=../rpv-image-vk/shader_source.rs");
    println!("cargo:rerun-if-changed=src/motion.wgsl");
    compile(
        &std::fs::read_to_string("src/motion.wgsl").unwrap(),
        "motion",
        &[
            "luma",
            "pair",
            "synth",
            "classify",
            "blend_align",
            "blend_mean_max",
            "blend_luma",
            "blend_chroma",
            "blend",
            "synth_canvas",
            "pair_diff",
            "warp_seed",
            "warp_rows",
            "warp_cols",
            "est_down",
            "est_search",
            "est_global",
            "est_pick",
            "est_settle",
            "est_settle_finish",
            "est_upsample_l2",
            "est_search_coarse",
            "est_search_l0",
            "synth_luma",
            "synth_chroma",
            "synth_canvas_cam",
        ],
    );
    let files = ["src/grain-gaussian.wgsl", "src/grain.wgsl"];
    let source = files
        .iter()
        .map(|file| {
            println!("cargo:rerun-if-changed={file}");
            std::fs::read_to_string(file).unwrap()
        })
        .collect::<Vec<_>>()
        .join("\n");
    let module = naga::front::wgsl::parse_str(&source)
        .unwrap_or_else(|e| panic!("{}", e.emit_to_string(&source)));
    let info = naga::valid::Validator::new(
        naga::valid::ValidationFlags::all(),
        naga::valid::Capabilities::all(),
    )
    .validate(&module)
    .unwrap();
    for entry in ["prepare", "main"] {
        let words = naga::back::spv::write_vec(
            &module,
            &info,
            &Default::default(),
            Some(&naga::back::spv::PipelineOptions {
                shader_stage: naga::ShaderStage::Compute,
                entry_point: entry.into(),
            }),
        )
        .unwrap();
        std::fs::write(
            std::path::PathBuf::from(std::env::var_os("OUT_DIR").unwrap())
                .join(format!("grain-{entry}.spv")),
            words
                .iter()
                .flat_map(|w| w.to_le_bytes())
                .collect::<Vec<_>>(),
        )
        .unwrap();
    }
}
