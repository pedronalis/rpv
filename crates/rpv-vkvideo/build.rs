#[allow(dead_code)]
#[path = "../rpv-image-vk/shader_source.rs"]
mod shader_source;

fn spv_options() -> naga::back::spv::Options<'static> {
    naga::back::spv::Options {
        lang_version: (1, 3),
        force_loop_bounding: false,
        // grain.wgsl initializes every used workgroup element before read.
        zero_initialize_workgroup_memory: naga::back::spv::ZeroInitializeWorkgroupMemoryMode::None,
        ..Default::default()
    }
}

fn compile(source: &str, prefix: &str, entries: &[&str]) {
    let module = naga::front::wgsl::parse_str(source)
        .unwrap_or_else(|e| panic!("{}", e.emit_to_string(source)));
    let info = naga::valid::Validator::new(
        naga::valid::ValidationFlags::all(),
        naga::valid::Capabilities::all(),
    )
    .validate(&module)
    .unwrap_or_else(|e| panic!("{}", e.emit_to_string(source)));
    let options = spv_options();
    for entry in entries {
        let words = naga::back::spv::write_vec(
            &module,
            &info,
            &options,
            Some(&naga::back::spv::PipelineOptions {
                shader_stage: naga::ShaderStage::Compute,
                entry_point: (*entry).into(),
            }),
        )
        .unwrap();
        let words = shader_source::workgroup_layout(&words);
        let bytes: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
        let compressed = miniz_oxide::deflate::compress_to_vec(&bytes, 7);
        std::fs::write(
            std::path::PathBuf::from(std::env::var_os("OUT_DIR").unwrap())
                .join(format!("{prefix}-{entry}.spv.z")),
            compressed,
        )
        .unwrap();
    }
}

fn main() {
    println!("cargo:rerun-if-changed=../rpv-image-vk/shader_source.rs");
    println!("cargo:rerun-if-changed=src/grain.wgsl");
    println!("cargo:rerun-if-changed=src/grain-storage.wgsl");
    println!("cargo:rerun-if-changed=src/camera_est.wgsl");
    let cam_src = std::fs::read_to_string("src/camera_est.wgsl").unwrap();
    compile(
        &cam_src,
        "camera_est",
        &[
            "extract_luma",
            "est_down",
            "pair_stats",
            "est_global",
            "est_pick",
            "est_settle",
            "est_settle_finish",
        ],
    );
    let grain_src = std::fs::read_to_string("src/grain.wgsl").unwrap();
    compile(&grain_src, "grain", &["main"]);
    let start_marker = "// --- grain-math-start ---";
    let end_marker = "// --- grain-math-end ---";
    let math_start = grain_src
        .find(start_marker)
        .expect("missing grain-math-start in grain.wgsl");
    let math_end = grain_src
        .find(end_marker)
        .expect("missing grain-math-end in grain.wgsl");
    let math_core = &grain_src[math_start..math_end + end_marker.len()];
    let storage_tpl = std::fs::read_to_string("src/grain-storage.wgsl")
        .unwrap()
        .replace("GRAIN_MATH_CORE", math_core);
    for (suffix, y_fmt, uv_fmt) in [
        ("storage8", "r8unorm", "rg8unorm"),
        ("storage10", "r16unorm", "rg16unorm"),
    ] {
        let src = storage_tpl
            .replace("OUT_Y_FMT", y_fmt)
            .replace("OUT_UV_FMT", uv_fmt);
        compile(&src, &format!("grain-{suffix}"), &["main_storage"]);
    }
}
