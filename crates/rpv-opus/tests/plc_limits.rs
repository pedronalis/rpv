//! Bounds and timeline contracts shared by explicit loss, FEC and normal packets.
use rpv_core::{AudioDecoder, Demuxer, Packet};
use rpv_opus::Decoder;

fn decoder() -> Decoder {
    let demux = rpv_ogg::OggDemuxer::from_bytes(include_bytes!("data/trim.opus").to_vec()).unwrap();
    let mut info = demux.streams()[0].clone();
    info.extradata[10..12].fill(0);
    Decoder::new(&info).unwrap()
}
fn next_celt(pts: i64) -> Packet {
    let mut demux =
        rpv_ogg::OggDemuxer::from_bytes(include_bytes!("data/trim.opus").to_vec()).unwrap();
    let mut packet = demux.read_packet().unwrap().unwrap();
    packet.pts = Some(pts);
    packet.duration = Some(960);
    packet
}

#[test]
fn loss_over_120_ms_is_rejected_without_advancing_state() {
    let mut decoder = decoder();
    assert!(decoder.send_lost(Some(6000), Some(0)).is_err());
    assert!(decoder.receive().unwrap().is_none());
    decoder.send_lost(Some(960), None).unwrap();
    let frame = decoder.receive().unwrap().unwrap();
    assert_eq!(frame.pts, 0);
    assert_eq!(frame.samples.len() / frame.channels as usize, 960);
}

#[test]
fn loss_honors_discard_padding_at_the_container_tail() {
    let mut decoder = decoder();
    decoder.set_discard_padding_ns(2_500_000);
    decoder.send_lost(Some(960), Some(0)).unwrap();
    let frame = decoder.receive().unwrap().unwrap();
    assert_eq!(frame.samples.len() / frame.channels as usize, 840);
    decoder.send_lost(Some(960), None).unwrap();
    let next = decoder.receive().unwrap().unwrap();
    assert_eq!(next.pts, 960);
    assert_eq!(next.samples.len() / next.channels as usize, 960);
}

#[test]
fn zero_duration_loss_emits_no_audio_and_negative_duration_is_rejected() {
    let mut decoder = decoder();
    decoder.send_lost(Some(0), Some(0)).unwrap();
    assert!(decoder.receive().unwrap().is_none());
    assert!(decoder.send_lost(Some(-1), Some(0)).is_err());
}

#[test]
fn fec_without_redundancy_is_timestamped_before_the_following_packet() {
    let mut decoder = decoder();
    let packet = next_celt(1920);
    decoder
        .send_fec_for(&packet, packet.duration.unwrap() as usize)
        .unwrap();
    let recovered = decoder.receive().unwrap().unwrap();
    assert_eq!(recovered.pts, 960);
    assert_eq!(recovered.samples.len() / recovered.channels as usize, 960);
    decoder.send(&packet).unwrap();
    assert_eq!(decoder.receive().unwrap().unwrap().pts, 1920);
}

#[test]
fn dtx_uses_its_toc_duration_without_a_container_duration() {
    let mut decoder = decoder();
    let packet = Packet {
        stream: 0,
        pts: Some(0),
        dts: None,
        duration: None,
        keyframe: true,
        data: vec![0xf8],
    };
    decoder.send(&packet).unwrap();
    let frame = decoder.receive().unwrap().unwrap();
    assert_eq!(frame.samples.len() / frame.channels as usize, 960);
}

#[test]
fn all_send_paths_bound_retained_output_and_recover_after_drain() {
    let mut decoder = decoder();
    for _ in 0..64 {
        decoder.send_lost(Some(960), None).unwrap();
    }
    let packet = next_celt(64 * 960);
    assert!(
        decoder.send_lost(Some(960), None).is_err(),
        "loss queue was unbounded"
    );
    assert!(
        decoder.send_fec(&packet).is_err(),
        "FEC queue was unbounded"
    );
    assert!(decoder.send(&packet).is_err(), "normal queue was unbounded");
    let mut count = 0;
    while decoder.receive().unwrap().is_some() {
        count += 1;
    }
    assert_eq!(count, 64);
    decoder.send_lost(Some(960), None).unwrap();
    assert_eq!(decoder.receive().unwrap().unwrap().pts, 64 * 960);
}

#[test]
fn direct_silk_concealment_rejects_unbounded_and_invalid_sizes() {
    for channels in [1, 2] {
        let mut decoder = rpv_opus::SilkDecoder::new(channels);
        for samples in [6000, usize::MAX, 0, 121] {
            assert!(
                decoder.conceal_frame(samples).is_err(),
                "accepted {samples}"
            );
        }
        assert_eq!(decoder.conceal_frame(960).unwrap().len(), 960 * channels);
    }
}

#[test]
fn loss_duration_arithmetic_rejects_extreme_time_bases_without_panicking() {
    let demux = rpv_ogg::OggDemuxer::from_bytes(include_bytes!("data/trim.opus").to_vec()).unwrap();
    let mut info = demux.streams()[0].clone();
    info.time_base = rpv_core::Rational {
        num: i64::MAX,
        den: 1,
    };
    let mut decoder = Decoder::new(&info).unwrap();
    assert!(decoder.send_lost(Some(i64::MAX), Some(0)).is_err());
    assert!(decoder.receive().unwrap().is_none());
}

#[test]
fn short_encoded_dtx_frames_reuse_history_instead_of_silence() {
    for grouped in [false, true] {
        let mut actual = decoder();
        let mut expected = decoder();
        let mut demux =
            rpv_ogg::OggDemuxer::from_bytes(include_bytes!("data/trim.opus").to_vec()).unwrap();
        for _ in 0..8 {
            let packet = demux.read_packet().unwrap().unwrap();
            for decoder in [&mut actual, &mut expected] {
                decoder.send(&packet).unwrap();
                while decoder.receive().unwrap().is_some() {}
            }
        }
        let mut packet = next_celt(8 * 960);
        packet.duration = None;
        packet.data = if grouped {
            vec![0xfb, 2]
        } else {
            vec![0xf8, 0]
        };
        actual.send(&packet).unwrap();
        expected
            .send_lost(Some(if grouped { 1920 } else { 960 }), packet.pts)
            .unwrap();
        let a = actual.receive().unwrap().unwrap();
        let e = expected.receive().unwrap().unwrap();
        assert!(e.samples.iter().any(|x| x.abs() > 1e-6));
        assert_eq!(a.samples.len(), e.samples.len());
        assert!(a.samples == e.samples, "short encoded DTX became silence");
    }
}

#[test]
fn long_silk_fec_never_indexes_beyond_its_internal_frame() {
    for config in [2, 3] {
        let mut demux =
            rpv_ogg::OggDemuxer::from_bytes(include_bytes!("data/silk.opus").to_vec()).unwrap();
        let mut decoder = Decoder::new(&demux.streams()[0]).unwrap();
        for _ in 0..3 {
            let packet = demux.read_packet().unwrap().unwrap();
            decoder.send(&packet).unwrap();
            while decoder.receive().unwrap().is_some() {}
        }
        let duration = if config == 2 { 1920 } else { 2880 };
        let packet = Packet {
            stream: 0,
            pts: Some(9600),
            dts: None,
            duration: Some(duration),
            keyframe: true,
            data: vec![config << 3, 0, 0],
        };
        decoder
            .send_fec_for(&packet, packet.duration.unwrap() as usize)
            .unwrap();
        let frame = decoder.receive().unwrap().unwrap();
        assert_eq!(
            frame.samples.len() / frame.channels as usize,
            duration as usize
        );
    }
}

fn mixed_packet(celt: &Packet, silk: &Packet, pts: i64) -> Packet {
    let parsed = rpv_opus::packet::parse(&celt.data, false).unwrap();
    assert_eq!(parsed.frames.len(), 1);
    assert_eq!(celt.data[0] & 3, 0);
    let length = parsed.frames[0].data.len();
    let mut data = vec![celt.data[0]];
    if length < 252 {
        data.push(length as u8);
    } else {
        data.push((252 + (length & 3)) as u8);
        data.push(((length - 252 - (length & 3)) / 4) as u8);
    }
    data.extend_from_slice(&celt.data[1..]);
    data.extend_from_slice(&silk.data);
    Packet {
        stream: 0,
        pts: Some(pts),
        dts: None,
        duration: Some(960),
        keyframe: true,
        data,
    }
}

fn mixed_history() -> (Decoder, Decoder, Decoder) {
    let mut cd =
        rpv_ogg::OggDemuxer::from_bytes(include_bytes!("data/trim.opus").to_vec()).unwrap();
    let mut sd =
        rpv_ogg::OggDemuxer::from_bytes(include_bytes!("data/silk.opus").to_vec()).unwrap();
    let mut ci = cd.streams()[0].clone();
    ci.extradata[10..12].fill(0);
    let mut si = sd.streams()[0].clone();
    si.extradata[10..12].fill(0);
    let mut mixed = ci.clone();
    mixed.channels = 3;
    mixed.extradata[9] = 3;
    mixed.extradata[18] = 255;
    mixed.extradata.extend_from_slice(&[2, 1, 0, 1, 2]);
    let mut actual = Decoder::new(&mixed).unwrap();
    let mut celt = Decoder::new(&ci).unwrap();
    let mut silk = Decoder::new(&si).unwrap();
    for n in 0..8 {
        let cp = cd.read_packet().unwrap().unwrap();
        let sp = sd.read_packet().unwrap().unwrap();
        actual.send(&mixed_packet(&cp, &sp, n * 960)).unwrap();
        celt.send(&cp).unwrap();
        silk.send(&sp).unwrap();
        for decoder in [&mut actual, &mut celt, &mut silk] {
            while decoder.receive().unwrap().is_some() {}
        }
    }
    (actual, celt, silk)
}

#[test]
fn mixed_celt_and_silk_streams_keep_independent_loss_history() {
    let (mut actual, mut celt, mut silk) = mixed_history();
    for decoder in [&mut actual, &mut celt, &mut silk] {
        decoder.send_lost(Some(960), Some(8 * 960)).unwrap();
    }
    let a = actual.receive().unwrap().unwrap();
    let c = celt.receive().unwrap().unwrap();
    let s = silk.receive().unwrap().unwrap();
    let mut expected = Vec::new();
    for (c, s) in c.samples.as_chunks::<2>().0.iter().zip(&s.samples) {
        expected.extend_from_slice(&[c[0], c[1], *s]);
    }
    assert!(
        a.samples == expected,
        "mixed streams used a shared previous mode"
    );
}

#[test]
fn explicit_fec_duration_is_independent_of_the_following_packet_duration() {
    let mut decoder = decoder();
    let packet = next_celt(1920);
    decoder.send_fec_for(&packet, 1920).unwrap();
    let frame = decoder.receive().unwrap().unwrap();
    assert_eq!(frame.samples.len() / frame.channels as usize, 1920);
    assert_eq!(frame.pts, 0);
}

#[test]
fn celt_public_concealment_rejects_non_frame_sizes() {
    let mut decoder = rpv_opus::CeltDecoder::new(2);
    for samples in [360, 600, 720, 840, 0, usize::MAX] {
        assert!(
            decoder.conceal_frame(samples).is_err(),
            "accepted {samples}"
        );
    }
    assert_eq!(decoder.conceal_frame(960).unwrap().len(), 1920);
}

#[test]
fn mixed_fec_uses_each_streams_mode_bandwidth_and_channels() {
    let (mut actual, mut celt, mut silk) = mixed_history();
    let mut demux =
        rpv_ogg::OggDemuxer::from_bytes(include_bytes!("data/silk-fec.opus").to_vec()).unwrap();
    let mut packet = None;
    while let Some(p) = demux.read_packet().unwrap() {
        let parsed = rpv_opus::packet::parse(&p.data, false).unwrap();
        let mut range = rpv_opus::range::RangeDecoder::new(parsed.frames[0].data);
        let _ = range.decode_bit_logp(1);
        if range.decode_bit_logp(1) {
            packet = Some(p);
            break;
        }
    }
    let mut sp = packet.expect("FEC fixture must carry redundancy");
    sp.pts = Some(9 * 960);
    sp.duration = Some(960);
    let cp = next_celt(9 * 960);
    let mp = mixed_packet(&cp, &sp, 9 * 960);
    actual.send_fec_for(&mp, 960).unwrap();
    celt.send_fec_for(&cp, 960).unwrap();
    silk.send_fec_for(&sp, 960).unwrap();
    let a = actual.receive().unwrap().unwrap();
    let c = celt.receive().unwrap().unwrap();
    let s = silk.receive().unwrap().unwrap();
    let mut expected = Vec::new();
    for (c, s) in c.samples.as_chunks::<2>().0.iter().zip(&s.samples) {
        expected.extend_from_slice(&[c[0], c[1], *s]);
    }
    assert!(
        a.samples == expected,
        "FEC used the first stream's mode or TOC for another stream"
    );
    assert_eq!(a.pts, 8 * 960);
}

#[test]
fn corrupt_tail_synthesizes_the_coded_frame_before_applying_the_container_cut() {
    let mut demux =
        rpv_ogg::OggDemuxer::from_bytes(include_bytes!("data/trim.opus").to_vec()).unwrap();
    let mut info = demux.streams()[0].clone();
    info.extradata[10..12].fill(0);
    let mut packets = Vec::new();
    while let Some(p) = demux.read_packet().unwrap() {
        packets.push(p);
    }
    let mut actual = Decoder::new(&info).unwrap();
    let mut expected = Decoder::new(&info).unwrap();
    for packet in &packets[..packets.len() - 1] {
        for decoder in [&mut actual, &mut expected] {
            decoder.send(packet).unwrap();
            while decoder.receive().unwrap().is_some() {}
        }
    }
    let mut tail = packets.last().unwrap().clone();
    assert_eq!(tail.duration, Some(552));
    let mut dtx = tail.clone();
    dtx.data = vec![tail.data[0] & !3];
    expected.send(&dtx).unwrap();
    tail.data = vec![
        252, 108, 43, 214, 111, 30, 16, 205, 140, 87, 203, 1, 37, 168, 196, 65, 83, 255, 208, 128,
        129, 136, 209, 130, 96, 171, 66, 194, 123, 187, 154, 125, 92, 153, 131, 95, 80,
    ];
    actual
        .send_or_conceal(&tail)
        .expect("cropped corrupt tail must be concealed");
    let a = actual.receive().unwrap().unwrap();
    let e = expected.receive().unwrap().unwrap();
    assert_eq!(a.samples.len() / a.channels as usize, 552);
    assert!(a.samples == e.samples);
    assert_eq!(a.pts, e.pts);
}

#[test]
fn coarse_container_ticks_do_not_turn_a_2_5_ms_loss_into_144_samples() {
    let mut demux =
        rpv_ogg::OggDemuxer::from_bytes(include_bytes!("data/trim.opus").to_vec()).unwrap();
    let mut info = demux.streams()[0].clone();
    info.extradata[10..12].fill(0);
    info.time_base = rpv_core::Rational { num: 1, den: 1000 };
    let mut actual = Decoder::new(&info).unwrap();
    let mut expected = Decoder::new(&info).unwrap();
    let mut warm = demux.read_packet().unwrap().unwrap();
    warm.pts = Some(0);
    warm.duration = Some(20);
    for decoder in [&mut actual, &mut expected] {
        decoder.send(&warm).unwrap();
        while decoder.receive().unwrap().is_some() {}
    }
    let mut packet = warm.clone();
    packet.data = vec![0xe4];
    packet.duration = Some(3);
    packet.pts = Some(20);
    for decoder in [&mut actual, &mut expected] {
        decoder.send(&packet).unwrap();
        while decoder.receive().unwrap().is_some() {}
    }
    packet.pts = Some(23);
    expected.send(&packet).unwrap();
    packet.data = vec![0xe7, 0xff];
    actual
        .send_or_conceal(&packet)
        .expect("rounded container duration must not reject PLC");
    let a = actual.receive().unwrap().unwrap();
    let e = expected.receive().unwrap().unwrap();
    assert_eq!(a.samples.len() / a.channels as usize, 120);
    assert!(a.samples == e.samples);
    assert_eq!(a.pts, e.pts);
}

#[test]
fn fec_before_any_history_uses_the_available_redundancy() {
    let mut demux =
        rpv_ogg::OggDemuxer::from_bytes(include_bytes!("data/silk-fec.opus").to_vec()).unwrap();
    let mut info = demux.streams()[0].clone();
    info.extradata[10..12].fill(0);
    let mut packet = None;
    while let Some(p) = demux.read_packet().unwrap() {
        let parsed = rpv_opus::packet::parse(&p.data, false).unwrap();
        let mut range = rpv_opus::range::RangeDecoder::new(parsed.frames[0].data);
        let _ = range.decode_bit_logp(1);
        if range.decode_bit_logp(1) {
            packet = Some(p);
            break;
        }
    }
    let mut decoder = Decoder::new(&info).unwrap();
    decoder.send_fec_for(&packet.unwrap(), 960).unwrap();
    let frame = decoder.receive().unwrap().unwrap();
    assert!(
        frame.samples.iter().any(|x| x.abs() > 1e-6),
        "available initial FEC became silence"
    );
}
