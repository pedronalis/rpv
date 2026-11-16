//! Compiles `src/shaders/*.wgsl` and the generated int8 convolution variants to SPIR-V with naga, normalised
//! as in `rpv-image-vk`. A shader that fails naga's validation fails the build.
#[allow(dead_code)]
#[path = "../rpv-image-vk/shader_source.rs"]
mod shader_source;
#[allow(dead_code)]
#[path = "src/variant.rs"]
mod variant;

const SHADERS: [&str; 6] = [
    "conv",
    "shuffle",
    "unshuffle",
    "elementwise",
    "concat",
    "quant",
];

/// SPIR-V 1.6 is what makes naga emit OpSDot (`dot4I8Packed`) instead of its polyfill.
fn compile(source: &str, label: &str, version: (u8, u8)) -> Vec<u8> {
    let module = naga::front::wgsl::parse_str(source)
        .unwrap_or_else(|e| panic!("{label}: {}", e.emit_to_string(source)));
    let info = naga::valid::Validator::new(
        naga::valid::ValidationFlags::all(),
        naga::valid::Capabilities::all(),
    )
    .validate(&module)
    .unwrap_or_else(|e| panic!("{label}: {e:?}"));
    let words = naga::back::spv::write_vec(
        &module,
        &info,
        &naga::back::spv::Options {
            lang_version: version,
            flags: naga::back::spv::Options::default().flags | naga::back::spv::WriterFlags::DEBUG,
            force_loop_bounding: false,
            ..Default::default()
        },
        Some(&naga::back::spv::PipelineOptions {
            shader_stage: naga::ShaderStage::Compute,
            entry_point: "main".into(),
        }),
    )
    .unwrap_or_else(|e| panic!("{label}: {e:?}"));
    shader_source::workgroup_layout(&words)
        .iter()
        .flat_map(|w| w.to_le_bytes())
        .collect()
}

fn main() {
    println!("cargo:rerun-if-changed=../rpv-image-vk/shader_source.rs");
    println!("cargo:rerun-if-changed=src/variant.rs");
    println!("cargo:rerun-if-changed=variants.txt");
    let out = std::path::PathBuf::from(std::env::var_os("OUT_DIR").unwrap());
    for name in SHADERS {
        let path = format!("src/shaders/{name}.wgsl");
        println!("cargo:rerun-if-changed={path}");
        let source = std::fs::read_to_string(&path).unwrap();
        std::fs::write(
            out.join(format!("nn-{name}.spv")),
            compile(&source, &path, (1, 0)),
        )
        .unwrap();
    }
    // One variant per base shape and epilogue (the epilogue is decided per convolution by the plan).
    let mut table =
        String::from("pub(crate) static VARIANTS: &[(crate::variant::Key, &[u8])] = &[\n");
    for line in std::fs::read_to_string("variants.txt").unwrap().lines() {
        let v: Vec<u32> = line
            .split_whitespace()
            .map(|x| x.parse().unwrap())
            .collect();
        if v.is_empty() {
            continue;
        }
        for (relu, fout, pout) in [
            (false, true, false),
            (true, true, false),
            (false, false, true),
            (true, false, true),
            (false, true, true),
            (true, true, true),
        ] {
            let key = variant::Key {
                cin: v[0],
                cout: v[1],
                k: v[2],
                relu,
                fout,
                pout,
            };
            let file = out.join(format!("nn-{}.spv", key.name()));
            std::fs::write(&file, compile(&variant::wgsl(key), &key.name(), (1, 6))).unwrap();
            table += &format!(
                "(crate::variant::Key {{ cin: {}, cout: {}, k: {}, relu: {relu}, fout: {fout}, pout: {pout} }}, include_bytes!({:?})),\n",
                key.cin,
                key.cout,
                key.k,
                file.to_str().unwrap()
            );
        }
    }
    std::fs::write(out.join("nn-variants.rs"), table + "];\n").unwrap();
}
