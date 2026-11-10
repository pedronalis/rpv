//! Opt-in: set `RPV_AVI_GOOFY` to the truncated DIV3 "Goofy" sample
//! (samples.ffmpeg.org archive/video/msmpeg4, sha256 in the fix commit message).
use rpv_avi::AviDemuxer;
use rpv_core::Demuxer;

#[test]
fn truncated_goofy_sample_reaches_end_of_file() {
    let Some(path) = std::env::var_os("RPV_AVI_GOOFY") else {
        eprintln!("RPV_AVI_GOOFY not set; skipping");
        return;
    };
    let mut demux = AviDemuxer::open(std::path::Path::new(&path)).unwrap();
    let mut packets = 0u64;
    while demux.read_packet().unwrap().is_some() {
        packets += 1;
        assert!(packets < 1_000_000, "never reached end of file");
    }
    assert!(packets > 0);
}
