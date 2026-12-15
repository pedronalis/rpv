pub(crate) fn same3(source: &str) -> String {
    let (before, after) = source
        .split_once("// Specialization entry.")
        .expect("missing convolution specialization entry");
    let after = after
        .strip_prefix("\r\n")
        .or_else(|| after.strip_prefix('\n'))
        .expect("missing newline after convolution specialization entry");
    format!(
        "{before}if write_same3_interior(id) {{ return; }}\n{after}\n{}",
        include_str!("shaders/conv_same3.wgsl")
    )
}
