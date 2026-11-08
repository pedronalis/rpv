#[test]
fn unguarded_probe_exits_before_loading_vulkan() {
    let result = std::process::Command::new(env!("CARGO_BIN_EXE_rpv-image-probe"))
        .env_remove("RPV_IMAGE_LEASE")
        .env_remove("RPV_IMAGE_NONCE")
        .env_remove("RPV_IMAGE_LOCK_FD")
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(75));
    assert!(result.stdout.is_empty());
    assert!(String::from_utf8(result.stderr).unwrap().contains("Guard"));
}
#[test]
fn unguarded_compute_exits_before_loading_vulkan() {
    let result = std::process::Command::new(env!("CARGO_BIN_EXE_rpv-image-check"))
        .args(["croma-scale", "--output", "/this/must/not/be/created.json"])
        .env_remove("RPV_IMAGE_LEASE")
        .env_remove("RPV_IMAGE_NONCE")
        .env_remove("RPV_IMAGE_LOCK_FD")
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(75));
    assert!(result.stdout.is_empty());
    assert!(String::from_utf8(result.stderr).unwrap().contains("Guard"));
}
