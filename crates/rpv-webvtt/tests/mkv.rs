//! The `S_TEXT/WEBVTT` Matroska path, including `BlockAdditions` parsed by `rpv-mkv`.

use rpv_core::{Codec, Demuxer, StreamKind};
use rpv_mkv::MkvDemuxer;
use rpv_webvtt::{Align, parse_codec_private, parse_mkv_cue, parse_webm_cue};

fn id_bytes(id: u64) -> Vec<u8> {
    let bytes = id.to_be_bytes();
    bytes[bytes.iter().position(|&b| b != 0).unwrap()..].to_vec()
}

fn el(id: u64, body: &[u8]) -> Vec<u8> {
    let mut out = id_bytes(id);
    out.push(0x01);
    out.extend_from_slice(&(body.len() as u64).to_be_bytes()[1..]);
    out.extend_from_slice(body);
    out
}

fn u(id: u64, value: u64) -> Vec<u8> {
    el(id, &value.to_be_bytes())
}

fn s(id: u64, value: &str) -> Vec<u8> {
    el(id, value.as_bytes())
}

fn open(id: u64, body: &[u8]) -> Vec<u8> {
    let mut out = id_bytes(id);
    out.extend([0x01, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff]);
    out.extend_from_slice(body);
    out
}

fn track() -> Vec<u8> {
    el(
        0xae,
        &[
            u(0xd7, 1),
            u(0x73c5, 1),
            u(0x83, 17),
            s(0x86, "S_TEXT/WEBVTT"),
            s(
                0x63a2,
                "WEBVTT\n\nSTYLE\n::cue { color: red }\n\nREGION\nid:fred width:40%\n",
            ),
        ]
        .concat(),
    )
}

fn block_group(text: &str, addition: &[u8]) -> Vec<u8> {
    el(
        0xa0,
        &[
            el(
                0xa1,
                &[&[0x81u8][..], &0i16.to_be_bytes(), &[0x80], text.as_bytes()].concat(),
            ),
            u(0x9b, 2000),
            el(
                0x75a1,
                &el(0xa6, &[u(0xee, 1), el(0xa5, addition)].concat()),
            ),
        ]
        .concat(),
    )
}

#[test]
fn block_additions_carry_settings_identifier_and_notes() {
    let header = el(
        0x1a45dfa3,
        &[u(0x4286, 1), s(0x4282, "webm"), u(0x4287, 4), u(0x4285, 2)].concat(),
    );
    let segment = [
        el(0x1549a966, &u(0x2ad7b1, 1_000_000)),
        el(0x1654ae6b, &track()),
        el(
            0x1f43b675,
            &[
                u(0xe7, 0),
                block_group(
                    "Hello <b>world</b>",
                    b"align:start line:0\nfirst\n\nNOTE hi",
                ),
                block_group("Second", b"\n\n"),
            ]
            .concat(),
        ),
    ]
    .concat();
    let bytes = [header, open(0x18538067, &segment)].concat();

    let mut demuxer = MkvDemuxer::from_bytes(bytes).expect("synthetic WebM opens");
    let stream = &demuxer.streams()[0];
    assert_eq!(stream.kind, StreamKind::Subtitle);
    assert_eq!(stream.codec, Codec::WebVtt);
    let global = parse_codec_private(&stream.extradata).expect("CodecPrivate parses");
    assert_eq!(global.styles, ["::cue { color: red }"]);
    assert_eq!(global.regions.len(), 1);
    assert_eq!(global.regions[0].id, "fred");

    let packet = demuxer.read_packet().unwrap().unwrap();
    assert_eq!((packet.pts, packet.duration), (Some(0), Some(2000)));
    let addition = demuxer
        .block_additions()
        .iter()
        .find(|addition| addition.id == 1)
        .expect("BlockAddID 1");
    let cue = parse_mkv_cue(&packet.data, Some(&addition.data), &global.regions, 0, 2000);
    assert_eq!(cue.identifier.as_deref(), Some("first"));
    assert_eq!(cue.settings.align, Align::Start);
    assert_eq!(cue.settings.line.expect("line").value, 0.0);
    assert_eq!(cue.notes, ["NOTE hi"]);
    assert_eq!(cue.plain_text(), "Hello world");

    let packet = demuxer.read_packet().unwrap().unwrap();
    assert_eq!(
        demuxer.block_additions(),
        [rpv_mkv::BlockAddition {
            id: 1,
            data: b"\n\n".to_vec()
        }]
    );
    let cue = parse_mkv_cue(
        &packet.data,
        Some(&b"\n\n"[..]),
        &global.regions,
        2000,
        4000,
    );
    assert_eq!(cue.identifier, None);
    assert_eq!(cue.settings, rpv_webvtt::Settings::default());
    assert_eq!(cue.plain_text(), "Second");
}

#[test]
fn ffmpeg_webm_layout_puts_identifier_and_settings_in_the_block() {
    let cue = parse_webm_cue(b"id1\nalign:end size:50%\ntext", 1000, 2500);
    assert_eq!(cue.identifier.as_deref(), Some("id1"));
    assert_eq!(cue.settings.align, Align::End);
    assert_eq!(cue.settings.size, 50.0);
    assert_eq!((cue.start_ms, cue.end_ms), (1000, 2500));
    assert_eq!(cue.plain_text(), "text");
}

#[test]
fn an_empty_codec_private_is_a_valid_global_document() {
    let document = parse_codec_private(&[]).expect("empty header");
    assert!(document.cues.is_empty());
    assert_eq!(document.header.signature, "");
}
