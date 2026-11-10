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

// The phase 7 corpus plays 12-bit FFV1 through the bridge; an unmapped format
// left the player without a single frame.
#[test]
fn twelve_bit_planar_frames_match_ffmpeg() {
    for (pixel, expected_format) in [
        ("yuv420p12le", rpv_core::PixelFormat::Yuv420p12),
        ("yuv422p12le", rpv_core::PixelFormat::Yuv422p12),
        ("yuv444p12le", rpv_core::PixelFormat::Yuv444p12),
    ] {
        let path = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("ffv1-{pixel}.mkv"));
        let status = Command::new("ffmpeg")
            .args(["-v", "error", "-y", "-f", "lavfi", "-i"])
            .arg("testsrc2=size=65x49:rate=24:duration=0.125")
            .args([
                "-pix_fmt", pixel, "-c:v", "ffv1", "-level", "3", "-threads", "1",
            ])
            .arg(&path)
            .status()
            .unwrap();
        assert!(status.success());
        let oracle = Command::new("ffmpeg")
            .args(["-v", "error", "-threads", "1", "-i"])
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
        let stream = demux.streams()[0].clone();
        let mut decoder = BridgeVideoDecoder::new(&stream).unwrap();
        let mut actual = Vec::new();
        let mut push = |frame: rpv_core::VideoFrame| {
            assert_eq!(
                format!("{:?}", frame.format),
                format!("{expected_format:?}"),
                "{pixel}"
            );
            assert_eq!(frame.format.bit_depth(), 12);
            actual.push(md5(&frame
                .planes
                .iter()
                .flat_map(|p| p.data.clone())
                .collect::<Vec<_>>()));
        };
        while let Some(packet) = demux.read_packet().unwrap() {
            decoder.send(&packet).unwrap();
            while let Some(frame) = decoder.receive().unwrap() {
                push(frame);
            }
        }
        decoder.finish().unwrap();
        while let Some(frame) = decoder.receive().unwrap() {
            push(frame);
        }
        assert_eq!(actual, expected, "{pixel}");
        assert_eq!(actual.len(), 3, "{pixel}");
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
