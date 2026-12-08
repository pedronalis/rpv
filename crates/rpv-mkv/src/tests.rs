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
fn seek_lands_on_a_video_keyframe_with_or_without_cues() {
    let mut demux = MkvDemuxer::from_bytes(seek_file(true)).unwrap();
    assert!(
        !demux.cues.is_empty() && demux.cues.iter().all(|c| c.1 == 1),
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
        el(
            TRACKS,
            &track(1, 1, "V_MPEGH/ISO/HEVC", &[mapping]),
        ),
        cluster(0, &[block(1, 0, 0x80, b"key0")]),
    ]);
    let demux = MkvDemuxer::from_bytes(bytes).unwrap();
    assert_eq!(demux.dolby_vision_profile(0), Some(5));
}
