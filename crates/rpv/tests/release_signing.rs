#![cfg(unix)]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::Command;

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf()
}

#[test]
fn release_checksums_script_sign_roundtrip_verifies_with_ed25519() {
    if Command::new("openssl").arg("version").output().is_err() {
        return;
    }
    let dir = std::env::temp_dir().join(format!("rpv-sign-script-test-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();

    let key = dir.join("ephemeral.pem");
    assert!(
        Command::new("openssl")
            .args(["genpkey", "-algorithm", "ED25519", "-out"])
            .arg(&key)
            .output()
            .unwrap()
            .status
            .success()
    );
    fs::set_permissions(&key, fs::Permissions::from_mode(0o600)).unwrap();

    let pub_der = Command::new("openssl")
        .args(["pkey", "-in"])
        .arg(&key)
        .args(["-pubout", "-outform", "DER"])
        .output()
        .unwrap();
    assert!(pub_der.status.success());
    assert_eq!(pub_der.stdout.len(), 44);
    let pubkey: [u8; 32] = pub_der.stdout[12..44].try_into().unwrap();

    let artifact = dir.join("rpv-x86_64.AppImage");
    fs::write(&artifact, b"dummy appimage payload for signing test").unwrap();
    let sums_path = dir.join("SHA256SUMS.txt");

    let script = repo_root().join("scripts/release-checksums.sh");
    let out = Command::new(&script)
        .env("RPV_SIGNING_ALLOW_UNPINNED", "1")
        .args(["--sign", "--key"])
        .arg(&key)
        .arg(&sums_path)
        .arg(&artifact)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "release-checksums.sh failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    let sums = fs::read(&sums_path).unwrap();
    let sig = fs::read(dir.join("SHA256SUMS.txt.sig")).unwrap();
    assert_eq!(sig.len(), 64);

    let verified = rpv::update::verify_signed_checksums(&pubkey, &sums, &sig).unwrap();
    let expected_sha = rpv::update::sha256_file(&artifact).unwrap();
    assert_eq!(
        rpv::update::parse_sha256sums(&verified, "rpv-x86_64.AppImage").as_deref(),
        Some(expected_sha.as_str())
    );
    assert!(
        rpv::update::verify_signed_checksums(&rpv::update::RELEASE_SIGNING_PUBKEY, &sums, &sig)
            .is_err()
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn pinned_release_key_roundtrip_when_requested() {
    if std::env::var("RPV_VERIFY_REAL_SIGNING_KEY").as_deref() != Ok("1") {
        return;
    }
    let dir = std::env::temp_dir().join(format!("rpv-real-sign-test-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();

    let artifact = dir.join("rpv-setup.exe");
    fs::write(&artifact, b"dummy release artifact").unwrap();
    let sums_path = dir.join("SHA256SUMS.txt");

    let script = repo_root().join("scripts/release-checksums.sh");
    let out = Command::new(&script)
        .arg("--sign")
        .arg(&sums_path)
        .arg(&artifact)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "release-checksums.sh --sign with real key failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    let sums = fs::read(&sums_path).unwrap();
    let sig = fs::read(dir.join("SHA256SUMS.txt.sig")).unwrap();
    assert_eq!(sig.len(), 64);

    let verified =
        rpv::update::verify_signed_checksums(&rpv::update::RELEASE_SIGNING_PUBKEY, &sums, &sig)
            .unwrap();
    let expected_sha = rpv::update::sha256_file(&artifact).unwrap();
    assert_eq!(
        rpv::update::parse_sha256sums(&verified, "rpv-setup.exe").as_deref(),
        Some(expected_sha.as_str())
    );

    let _ = fs::remove_dir_all(&dir);
}
