#![cfg(not(target_os = "windows"))]
use rpv_bridge::BridgeDemuxer;
use rpv_core::Demuxer;

#[test]
fn in_memory_demux_never_overwrites_or_removes_an_existing_temp_path() {
    let collision = std::env::temp_dir().join(format!("rpv-bridge-{}-0.tmp", std::process::id()));
    let sentinel = b"owned by another operation";
    std::fs::write(&collision, sentinel).unwrap();
    let input = std::fs::read(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../rpv/tests/fixtures/audio/fallback.wav"),
    )
    .unwrap();
    let demux = BridgeDemuxer::from_bytes(&input).unwrap();
    let preserved = std::fs::read(&collision).ok();
    let _ = std::fs::remove_file(&collision);
    assert_eq!(
        preserved.as_deref(),
        Some(sentinel.as_slice()),
        "existing temp path was overwritten or unlinked"
    );
    assert_eq!(demux.streams().len(), 1);
}
