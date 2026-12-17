//! Compiles `src/shaders/*.wgsl` and the generated int8 convolution variants to SPIR-V with naga, normalised
//! as in `rpv-image-vk`. A shader that fails naga's validation fails the build.
#[allow(dead_code)]
#[path = "src/camflow_wgsl.rs"]
mod camflow_wgsl;
#[path = "src/conv_source.rs"]
mod conv_source;
#[allow(dead_code)]
#[path = "src/rife_wgsl.rs"]
mod rife_wgsl;
#[allow(dead_code)]
#[path = "src/sample.rs"]
mod sample;
#[allow(dead_code)]
#[path = "src/sha256.rs"]
mod sha256;
#[allow(dead_code)]
#[path = "../rpv-image-vk/shader_source.rs"]
mod shader_source;
#[allow(dead_code)]
#[path = "src/variant.rs"]
mod variant;

/// The fused block-input stand-ins RIFE 4.26 at full scale needs (`sample.rs`): blocks 0-4 (16, 20, 24, 28 and 8
/// fetches; 32 for block 4 at a scale under 1, timed for comparison), packed and float (for a block whose first
/// convolution reads float input), the final pass with a 2- and a 4-picture guard (900 + pictures) and the colour
/// conversion (0); the 3-fetch warp and blend stays for the first gate's table.
const SAMPLES: [sample::SampleKey; 15] = [
    (16, 4, false, false),
    (20, 7, true, false),
    (24, 7, true, false),
    (28, 7, true, false),
    (8, 7, false, false),
    (902, 1, false, false),
    (904, 1, false, false),
    (0, 1, false, false),
    (16, 4, false, true),
    (20, 7, true, true),
    (24, 7, true, true),
    (28, 7, true, true),
    (8, 7, false, true),
    (32, 7, false, true),
    (3, 1, false, false),
];

const SHADERS: [&str; 11] = [
    "conv",
    "shuffle",
    "unshuffle",
    "elementwise",
    "concat",
    "quant",
    "concatq",
    "bundle",
    "frame_in",
    "frame_out",
    "gate",
];

/// SPIR-V 1.6 is what makes naga emit OpSDot (`dot4I8Packed`) instead of its polyfill.
/// Returns `(compressed_spv, sha256_of_raw_words)`.
fn compile(source: &str, label: &str, version: (u8, u8)) -> (Vec<u8>, [u8; 32]) {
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
            force_loop_bounding: false,
            // The only workgroup memory here is the multi-pixel variants' weight words and input tile, written whole
            // before any read.
            zero_initialize_workgroup_memory:
                naga::back::spv::ZeroInitializeWorkgroupMemoryMode::None,
            ..Default::default()
        },
        Some(&naga::back::spv::PipelineOptions {
            shader_stage: naga::ShaderStage::Compute,
            entry_point: "main".into(),
        }),
    )
    .unwrap_or_else(|e| panic!("{label}: {e:?}"));
    let words = shader_source::workgroup_layout(&words);
    let raw: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
    let hash = sha256::sha256(&raw);
    (miniz_oxide::deflate::compress_to_vec(&raw, 7), hash)
}

fn push_hash(acc: &mut Vec<u8>, tag: &str, hash: &[u8; 32]) {
    acc.extend_from_slice(tag.as_bytes());
    acc.push(0);
    acc.extend_from_slice(hash);
}

fn main() {
    println!("cargo:rerun-if-changed=../rpv-image-vk/shader_source.rs");
    println!("cargo:rerun-if-changed=src/sha256.rs");
    println!("cargo:rerun-if-changed=src/variant.rs");
    println!("cargo:rerun-if-changed=variants.txt");
    let out = std::path::PathBuf::from(std::env::var_os("OUT_DIR").unwrap());
    let mut restore_acc = Vec::new();
    let mut rife_acc = Vec::new();
    for name in SHADERS {
        let path = format!("src/shaders/{name}.wgsl");
        println!("cargo:rerun-if-changed={path}");
        let source = std::fs::read_to_string(&path).unwrap();
        let (spv, hash) = compile(&source, &path, (1, 0));
        if matches!(name, "frame_in" | "frame_out") {
            push_hash(&mut rife_acc, name, &hash);
        } else {
            push_hash(&mut restore_acc, name, &hash);
            push_hash(&mut rife_acc, name, &hash);
        }
        std::fs::write(out.join(format!("nn-{name}.spv.z")), spv).unwrap();
        if name == "conv" {
            println!("cargo:rerun-if-changed=src/shaders/conv_same3.wgsl");
            let specialized = conv_source::same3(&source);
            let single_group = conv_source::group1(&source);
            for (name, code) in [("conv-same3", specialized), ("conv-group1", single_group)] {
                let (spv, hash) = compile(&code, name, (1, 0));
                push_hash(&mut restore_acc, name, &hash);
                std::fs::write(out.join(format!("nn-{name}.spv.z")), spv).unwrap();
            }
        }
    }
    // One variant per base shape and epilogue (the epilogue is decided per convolution by the plan). A line of
    // `variants.txt` is `cin cout k [f] [prelu] [attn] [res] [lrelu] [add] [s2] [x1|x4]`: `f` reads float input; `res` the residual tails; `s2` stride 2;
    // `xN` the split-output form with N output quads per invocation; `pN` N output pixels per invocation; `l` their input tile in workgroup memory; ReLU and no epilogue always exist; `n` marks a line only a model outside a bundle reads (`int8::lines`).
    let mut table =
        String::from("pub(crate) static VARIANTS: &[(crate::variant::Key, &[u8])] = &[\n");
    for line in std::fs::read_to_string("variants.txt").unwrap().lines() {
        let words: Vec<&str> = line.split_whitespace().collect();
        if words.is_empty() {
            continue;
        }
        let v: Vec<u32> = words[..3].iter().map(|x| x.parse().unwrap()).collect();
        let stride = if words.contains(&"s2") { 2 } else { 1 };
        let split = words
            .iter()
            .find_map(|w| w.strip_prefix('x').and_then(|n| n.parse().ok()))
            .unwrap_or(0);
        // `pN`: N output pixels along x per invocation of the original form.
        let px = words
            .iter()
            .find_map(|w| w.strip_prefix('p').and_then(|n| n.parse().ok()))
            .unwrap_or(1);
        // `l`: the multi-pixel form reads its input tile from workgroup memory.
        let tile = words.contains(&"l");
        let mut epis = vec![variant::Epi::None, variant::Epi::Relu];
        if words.contains(&"prelu") {
            epis.push(variant::Epi::Prelu);
        }
        if words.contains(&"attn") {
            epis.push(variant::Epi::Attn);
        }
        if words.contains(&"res") {
            epis.extend([variant::Epi::Res, variant::Epi::ResF]);
        }
        // `lrelu`: the leaky ReLU of a bundle part, and with `res` its residual tail with the int8 skip.
        if words.contains(&"lrelu") {
            epis.push(variant::Epi::Lrelu);
            if words.contains(&"res") {
                epis.push(variant::Epi::ResL);
            }
        }
        // `add`: the sum of a 1x model's output convolution and the model input.
        if words.contains(&"add") {
            epis.push(variant::Epi::Add);
        }
        if words.contains(&"addy") {
            epis.push(variant::Epi::AddY);
        }
        if words.contains(&"shuffle2xadd") {
            epis.push(variant::Epi::Shuffle2xAdd);
        }
        for epi in epis {
            let io_modes: &[(bool, bool)] = match epi {
                variant::Epi::Shuffle2xAdd | variant::Epi::AddY => &[(true, false)],
                _ => &[(true, false), (false, true), (true, true)],
            };
            for &(fout, pout) in io_modes {
                let key = variant::Key {
                    cin: v[0],
                    cout: v[1],
                    k: v[2],
                    fin: words.contains(&"f"),
                    epi,
                    fout,
                    pout,
                    stride,
                    split,
                    px,
                    tile,
                };
                let file = out.join(format!("nn-{}.spv.z", key.name()));
                let (spv, hash) = compile(&variant::wgsl(key), &key.name(), (1, 6));
                push_hash(&mut restore_acc, &key.name(), &hash);
                if !words.contains(&"n") {
                    push_hash(&mut rife_acc, &key.name(), &hash);
                }
                std::fs::write(&file, spv).unwrap();
                table += &format!(
                    "(crate::variant::Key {{ cin: {}, cout: {}, k: {}, fin: {}, epi: crate::variant::Epi::{epi:?}, fout: {fout}, pout: {pout}, stride: {stride}, split: {split}, px: {px}, tile: {tile} }}, include_bytes!({:?})),\n",
                    key.cin,
                    key.cout,
                    key.k,
                    key.fin,
                    file.to_str().unwrap()
                );
            }
        }
    }
    std::fs::write(out.join("nn-variants.rs"), table + "];\n").unwrap();
    println!("cargo:rerun-if-changed=src/sample.rs");
    let mut table =
        String::from("pub(crate) static SAMPLES: &[(crate::sample::SampleKey, &[u8])] = &[\n");
    for key in SAMPLES {
        let (f, q, previous, packed) = key;
        let file = out.join(format!(
            "nn-sample-{f}-{q}-{}{}.spv.z",
            u8::from(previous),
            u8::from(packed)
        ));
        let label = file.to_str().unwrap().to_owned();
        let (spv, hash) = compile(&sample::sample_wgsl(key), &label, (1, 6));
        push_hash(
            &mut rife_acc,
            &format!("sample-{f}-{q}-{}-{}", u8::from(previous), u8::from(packed)),
            &hash,
        );
        std::fs::write(&file, spv).unwrap();
        table += &format!("(({f}, {q}, {previous}, {packed}), include_bytes!({label:?})),\n");
    }
    std::fs::write(out.join("nn-samples.rs"), table + "];\n").unwrap();
    // The RIFE passes between the bundle's files (`rife.rs` includes them by name).
    println!("cargo:rerun-if-changed=src/rife_wgsl.rs");
    for (name, source) in rife_wgsl::passes() {
        let label = format!("nn-rife-{name}.spv.z");
        let spv_ver = if source.contains("pack4xI8") || source.contains("dot4I8Packed") {
            (1, 6)
        } else {
            (1, 0)
        };
        let (spv, hash) = compile(&source, &label, spv_ver);
        push_hash(&mut rife_acc, &label, &hash);
        std::fs::write(out.join(&label), spv).unwrap();
    }
    println!("cargo:rerun-if-changed=src/camflow_wgsl.rs");
    for (name, source) in camflow_wgsl::passes() {
        let label = format!("nn-camflow-{name}.spv.z");
        let spv_ver = if source.contains("pack4xI8") || source.contains("dot4I8Packed") {
            (1, 6)
        } else {
            (1, 0)
        };
        let (spv, hash) = compile(&source, &label, spv_ver);
        push_hash(&mut rife_acc, &label, &hash);
        std::fs::write(out.join(&label), spv).unwrap();
    }
    for file in [
        "camflow-v1.json",
        "cam_head.rpvnn",
        "cam_block0.rpvnn",
        "cam_block1.rpvnn",
        "cam_block2.rpvnn",
        "cam_block3.rpvnn",
    ] {
        let src = format!("../../lab/nn/camflow/bundle/{file}");
        println!("cargo:rerun-if-changed={src}");
        let raw = std::fs::read(&src).unwrap_or_else(|e| panic!("{src}: {e}"));
        let comp = miniz_oxide::deflate::compress_to_vec(&raw, 6);
        std::fs::write(out.join(format!("{file}.z")), comp).unwrap();
    }
    println!("cargo:rerun-if-changed=src/coop_spv.rs");
    let coop_hash = sha256::sha256(&std::fs::read("src/coop_spv.rs").unwrap());
    push_hash(&mut restore_acc, "coop_spv", &coop_hash);
    push_hash(&mut rife_acc, "coop_spv", &coop_hash);
    let restore_digest = sha256::sha256(&restore_acc);
    let rife_digest = sha256::sha256(&rife_acc);
    let mut combined = [0u8; 64];
    combined[..32].copy_from_slice(&restore_digest);
    combined[32..].copy_from_slice(&rife_digest);
    let legacy = u64::from_le_bytes(sha256::sha256(&combined)[..8].try_into().unwrap());
    std::fs::write(
        out.join("nn-digest.rs"),
        format!(
            "/// SHA-256 digest of restoration shaders of this build.\npub const RESTORE_SHADERS_DIGEST: [u8; 32] = {restore_digest:?};\n/// SHA-256 digest of RIFE paired shaders of this build.\npub const RIFE_SHADERS_DIGEST: [u8; 32] = {rife_digest:?};\n/// Legacy combined 64-bit digest.\npub const SHADERS_DIGEST: u64 = {legacy};\n"
        ),
    )
    .unwrap();
}
