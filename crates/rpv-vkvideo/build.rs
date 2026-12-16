#[allow(dead_code)]
#[path = "../rpv-image-vk/shader_source.rs"]
mod shader_source;

fn spv_options() -> naga::back::spv::Options<'static> {
    naga::back::spv::Options {
        lang_version: (1, 3),
        force_loop_bounding: false,
        // Both motion.wgsl and grain.wgsl initialize every used workgroup element before read.
        zero_initialize_workgroup_memory: naga::back::spv::ZeroInitializeWorkgroupMemoryMode::None,
        ..Default::default()
    }
}

fn find_matching_delim(s: &str, open_idx: usize, open: u8, close: u8) -> usize {
    let bytes = s.as_bytes();
    let mut depth = 0usize;
    for (i, &b) in bytes.iter().enumerate().skip(open_idx) {
        if b == open {
            depth += 1;
        } else if b == close {
            depth -= 1;
            if depth == 0 {
                return i;
            }
        }
    }
    panic!("unmatched delimiter starting at {open_idx}");
}

fn rewrite_atomic_calls(source: &mut String, op: &str, targets: &[&str]) {
    let prefix = format!("{op}(&");
    let mut out = String::with_capacity(source.len());
    let mut pos = 0usize;
    while let Some(rel) = source[pos..].find(&prefix) {
        let start = pos + rel;
        let after_amp = start + prefix.len();
        let matched = targets.iter().find(|name| {
            source[after_amp..].starts_with(**name)
                && source.as_bytes().get(after_amp + name.len()) == Some(&b'[')
        });
        let Some(name) = matched else {
            out.push_str(&source[pos..after_amp]);
            pos = after_amp;
            continue;
        };
        let lbrack = after_amp + name.len();
        let rbrack = find_matching_delim(source, lbrack, b'[', b']');
        let rparen = find_matching_delim(source, start + op.len(), b'(', b')');
        out.push_str(&source[pos..start]);
        let idx = &source[lbrack + 1..rbrack];
        if op == "atomicLoad" {
            out.push_str(&format!("({name}[{idx}])"));
        } else {
            let after_idx = &source[rbrack + 1..rparen];
            let comma = after_idx.find(',').expect("atomic op expects comma");
            let rhs = after_idx[comma + 1..].trim();
            let assign = match op {
                "atomicStore" => "=",
                "atomicAdd" => "+=",
                "atomicOr" => "|=",
                _ => unreachable!(),
            };
            out.push_str(&format!("{name}[{idx}] {assign} {rhs}"));
        }
        pos = rparen + 1;
    }
    out.push_str(&source[pos..]);
    *source = out;
}

/// Remove `atomic<u32>` qualifiers from read-only / disjoint storage buffers for entry points
/// that never perform inter-thread atomics on them.
fn deatomize_bindings(source: &str, targets: &[&str]) -> String {
    let mut out = source.to_string();
    for name in targets {
        out = out
            .replace(
                &format!("var<storage, read_write> {name}: array<atomic<u32>>"),
                &format!("var<storage, read_write> {name}: array<u32>"),
            )
            .replace(
                &format!("var<storage, read_write> {name}: array<atomic<u32>,"),
                &format!("var<storage, read_write> {name}: array<u32,"),
            );
    }
    rewrite_atomic_calls(&mut out, "atomicLoad", targets);
    rewrite_atomic_calls(&mut out, "atomicStore", targets);
    rewrite_atomic_calls(&mut out, "atomicAdd", targets);
    rewrite_atomic_calls(&mut out, "atomicOr", targets);
    out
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
    let motion_src = std::fs::read_to_string("src/motion.wgsl").unwrap();
    compile(
        &motion_src,
        "motion",
        &[
            "luma",
            "pair",
            "classify",
            "pair_diff",
            "est_down",
            "est_global",
            "est_settle",
            "est_settle_finish",
            "luma_exact_diff",
            "dup_gate",
            "dup_gate_l2",
            "classify_gate",
            "pair_peak",
        ],
    );
    let motion_non_atomic = deatomize_bindings(&motion_src, &["out", "evidence", "hold"]);
    compile(
        &motion_non_atomic,
        "motion",
        &[
            "synth",
            "blend_align",
            "blend_mean_max",
            "blend_luma",
            "blend_chroma",
            "blend",
            "synth_canvas",
            "warp_seed",
            "camflow_zone",
            "warp_rows",
            "warp_cols",
            "est_search",
            "est_pick",
            "est_upsample_l2",
            "est_search_coarse",
            "est_search_l0",
            "synth_luma",
            "synth_chroma",
            "synth_canvas_cam",
            "synth_canvas_cam_f16",
            "blend_mean_max_luma",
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
    let grain_options = spv_options();
    for entry in ["prepare", "main"] {
        let words = naga::back::spv::write_vec(
            &module,
            &info,
            &grain_options,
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
