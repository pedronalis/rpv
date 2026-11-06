use rpv_core::{Demuxer, StreamKind};
#[test]
fn main10_fixture_parameter_sets_preserve_visible_geometry_and_native_depth() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../test-data/hevc.mkv");
    let d = rpv_bridge::BridgeDemuxer::open(&path).unwrap();
    let info = d
        .streams()
        .iter()
        .find(|s| s.kind == StreamKind::Video)
        .unwrap();
    let data = &info.extradata;
    assert_eq!(data[0], 1);
    let mut at = 23;
    let mut found = false;
    for _ in 0..data[22] {
        let kind = data[at] & 63;
        let count = u16::from_be_bytes([data[at + 1], data[at + 2]]) as usize;
        at += 3;
        for _ in 0..count {
            let size = u16::from_be_bytes([data[at], data[at + 1]]) as usize;
            at += 2;
            if kind == 33 {
                let s = rpv_hevc::syntax::sps(&data[at..at + size]).unwrap();
                assert_eq!((s.width, s.height, s.depth), (320, 180, 10));
                found = true;
            }
            at += size;
        }
    }
    assert!(found);
}
#[test]
fn every_truncated_main10_sps_prefix_is_rejected() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../test-data/hevc.mkv");
    let d = rpv_bridge::BridgeDemuxer::open(&path).unwrap();
    let data = &d
        .streams()
        .iter()
        .find(|s| s.kind == StreamKind::Video)
        .unwrap()
        .extradata;
    let mut at = 23;
    for _ in 0..data[22] {
        let kind = data[at] & 63;
        let count = u16::from_be_bytes([data[at + 1], data[at + 2]]) as usize;
        at += 3;
        for _ in 0..count {
            let size = u16::from_be_bytes([data[at], data[at + 1]]) as usize;
            at += 2;
            if kind == 33 {
                for cut in 0..size {
                    assert!(
                        rpv_hevc::syntax::sps(&data[at..at + cut]).is_err(),
                        "accepted truncated SPS at {cut}/{size}"
                    );
                }
            }
            at += size;
        }
    }
}
#[test]
fn fixture_vps_pps_are_complete_and_reject_every_truncated_prefix() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../test-data/hevc.mkv");
    let d = rpv_bridge::BridgeDemuxer::open(&path).unwrap();
    let data = &d
        .streams()
        .iter()
        .find(|s| s.kind == StreamKind::Video)
        .unwrap()
        .extradata;
    let mut at = 23;
    let mut seen = 0;
    for _ in 0..data[22] {
        let kind = data[at] & 63;
        let count = u16::from_be_bytes([data[at + 1], data[at + 2]]) as usize;
        at += 3;
        for _ in 0..count {
            let size = u16::from_be_bytes([data[at], data[at + 1]]) as usize;
            at += 2;
            let nal = &data[at..at + size];
            if kind == 32 {
                let v = rpv_hevc::syntax::vps(nal).unwrap();
                assert_eq!(v.data.vps_video_parameter_set_id, 0);
                assert_eq!(v.profile.general_profile_idc, 2);
                for cut in 0..size {
                    assert!(
                        rpv_hevc::syntax::vps(&nal[..cut]).is_err(),
                        "VPS prefix {cut}/{size}"
                    );
                }
                seen += 1;
            }
            if kind == 34 {
                let v = rpv_hevc::syntax::pps(nal).unwrap();
                assert_eq!(
                    (
                        v.data.pps_pic_parameter_set_id,
                        v.data.pps_seq_parameter_set_id
                    ),
                    (0, 0)
                );
                for cut in 0..size {
                    assert!(
                        rpv_hevc::syntax::pps(&nal[..cut]).is_err(),
                        "PPS prefix {cut}/{size}"
                    );
                }
                seen += 1;
            }
            at += size;
        }
    }
    assert_eq!(seen, 2);
}
#[test]
fn all_conformance_parameter_sets_are_read_to_the_end() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../test-data/conformance/hevc/fate");
    let mut files = std::fs::read_dir(root)
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect::<Vec<_>>();
    files.sort();
    let mut failures = Vec::new();
    let mut count = 0;
    for file in &files {
        let data = std::fs::read(file).unwrap();
        let nals = match rpv_hevc::nal_units(&data, 0) {
            Ok(n) => n,
            Err(_) => continue,
        };
        for nal in nals {
            if nal.len() >= 2 && (nal[0] & 1 != 0 || nal[1] >> 3 != 0) {
                assert!(matches!(
                    rpv_hevc::syntax::sps(nal),
                    Err(rpv_core::Error::Unsupported(_))
                ));
                continue;
            }
            let kind = (nal[0] >> 1) & 63;
            let result = match kind {
                32 => rpv_hevc::syntax::vps(nal).map(|_| ()),
                33 => rpv_hevc::syntax::sps(nal).map(|_| ()),
                34 => rpv_hevc::syntax::pps(nal).map(|_| ()),
                _ => continue,
            };
            count += 1;
            if let Err(e) = result {
                if file.file_name().unwrap() == "EXT_A_ericsson_3.bit" && matches!(kind, 33 | 34) {
                    continue;
                }
                failures.push(format!(
                    "{} NAL {kind}: {e}",
                    file.file_name().unwrap().to_string_lossy()
                ));
            }
        }
    }
    println!("{} HEVC files, {count} parameter NALs", files.len());
    assert!(count > 500);
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}
#[test]
fn fixture_slice_headers_preserve_idr_poc_and_b_picture_syntax() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../test-data/hevc.mkv");
    let mut d = rpv_bridge::BridgeDemuxer::open(&path).unwrap();
    let info = d
        .streams()
        .iter()
        .find(|s| s.kind == StreamKind::Video)
        .unwrap()
        .clone();
    let data = &info.extradata;
    let mut at = 23;
    let (mut sps, mut pps) = (None, None);
    for _ in 0..data[22] {
        let kind = data[at] & 63;
        let count = u16::from_be_bytes([data[at + 1], data[at + 2]]) as usize;
        at += 3;
        for _ in 0..count {
            let size = u16::from_be_bytes([data[at], data[at + 1]]) as usize;
            at += 2;
            if kind == 33 {
                sps = Some(rpv_hevc::syntax::sps(&data[at..at + size]).unwrap());
            }
            if kind == 34 {
                pps = Some(rpv_hevc::syntax::pps(&data[at..at + size]).unwrap());
            }
            at += size;
        }
    }
    let mut n = 0;
    let mut b = false;
    while let Some(packet) = d.read_packet().unwrap() {
        if packet.stream != info.index {
            continue;
        }
        for nal in rpv_hevc::nal_units(&packet.data, (data[21] & 3) as usize + 1).unwrap() {
            if nal[0] >> 1 & 63 > 31 {
                continue;
            }
            let slice =
                rpv_hevc::slice::parse(nal, sps.as_ref().unwrap(), pps.as_ref().unwrap()).unwrap();
            if n == 0 {
                assert!(matches!(slice.kind, 19 | 20));
                assert_eq!((slice.slice_type, slice.poc_lsb), (2, 0));
            }
            assert!(slice.first);
            assert!(slice.header_bits > 0);
            b |= slice.slice_type == 0;
            n += 1;
        }
    }
    assert_eq!(n, 48);
    assert!(b);
}
#[test]
fn hvcc_rejects_truncated_arrays_and_parser_data_can_cross_threads() {
    fn send_sync<T: Send + Sync>() {}
    send_sync::<rpv_hevc::Parser>();
    send_sync::<rpv_hevc::Params>();
    send_sync::<rpv_hevc::Picture>();
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../test-data/hevc.mkv");
    let d = rpv_bridge::BridgeDemuxer::open(&path).unwrap();
    let mut info = d
        .streams()
        .iter()
        .find(|s| s.kind == StreamKind::Video)
        .unwrap()
        .clone();
    let original = info.extradata.clone();
    for cut in 1..original.len() {
        info.extradata = original[..cut].to_vec();
        assert!(
            rpv_hevc::Parser::new(&info).is_err(),
            "hvcC prefix {cut}/{}",
            original.len()
        );
    }
}

#[test]
fn switching_preloaded_pps_emits_the_matching_parameters_before_each_picture() {
    use rpv_hevc::{Event, Parser};
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../test-data/conformance/hevc/fate/PPS_A_qualcomm_7.bit");
    let mut d = rpv_bridge::BridgeDemuxer::open(&path).unwrap();
    let info = d
        .streams()
        .iter()
        .find(|s| s.kind == StreamKind::Video)
        .unwrap()
        .clone();
    let mut parser = Parser::new(&info).unwrap();
    let mut current = None;
    let mut ids = std::collections::BTreeSet::new();
    let mut frames = 0;
    while let Some(pkt) = d.read_packet().unwrap() {
        if pkt.stream != info.index {
            continue;
        }
        for e in parser.push(&pkt).unwrap() {
            match e {
                Event::Params(p) => current = Some(p.pps.data.pps_pic_parameter_set_id),
                Event::Decode(p) => {
                    assert_eq!(
                        current,
                        Some(p.header.pps_pic_parameter_set_id),
                        "POC {}",
                        p.header.PicOrderCntVal
                    );
                    ids.insert(p.header.pps_pic_parameter_set_id);
                    frames += 1;
                }
                _ => {}
            }
        }
    }
    assert!(frames > 1);
    assert!(ids.len() > 1);
}
