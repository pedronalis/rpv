fn main() {
    for (file, stage, entry, name) in [
        (
            "subtitle",
            naga::ShaderStage::Vertex,
            "vertex",
            "subtitle-vertex",
        ),
        (
            "subtitle",
            naga::ShaderStage::Fragment,
            "fragment",
            "subtitle-fragment",
        ),
        ("video", naga::ShaderStage::Compute, "main", "video"),
        (
            "video",
            naga::ShaderStage::Compute,
            "scaled",
            "video-scaled",
        ),
        ("osd", naga::ShaderStage::Vertex, "vertex", "osd-vertex"),
        (
            "osd",
            naga::ShaderStage::Fragment,
            "fragment",
            "osd-fragment",
        ),
    ] {
        println!("cargo:rerun-if-changed=src/{file}.wgsl");
        let source = std::fs::read_to_string(format!("src/{file}.wgsl")).unwrap();
        for linear in [false, true] {
            if linear && file == "video" {
                continue;
            }
            let source = if linear {
                source.replace("const LINEAR:bool=false;", "const LINEAR:bool=true;")
            } else {
                source.clone()
            };
            let name = if linear {
                format!("{name}-linear")
            } else {
                name.to_owned()
            };
            let module = naga::front::wgsl::parse_str(&source).unwrap();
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
                    shader_stage: stage,
                    entry_point: entry.into(),
                }),
            )
            .unwrap();
            let bytes: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
            std::fs::write(
                std::path::PathBuf::from(std::env::var_os("OUT_DIR").unwrap())
                    .join(format!("{name}.spv")),
                bytes,
            )
            .unwrap();
        }
    }
}
