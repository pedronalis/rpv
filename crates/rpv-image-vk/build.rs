fn compile(source: &str, name: &str) {
    let module = naga::front::wgsl::parse_str(source).unwrap();
    let info = naga::valid::Validator::new(
        naga::valid::ValidationFlags::all(),
        naga::valid::Capabilities::all(),
    )
    .validate(&module)
    .unwrap();
    let words = naga::back::spv::write_vec(
        &module,
        &info,
        &Default::default(),
        Some(&naga::back::spv::PipelineOptions {
            shader_stage: naga::ShaderStage::Compute,
            entry_point: "main".into(),
        }),
    )
    .unwrap();
    let bytes: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
    std::fs::write(
        std::path::PathBuf::from(std::env::var_os("OUT_DIR").unwrap()).join(format!("{name}.spv")),
        bytes,
    )
    .unwrap();
}

fn main() {
    println!("cargo:rerun-if-changed=src/kernels.wgsl");
    println!("cargo:rerun-if-changed=src/store.wgsl");
    compile(
        &std::fs::read_to_string("src/kernels.wgsl").unwrap(),
        "kernels",
    );
    let source = std::fs::read_to_string("src/store.wgsl").unwrap();
    for (name, format) in [("store16", "rgba16float"), ("store32", "rgba32float")] {
        compile(&source.replace("FORMAT", format), name);
    }
}
