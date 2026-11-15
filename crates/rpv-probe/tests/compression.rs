use std::process::Command;

#[test]
fn native_probe_reports_every_display_picture_for_all_four_codecs() {
    for (name, codec) in [
        ("h264.mp4", "H264"),
        ("hevc.mkv", "Hevc"),
        ("av1.mkv", "Av1"),
        ("mp4-vp9.mp4", "Vp9"),
    ] {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../test-data")
            .join(name);
        let output = Command::new(env!("CARGO_BIN_EXE_rpv-compression-probe"))
            .arg(path)
            .args(["1", "10000"])
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let text = String::from_utf8(output.stdout).unwrap();
        let rows: Vec<_> = text
            .lines()
            .skip(1)
            .map(|line| line.split(',').collect::<Vec<_>>())
            .collect();
        assert_eq!(rows.len(), 48, "{name}");
        for row in rows {
            assert_eq!(row[3], codec);
            assert!(row[4].parse::<f64>().unwrap() > 0.0);
            assert!((0.0..=1.0).contains(&row[7].parse::<f64>().unwrap()));
        }
    }
}

#[test]
fn sample_bounds_are_validated_before_opening_the_library() {
    let output = Command::new(env!("CARGO_BIN_EXE_rpv-compression-probe"))
        .args(["unused", "0", "24"])
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("sample bounds"));
}
