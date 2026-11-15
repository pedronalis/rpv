//! Compiles `src/shaders/*.wgsl` to SPIR-V with naga, normalised as in `rpv-image-vk`.
#[allow(dead_code)]
#[path = "../rpv-image-vk/shader_source.rs"]
mod shader_source;

const SHADERS: [&str; 5] = ["conv", "shuffle", "unshuffle", "elementwise", "concat"];

fn main() {
    println!("cargo:rerun-if-changed=../rpv-image-vk/shader_source.rs");
    for name in SHADERS {
        let path = format!("src/shaders/{name}.wgsl");
        println!("cargo:rerun-if-changed={path}");
        let module = naga::front::wgsl::parse_str(&std::fs::read_to_string(&path).unwrap())
            .unwrap_or_else(|e| panic!("{path}: {}", e.emit_to_string("")));
        let info = naga::valid::Validator::new(
            naga::valid::ValidationFlags::all(),
            naga::valid::Capabilities::all(),
        )
        .validate(&module)
        .unwrap_or_else(|e| panic!("{path}: {e:?}"));
        let words = naga::back::spv::write_vec(
            &module,
            &info,
            &naga::back::spv::Options {
                flags: naga::back::spv::Options::default().flags
                    | naga::back::spv::WriterFlags::DEBUG,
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
        let bytes: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
        let out = std::path::PathBuf::from(std::env::var_os("OUT_DIR").unwrap())
            .join(format!("nn-{name}.spv"));
        std::fs::write(out, bytes).unwrap();
    }
}
