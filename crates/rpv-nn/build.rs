//! Compiles `src/shaders/*.wgsl` and the generated int8 convolution variants to SPIR-V with naga, normalised
//! as in `rpv-image-vk`. A shader that fails naga's validation fails the build.
use std::hash::{DefaultHasher, Hash, Hasher};

#[allow(dead_code)]
#[path = "../rpv-image-vk/shader_source.rs"]
mod shader_source;
#[allow(dead_code)]
#[path = "src/variant.rs"]
mod variant;
#[allow(dead_code)]
#[path = "src/sample.rs"]
mod sample;
#[allow(dead_code)]
#[path = "src/rife_wgsl.rs"]
mod rife_wgsl;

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

const SHADERS: [&str; 10] = [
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
];

/// SPIR-V 1.6 is what makes naga emit OpSDot (`dot4I8Packed`) instead of its polyfill.
/// What is compiled is added to `digest`.
fn compile(source: &str, label: &str, version: (u8, u8), digest: &mut DefaultHasher) -> Vec<u8> {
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
            zero_initialize_workgroup_memory: naga::back::spv::ZeroInitializeWorkgroupMemoryMode::None,
            ..Default::default()
        },
        Some(&naga::back::spv::PipelineOptions {
            shader_stage: naga::ShaderStage::Compute,
            entry_point: "main".into(),
        }),
    )
    .unwrap_or_else(|e| panic!("{label}: {e:?}"));
    let words = shader_source::workgroup_layout(&words);
    words.hash(digest);
    let raw: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
    miniz_oxide::deflate::compress_to_vec(&raw, 7)
}

fn main() {
    println!("cargo:rerun-if-changed=../rpv-image-vk/shader_source.rs");
    println!("cargo:rerun-if-changed=src/variant.rs");
    println!("cargo:rerun-if-changed=variants.txt");
    let out = std::path::PathBuf::from(std::env::var_os("OUT_DIR").unwrap());
    let mut digest = DefaultHasher::new();
    for name in SHADERS {
        let path = format!("src/shaders/{name}.wgsl");
        println!("cargo:rerun-if-changed={path}");
        let source = std::fs::read_to_string(&path).unwrap();
        std::fs::write(
            out.join(format!("nn-{name}.spv.z")),
            compile(&source, &path, (1, 0), &mut digest),
        )
        .unwrap();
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
        for epi in epis {
            for (fout, pout) in [(true, false), (false, true), (true, true)] {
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
                std::fs::write(&file, compile(&variant::wgsl(key), &key.name(), (1, 6), &mut digest)).unwrap();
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
    let mut table = String::from("pub(crate) static SAMPLES: &[(crate::sample::SampleKey, &[u8])] = &[\n");
    for key in SAMPLES {
        let (f, q, previous, packed) = key;
        let file = out.join(format!("nn-sample-{f}-{q}-{}{}.spv.z", u8::from(previous), u8::from(packed)));
        let label = file.to_str().unwrap().to_owned();
        std::fs::write(&file, compile(&sample::sample_wgsl(key), &label, (1, 6), &mut digest)).unwrap();
        table += &format!("(({f}, {q}, {previous}, {packed}), include_bytes!({label:?})),\n");
    }
    std::fs::write(out.join("nn-samples.rs"), table + "];\n").unwrap();
    // The RIFE passes between the bundle's files (`rife.rs` includes them by name).
    println!("cargo:rerun-if-changed=src/rife_wgsl.rs");
    for (name, source) in rife_wgsl::passes() {
        let label = format!("nn-rife-{name}.spv.z");
        std::fs::write(out.join(&label), compile(&source, &label, (1, 0), &mut digest)).unwrap();
    }
    println!("cargo:rerun-if-changed=src/coop_spv.rs");
    std::fs::read("src/coop_spv.rs").unwrap().hash(&mut digest);
    std::fs::write(
        out.join("nn-digest.rs"),
        format!(
            "/// Digest of every shader of this build.\npub const SHADERS_DIGEST: u64 = {};\n",
            digest.finish()
        ),
    )
    .unwrap();
}
