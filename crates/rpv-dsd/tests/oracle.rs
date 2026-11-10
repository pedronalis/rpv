//! Bit-exact comparison with FFmpeg's DSD decoders on the synthetic fixtures
//! (`tests/data/generate.py`); `expected.sha256` holds the digest of FFmpeg's `f32le`
//! decode of each one, demuxed by FFmpeg's `dsf` and `iff` readers.

mod common;
use common::*;
use rpv_core::{AudioDecoder, Codec, Error, Packet, SeekMode};
use rpv_dsd::DffDemuxer;
use std::time::Duration;

#[test]
fn matches_the_committed_ffmpeg_digests() {
    let fixtures = fixtures();
    assert_eq!(fixtures.len(), 11);
    for (name, digest, samples) in &fixtures {
        let bytes = load(name).decode();
        assert_eq!(bytes.len(), samples * 4, "{name}");
        assert_eq!(&sha256(&bytes), digest, "{name}");
    }
}

#[test]
fn matches_live_ffmpeg() {
    for (name, ..) in fixtures() {
        let expected = ffmpeg(&data(&name));
        assert_same(&load(&name).decode(), &expected, &name);
    }
}

#[test]
fn stream_parameters_follow_ffmpeg() {
    for (name, codec, rate, channels) in [
        ("stereo-lsbf.dsf", "dsd_lsbf_planar", 352_800, 2),
        ("mono-msbf.dsf", "dsd_msbf_planar", 352_800, 1),
        ("surround51.dsf", "dsd_lsbf_planar", 352_800, 6),
        ("dsd128-exact.dsf", "dsd_lsbf_planar", 705_600, 2),
        ("stereo.dff", "dsd_msbf", 352_800, 2),
        ("mono.dff", "dsd_msbf", 352_800, 1),
        ("surround51.dff", "dsd_msbf", 352_800, 6),
    ] {
        let dsd = load(name);
        assert_eq!(dsd.info.codec, Codec::Other(codec.into()), "{name}");
        assert_eq!(dsd.info.sample_rate, rate, "{name}");
        assert_eq!(dsd.info.channels, channels, "{name}");
        assert_eq!(dsd.info.time_base.den, i64::from(rate), "{name}");
        // Timestamps count bytes per channel from the start of the sound data.
        let mut expected = 0;
        for (packet, &pts) in dsd.packets.iter().zip(&dsd.pts) {
            assert_eq!(pts, expected, "{name}");
            expected += (packet.len() / usize::from(channels)) as i64;
        }
    }
}

#[test]
fn the_last_dsf_block_keeps_only_counted_bytes() {
    let dsd = load("stereo-lsbf.dsf");
    let sizes: Vec<usize> = dsd.packets.iter().map(Vec::len).collect();
    assert_eq!(sizes, [8192, 8192, 8192, 8192, 8192, 2 * 688]);
    // No trimming when the blocks are exactly full.
    let sizes: Vec<usize> = load("dsd128-exact.dsf")
        .packets
        .iter()
        .map(Vec::len)
        .collect();
    assert_eq!(sizes, [8192, 8192]);
}

#[test]
fn dst_is_left_to_ffmpeg() {
    let dst = std::fs::read(data("dst.dff")).unwrap();
    assert!(matches!(
        DffDemuxer::from_bytes(dst),
        Err(Error::Unsupported(_))
    ));
}

#[test]
fn audio_decoder_continues_timestamps_and_keeps_its_filter_across_flush() {
    for name in ["stereo-lsbf.dsf", "stereo.dff", "surround51.dsf"] {
        let dsd = load(name);
        let mut decoder = dsd.decoder();
        let mut reference = dsd.decoder();
        let mut expected_pts = 0;
        let flush_at = dsd.packets.len() / 2;
        for (index, data) in dsd.packets.iter().enumerate() {
            // FFmpeg's DSD decoders have no flush: the filter history survives it.
            if index == flush_at {
                decoder.flush();
            }
            let packet = Packet {
                stream: 0,
                pts: (index == 0 || index == flush_at).then_some(expected_pts),
                dts: None,
                duration: None,
                keyframe: true,
                data: data.clone(),
            };
            decoder.send(&packet).unwrap();
            let out = decoder.receive().unwrap().unwrap();
            assert_eq!(out.pts, expected_pts, "{name}");
            assert_eq!(out.channels, dsd.info.channels);
            assert_eq!(out.sample_rate, dsd.info.sample_rate);
            assert_eq!(out.samples, reference.decode_packet(data), "{name}");
            expected_pts += (out.samples.len() / usize::from(out.channels)) as i64;
        }
        assert!(decoder.receive().unwrap().is_none());
    }
}

#[test]
fn seeking_restarts_at_a_block_boundary() {
    for name in ["stereo-lsbf.dsf", "stereo.dff"] {
        let mut demux = demux_bytes(name, std::fs::read(data(name)).unwrap()).unwrap();
        let mut all = Vec::new();
        while let Some(packet) = demux.read_packet().unwrap() {
            all.push(packet);
        }
        for at in [0.0, 0.013, 0.03, 10.0] {
            demux
                .seek(Duration::from_secs_f64(at), SeekMode::Keyframe)
                .unwrap();
            let packet = demux.read_packet().unwrap().unwrap();
            let expected = all
                .iter()
                .rev()
                .find(|p| p.pts.unwrap() as f64 <= at * 352_800.0)
                .unwrap();
            assert_eq!(packet.pts, expected.pts, "{name} at {at}");
            assert_eq!(packet.data, expected.data, "{name} at {at}");
        }
    }
}
