//! Corrupt, truncated and mutated packets and files must produce errors, never panics.

mod common;
use common::*;
use rpv_core::{Codec, Demuxer, Error, SeekMode};
use rpv_wavpack::{Decoder, WvDemuxer, decode_packet};
use std::time::Duration;

fn invalid(result: rpv_core::Result<rpv_wavpack::Frame>, context: &str) {
    match result {
        Err(Error::Invalid(_)) => (),
        other => panic!(
            "{context}: expected Invalid, got {:?}",
            other.map(|f| f.frames())
        ),
    }
}

#[test]
fn damaged_packets_are_invalid() {
    for (name, _) in FIXTURES {
        let wv = load(name);
        let packet = &wv.packets[0];
        invalid(decode_packet(&[]), name);
        invalid(decode_packet(&packet[..32]), name);
        // Every truncation inside the first block loses samples or its metadata.
        for cut in (33..packet.len()).step_by(packet.len() / 40 + 1) {
            invalid(
                decode_packet(&packet[..cut]),
                &format!("{name} cut at {cut}"),
            );
        }
        let mut magic = packet.clone();
        magic[0] = b'x';
        invalid(decode_packet(&magic), name);
        let mut size = packet.clone();
        size[4..8].copy_from_slice(&(packet.len() as u32 * 2).to_le_bytes());
        invalid(decode_packet(&size), name);
        for samples in [0u32, 150_001, u32::MAX] {
            let mut bad = packet.clone();
            bad[20..24].copy_from_slice(&samples.to_le_bytes());
            invalid(decode_packet(&bad), name);
        }
        // Flipped residual bits change the samples, which the block checksum catches.
        let block_end = 8 + u32::from_le_bytes(packet[4..8].try_into().unwrap()) as usize;
        for at in [block_end / 2, block_end * 3 / 4] {
            let mut flipped = packet.clone();
            flipped[at] ^= 0x10;
            invalid(decode_packet(&flipped), &format!("{name} flip at {at}"));
        }
    }
}

#[test]
fn mixed_modulation_and_other_codecs_are_rejected() {
    let wv = load("stereo16");
    // A DSD header over PCM data, and a PCM header over DSD data.
    let mut dsd = wv.packets[0].clone();
    dsd[27] |= 0x80;
    invalid(decode_packet(&dsd), "PCM data in a DSD block");
    let mut pcm = load("dsd-high").packets[0].clone();
    pcm[27] &= 0x7f;
    invalid(decode_packet(&pcm), "DSD data in a PCM block");
    let mut info = wv.info.clone();
    info.codec = Codec::Other("tta".into());
    assert!(matches!(Decoder::new(&info), Err(Error::Unsupported(_))));
    let mut info = wv.info.clone();
    info.time_base.den = 0;
    assert!(matches!(Decoder::new(&info), Err(Error::Invalid(_))));
}

#[test]
fn the_demuxer_reports_the_stream_and_seeks() {
    let bytes = std::fs::read(data("stereo24.wv")).unwrap();
    let mut demux = WvDemuxer::from_bytes(bytes.clone()).unwrap();
    let info = demux.streams()[0].clone();
    assert_eq!(info.codec, Codec::Other("wavpack".into()));
    assert_eq!((info.sample_rate, info.channels), (8000, 2));
    assert_eq!(info.extradata.len(), 2);
    assert_eq!(demux.duration(), Some(Duration::from_secs_f64(1.2)));
    let mut pts = Vec::new();
    while let Some(packet) = demux.read_packet().unwrap() {
        assert_eq!(packet.pts, Some(pts.len() as i64 * 2048));
        pts.push(packet.pts.unwrap());
    }
    assert_eq!(pts.len(), 5);
    demux
        .seek(Duration::from_millis(600), SeekMode::Keyframe)
        .unwrap();
    assert_eq!(demux.read_packet().unwrap().unwrap().pts, Some(4096));
    demux.seek(Duration::ZERO, SeekMode::Exact).unwrap();
    assert_eq!(demux.read_packet().unwrap().unwrap().pts, Some(0));

    // Multichannel: blocks are grouped until the final one.
    let mut demux = WvDemuxer::from_bytes(std::fs::read(data("surround16.wv")).unwrap()).unwrap();
    assert_eq!(demux.streams()[0].channels, 6);
    let packet = demux.read_packet().unwrap().unwrap();
    assert_eq!(decode_packet(&packet.data).unwrap().channels, 6);

    // A truncated file keeps its complete packets; garbage is not WavPack.
    let mut truncated = WvDemuxer::from_bytes(bytes[..bytes.len() * 2 / 3].to_vec()).unwrap();
    let mut count = 0;
    while let Some(packet) = truncated.read_packet().unwrap() {
        decode_packet(&packet.data).unwrap();
        count += 1;
    }
    assert!((1..5).contains(&count), "{count}");
    assert!(matches!(
        WvDemuxer::from_bytes(b"RIFF....WAVEfmt ".repeat(4)),
        Err(Error::Invalid(_))
    ));
    assert!(WvDemuxer::from_bytes(Vec::new()).is_err());
}

/// Offset of the first block's DSD sub-block payload.
fn dsd_payload(packet: &[u8]) -> usize {
    let mut at = 32;
    loop {
        let id = packet[at];
        let mut size = usize::from(packet[at + 1]);
        at += 2;
        if id & 0x80 != 0 {
            size |= usize::from(u16::from_le_bytes([packet[at], packet[at + 1]])) << 8;
            at += 2;
        }
        if id & 0x3f == 0xe {
            return at;
        }
        at += size * 2;
    }
}

#[test]
fn damaged_dsd_packets_are_invalid() {
    for name in DSD_FIXTURES {
        let wv = load(name);
        let packet = &wv.packets[0];
        let block_end = 8 + u32::from_le_bytes(packet[4..8].try_into().unwrap()) as usize;
        let payload = dsd_payload(packet);
        // Cutting the coded bytes either runs the range coder dry or breaks the checksum.
        for cut in (payload..block_end).step_by((block_end - payload) / 30 + 1) {
            invalid(
                decode_packet(&packet[..cut]),
                &format!("{name} cut at {cut}"),
            );
        }
        let mut rate = packet.clone();
        rate[payload] = 31;
        invalid(decode_packet(&rate), &format!("{name} rate multiplier"));
        for mode in [2u8, 4, 255] {
            let mut bad = packet.clone();
            bad[payload + 1] = mode;
            invalid(decode_packet(&bad), &format!("{name} mode {mode}"));
        }
        let mut crc = packet.clone();
        crc[28] ^= 1;
        invalid(decode_packet(&crc), &format!("{name} checksum"));
        for at in [payload + 2, payload + 3, (payload + block_end) / 2] {
            for bit in [0x01, 0x10, 0x80] {
                let mut flipped = packet.clone();
                flipped[at] ^= bit;
                assert!(
                    decode_packet(&flipped).is_err(),
                    "{name}: flip {bit:#x} at {at} decoded"
                );
            }
        }
    }
}
