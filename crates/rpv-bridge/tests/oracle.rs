use rpv_bridge::{BridgeDemuxer, BridgeVideoDecoder, md5};
use rpv_core::{Demuxer, StreamKind, VideoDecoder};
use std::{path::Path, process::Command};

// Losing delayed frames or copying row padding must break this oracle.
#[test]
fn every_decoded_frame_matches_ffmpeg() {
    for name in ["h264", "hevc", "av1"] {
        let path =
            Path::new(env!("CARGO_MANIFEST_DIR")).join(format!("../../test-data/{name}.mkv"));
        assert!(path.exists(), "run scripts/generate-media.sh first");
        let oracle = Command::new("ffmpeg")
            .args(["-v", "error", "-threads", "4", "-i"])
            .arg(&path)
            .args(["-map", "0:v:0", "-f", "framemd5", "-"])
            .output()
            .unwrap();
        assert!(oracle.status.success());
        let expected: Vec<String> = String::from_utf8(oracle.stdout)
            .unwrap()
            .lines()
            .filter(|line| !line.starts_with('#') && !line.is_empty())
            .map(|line| line.rsplit(',').next().unwrap().trim().to_owned())
            .collect();
        let mut demux = BridgeDemuxer::open(&path).unwrap();
        let stream = demux
            .streams()
            .iter()
            .find(|s| s.kind == StreamKind::Video)
            .unwrap();
        let index = stream.index;
        let mut decoder = BridgeVideoDecoder::new(stream).unwrap();
        let mut actual = Vec::new();
        while let Some(packet) = demux.read_packet().unwrap() {
            if packet.stream != index {
                continue;
            }
            decoder.send(&packet).unwrap();
            while let Some(frame) = decoder.receive().unwrap() {
                actual.push(md5(&frame
                    .planes
                    .iter()
                    .flat_map(|p| p.data.clone())
                    .collect::<Vec<_>>()));
            }
        }
        decoder.finish().unwrap();
        while let Some(frame) = decoder.receive().unwrap() {
            actual.push(md5(&frame
                .planes
                .iter()
                .flat_map(|p| p.data.clone())
                .collect::<Vec<_>>()));
        }
        assert_eq!(actual, expected, "{name}");
        println!("{name}: {} frame hashes identical", actual.len());
    }
}

#[test]
fn audio_codecs_produce_finite_interleaved_samples() {
    use rpv_bridge::BridgeAudioDecoder;
    use rpv_core::AudioDecoder;
    for name in ["aac", "ac3", "eac3", "libopus", "flac"] {
        let path =
            Path::new(env!("CARGO_MANIFEST_DIR")).join(format!("../../test-data/{name}.mka"));
        let mut demux = BridgeDemuxer::open(&path).unwrap();
        let info = &demux.streams()[0];
        let mut decoder = BridgeAudioDecoder::new(info).unwrap();
        let mut count = 0;
        while let Some(packet) = demux.read_packet().unwrap() {
            decoder.send(&packet).unwrap();
            while let Some(frame) = decoder.receive().unwrap() {
                assert_eq!(frame.sample_rate, 48000);
                assert!(
                    frame
                        .samples
                        .iter()
                        .all(|s| s.is_finite() && s.abs() <= 1.0)
                );
                count += frame.samples.len();
            }
        }
        decoder.finish().unwrap();
        while let Some(frame) = decoder.receive().unwrap() {
            count += frame.samples.len();
        }
        assert!(count >= 95000, "{name}: {count}");
        println!("{name}: {count} decoded audio samples");
    }
}

#[test]
fn multichannel_center_reaches_both_stereo_channels() {
    use rpv_bridge::BridgeAudioDecoder;
    use rpv_core::AudioDecoder;
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../test-data/center.mka");
    let mut demux = BridgeDemuxer::open(&path).unwrap();
    let mut decoder = BridgeAudioDecoder::new(&demux.streams()[0]).unwrap();
    let mut energy = [0.0f64; 2];
    while let Some(packet) = demux.read_packet().unwrap() {
        decoder.send(&packet).unwrap();
        while let Some(frame) = decoder.receive().unwrap() {
            assert_eq!(frame.channels, 2);
            for pair in frame.samples.as_chunks::<2>().0 {
                energy[0] += pair[0].abs() as f64;
                energy[1] += pair[1].abs() as f64;
            }
        }
    }
    assert!(energy[0] > 1.0 && energy[1] > 1.0, "{energy:?}");
    assert!((energy[0] - energy[1]).abs() < 1e-5);
}

#[test]
fn demux_exposes_an_owned_video_metadata_snapshot() {
    use rpv_core::Demuxer;
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../test-data/h264.mp4");
    let demux = rpv_bridge::BridgeDemuxer::open(&path).unwrap();
    let stream = demux
        .streams()
        .iter()
        .find(|s| s.kind == rpv_core::StreamKind::Video)
        .unwrap()
        .index;
    let raw = demux.video_metadata(stream).expect("probe metadata");
    drop(demux);
    assert_eq!(raw.color.origin, rpv_core::video_metadata::Origin::Decoder);
}
