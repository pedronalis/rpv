pub(crate) fn same3(source: &str) -> String {
    let (before, after) = source
        .split_once("// Specialization entry.")
        .expect("missing convolution specialization entry");
    let after = after_marker(after);
    format!(
        "{before}if write_same3_interior(id) {{ return; }}\n{after}\n{}",
        include_str!("shaders/conv_same3.wgsl")
    )
}

pub(crate) fn group1(source: &str) -> String {
    let (before, grouped) = source
        .split_once("// Grouped input load.")
        .expect("missing grouped convolution input");
    let (_, after) = grouped
        .split_once("// Accumulate input lanes.")
        .expect("missing convolution input accumulation");
    let after = after_marker(after);
    format!("{before}let v = vec4<f32>(load(pix, ci));\n{after}")
}

fn after_marker(source: &str) -> &str {
    source
        .strip_prefix("\r\n")
        .or_else(|| source.strip_prefix('\n'))
        .expect("missing newline after convolution specialization marker")
}
