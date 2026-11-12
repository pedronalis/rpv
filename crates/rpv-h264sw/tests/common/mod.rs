use std::path::{Path, PathBuf};

pub fn h264_paths() -> Vec<PathBuf> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    std::fs::read_to_string(root.join("scripts/conformance.sha256"))
        .unwrap()
        .lines()
        .filter_map(|line| line.split_once("  ").map(|(_, p)| p))
        .filter(|p| {
            (p.starts_with("test-data/conformance/h264/")
                || p.starts_with("test-data/fate-samples/h264/"))
                && !p.ends_with("/md5sum")
        })
        .map(|p| root.join(p))
        .collect()
}
