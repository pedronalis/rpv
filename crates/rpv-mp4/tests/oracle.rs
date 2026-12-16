use rpv_bridge::{BridgeDemuxer, md5};
use rpv_core::{Demuxer, SeekMode};
use rpv_mp4::Mp4Demuxer;
use std::{path::Path, time::Duration};
/// QuickTime PCM: the codec (byte order from `wave`/`enda`) and the sample bytes match FFmpeg.
/// The reader hands out one packet per sample where FFmpeg groups them, so the bytes are compared
/// as one run.
#[test]
fn quicktime_pcm_codec_and_bytes_match_bridge() {
    for name in [
        "mov-pcm-s24le.mov",
        "mov-pcm-s24be.mov",
        "mov-pcm-s32le.mov",
        "mov-pcm-f32le.mov",
    ] {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../test-data")
            .join(name);
        let mut own = Mp4Demuxer::open(&path).unwrap();
        let mut oracle = BridgeDemuxer::open(&path).unwrap();
        let info = |s: &rpv_core::StreamInfo| (s.codec.clone(), s.sample_rate, s.channels);
        assert_eq!(
            info(&own.streams()[0]),
            info(&oracle.streams()[0]),
            "{name}"
        );
        let bytes = |d: &mut dyn rpv_core::Demuxer| {
            let mut all = Vec::new();
            while let Some(p) = d.read_packet().unwrap() {
                all.extend_from_slice(&p.data);
            }
            all
        };
        let (a, b) = (bytes(&mut own), bytes(&mut oracle));
        assert!(!a.is_empty(), "{name}");
        assert_eq!((a.len(), md5(&a)), (b.len(), md5(&b)), "{name}");
    }
}

#[test]
fn regular_and_fragmented_packets_match_bridge() {
    let names: Vec<String> = ["h264", "hevc", "av1"]
        .iter()
        .flat_map(|c| [format!("{c}.mp4"), format!("{c}-fragmented.mp4")])
        .chain(
            [
                "h264-multifragment.mp4",
                "h264-explicit-base.mp4",
                "h264-offset.mp4",
                "h264-wide.mp4",
                "mp4-ac3.mp4",
                "mp4-eac3.mp4",
                "mp4-libopus.mp4",
                "mp4-flac.mp4",
                "mp4-vp9.mp4",
                "mp4-mpeg4.mp4",
                "mp4-mp3.mp4",
                "mp4-alac.mp4",
                "mov-aac51.mov",
            ]
            .into_iter()
            .map(String::from),
        )
        .collect();
    for name in names {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../test-data")
            .join(&name);
        let mut own = Mp4Demuxer::open(&path).unwrap();
        let mut oracle = BridgeDemuxer::open(&path).unwrap();
        assert_eq!(own.streams().len(), oracle.streams().len(), "{name}");
        for (a, b) in own.streams().iter().zip(oracle.streams()) {
            assert_eq!(
                (
                    &a.codec,
                    a.kind,
                    a.time_base,
                    a.width,
                    a.height,
                    a.sample_rate,
                    a.channels,
                    &a.extradata,
                    &a.language,
                    a.default,
                    a.forced
                ),
                (
                    &b.codec,
                    b.kind,
                    b.time_base,
                    b.width,
                    b.height,
                    b.sample_rate,
                    b.channels,
                    &b.extradata,
                    &b.language,
                    b.default,
                    b.forced
                ),
                "{name} stream {}",
                a.index
            );
        }
        // Streams are compared one by one: FFmpeg's AC-3 parser holds each access unit until the
        // next arrives, which changes the interleaving but never a stream's own sequence.
        let packets = |d: &mut dyn rpv_core::Demuxer| {
            let mut by_stream = std::collections::BTreeMap::<u32, Vec<_>>::new();
            while let Some(p) = d.read_packet().unwrap() {
                by_stream.entry(p.stream).or_default().push((
                    p.pts,
                    p.dts,
                    p.duration,
                    p.keyframe,
                    p.data.len(),
                    md5(&p.data),
                ));
            }
            by_stream
        };
        let (a, b) = (packets(&mut own), packets(&mut oracle));
        assert_eq!(
            a.keys().collect::<Vec<_>>(),
            b.keys().collect::<Vec<_>>(),
            "{name} streams with packets"
        );
        for (stream, list) in &a {
            assert_eq!(list.len(), b[stream].len(), "{name} stream {stream} count");
            for (i, (x, y)) in list.iter().zip(&b[stream]).enumerate() {
                // For MP3, AC-3 and E-AC-3 FFmpeg's parser replaces the stts duration with the codec
                // frame length (1152, 1536), even where the file trims it (1144, 1008); the container's
                // value is kept, so only timestamps and data are compared for those codecs.
                let (mut x, mut y) = (x.clone(), y.clone());
                let codec = &own
                    .streams()
                    .iter()
                    .find(|t| t.index == *stream)
                    .unwrap()
                    .codec;
                if matches!(
                    codec,
                    rpv_core::Codec::Mp3 | rpv_core::Codec::Ac3 | rpv_core::Codec::Eac3
                ) {
                    (x.2, y.2) = (None, None);
                }
                assert_eq!(x, y, "{name} stream {stream} packet {i}");
            }
        }
        let n: usize = a.values().map(Vec::len).sum();
        own.seek(Duration::from_secs(1), SeekMode::Exact).unwrap();
        assert!(own.read_packet().unwrap().is_some());
        println!("{name}: {n} identical packets");
    }
}
