//! Synthetic Matroska files that pin down each damaged or legacy layout the demuxer must survive.
use super::*;
use rpv_bridge::{BridgeDemuxer, md5};
use std::path::PathBuf;

fn id_bytes(id: u64) -> Vec<u8> {
    let b = id.to_be_bytes();
    b[b.iter().position(|&x| x != 0).unwrap()..].to_vec()
}
fn el(id: u64, body: &[u8]) -> Vec<u8> {
    let mut v = id_bytes(id);
    v.push(0x01);
    v.extend_from_slice(&(body.len() as u64).to_be_bytes()[1..]);
    v.extend_from_slice(body);
    v
}
fn open_ended(id: u64, body: &[u8]) -> Vec<u8> {
    let mut v = id_bytes(id);
    v.extend([0x01, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff]);
    v.extend_from_slice(body);
    v
}
fn u(id: u64, value: u64) -> Vec<u8> {
    el(id, &value.to_be_bytes())
}
fn s(id: u64, value: &str) -> Vec<u8> {
    el(id, value.as_bytes())
}
fn f(id: u64, value: f64) -> Vec<u8> {
    el(id, &value.to_be_bytes())
}
fn info() -> Vec<u8> {
    el(
        INFO,
        &[u(0x2ad7b1, 1_000_000), s(0x4d80, "rpv"), s(0x5741, "rpv")].concat(),
    )
}
fn track(number: u64, kind: u64, codec: &str, extra: &[Vec<u8>]) -> Vec<u8> {
    el(
        0xae,
        &[
            &[
                u(0xd7, number),
                u(0x73c5, number),
                u(0x83, kind),
                s(0x86, codec),
            ][..],
            extra,
        ]
        .concat()
        .concat(),
    )
}
fn audio(rate: f64, extra: &[Vec<u8>]) -> Vec<u8> {
    el(
        0xe1,
        &[&[f(0xb5, rate), u(0x9f, 2)][..], extra].concat().concat(),
    )
}
fn pcm(number: u64, extra: &[Vec<u8>]) -> Vec<u8> {
    track(
        number,
        2,
        "A_PCM/INT/LIT",
        &[&[audio(48000.0, &[u(0x6264, 16)])][..], extra].concat(),
    )
}
fn compression(algorithm: u64, scope: u64) -> Vec<u8> {
    el(
        0x6d80,
        &el(
            0x6240,
            &[u(0x5032, scope), el(0x5034, &u(0x4254, algorithm))].concat(),
        ),
    )
}
fn block(track: u8, time: i16, flags: u8, payload: &[u8]) -> Vec<u8> {
    el(
        0xa3,
        &[&[0x80 | track][..], &time.to_be_bytes(), &[flags], payload].concat(),
    )
}
fn cluster(time: u64, blocks: &[Vec<u8>]) -> Vec<u8> {
    el(CLUSTER, &[u(TIMESTAMP, time), blocks.concat()].concat())
}
fn file(segment: &[Vec<u8>]) -> Vec<u8> {
    let head = el(
        EBML,
        &[
            u(0x4286, 1),
            s(0x4282, "matroska"),
            u(0x4287, 4),
            u(0x4285, 2),
        ]
        .concat(),
    );
    [head, open_ended(SEGMENT, &segment.concat())].concat()
}
fn save(name: &str, bytes: &[u8]) -> PathBuf {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/mkv-synthetic");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join(name);
    std::fs::write(&path, bytes).unwrap();
    path
}
fn all(demux: &mut dyn Demuxer) -> Vec<Packet> {
    std::iter::from_fn(|| demux.read_packet().ok().flatten())
        .take(100_000)
        .collect()
}
fn key(p: &Packet) -> (u32, Option<i64>, Option<i64>, String) {
    (p.stream, p.pts, p.dts, md5(&p.data))
}
fn assert_matches_bridge(path: &Path) -> Vec<Packet> {
    let mut own = MkvDemuxer::open(path).unwrap();
    let mut bridge = BridgeDemuxer::open(path).unwrap();
    let streams = |d: &dyn Demuxer| -> Vec<_> {
        d.streams()
            .iter()
            .map(|s| {
                (
                    s.kind,
                    s.codec.clone(),
                    s.sample_rate,
                    s.channels,
                    s.extradata.clone(),
                )
            })
            .collect()
    };
    assert_eq!(streams(&own), streams(&bridge), "{path:?} streams");
    let (a, b) = (all(&mut own), all(&mut bridge));
    assert_eq!(
        a.iter().map(key).collect::<Vec<_>>(),
        b.iter().map(key).collect::<Vec<_>>(),
        "{path:?} packets"
    );
    a
}

#[test]
fn truncated_download_plays_up_to_the_cut() {
    let data = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../test-data");
    // truncated.mkv stops inside the attached font, before any cluster: it opens with its tracks and no packets.
    let mut head =
        MkvDemuxer::open(&data.join("truncated.mkv")).expect("a cut-off file must still open");
    assert_eq!((head.streams().len(), all(&mut head).len()), (4, 0));
    // Cut at 90 %, two thirds into the clusters: every complete block before the cut plays.
    let bytes = std::fs::read(data.join("matrix-h264-aac.mkv")).unwrap();
    let mut own = MkvDemuxer::from_bytes(bytes[..bytes.len() * 9 / 10].to_vec()).unwrap();
    let own = all(&mut own);
    let mut full = BridgeDemuxer::open(&data.join("matrix-h264-aac.mkv")).unwrap();
    let full = all(&mut full);
    assert!(
        own.len() * 2 >= full.len() && own.len() < full.len(),
        "{} of {} packets before the cut",
        own.len(),
        full.len()
    );
    assert_eq!(
        own.iter().map(key).collect::<Vec<_>>(),
        full[..own.len()].iter().map(key).collect::<Vec<_>>()
    );
}

#[test]
fn unknown_size_clusters_end_at_the_next_top_level_element() {
    let tags = el(
        TAGS,
        &el(
            0x7373,
            &el(
                0x67c8,
                &[s(0x45a3, "TITLE"), s(0x4487, "not a block")].concat(),
            ),
        ),
    );
    let blocks = |t: i16| {
        (0..3)
            .map(|i| block(1, t + i, 0x80, &[i as u8; 8]))
            .collect::<Vec<_>>()
    };
    let mut first = vec![u(TIMESTAMP, 0)];
    first.extend(blocks(0));
    let mut second = vec![u(TIMESTAMP, 100)];
    second.extend(blocks(0));
    let bytes = file(&[
        info(),
        el(TRACKS, &pcm(1, &[])),
        open_ended(CLUSTER, &first.concat()),
        tags.clone(),
        open_ended(CLUSTER, &second.concat()),
        tags,
    ]);
    let packets = assert_matches_bridge(&save("unknown-size.mkv", &bytes));
    assert_eq!(
        packets.iter().map(|p| p.pts.unwrap()).collect::<Vec<_>>(),
        [0, 1, 2, 100, 101, 102]
    );
    let mut demux = MkvDemuxer::from_bytes(bytes).unwrap();
    demux
        .seek(Duration::from_millis(100), SeekMode::Keyframe)
        .unwrap();
    assert_eq!(demux.read_packet().unwrap().unwrap().pts, Some(100));
}

/// Video track 1 is keyed at 0 and 2000 ms; the cluster at 1000 ms starts on an inter frame.
fn seek_file(with_cues: bool) -> Vec<u8> {
    let tracks = el(
        TRACKS,
        &[
            track(
                1,
                1,
                "V_MPEG4/ISO/AVC",
                &[el(0xe0, &[u(0xb0, 64), u(0xba, 64)].concat())],
            ),
            track(2, 17, "S_TEXT/UTF8", &[]),
        ]
        .concat(),
    );
    let clusters = [
        cluster(0, &[block(1, 0, 0x80, b"key0"), block(2, 0, 0x80, b"text")]),
        cluster(
            1000,
            &[block(2, 0, 0x80, b"text"), block(1, 0, 0x00, b"inter")],
        ),
        cluster(2000, &[block(1, 0, 0x80, b"key2")]),
    ];
    if !with_cues {
        return file(&[&[info(), tracks][..], &clusters].concat());
    }
    let cue = |time: u64, track: u64, at: u64| {
        el(
            0xbb,
            &[
                u(0xb3, time),
                el(0xb7, &[u(0xf7, track), u(0xf1, at)].concat()),
            ]
            .concat(),
        )
    };
    let seek_head = |at: u64| {
        el(
            SEEK_HEAD,
            &el(
                0x4dbb,
                &[el(0x53ab, &id_bytes(CUES)), u(0x53ac, at)].concat(),
            ),
        )
    };
    // Fixed-width integers keep the SeekHead the same size whatever position it holds.
    let mut at = (seek_head(0).len() + info().len() + tracks.len()) as u64;
    let mut starts = vec![];
    for c in &clusters {
        starts.push(at);
        at += c.len() as u64;
    }
    // The subtitle cue at 1500 ms points at the inter-frame cluster and must not be used.
    let cues = el(
        CUES,
        &[
            cue(0, 1, starts[0]),
            cue(1500, 2, starts[1]),
            cue(2000, 1, starts[2]),
        ]
        .concat(),
    );
    file(&[&[seek_head(at), info(), tracks][..], &clusters, &[cues]].concat())
}
#[test]
fn seek_before_the_first_video_cue_keeps_audio_from_the_start() {
    let info = info();
    let tracks = el(
        TRACKS,
        &[
            track(
                1,
                1,
                "V_VP8",
                &[el(0xe0, &[u(0xb0, 64), u(0xba, 64)].concat())],
            ),
            pcm(2, &[]),
        ]
        .concat(),
    );
    let intro = cluster(0, &[block(2, 1500, 0x80, &[1, 2, 3, 4])]);
    let video = cluster(3000, &[block(1, 0, 0x80, b"first video")]);
    let cue = |position: u64| {
        el(
            CUES,
            &el(
                0xbb,
                &[
                    u(0xb3, 3000),
                    el(0xb7, &[u(0xf7, 1), u(0xf1, position)].concat()),
                ]
                .concat(),
            ),
        )
    };
    let position = (info.len() + tracks.len() + cue(0).len() + intro.len()) as u64;
    let mut demux =
        MkvDemuxer::from_bytes(file(&[info, tracks, cue(position), intro, video])).unwrap();
    assert_eq!(demux.keyframe_times(), Some(vec![Duration::from_secs(3)]));
    demux
        .seek(Duration::from_millis(1500), SeekMode::Keyframe)
        .unwrap();
    let audio = demux.read_packet().unwrap().unwrap();
    assert_eq!((audio.stream, audio.pts), (1, Some(1500)));
    demux
        .seek(Duration::from_secs(3), SeekMode::Keyframe)
        .unwrap();
    let keyframe = demux.read_packet().unwrap().unwrap();
    assert_eq!((keyframe.stream, keyframe.pts), (0, Some(3000)));
}

#[test]
fn keyframe_times_come_from_the_video_cues_only() {
    let demux = MkvDemuxer::from_bytes(seek_file(true)).unwrap();
    assert_eq!(
        demux.keyframe_times(),
        Some(vec![Duration::ZERO, Duration::from_millis(2000)])
    );
    let demux = MkvDemuxer::from_bytes(seek_file(false)).unwrap();
    assert_eq!(demux.keyframe_times(), None);
}
#[test]
fn seek_lands_on_a_video_keyframe_with_or_without_cues() {
    let mut demux = MkvDemuxer::from_bytes(seek_file(true)).unwrap();
    assert!(
        !demux.cues.is_empty() && demux.cues.iter().all(|c| c.track == 1),
        "cues come from the SeekHead, video only"
    );
    demux
        .seek(Duration::from_millis(1800), SeekMode::Keyframe)
        .unwrap();
    let first = all(&mut demux).into_iter().find(|p| p.stream == 0).unwrap();
    assert_eq!(
        (first.keyframe, first.pts, first.data.as_slice()),
        (true, Some(0), &b"key0"[..])
    );

    let mut demux = MkvDemuxer::from_bytes(seek_file(false)).unwrap();
    assert!(
        demux.cues.is_empty() && demux.index.is_none(),
        "open must not walk the clusters"
    );
    demux
        .seek(Duration::from_millis(1800), SeekMode::Keyframe)
        .unwrap();
    let video: Vec<_> = all(&mut demux)
        .into_iter()
        .filter(|p| p.stream == 0)
        .collect();
    assert_eq!(
        (video[0].keyframe, video[0].pts),
        (true, Some(2000)),
        "inter frames before the next key are dropped"
    );
}

#[test]
fn unsupported_tracks_are_dropped_alone() {
    let text = b"Legenda comprimida";
    let zipped = miniz_oxide::deflate::compress_to_vec_zlib(text, 6);
    let encrypted = el(
        0x6d80,
        &el(0x6240, &[u(0x5033, 1), el(0x5035, &u(0x47e1, 5))].concat()),
    );
    let tracks = [
        pcm(1, &[]),
        track(2, 0x12, "B_VOBBTN", &[]),
        pcm(3, &[encrypted]),
        pcm(4, &[compression(1, 1)]),
        track(5, 17, "S_TEXT/UTF8", &[compression(0, 1)]),
        track(1, 17, "S_TEXT/UTF8", &[]),
    ]
    .concat();
    let blocks: Vec<_> = (1..=4)
        .map(|n| block(n, 0, 0x80, &[n; 4]))
        .chain([block(5, 0, 0x80, &zipped), block(9, 0, 0x80, b"undeclared")])
        .collect();
    let mut demux =
        MkvDemuxer::from_bytes(file(&[info(), el(TRACKS, &tracks), cluster(0, &blocks)])).unwrap();
    let kinds: Vec<_> = demux
        .streams()
        .iter()
        .map(|s| (s.index, s.kind, s.codec.clone()))
        .collect();
    assert_eq!(
        kinds,
        [
            (0, StreamKind::Audio, Codec::Pcm),
            (1, StreamKind::Subtitle, Codec::Srt)
        ]
    );
    let packets = all(&mut demux);
    assert_eq!(
        packets
            .iter()
            .map(|p| (p.stream, p.data.clone()))
            .collect::<Vec<_>>(),
        [(0, vec![1; 4]), (1, text.to_vec())]
    );
}

#[test]
fn zlib_compressed_codec_private_and_frames_match_ffmpeg() {
    let header = b"[Script Info]\nScriptType: v4.00+\n\n[Events]\nFormat: ReadOrder, Layer, Style, Name, MarginL, MarginR, MarginV, Effect, Text\n";
    let line = b"0,0,Default,,0,0,0,,Texto comprimido";
    let z = |d: &[u8]| miniz_oxide::deflate::compress_to_vec_zlib(d, 6);
    let tracks = el(
        TRACKS,
        &track(
            1,
            17,
            "S_TEXT/ASS",
            &[el(0x63a2, &z(header)), compression(0, 3)],
        ),
    );
    let group = el(
        0xa0,
        &[
            el(
                0xa1,
                &[&[0x81][..], &0i16.to_be_bytes(), &[0], &z(line)].concat(),
            ),
            u(0x9b, 1500),
        ]
        .concat(),
    );
    let bytes = file(&[
        info(),
        tracks,
        el(CLUSTER, &[u(TIMESTAMP, 0), group].concat()),
    ]);
    let packets = assert_matches_bridge(&save("zlib-ass.mkv", &bytes));
    assert_eq!(
        (packets[0].data.as_slice(), packets[0].duration),
        (&line[..], Some(1500))
    );
}

#[test]
fn name_only_aac_gets_ffmpegs_config_and_laces_are_timed_per_frame() {
    // Xiph lacing, three frames of 10, 12 and 8 bytes, with no BlockDuration and no DefaultDuration.
    let laced = |n: u8| block(n, 0, 0x80 | 0x02, &[&[2, 10, 12][..], &[0xaa; 30]].concat());
    let lc = file(&[
        info(),
        el(
            TRACKS,
            &track(1, 2, "A_AAC/MPEG4/LC", &[audio(48000.0, &[])]),
        ),
        cluster(0, &[laced(1)]),
    ]);
    let mut demux = MkvDemuxer::from_bytes(lc.clone()).unwrap();
    assert_eq!(demux.streams()[0].extradata, [0x11, 0x90]);
    assert_eq!(
        all(&mut demux).iter().map(|p| p.pts).collect::<Vec<_>>(),
        [Some(0), Some(21), Some(42)]
    );
    for (name, bytes) in [
        ("aac-lc.mkv", lc),
        (
            "aac-sbr.mkv",
            file(&[
                info(),
                el(
                    TRACKS,
                    &track(
                        1,
                        2,
                        "A_AAC/MPEG4/LC/SBR",
                        &[audio(24000.0, &[f(0x78b5, 48000.0)])],
                    ),
                ),
                cluster(0, &[block(1, 0, 0x80, &[0xaa; 8])]),
            ]),
        ),
    ] {
        let own = MkvDemuxer::open(&save(name, &bytes)).unwrap();
        let bridge = BridgeDemuxer::open(&save(name, &bytes)).unwrap();
        let config =
            |d: &dyn Demuxer| (d.streams()[0].sample_rate, d.streams()[0].extradata.clone());
        assert_eq!(config(&own), config(&bridge), "{name}");
    }
}

#[test]
fn default_duration_spreads_over_laces_like_ffmpeg() {
    let tracks = el(
        TRACKS,
        &track(
            1,
            2,
            "A_PCM/INT/LIT",
            &[u(0x23e383, 21_333_333), audio(48000.0, &[u(0x6264, 16)])],
        ),
    );
    let fixed = block(1, 0, 0x80 | 0x04, &[&[7][..], &[0; 32]].concat());
    let mut demux = MkvDemuxer::from_bytes(file(&[info(), tracks, cluster(0, &[fixed])])).unwrap();
    let last = all(&mut demux).pop().unwrap();
    assert_eq!((last.pts, last.duration), (Some(148), Some(22)));
}

#[test]
fn a_corrupt_block_costs_only_itself_and_a_broken_cluster_resyncs() {
    let tracks = el(TRACKS, &pcm(1, &[]));
    let good = |t: i16| block(1, t, 0x80, &[t as u8; 8]);
    // EBML lacing whose first lace claims more bytes than the block holds.
    let bad_lace = block(1, 1, 0x80 | 0x06, &[2, 0x40, 0xff, 0, 0]);
    let bytes = file(&[
        info(),
        tracks.clone(),
        cluster(0, &[good(0), good(1), good(2)]),
        cluster(100, &[good(0), bad_lace, good(2)]),
        cluster(200, &[good(0), good(1), good(2)]),
    ]);
    let pts: Vec<_> = all(&mut MkvDemuxer::from_bytes(bytes).unwrap())
        .iter()
        .map(|p| p.pts.unwrap())
        .collect();
    assert_eq!(pts, [0, 1, 2, 100, 102, 200, 201, 202]);

    // A block whose size field runs past its cluster: the rest of that cluster is lost, the next one plays.
    let mut broken = good(1);
    broken[1..9].copy_from_slice(&[0x01, 0, 0, 0, 0x10, 0, 0, 0]);
    let bytes = file(&[
        info(),
        tracks,
        cluster(0, &[good(0), good(1), good(2)]),
        cluster(100, &[good(0), broken, good(2)]),
        cluster(200, &[good(0), good(1), good(2)]),
    ]);
    let pts: Vec<_> = all(&mut MkvDemuxer::from_bytes(bytes).unwrap())
        .iter()
        .map(|p| p.pts.unwrap())
        .collect();
    assert_eq!(pts, [0, 1, 2, 100, 200, 201, 202]);
}

#[test]
fn an_oversized_attachment_is_skipped_and_the_fonts_stay() {
    let file_el = |name: &str, data: &[u8]| {
        el(
            0x61a7,
            &[
                s(0x466e, name),
                s(0x4660, "font/ttf"),
                u(0x46ae, 1),
                el(0x465c, data),
            ]
            .concat(),
        )
    };
    let big = vec![0u8; MAX_ELEMENT as usize + 1];
    let attachments = el(
        ATTACHMENTS,
        &[file_el("huge.bin", &big), file_el("font.ttf", b"glyphs")].concat(),
    );
    let demux = MkvDemuxer::from_bytes(file(&[
        info(),
        el(TRACKS, &pcm(1, &[])),
        attachments,
        cluster(0, &[block(1, 0, 0x80, &[0; 4])]),
    ]))
    .unwrap();
    assert_eq!(
        demux
            .attachments()
            .iter()
            .map(|a| a.name.as_str())
            .collect::<Vec<_>>(),
        ["font.ttf"]
    );
}

#[test]
fn legacy_codec_ids_resolve_like_ffmpeg() {
    use codec::resolve;
    let id = |name: &str| resolve(name, &[], 48000, 48000, 2, 0).0;
    assert_eq!(id("A_AAC/MPEG2/LC"), Codec::Aac);
    assert_eq!(id("A_DTS/EXPRESS"), Codec::Dts);
    assert_eq!(id("A_MPEG/L2"), Codec::Mp2);
    assert_eq!(id("V_MPEG4/ISO/SP"), Codec::Mpeg4Asp);
    assert_eq!(
        resolve("A_PCM/INT/BIG", &[], 48000, 48000, 2, 24).0,
        Codec::Other("pcm_s24be".into())
    );
    assert_eq!(
        resolve("A_PCM/INT/LIT", &[], 48000, 48000, 2, 24).0,
        Codec::Other("pcm_s24le".into())
    );
    let mut bitmap = vec![0u8; 40];
    bitmap[16..20].copy_from_slice(b"XVID");
    bitmap.extend([1, 2, 3]);
    assert_eq!(
        resolve("V_MS/VFW/FOURCC", &bitmap, 0, 0, 0, 0),
        (Codec::Mpeg4Asp, Some(vec![1, 2, 3]))
    );
    let mut wave = vec![
        0x55, 0, 2, 0, 0x80, 0xbb, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0, 12, 0,
    ];
    wave.extend([9; 12]);
    assert_eq!(
        resolve("A_MS/ACM", &wave, 0, 0, 0, 0),
        (Codec::Mp3, Some(vec![9; 12]))
    );
    let mut extensible = vec![
        0xfe, 0xff, 2, 0, 0x80, 0xbb, 0, 0, 0, 0, 0, 0, 6, 0, 24, 0, 22, 0,
    ];
    extensible.extend([
        24, 0, 3, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0x10, 0, 0x80, 0, 0, 0xaa, 0, 0x38, 0x9b, 0x71,
    ]);
    assert_eq!(
        resolve("A_MS/ACM", &extensible, 0, 0, 0, 0),
        (Codec::Other("pcm_s24le".into()), Some(vec![]))
    );
    let mut flac = b"fLaC\x80\0\0\x22".to_vec();
    flac.extend([7; 34]);
    assert_eq!(resolve("A_FLAC", &flac, 0, 0, 0, 0).1, Some(vec![7; 34]));
}

#[test]
fn block_additions_travel_with_the_packet_and_default_to_opaque() {
    let tracks = el(TRACKS, &track(1, 17, "S_TEXT/WEBVTT", &[]));
    let group = |payload: &[u8], extra: &[u8]| {
        el(
            0xa0,
            &[
                el(
                    0xa1,
                    &[&[0x81u8][..], &0i16.to_be_bytes(), &[0x80], payload].concat(),
                ),
                u(0x9b, 1000),
                el(0x75a1, &el(0xa6, extra)),
            ]
            .concat(),
        )
    };
    let with_id = [u(0xee, 1), el(0xa5, b"align:start\nfirst note".as_slice())].concat();
    let without_id = el(0xa5, b"line:0\n".as_slice());
    let bytes = file(&[
        info(),
        tracks,
        cluster(
            0,
            &[
                group(b"hello", &with_id),
                group(b"world", &without_id),
                block(1, 0, 0x80, b"plain"),
            ],
        ),
    ]);
    let mut demux = MkvDemuxer::from_bytes(bytes).unwrap();
    assert_eq!(demux.block_additions(), []);
    assert_eq!(demux.read_packet().unwrap().unwrap().data, b"hello");
    assert_eq!(
        demux.block_additions(),
        [BlockAddition {
            id: 1,
            data: b"align:start\nfirst note".to_vec()
        }]
    );
    assert_eq!(demux.read_packet().unwrap().unwrap().data, b"world");
    assert_eq!(
        demux.block_additions(),
        [BlockAddition {
            id: 1,
            data: b"line:0\n".to_vec()
        }]
    );
    assert_eq!(demux.read_packet().unwrap().unwrap().data, b"plain");
    assert_eq!(demux.block_additions(), []);
}

#[test]
fn subtitle_only_reader_preserves_packet_side_data_and_skips_video_tracks() {
    let bytes = file(&[
        info(),
        el(
            TRACKS,
            &[
                track(1, 1, "V_MPEG4/ISO/AVC", &[]),
                track(2, 17, "S_TEXT/WEBVTT", &[]),
            ]
            .concat(),
        ),
        cluster(
            1000,
            &[
                block(1, 0, 0x80, b"video"),
                el(
                    0xa0,
                    &[
                        el(
                            0xa1,
                            &[&[0x82][..], &0i16.to_be_bytes(), &[0x80], b"subtitle"].concat(),
                        ),
                        u(0x9b, 2000),
                        el(0x75a1, &el(0xa6, &el(0xa5, b"line:10%\n"))),
                    ]
                    .concat(),
                ),
                block(1, 1, 0, b"video2"),
            ],
        ),
    ]);
    let mut filtered = MkvDemuxer::from_bytes(bytes).unwrap();
    filtered.subtitle_only(1, Duration::from_secs(1)).unwrap();
    let packet = filtered.read_packet().unwrap().unwrap();
    assert_eq!(packet.stream, 1);
    assert_eq!(packet.data, b"subtitle");
    assert_eq!(packet.duration, Some(2000));
    assert_eq!(
        filtered.block_additions(),
        [BlockAddition {
            id: 1,
            data: b"line:10%\n".to_vec()
        }]
    );
    assert!(filtered.read_packet().unwrap().is_none());
    assert!(
        filtered.subtitle_only(0, Duration::from_secs(1)).is_err(),
        "a subtitle scan must reject video selection"
    );
}

#[test]
fn short_subtitle_replay_does_not_scan_the_rest_of_a_sparse_movie() {
    let mut parts = vec![
        info(),
        el(
            TRACKS,
            &[
                track(1, 1, "V_MPEG4/ISO/AVC", &[]),
                track(2, 17, "S_TEXT/UTF8", &[]),
            ]
            .concat(),
        ),
        cluster(0, &[block(2, 0, 0x80, b"subtitle")]),
    ];
    for second in 1..200 {
        parts.push(cluster(second * 1000, &[block(1, 0, 0x80, &[1; 1000])]));
    }
    let bytes = file(&parts);
    let length = bytes.len() as u64;
    let mut demux = MkvDemuxer::from_bytes(bytes).unwrap();
    demux.subtitle_only(1, Duration::from_secs(1)).unwrap();
    while demux.read_packet().unwrap().is_some() {}
    assert!(
        demux.cursor < length / 2,
        "a short replay scanned to EOF: {} / {length}",
        demux.cursor
    );
}

#[test]
fn subtitle_only_from_jumps_via_cues_without_scanning_earlier_clusters() {
    let tracks = el(
        TRACKS,
        &[
            track(1, 1, "V_MPEG4/ISO/AVC", &[]),
            track(2, 17, "S_TEXT/UTF8", &[]),
        ]
        .concat(),
    );
    let clusters = [
        cluster(
            0,
            &[block(1, 0, 0x80, &[1; 1024]), block(2, 500, 0x80, b"early")],
        ),
        cluster(
            60_000,
            &[
                block(1, 0, 0x80, &[2; 1024]),
                block(2, 5_000, 0x80, b"target"),
            ],
        ),
        cluster(
            120_000,
            &[block(1, 0, 0x80, &[3; 1024]), block(2, 0, 0x80, b"late")],
        ),
    ];
    let cue = |time: u64, track: u64, pos: u64| {
        el(
            0xbb,
            &[
                u(0xb3, time),
                el(0xb7, &[u(0xf7, track), u(0xf1, pos)].concat()),
            ]
            .concat(),
        )
    };
    let seek_head = |at: u64| {
        el(
            SEEK_HEAD,
            &el(
                0x4dbb,
                &[el(0x53ab, &id_bytes(CUES)), u(0x53ac, at)].concat(),
            ),
        )
    };
    let mut at = (seek_head(0).len() + info().len() + tracks.len()) as u64;
    let mut starts = vec![];
    for c in &clusters {
        starts.push(at);
        at += c.len() as u64;
    }
    let cues = el(
        CUES,
        &[
            cue(0, 1, starts[0]),
            cue(60_000, 1, starts[1]),
            cue(120_000, 1, starts[2]),
        ]
        .concat(),
    );
    let bytes = file(&[&[seek_head(at), info(), tracks][..], &clusters, &[cues]].concat());
    let mut demux = MkvDemuxer::from_bytes(bytes).unwrap();
    assert!(demux.has_cues());
    demux
        .subtitle_only_from(1, Duration::from_secs(60), Duration::from_secs(70))
        .unwrap();
    let p = demux.read_packet().unwrap().expect("expected target cue");
    assert_eq!(p.data, b"target");
    assert!(demux.read_packet().unwrap().is_none());
}

#[test]
fn subtitle_replay_bound_includes_the_tracks_codec_delay() {
    let bytes = file(&[
        info(),
        el(
            TRACKS,
            &track(2, 17, "S_TEXT/UTF8", &[u(0x56aa, 1_000_000_000)]),
        ),
        cluster(34_000, &[block(2, i16::MIN, 0x80, b"delayed subtitle")]),
    ]);
    let mut demux = MkvDemuxer::from_bytes(bytes).unwrap();
    demux.subtitle_only(0, Duration::from_secs(1)).unwrap();
    let p = demux
        .read_packet()
        .unwrap()
        .expect("codec delay puts this cue before the seek destination");
    assert_eq!(p.pts, Some(232));
}

#[test]
fn subtitle_scan_can_resume_after_its_temporary_time_limit() {
    let bytes = file(&[
        info(),
        el(TRACKS, &track(1, 17, "S_TEXT/UTF8", &[])),
        cluster(0, &[block(1, 0, 0x80, b"first")]),
        cluster(100_000, &[block(1, 0, 0x80, b"later")]),
    ]);
    let mut demux = MkvDemuxer::from_bytes(bytes).unwrap();
    demux.subtitle_only(0, Duration::from_secs(1)).unwrap();
    assert_eq!(demux.read_packet().unwrap().unwrap().data, b"first");
    assert!(demux.read_packet().unwrap().is_none());
    demux.subtitle_until(Duration::from_secs(100));
    assert_eq!(demux.read_packet().unwrap().unwrap().data, b"later");
    assert!(demux.read_packet().unwrap().is_none());
}

#[test]
fn subtitle_only_until_byte_stops_strictly_before_main_demux_position_and_skips_attachments() {
    let info = info();
    let tracks = el(
        TRACKS,
        &[
            track(1, 1, "V_MPEG4/ISO/AVC", &[]),
            track(2, 17, "S_TEXT/UTF8", &[]),
        ]
        .concat(),
    );
    let attach = el(
        ATTACHMENTS,
        &el(
            0x61a7,
            &[
                el(0x466e, b"font.ttf"),
                el(0x4660, b"font/ttf"),
                el(0x465c, &[0xaa; 256]),
            ]
            .concat(),
        ),
    );
    let c0 = cluster(0, &[block(1, 0, 0x80, b"v0"), block(2, 0, 0x80, b"sub-0")]);
    let c1 = cluster(
        20_000,
        &[block(1, 0, 0x80, b"v1"), block(2, 0, 0x80, b"sub-20")],
    );
    let c2 = cluster(
        40_000,
        &[block(1, 0, 0x80, b"v2"), block(2, 0, 0x80, b"sub-40")],
    );
    let bytes = file(&[info, tracks, attach, c0, c1, c2]);
    let path = std::env::temp_dir().join(format!("rpv-mkv-sub-byte-{}.mkv", std::process::id()));
    std::fs::write(&path, &bytes).unwrap();

    let mut main = MkvDemuxer::open(&path).unwrap();
    assert_eq!(main.attachments().len(), 1);
    main.seek(Duration::from_secs(40), SeekMode::Keyframe)
        .unwrap();
    let boundary = main.byte_position();
    assert!(boundary > main.first_cluster_pos());

    let mut sub = MkvDemuxer::open_subtitle_only(&path).unwrap();
    assert!(
        sub.attachments().is_empty(),
        "open_subtitle_only must skip attachment payloads"
    );
    sub.subtitle_only_until_byte(1, Duration::ZERO, boundary)
        .unwrap();
    let mut pre = vec![];
    while let Some(pkt) = sub.read_packet().unwrap() {
        pre.push(pkt.data);
    }
    assert_eq!(pre, vec![b"sub-0".to_vec(), b"sub-20".to_vec()]);

    // Main demuxer owns everything from `boundary` onward with no overlap or gap.
    let mut post = vec![];
    while let Some(pkt) = main.read_packet().unwrap() {
        if pkt.stream == 1 {
            post.push(pkt.data);
        }
    }
    assert_eq!(post, vec![b"sub-40".to_vec()]);
    let _ = std::fs::remove_file(path);
}

#[test]
fn wavpack_frames_regain_their_block_headers() {
    use codec::resolve;
    assert_eq!(
        resolve("A_WAVPACK4", &[], 44100, 44100, 2, 0),
        (Codec::Other("wavpack".into()), Some(vec![0x10, 0x04]))
    );
    assert_eq!(
        resolve("A_WAVPACK4", &[0x07, 0x04], 44100, 44100, 2, 0),
        (Codec::Other("wavpack".into()), None)
    );
    let le = |v: u32| v.to_le_bytes();
    // One stereo block: samples, flags (initial and final), checksum, body.
    let single = [&le(4096)[..], &le(0x1800 | 0x11), &le(0xabcd), b"BODY"].concat();
    let blocks = wavpack_blocks(&single, &[0x07, 0x04]).unwrap();
    assert_eq!(&blocks[..4], b"wvpk");
    assert_eq!(blocks[4..8], le(4 + 24));
    assert_eq!(blocks[8..10], [0x07, 0x04]);
    assert_eq!(blocks[20..24], le(4096));
    assert_eq!(blocks[24..28], le(0x1811));
    assert_eq!(blocks[28..32], le(0xabcd));
    assert_eq!(&blocks[32..], b"BODY");
    // Two blocks of a multichannel frame carry their own sizes.
    let multi = [
        &le(10)[..],
        &le(0x800),
        &le(1),
        &le(2),
        b"AB",
        &le(0x1000),
        &le(2),
        &le(3),
        b"CDE",
    ]
    .concat();
    let blocks = wavpack_blocks(&multi, &[0x10, 0x04]).unwrap();
    assert_eq!(blocks.len(), 2 * 32 + 5);
    assert_eq!(&blocks[32..34], b"AB");
    assert_eq!(&blocks[34..38], b"wvpk");
    assert_eq!(blocks[54..58], le(10));
    assert_eq!(&blocks[66..], b"CDE");
    // Sizes past the frame and frames shorter than one block are left alone.
    let mut long = multi.clone();
    long[12..16].copy_from_slice(&le(1000));
    assert!(wavpack_blocks(&long, &[0x10, 0x04]).is_none());
    assert!(wavpack_blocks(&single[..10], &[0x10, 0x04]).is_none());
}

#[test]
fn chapters_come_from_the_default_edition_without_hidden_atoms() {
    // scripts/generate-mkv-chapters.sh: mkvmerge with tests/data/chapters.xml.
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/chapters.mkv");
    let demux = MkvDemuxer::open(&path).unwrap();
    let ms = |ms: u64| Duration::from_millis(ms);
    let got: Vec<_> = demux
        .chapters()
        .iter()
        .map(|c| (c.start, c.end, c.name.as_str()))
        .collect();
    assert_eq!(
        got,
        [
            (ms(0), None, "Abertura"),
            (ms(400), Some(ms(800)), "Episódio"),
            (ms(800), None, "Encerramento"),
        ]
    );
}

#[test]
fn a_file_without_chapters_reports_none() {
    let bytes = file(&[
        info(),
        el(TRACKS, &pcm(1, &[])),
        cluster(0, &[block(1, 0, 0x80, &[0; 4])]),
    ]);
    assert!(MkvDemuxer::from_bytes(bytes).unwrap().chapters().is_empty());
}

/// Lists the chapters of a real file into `target/mkv-synthetic/chapters.txt`, to compare with
/// `ffprobe -show_chapters`:
/// `RPV_CHAPTERS_FILE=<file.mkv> cargo test -p rpv-mkv -- --ignored list_chapters`.
#[test]
#[ignore]
fn list_chapters() {
    let path = std::env::var_os("RPV_CHAPTERS_FILE").expect("RPV_CHAPTERS_FILE");
    let list: String = MkvDemuxer::open(Path::new(&path))
        .unwrap()
        .chapters()
        .iter()
        .map(|c| {
            format!(
                "start={} end={:?} title={}\n",
                c.start.as_nanos(),
                c.end.map(|e| e.as_nanos()),
                c.name
            )
        })
        .collect();
    save("chapters.txt", list.as_bytes());
}

#[test]
fn display_width_and_height_declare_the_picture_shape() {
    let shape_of = |video: &[Vec<u8>]| {
        let bytes = file(&[
            info(),
            el(
                TRACKS,
                &track(1, 1, "V_MPEG4/ISO/AVC", &[el(0xe0, &video.concat())]),
            ),
            cluster(0, &[block(1, 0, 0x80, b"key0")]),
        ]);
        let demux = MkvDemuxer::from_bytes(bytes).unwrap();
        let stream = demux.streams()[0].index;
        demux.display_shape(stream)
    };
    let pixels = [u(0xb0, 704), u(0xba, 480)];
    // Texhnolyze 01: stored 704x480, declared 16:9.
    let declared = [&pixels[..], &[u(0x54b0, 853), u(0x54ba, 480)]].concat();
    assert_eq!(shape_of(&declared), Some([853, 480]));
    // Any unit but "unknown" keeps the ratio.
    let ratio_unit = [&pixels[..], &[u(0x54b0, 16), u(0x54ba, 9), u(0x54b2, 3)]].concat();
    assert_eq!(shape_of(&ratio_unit), Some([16, 9]));
    // Without the elements, with a zero, one missing or an unknown unit: square pixels.
    assert_eq!(shape_of(&pixels), None);
    let zero = [&pixels[..], &[u(0x54b0, 0), u(0x54ba, 480)]].concat();
    assert_eq!(shape_of(&zero), None);
    let only_width = [&pixels[..], &[u(0x54b0, 853)]].concat();
    assert_eq!(shape_of(&only_width), None);
    let unknown = [&pixels[..], &[u(0x54b0, 853), u(0x54ba, 480), u(0x54b2, 4)]].concat();
    assert_eq!(shape_of(&unknown), None);
    // The stored size is untouched.
    let bytes = file(&[
        info(),
        el(
            TRACKS,
            &track(1, 1, "V_MPEG4/ISO/AVC", &[el(0xe0, &declared.concat())]),
        ),
        cluster(0, &[block(1, 0, 0x80, b"key0")]),
    ]);
    let demux = MkvDemuxer::from_bytes(bytes).unwrap();
    assert_eq!(
        (demux.streams()[0].width, demux.streams()[0].height),
        (704, 480)
    );
}

#[test]
fn detects_dolby_vision_profile_from_block_addition_mapping() {
    let mapping = el(
        0x41e4,
        &[
            u(0x41e7, u32::from_be_bytes(*b"dvvC") as u64),
            el(0x41ed, &[1, 0, 5 << 1, 0x01, 0x00, 0, 0, 0]),
        ]
        .concat(),
    );
    let bytes = file(&[
        info(),
        el(TRACKS, &track(1, 1, "V_MPEGH/ISO/HEVC", &[mapping])),
        cluster(0, &[block(1, 0, 0x80, b"key0")]),
    ]);
    let demux = MkvDemuxer::from_bytes(bytes).unwrap();
    assert_eq!(demux.dolby_vision_profile(0), Some(5));
}

/// Minimal valid H.264 High profile `avcC` extradata with `max_num_reorder_frames` signaled
/// (or High-profile DPB default > 2), so `reorder::depth` reports a non-zero reorder depth.
fn avcc_high_reordered() -> Vec<u8> {
    // High profile (100), level 3.1 (31), no VUI -> reorder::depth derives DPB default = 16.
    // SPS RBSP: profile_idc=100, flags=0, level=31, seq_param_set_id=0 (1), chroma=1 (010),
    // bit_depth_luma=0 (1), bit_depth_chroma=0 (1), qpprime=0, seq_scaling=0,
    // log2_max_frame_num=0 (1), poc_type=0 (1), log2_max_poc=0 (1),
    // max_num_ref_frames=2 (011), gaps=0, pic_width_mbs=15 (000010000),
    // pic_height=15 (000010000), frame_mbs_only=1, direct_8x8=1, crop=0, vui=0.
    let mut bits: Vec<u8> = Vec::new();
    let mut push_bits = |val: u32, n: usize| {
        for i in (0..n).rev() {
            bits.push(((val >> i) & 1) as u8);
        }
    };
    let push_ue = |bits: &mut Vec<u8>, val: u32| {
        let code = val + 1;
        let len = 32 - code.leading_zeros() as usize;
        for _ in 0..len - 1 {
            bits.push(0);
        }
        for i in (0..len).rev() {
            bits.push(((code >> i) & 1) as u8);
        }
    };
    push_bits(100, 8); // profile_idc = High
    push_bits(0, 8); // constraints
    push_bits(31, 8); // level_idc = 3.1
    push_ue(&mut bits, 0); // sps_id
    push_ue(&mut bits, 1); // chroma_format_idc = 4:2:0
    push_ue(&mut bits, 0); // bit_depth_luma_minus8
    push_ue(&mut bits, 0); // bit_depth_chroma_minus8
    bits.push(0); // qpprime_y_zero_transform_bypass
    bits.push(0); // seq_scaling_matrix_present
    push_ue(&mut bits, 0); // log2_max_frame_num_minus4
    push_ue(&mut bits, 0); // pic_order_cnt_type
    push_ue(&mut bits, 0); // log2_max_pic_order_cnt_lsb_minus4
    push_ue(&mut bits, 2); // max_num_ref_frames
    bits.push(0); // gaps_in_frame_num_value_allowed
    push_ue(&mut bits, 15); // pic_width_in_mbs_minus1
    push_ue(&mut bits, 15); // pic_height_in_map_units_minus1
    bits.push(1); // frame_mbs_only_flag
    bits.push(1); // direct_8x8_inference_flag
    bits.push(0); // frame_cropping_flag
    bits.push(0); // vui_parameters_present_flag
    bits.push(1); // rbsp stop bit
    while !bits.len().is_multiple_of(8) {
        bits.push(0);
    }
    let mut sps = vec![0x67u8];
    for chunk in bits.chunks(8) {
        sps.push(chunk.iter().fold(0u8, |acc, &b| (acc << 1) | b));
    }
    let mut avcc = vec![1, 100, 0, 31, 0xff, 0xe1];
    avcc.extend_from_slice(&(sps.len() as u16).to_be_bytes());
    avcc.extend_from_slice(&sps);
    avcc.push(0); // 0 PPS
    avcc
}

#[test]
fn first_ticks_reads_across_b_frames_and_guards_timestamp_overflow() {
    let avcc = avcc_high_reordered();
    assert!(reorder::depth(&Codec::H264, &avcc).unwrap_or(0) >= 2);
    let vtrack = track(
        1,
        1,
        "V_MPEG4/ISO/AVC",
        &[
            el(0x63a2, &avcc),
            el(0xe0, &[u(0xb0, 256), u(0xba, 256)].concat()),
        ],
    );
    // Reordered video starting at 0 ms: coding order I(120), P(240), B(0), B(40).
    let at_zero = file(&[
        info(),
        el(TRACKS, &vtrack),
        cluster(
            0,
            &[
                block(1, 120, 0x80, b"I"),
                block(1, 240, 0x00, b"P"),
                block(1, 0, 0x00, b"B0"),
                block(1, 40, 0x00, b"B1"),
            ],
        ),
    ]);
    let demux = MkvDemuxer::from_bytes(at_zero).unwrap();
    assert_eq!(demux.start_time(), None);

    // Shifted B-frame stream starting at 10_000 ms: coding order I(10120), P(10240), B(10000).
    let shifted = file(&[
        info(),
        el(TRACKS, &vtrack),
        cluster(
            10_000,
            &[
                block(1, 120, 0x80, b"I"),
                block(1, 240, 0x00, b"P"),
                block(1, 0, 0x00, b"B0"),
                block(1, 40, 0x00, b"B1"),
            ],
        ),
    ]);
    let demux = MkvDemuxer::from_bytes(shifted).unwrap();
    assert_eq!(demux.start_time(), Some(Duration::from_millis(10_000)));

    // Extreme cluster timestamp near i64::MAX with positive relative offset must not overflow.
    let overflow = file(&[
        info(),
        el(TRACKS, &vtrack),
        cluster(i64::MAX as u64, &[block(1, 100, 0x80, b"I")]),
    ]);
    let demux = MkvDemuxer::from_bytes(overflow).unwrap();
    assert_eq!(demux.start_time(), None);
}

#[test]
fn duration_is_end_time_measures_last_cluster_with_and_without_cues() {
    let make_split = |header_duration_ms: f64, with_cues: bool| {
        let info_el = el(
            INFO,
            &[u(0x2ad7b1, 1_000_000), f(0x4489, header_duration_ms)].concat(),
        );
        let tracks = el(
            TRACKS,
            &track(
                1,
                1,
                "V_MPEG4/ISO/AVC",
                &[
                    u(0x23e383, 1_000_000_000), // 1 s default frame duration
                    el(0xe0, &[u(0xb0, 64), u(0xba, 64)].concat()),
                ],
            ),
        );
        // Actual media spans [10_000 ms, 40_000 ms) -> length 30_000 ms, end 40_000 ms.
        let c0 = cluster(10_000, &[block(1, 0, 0x80, b"k0")]);
        let c1 = cluster(25_000, &[block(1, 0, 0x80, b"k1")]);
        let c2 = cluster(39_000, &[block(1, 0, 0x80, b"k2")]);
        if !with_cues {
            return file(&[info_el, tracks, c0, c1, c2]);
        }
        let seek_head = |at: u64| {
            el(
                SEEK_HEAD,
                &el(
                    0x4dbb,
                    &[el(0x53ab, &id_bytes(CUES)), u(0x53ac, at)].concat(),
                ),
            )
        };
        let off0 = (seek_head(0).len() + info_el.len() + tracks.len()) as u64;
        let off1 = off0 + c0.len() as u64;
        let cues_off = off1 + c1.len() as u64 + c2.len() as u64;
        // Last cue at 25_000 ms: notice 30_000 >= 25_000 would fool a cue-only heuristic,
        // while measuring the last cluster at 39_000 + 1_000 = 40_000 ms separates 30s vs 40s!
        let cue = |t: u64, pos: u64| {
            el(
                0xbb,
                &[u(0xb3, t), el(0xb7, &[u(0xf7, 1), u(0xf1, pos)].concat())].concat(),
            )
        };
        let cues = el(CUES, &[cue(10_000, off0), cue(25_000, off1)].concat());
        file(&[seek_head(cues_off), info_el, tracks, c0, c1, c2, cues])
    };

    for with_cues in [true, false] {
        // mkvmerge writes length (30 s): must stay 30 s.
        let len_demux = MkvDemuxer::from_bytes(make_split(30_000.0, with_cues)).unwrap();
        assert_eq!(len_demux.start_time(), Some(Duration::from_secs(10)));
        assert_eq!(
            len_demux.duration(),
            Some(Duration::from_secs(30)),
            "with_cues={with_cues} length"
        );
        // FFmpeg writes end time (40 s): must become 30 s (40 s - 10 s).
        let end_demux = MkvDemuxer::from_bytes(make_split(40_000.0, with_cues)).unwrap();
        assert_eq!(end_demux.start_time(), Some(Duration::from_secs(10)));
        assert_eq!(
            end_demux.duration(),
            Some(Duration::from_secs(30)),
            "with_cues={with_cues} end"
        );
    }
}

#[test]
fn opus_seek_pre_roll_enqueues_only_audio_without_backing_up_video_gop() {
    let tracks = el(
        TRACKS,
        &[
            track(
                1,
                1,
                "V_MPEG4/ISO/AVC",
                &[el(0xe0, &[u(0xb0, 64), u(0xba, 64)].concat())],
            ),
            track(
                2,
                2,
                "A_OPUS",
                &[
                    u(0x56bb, 80_000_000), // 80 ms SeekPreRoll
                    audio(48000.0, &[]),
                ],
            ),
        ]
        .concat(),
    );
    // Opus 20 ms single-frame TOC byte (config 16 -> 10ms? No: config 17 -> 20ms, code 0 -> 1 frame = 0x88).
    let opus_pkt = |tag: u8| [0x88u8, tag, 0, 0];
    let c0 = cluster(
        0,
        &[
            block(1, 0, 0x80, b"vid_key_0"),
            block(2, 0, 0x80, &opus_pkt(0)),
        ],
    );
    let c1 = cluster(
        4000,
        &[
            block(1, 0, 0x00, b"vid_inter_4000"),
            block(2, 880, 0x80, &opus_pkt(1)), // 4880 ms (before pre-roll)
            block(2, 900, 0x80, &opus_pkt(2)), // 4900 ms (ends at 4920 -> excluded)
            block(2, 920, 0x80, &opus_pkt(3)), // 4920 ms (in [4920, 5000))
            block(2, 940, 0x80, &opus_pkt(4)), // 4940 ms
            block(2, 960, 0x80, &opus_pkt(5)), // 4960 ms
            block(2, 980, 0x80, &opus_pkt(6)), // 4980 ms
            block(1, 960, 0x00, b"vid_inter_4960"),
        ],
    );
    let c2 = cluster(
        5000,
        &[
            block(1, 0, 0x80, b"vid_key_5000"),
            block(2, 0, 0x80, &opus_pkt(7)),  // 5000 ms
            block(2, 20, 0x80, &opus_pkt(8)), // 5020 ms
        ],
    );
    let seek_head = |at: u64| {
        el(
            SEEK_HEAD,
            &el(
                0x4dbb,
                &[el(0x53ab, &id_bytes(CUES)), u(0x53ac, at)].concat(),
            ),
        )
    };
    let off0 = (seek_head(0).len() + info().len() + tracks.len()) as u64;
    let off2 = off0 + c0.len() as u64 + c1.len() as u64;
    let cues_off = off2 + c2.len() as u64;
    let cue = |t: u64, pos: u64| {
        el(
            0xbb,
            &[u(0xb3, t), el(0xb7, &[u(0xf7, 1), u(0xf1, pos)].concat())].concat(),
        )
    };
    let cues = el(CUES, &[cue(0, off0), cue(5000, off2)].concat());
    let bytes = file(&[seek_head(cues_off), info(), tracks, c0, c1, c2, cues]);

    let mut demux = MkvDemuxer::from_bytes(bytes).unwrap();
    demux
        .seek(Duration::from_millis(5000), SeekMode::Keyframe)
        .unwrap();
    let packets = all(&mut demux);
    let audio_pts: Vec<i64> = packets
        .iter()
        .filter(|p| p.stream == 1)
        .map(|p| p.pts.unwrap())
        .collect();
    assert_eq!(audio_pts, [4920, 4940, 4960, 4980, 5000, 5020]);
    let video: Vec<(&[u8], Option<i64>, bool)> = packets
        .iter()
        .filter(|p| p.stream == 0)
        .map(|p| (p.data.as_slice(), p.pts, p.keyframe))
        .collect();
    assert_eq!(video, [(&b"vid_key_5000"[..], Some(5000), true)]);
}

#[test]
fn eac3_lacing_parses_variable_frame_durations_from_syncframe_headers() {
    let eac3_frame = |fscod: u8, numblkscod: u8| -> [u8; 8] {
        // Sync 0x0b77, strmtyp=0, sub=0, frmsiz=3 (8 bytes), byte4 = (fscod<<6)|(numblkscod<<4), byte5 = bsid 16 (16<<3 = 0x80)
        [
            0x0b,
            0x77,
            0x00,
            0x03,
            (fscod << 6) | (numblkscod << 4),
            16 << 3,
            0x00,
            0x00,
        ]
    };
    let frames = [
        eac3_frame(0, 0), // 1 block  = 256 samples  -> 5 ms at 48 kHz
        eac3_frame(0, 1), // 2 blocks = 512 samples  -> 10 ms
        eac3_frame(0, 2), // 3 blocks = 768 samples  -> 16 ms
        eac3_frame(0, 3), // 6 blocks = 1536 samples -> 32 ms
        eac3_frame(3, 0), // fscod=3 half-rate -> always 6 blocks = 1536 samples -> 32 ms
    ];
    let mut payload = vec![(frames.len() - 1) as u8]; // fixed lacing: 5 frames of 8 bytes each
    for frame in &frames {
        payload.extend_from_slice(frame);
    }
    let bytes = file(&[
        info(),
        el(TRACKS, &track(1, 2, "A_EAC3", &[audio(48000.0, &[])])),
        cluster(0, &[block(1, 0, 0x80 | 0x04, &payload)]),
    ]);
    let mut demux = MkvDemuxer::from_bytes(bytes).unwrap();
    let got: Vec<(Option<i64>, Option<i64>)> = all(&mut demux)
        .into_iter()
        .map(|p| (p.pts, p.duration))
        .collect();
    assert_eq!(
        got,
        [
            (Some(0), Some(5)),
            (Some(5), Some(10)),
            (Some(15), Some(16)),
            (Some(31), Some(32)),
            (Some(63), Some(32)),
        ]
    );
}

#[test]
fn seek_uses_cue_relative_position_and_cue_block_number_within_cluster() {
    let tracks = el(
        TRACKS,
        &track(
            1,
            1,
            "V_MPEG4/ISO/AVC",
            &[el(0xe0, &[u(0xb0, 64), u(0xba, 64)].concat())],
        ),
    );
    let ts_el = u(TIMESTAMP, 0);
    let b1 = block(1, 0, 0x80, b"k0");
    let b2 = block(1, 500, 0x00, b"p1");
    let b3 = block(1, 1000, 0x80, b"k2");
    let b4 = block(1, 1500, 0x00, b"p3");
    let b5 = block(1, 2000, 0x80, b"k4");
    let rel_b3 = (ts_el.len() + b1.len() + b2.len()) as u64;
    let rel_b5 = rel_b3 + (b3.len() + b4.len()) as u64;
    let single_cluster = el(CLUSTER, &[ts_el, b1, b2, b3, b4, b5].concat());
    let seek_head = |at: u64| {
        el(
            SEEK_HEAD,
            &el(
                0x4dbb,
                &[el(0x53ab, &id_bytes(CUES)), u(0x53ac, at)].concat(),
            ),
        )
    };
    let cluster_off = (seek_head(0).len() + info().len() + tracks.len()) as u64;
    let cues_off = cluster_off + single_cluster.len() as u64;

    // Mode 1: CueRelativePosition jumps directly to block 3 and block 5.
    let cue_rel = |t: u64, rel: u64| {
        el(
            0xbb,
            &[
                u(0xb3, t),
                el(
                    0xb7,
                    &[u(0xf7, 1), u(0xf1, cluster_off), u(0xf0, rel)].concat(),
                ),
            ]
            .concat(),
        )
    };
    let cues_rel = el(
        CUES,
        &[cue_rel(0, 0), cue_rel(1000, rel_b3), cue_rel(2000, rel_b5)].concat(),
    );
    let mut demux = MkvDemuxer::from_bytes(file(&[
        seek_head(cues_off),
        info(),
        tracks.clone(),
        single_cluster.clone(),
        cues_rel,
    ]))
    .unwrap();
    demux
        .seek(Duration::from_millis(1200), SeekMode::Keyframe)
        .unwrap();
    let first = demux.read_packet().unwrap().unwrap();
    assert_eq!((first.pts, first.data.as_slice()), (Some(1000), &b"k2"[..]));
    demux
        .seek(Duration::from_millis(2000), SeekMode::Keyframe)
        .unwrap();
    let first = demux.read_packet().unwrap().unwrap();
    assert_eq!((first.pts, first.data.as_slice()), (Some(2000), &b"k4"[..]));

    // Mode 2: CueBlockNumber (1-based) without CueRelativePosition.
    let cue_num = |t: u64, num: u64| {
        el(
            0xbb,
            &[
                u(0xb3, t),
                el(
                    0xb7,
                    &[u(0xf7, 1), u(0xf1, cluster_off), u(0x5378, num)].concat(),
                ),
            ]
            .concat(),
        )
    };
    let cues_num = el(
        CUES,
        &[cue_num(0, 1), cue_num(1000, 3), cue_num(2000, 5)].concat(),
    );
    let mut demux = MkvDemuxer::from_bytes(file(&[
        seek_head(cues_off),
        info(),
        tracks.clone(),
        single_cluster.clone(),
        cues_num,
    ]))
    .unwrap();
    demux
        .seek(Duration::from_millis(1000), SeekMode::Keyframe)
        .unwrap();
    let first = demux.read_packet().unwrap().unwrap();
    assert_eq!((first.pts, first.data.as_slice()), (Some(1000), &b"k2"[..]));
    demux
        .seek(Duration::from_millis(2000), SeekMode::Keyframe)
        .unwrap();
    let first = demux.read_packet().unwrap().unwrap();
    assert_eq!((first.pts, first.data.as_slice()), (Some(2000), &b"k4"[..]));

    // Mode 3: Corrupt CueRelativePosition falls back cleanly to cluster start.
    let cues_bad = el(CUES, &[cue_rel(1000, 999_999)].concat());
    let mut demux = MkvDemuxer::from_bytes(file(&[
        seek_head(cues_off),
        info(),
        tracks,
        single_cluster,
        cues_bad,
    ]))
    .unwrap();
    demux
        .seek(Duration::from_millis(1000), SeekMode::Keyframe)
        .unwrap();
    let first = demux.read_packet().unwrap().unwrap();
    assert_eq!((first.pts, first.data.as_slice()), (Some(0), &b"k0"[..]));
}

#[allow(clippy::too_many_arguments)]
fn make_linked_segment(
    uid: [u8; 16],
    prev: Option<[u8; 16]>,
    next: Option<[u8; 16]>,
    duration_ms: f64,
    tag: &[u8],
    fonts: &[(&str, &[u8])],
    chapters_el: Option<Vec<u8>>,
    times_ms: &[u64],
) -> Vec<u8> {
    let mut info_parts = vec![
        u(0x2ad7b1, 1_000_000),
        f(0x4489, duration_ms),
        el(0x73a4, &uid),
    ];
    if let Some(p) = prev {
        info_parts.push(el(0x3cb923, &p));
    }
    if let Some(n) = next {
        info_parts.push(el(0x3eb923, &n));
    }
    let tracks = el(
        TRACKS,
        &[
            track(
                1,
                1,
                "V_MPEG4/ISO/AVC",
                &[el(0xe0, &[u(0xb0, 64), u(0xba, 64)].concat())],
            ),
            pcm(2, &[]),
        ]
        .concat(),
    );
    let mut seg_parts = vec![el(INFO, &info_parts.concat()), tracks];
    if !fonts.is_empty() {
        let files: Vec<Vec<u8>> = fonts
            .iter()
            .enumerate()
            .map(|(i, &(name, data))| {
                el(
                    0x61a7,
                    &[
                        s(0x466e, name),
                        s(0x4660, "font/ttf"),
                        u(0x46ae, i as u64 + 1),
                        el(0x465c, data),
                    ]
                    .concat(),
                )
            })
            .collect();
        seg_parts.push(el(ATTACHMENTS, &files.concat()));
    }
    if let Some(ch) = chapters_el {
        seg_parts.push(ch);
    }
    for &t in times_ms {
        let mut vdata = tag.to_vec();
        vdata.extend_from_slice(&(t as u32).to_be_bytes());
        seg_parts.push(cluster(
            t,
            &[block(1, 0, 0x80, &vdata), block(2, 0, 0x80, tag)],
        ));
    }
    file(&seg_parts)
}

#[test]
fn linked_mkv_ordered_chapters_plays_op_ep_ed_merges_fonts_and_degrades_on_missing() {
    let dir = std::env::temp_dir().join(format!(
        "rpv-linked-ordered-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();

    let op_uid = [0x11u8; 16];
    let ep_uid = [0x22u8; 16];
    let ed_uid = [0x33u8; 16];

    let atom = |start_ms: u64, end_ms: u64, name: &str, seg_uid: Option<[u8; 16]>| {
        let mut parts = vec![
            u(0x91, start_ms * 1_000_000),
            u(0x92, end_ms * 1_000_000),
            el(0x80, &s(0x85, name)),
        ];
        if let Some(uid) = seg_uid {
            parts.push(el(0x6e67, &uid));
        }
        el(0xb6, &parts.concat())
    };
    let ordered_chapters = el(
        CHAPTERS,
        &el(
            0x45b9,
            &[
                u(0x45db, 1), // EditionFlagDefault
                u(0x45dd, 1), // EditionFlagOrdered
                atom(0, 1000, "OP", Some(op_uid)),
                atom(0, 2000, "Episode", Some(ep_uid)),
                atom(0, 1000, "ED", Some(ed_uid)),
            ]
            .concat(),
        ),
    );

    let op_bytes = make_linked_segment(
        op_uid,
        None,
        None,
        1000.0,
        b"OP",
        &[("op.ttf", b"OPFONT"), ("shared.ttf", b"SHARED")],
        None,
        &[0, 500],
    );
    let ep_bytes = make_linked_segment(
        ep_uid,
        None,
        None,
        2000.0,
        b"EP",
        &[("ep.ttf", b"EPFONT"), ("shared.ttf", b"SHARED")],
        Some(ordered_chapters),
        &[0, 1000],
    );
    let ed_bytes = make_linked_segment(
        ed_uid,
        None,
        None,
        1000.0,
        b"ED",
        &[("ed.ttf", b"EDFONT"), ("shared.ttf", b"SHARED")],
        None,
        &[0, 500],
    );

    let op_path = dir.join("00_op.mkv");
    let ep_path = dir.join("01_ep.mkv");
    let ed_path = dir.join("02_ed.mkv");
    std::fs::write(&op_path, &op_bytes).unwrap();
    std::fs::write(&ep_path, &ep_bytes).unwrap();
    std::fs::write(&ed_path, &ed_bytes).unwrap();

    // 1. All 3 linked segments present: OP + EP + ED.
    let mut linked = LinkedMkvDemuxer::open(&ep_path).unwrap();
    assert!(linked.is_linked());
    assert!(linked.missing_segments().is_empty());
    assert!(linked.has_stream_segments());
    assert_eq!(linked.keyframe_times(), None);
    assert_eq!(linked.duration(), Some(Duration::from_millis(4000)));
    let chs: Vec<_> = linked
        .chapters()
        .iter()
        .map(|c| (c.start, c.end, c.name.as_str()))
        .collect();
    assert_eq!(
        chs,
        [
            (
                Duration::from_millis(0),
                Some(Duration::from_millis(1000)),
                "OP"
            ),
            (
                Duration::from_millis(1000),
                Some(Duration::from_millis(3000)),
                "Episode",
            ),
            (
                Duration::from_millis(3000),
                Some(Duration::from_millis(4000)),
                "ED",
            ),
        ]
    );
    let att_names: Vec<&str> = linked
        .attachments()
        .iter()
        .map(|a| a.name.as_str())
        .collect();
    assert_eq!(att_names, ["ep.ttf", "shared.ttf", "op.ttf", "ed.ttf"]);

    let mut video_timeline = Vec::new();
    let mut video_epochs = Vec::new();
    while let Some(pkt) = linked.read_packet().unwrap() {
        if pkt.stream == 0 {
            let epoch = linked.packet_stream_info(0).unwrap().epoch;
            video_timeline.push((pkt.pts.unwrap(), pkt.data[..2].to_vec()));
            video_epochs.push(epoch);
        }
    }
    assert_eq!(
        video_timeline,
        [
            (0, b"OP".to_vec()),
            (500, b"OP".to_vec()),
            (1000, b"EP".to_vec()),
            (2000, b"EP".to_vec()),
            (3000, b"ED".to_vec()),
            (3500, b"ED".to_vec()),
        ]
    );
    assert_eq!(video_epochs, [0, 0, 1, 1, 2, 2]);

    // Seek directly into ED (3500 ms), then back into OP (500 ms).
    linked
        .seek(Duration::from_millis(3500), SeekMode::Keyframe)
        .unwrap();
    let pkt = linked.read_packet().unwrap().unwrap();
    assert_eq!(
        (pkt.stream, pkt.pts, &pkt.data[..2]),
        (0, Some(3500), &b"ED"[..])
    );
    linked
        .seek(Duration::from_millis(500), SeekMode::Keyframe)
        .unwrap();
    let pkt = linked.read_packet().unwrap().unwrap();
    assert_eq!(
        (pkt.stream, pkt.pts, &pkt.data[..2]),
        (0, Some(500), &b"OP"[..])
    );

    // 2. Remove OP sibling: must degrade gracefully without erroring and play EP + ED.
    std::fs::remove_file(&op_path).unwrap();
    let mut degraded = LinkedMkvDemuxer::open(&ep_path).unwrap();
    assert!(degraded.is_linked());
    assert_eq!(degraded.missing_segments(), &[op_uid]);
    assert_eq!(degraded.duration(), Some(Duration::from_millis(3000)));
    let video_tags: Vec<(i64, Vec<u8>)> = all(&mut degraded)
        .into_iter()
        .filter(|p| p.stream == 0)
        .map(|p| (p.pts.unwrap(), p.data[..2].to_vec()))
        .collect();
    assert_eq!(
        video_tags,
        [
            (0, b"EP".to_vec()),
            (1000, b"EP".to_vec()),
            (2000, b"ED".to_vec()),
            (2500, b"ED".to_vec()),
        ]
    );

    // 3. Hard segment linking via SegmentUID / PrevUID / NextUID.
    let dir2 = std::env::temp_dir().join(format!(
        "rpv-linked-chain-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir2).unwrap();
    let p1_uid = [0xaa; 16];
    let p2_uid = [0xbb; 16];
    let p1_path = dir2.join("part1.mkv");
    let p2_path = dir2.join("part2.mkv");
    std::fs::write(
        &p1_path,
        make_linked_segment(
            p1_uid,
            None,
            Some(p2_uid),
            1000.0,
            b"P1",
            &[("p1.ttf", b"1")],
            None,
            &[0, 500],
        ),
    )
    .unwrap();
    std::fs::write(
        &p2_path,
        make_linked_segment(
            p2_uid,
            Some(p1_uid),
            None,
            1000.0,
            b"P2",
            &[("p2.ttf", b"2")],
            None,
            &[0, 500],
        ),
    )
    .unwrap();
    let mut chained = LinkedMkvDemuxer::open(&p2_path).unwrap();
    assert!(chained.is_linked());
    assert_eq!(chained.duration(), Some(Duration::from_millis(2000)));
    assert_eq!(
        chained
            .attachments()
            .iter()
            .map(|a| a.name.as_str())
            .collect::<Vec<_>>(),
        ["p1.ttf", "p2.ttf"]
    );
    let chain_video: Vec<(i64, Vec<u8>)> = all(&mut chained)
        .into_iter()
        .filter(|p| p.stream == 0)
        .map(|p| (p.pts.unwrap(), p.data[..2].to_vec()))
        .collect();
    assert_eq!(
        chain_video,
        [
            (0, b"P1".to_vec()),
            (500, b"P1".to_vec()),
            (1000, b"P2".to_vec()),
            (1500, b"P2".to_vec()),
        ]
    );

    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&dir2);
}

#[test]
fn linked_mkv_ordered_self_slices_cut_middle_range_and_respect_hidden_atoms() {
    let uid = [0x44u8; 16];
    let atom = |start_ms: u64, end_ms: u64, name: &str, hidden: bool| {
        let mut parts = vec![
            u(0x91, start_ms * 1_000_000),
            u(0x92, end_ms * 1_000_000),
            el(0x80, &s(0x85, name)),
        ];
        if hidden {
            parts.push(u(0x98, 1));
        }
        el(0xb6, &parts.concat())
    };
    // Play [1000..2000) (hidden) then [0..500) (visible), skipping [500..1000) and [2000..3000).
    let ordered = el(
        CHAPTERS,
        &el(
            0x45b9,
            &[
                u(0x45db, 1),
                u(0x45dd, 1),
                atom(1000, 2000, "ColdOpen", true),
                atom(0, 500, "Rewind", false),
            ]
            .concat(),
        ),
    );
    let bytes = make_linked_segment(
        uid,
        None,
        None,
        3000.0,
        b"SL",
        &[],
        Some(ordered),
        &[0, 500, 1000, 1500, 2000, 2500],
    );
    let mut demux = LinkedMkvDemuxer::from_bytes(bytes).unwrap();
    assert!(demux.is_linked());
    assert_eq!(demux.duration(), Some(Duration::from_millis(1500)));
    // Hidden chapter is played on the virtual timeline but omitted from `chapters()`.
    assert_eq!(demux.chapters().len(), 1);
    assert_eq!(demux.chapters()[0].name, "Rewind");
    assert_eq!(demux.chapters()[0].start, Duration::from_millis(1000));
    let video_pts: Vec<(i64, u32)> = all(&mut demux)
        .into_iter()
        .filter(|p| p.stream == 0)
        .map(|p| {
            let orig_t = u32::from_be_bytes(p.data[2..6].try_into().unwrap());
            (p.pts.unwrap(), orig_t)
        })
        .collect();
    assert_eq!(video_pts, [(0, 1000), (500, 1500), (1000, 0)]);
}
