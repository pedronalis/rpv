fn main() {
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
