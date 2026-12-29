//! CPU-only proofs through the exact video facade used by the media worker.
use super::*;
use rpv_core::md5::md5_hex as frame_md5;

fn annex_b_start_codes(data: &[u8]) -> Vec<(usize, usize)> {
    let mut positions = Vec::new();
    let mut at = 0usize;
    while at + 3 <= data.len() {
        if data[at] == 0 && data[at + 1] == 0 {
            if data[at + 2] == 1 {
                positions.push((at, 3));
                at += 3;
                continue;
            }
            if at + 4 <= data.len() && data[at + 2] == 0 && data[at + 3] == 1 {
                positions.push((at, 4));
                at += 4;
                continue;
            }
        }
        at += 1;
    }
    positions
}

fn skip_h264_scaling_list(r: &mut rpv_core::bits::BitReader<'_>, size: usize) -> Option<()> {
    let mut last = 8i32;
    let mut next = 8i32;
    for _ in 0..size {
        if next != 0 {
            let delta = r.se().ok()?;
            next = (last + delta + 256) % 256;
        }
        last = if next == 0 { last } else { next };
    }
    Some(())
}

fn h264_sps_max_num_ref_frames(nal: &[u8]) -> Option<(u32, u32)> {
    let rbsp = rpv_core::bits::unescape(nal.get(1..)?);
    let mut r = rpv_core::bits::BitReader::new(&rbsp);
    let profile_idc = r.u(8).ok()?;
    let _constraint_and_reserved = r.u(8).ok()?;
    let _level_idc = r.u(8).ok()?;
    let sps_id = r.ue().ok()?;
    if matches!(
        profile_idc,
        100 | 110 | 122 | 244 | 44 | 83 | 86 | 118 | 128 | 138 | 139 | 134 | 135
    ) {
        let chroma_format_idc = r.ue().ok()?;
        if chroma_format_idc == 3 {
            let _separate_colour_plane = r.flag().ok()?;
        }
        let _bit_depth_luma_minus8 = r.ue().ok()?;
        let _bit_depth_chroma_minus8 = r.ue().ok()?;
        let _qpprime_y_zero_transform_bypass = r.flag().ok()?;
        if r.flag().ok()? {
            let count = if chroma_format_idc != 3 { 8 } else { 12 };
            for i in 0..count {
                if r.flag().ok()? {
                    skip_h264_scaling_list(&mut r, if i < 6 { 16 } else { 64 })?;
                }
            }
        }
    }
    let _log2_max_frame_num_minus4 = r.ue().ok()?;
    let pic_order_cnt_type = r.ue().ok()?;
    if pic_order_cnt_type == 0 {
        let _log2_max_pic_order_cnt_lsb_minus4 = r.ue().ok()?;
    } else if pic_order_cnt_type == 1 {
        let _delta_pic_order_always_zero = r.flag().ok()?;
        let _offset_for_non_ref_pic = r.se().ok()?;
        let _offset_for_top_to_bottom_field = r.se().ok()?;
        let num_ref_frames_in_pic_order_cnt_cycle = r.ue().ok()?;
        for _ in 0..num_ref_frames_in_pic_order_cnt_cycle {
            let _ = r.se().ok()?;
        }
    }
    let max_num_ref_frames = r.ue().ok()?;
    Some((sps_id, max_num_ref_frames))
}

fn h264_pps_ref_count0(nal: &[u8]) -> Option<(u32, u32, u32)> {
    let rbsp = rpv_core::bits::unescape(nal.get(1..)?);
    let mut r = rpv_core::bits::BitReader::new(&rbsp);
    let pps_id = r.ue().ok()?;
    let sps_id = r.ue().ok()?;
    let _entropy_coding_mode = r.flag().ok()?;
    let _bottom_field_pic_order_in_frame_present = r.flag().ok()?;
    let num_slice_groups_minus1 = r.ue().ok()?;
    if num_slice_groups_minus1 > 0 {
        let map_type = r.ue().ok()?;
        match map_type {
            0 => {
                for _ in 0..=num_slice_groups_minus1 {
                    let _ = r.ue().ok()?;
                }
            }
            2 => {
                for _ in 0..num_slice_groups_minus1 {
                    let _ = r.ue().ok()?;
                    let _ = r.ue().ok()?;
                }
            }
            3..=5 => {
                let _ = r.flag().ok()?;
                let _ = r.ue().ok()?;
            }
            6 => {
                let pic_size_in_map_units_minus1 = r.ue().ok()?;
                let bits = 32 - num_slice_groups_minus1.leading_zeros();
                for _ in 0..=pic_size_in_map_units_minus1 {
                    let _ = r.u(bits).ok()?;
                }
            }
            _ => {}
        }
    }
    let num_ref_idx_l0_default_active_minus1 = r.ue().ok()?;
    Some((pps_id, sps_id, num_ref_idx_l0_default_active_minus1 + 1))
}

fn h264_nal_is_keyframe(
    nal: &[u8],
    sps_refs: &std::collections::HashMap<u32, u32>,
    pps_refs: &std::collections::HashMap<u32, (u32, u32)>,
) -> bool {
    if nal.is_empty() {
        return false;
    }
    let kind = nal[0] & 0x1f;
    if kind == 5 {
        return true;
    }
    if kind != 1 || nal.len() < 2 {
        return false;
    }
    let rbsp = rpv_core::bits::unescape(&nal[1..]);
    let mut r = rpv_core::bits::BitReader::new(&rbsp);
    if r.ue().is_err() {
        return false;
    }
    let Ok(slice_type) = r.ue() else {
        return false;
    };
    if slice_type % 5 != 2 {
        return false;
    }
    // Mirror FFmpeg's h264_parser.c heuristic for non-IDR I-slices: only treat
    // them as keyframes when SPS max_num_ref_frames <= 1 and PPS ref_count[0] <= 1.
    let Ok(pps_id) = r.ue() else {
        return false;
    };
    let Some(&(sps_id, ref_count0)) = pps_refs.get(&pps_id) else {
        return false;
    };
    let Some(&ref_frame_count) = sps_refs.get(&sps_id) else {
        return false;
    };
    ref_frame_count <= 1 && ref_count0 <= 1
}

fn raw_annex_b_inputs(path: &Path, hevc: bool) -> (StreamInfo, Vec<Packet>) {
    let data = std::fs::read(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    let positions = annex_b_start_codes(&data);
    let mut cuts = Vec::new();
    let mut has_vcl = false;
    let mut candidate: Option<usize> = None;
    let mut nal_ranges = Vec::with_capacity(positions.len());

    for (i, &(start, code)) in positions.iter().enumerate() {
        let header = start + code;
        if header >= data.len() {
            break;
        }
        let end = positions
            .get(i + 1)
            .map(|&(pos, _)| pos)
            .unwrap_or(data.len());
        let kind = if hevc {
            (data[header] >> 1) & 0x3f
        } else {
            data[header] & 0x1f
        };
        let vcl = if hevc {
            kind < 32
        } else {
            (1..=5).contains(&kind)
        };
        let first_slice = if vcl {
            if hevc {
                header + 2 < end && (data[header + 2] >> 7) & 1 == 1
            } else {
                header + 1 < end && (data[header + 1] >> 7) & 1 == 1
            }
        } else {
            false
        };
        nal_ranges.push((start, header, end, kind, vcl));

        if kind == if hevc { 35 } else { 9 } {
            let cut = candidate.take().unwrap_or(start);
            if cut > 0 && cuts.last().copied() != Some(cut) {
                cuts.push(cut);
            }
            has_vcl = false;
            continue;
        }
        if vcl {
            if first_slice {
                if has_vcl {
                    let cut = candidate.take().unwrap_or(start);
                    if cut > 0 && cuts.last().copied() != Some(cut) {
                        cuts.push(cut);
                    }
                }
                has_vcl = true;
            } else {
                has_vcl = true;
            }
        } else if has_vcl
            && candidate.is_none()
            && if hevc {
                matches!(kind, 32..=34 | 39 | 41..=44 | 48..=55)
            } else {
                matches!(kind, 6..=8 | 13..=15)
            }
        {
            candidate = Some(start);
        }
    }

    let first_start = nal_ranges.first().map(|&(s, _, _, _, _)| s).unwrap_or(0);
    let mut packets = Vec::new();
    let mut sps_refs = std::collections::HashMap::new();
    let mut pps_refs = std::collections::HashMap::new();
    let mut au_start = first_start;
    cuts.push(data.len());
    for cut in cuts {
        if cut <= au_start {
            continue;
        }
        let mut keyframe = false;
        for &(s, h, e, kind, _) in &nal_ranges {
            if s < au_start || s >= cut {
                continue;
            }
            if hevc {
                if (16..=21).contains(&kind) {
                    keyframe = true;
                }
            } else {
                match kind {
                    7 => {
                        if let Some((sps_id, refs)) = h264_sps_max_num_ref_frames(&data[h..e]) {
                            sps_refs.insert(sps_id, refs);
                        }
                    }
                    8 => {
                        if let Some((pps_id, sps_id, ref0)) = h264_pps_ref_count0(&data[h..e]) {
                            pps_refs.insert(pps_id, (sps_id, ref0));
                        }
                    }
                    1 | 5 if h264_nal_is_keyframe(&data[h..e], &sps_refs, &pps_refs) => {
                        keyframe = true;
                    }
                    _ => {}
                }
            }
        }
        packets.push(Packet {
            stream: 0,
            pts: None,
            dts: None,
            duration: None,
            keyframe,
            data: data[au_start..cut].to_vec(),
        });
        au_start = cut;
    }

    let info = StreamInfo {
        index: 0,
        kind: StreamKind::Video,
        codec: if hevc { Codec::Hevc } else { Codec::H264 },
        time_base: Rational { num: 1, den: 25 },
        width: 0,
        height: 0,
        sample_rate: 0,
        channels: 0,
        extradata: Vec::new(),
        language: None,
        title: None,
        default: false,
        forced: false,
    };
    (info, packets)
}

fn raw_ivf_inputs(path: &Path) -> (StreamInfo, Vec<Packet>) {
    let data = std::fs::read(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    assert!(
        data.len() >= 32 && &data[..4] == b"DKIF",
        "{}",
        path.display()
    );
    let fourcc = &data[8..12];
    let codec = match fourcc {
        b"VP80" => Codec::Vp8,
        b"VP90" => Codec::Vp9,
        b"AV01" => Codec::Av1,
        other => panic!("{}: unsupported IVF fourcc {other:?}", path.display()),
    };
    let width = u16::from_le_bytes([data[12], data[13]]) as u32;
    let height = u16::from_le_bytes([data[14], data[15]]) as u32;
    let rate_num = i64::from(u32::from_le_bytes([data[16], data[17], data[18], data[19]]));
    let rate_den = i64::from(u32::from_le_bytes([data[20], data[21], data[22], data[23]]));
    let mut at = 32usize;
    let mut packets = Vec::new();
    while at + 12 <= data.len() {
        let size = u32::from_le_bytes(data[at..at + 4].try_into().unwrap()) as usize;
        let pts = u64::from_le_bytes(data[at + 4..at + 12].try_into().unwrap()) as i64;
        at += 12;
        if size == 0 || at + size > data.len() {
            break;
        }
        let payload = &data[at..at + size];
        let keyframe = match &codec {
            Codec::Vp8 => payload[0] & 1 == 0,
            Codec::Vp9 => {
                let b = payload[0];
                if (b >> 6) == 2 {
                    let profile = ((b >> 4) & 1) | (((b >> 5) & 1) << 1);
                    if profile == 3 {
                        (b & 0x04) == 0 && (b & 0x02) == 0
                    } else {
                        (b & 0x08) == 0 && (b & 0x04) == 0
                    }
                } else {
                    false
                }
            }
            _ => packets.is_empty(),
        };
        packets.push(Packet {
            stream: 0,
            pts: Some(pts),
            dts: Some(pts),
            duration: None,
            keyframe,
            data: payload.to_vec(),
        });
        at += size;
    }
    let info = StreamInfo {
        index: 0,
        kind: StreamKind::Video,
        codec,
        time_base: Rational {
            num: rate_den.max(1),
            den: rate_num.max(1),
        },
        width,
        height,
        sample_rate: 0,
        channels: 0,
        extradata: Vec::new(),
        language: None,
        title: None,
        default: false,
        forced: false,
    };
    (info, packets)
}

fn raw_video_inputs(path: &Path) -> Option<(StreamInfo, Vec<Packet>)> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)?;
    match ext.as_str() {
        "ivf" => Some(raw_ivf_inputs(path)),
        "h264" | "264" | "jsv" => Some(raw_annex_b_inputs(path, false)),
        "hevc" => Some(raw_annex_b_inputs(path, true)),
        _ => None,
    }
}

pub(super) fn inputs(relative: &str) -> (StreamInfo, Vec<Packet>) {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join(relative);
    inputs_path(&path)
}
fn inputs_path(path: &Path) -> (StreamInfo, Vec<Packet>) {
    // Raw elementary video has no native demuxer; use pure-Rust test readers for
    // IVF/H.264/HEVC on all platforms and fall back to the bridge for legacy raw formats.
    let mut demux = match crate::playback_source::open(path) {
        Ok(source) => source.demux,
        Err(Error::Unsupported(_)) => {
            if let Some(raw) = raw_video_inputs(path) {
                assert!(!raw.1.is_empty(), "{}", path.display());
                return raw;
            }
            #[cfg(not(windows))]
            {
                Box::new(rpv_bridge::BridgeDemuxer::open(path).unwrap())
            }
            #[cfg(windows)]
            {
                panic!(
                    "{}: unsupported raw stream without rpv-bridge on Windows",
                    path.display()
                );
            }
        }
        Err(error) => panic!("{}: {error}", path.display()),
    };
    let info = demux
        .streams()
        .iter()
        .find(|s| s.kind == StreamKind::Video)
        .unwrap()
        .clone();
    let mut packets = Vec::new();
    while let Some(packet) = demux.read_packet().unwrap_or_else(|e| {
        panic!(
            "{} after {} selected packets: {e}",
            path.display(),
            packets.len()
        )
    }) {
        if packet.stream == info.index {
            packets.push(packet);
        }
    }
    assert!(!packets.is_empty(), "{}", path.display());
    (info, packets)
}
#[cfg(not(windows))]
pub(super) fn fixtures() -> &'static [&'static str] {
    &[
        "rpv-vp8/tests/data/tiny.ivf",
        "rpv-mpeg2v/tests/data/syn.m2v",
        "rpv-mpeg2v/tests/data/tiny.m1v",
        "rpv-mpeg4v/tests/data/tiny.avi",
        "rpv-theora/tests/data/tiny.ogv",
        "rpv-prores/tests/data/prores-422.mov",
        "rpv-prores/tests/data/prores-4444.mov",
        "rpv-dnxhd/tests/data/dnxhr-hqx.mov",
        "rpv-vp9sw/tests/data/tiny.webm",
        "rpv-vc1/tests/data/main-b.rcv",
        "rpv-vc1/tests/data/SA00040.vc1",
        "rpv-vc1/tests/data/SA00050.vc1",
        // VC-1 Advanced: bilinear B pictures; interlaced field pictures in MKV.
        "rpv-vc1/tests/data/advanced-bilinear-b.vc1",
        "rpv-vc1/tests/data/field-480i.mkv",
        // HEVC: Annex-B with B reordering (8 bit), TS (8 bit), MKV hvcC (10 bit).
        "rpv-hevcsw/tests/data/tiny.hevc",
        "../test-data/ts-hevc-ac3.ts",
        "../test-data/hevc.mkv",
        "rpv-av1sw/tests/data/tiny.ivf",
        // H.264: Hi10p 4:2:0 with weighted prediction, 8 bit with B
        // reordering, 4:2:2 and 4:4:4 10 bit (Annex B), 4:4:4 lossless
        // (transform bypass), MKV avcC 8 bit.
        "rpv-h264sw/tests/data/hi10-weighted-fade.h264",
        "rpv-h264sw/tests/data/synth-high8-cabac.h264",
        "rpv-h264sw/tests/data/yuv422p10le-cabac.h264",
        "rpv-h264sw/tests/data/yuv444p10le-cavlc-tools.h264",
        "rpv-h264sw/tests/data/yuv444p-cabac-lossless.h264",
        "../test-data/h264.mkv",
        // MS-MPEG-4 v3 with the DivX ;-) 3.11 fourcc and MP3 audio.
        "rpv-mpeg4v/tests/data/msmpeg4/v3-div3-mp3.avi",
    ]
}

#[cfg(windows)]
pub(super) fn fixtures() -> &'static [&'static str] {
    &[
        "rpv-vp8/tests/data/tiny.ivf",
        "rpv-mpeg4v/tests/data/tiny.avi",
        "rpv-theora/tests/data/tiny.ogv",
        "rpv-prores/tests/data/prores-422.mov",
        "rpv-prores/tests/data/prores-4444.mov",
        "rpv-dnxhd/tests/data/dnxhr-hqx.mov",
        "rpv-vp9sw/tests/data/tiny.webm",
        "rpv-vc1/tests/data/field-480i.mkv",
        // HEVC: Annex-B with B reordering (8 bit), TS (8 bit), MKV hvcC (10 bit).
        "rpv-hevcsw/tests/data/tiny.hevc",
        "../test-data/ts-hevc-ac3.ts",
        "../test-data/hevc.mkv",
        "rpv-av1sw/tests/data/tiny.ivf",
        // H.264: Hi10p 4:2:0 with weighted prediction, 8 bit with B
        // reordering, 4:2:2 and 4:4:4 10 bit (Annex B), 4:4:4 lossless
        // (transform bypass), MKV avcC 8 bit.
        "rpv-h264sw/tests/data/hi10-weighted-fade.h264",
        "rpv-h264sw/tests/data/synth-high8-cabac.h264",
        "rpv-h264sw/tests/data/yuv422p10le-cabac.h264",
        "rpv-h264sw/tests/data/yuv444p10le-cavlc-tools.h264",
        "rpv-h264sw/tests/data/yuv444p-cabac-lossless.h264",
        "../test-data/h264.mkv",
        // MS-MPEG-4 v3 with the DivX ;-) 3.11 fourcc and MP3 audio.
        "rpv-mpeg4v/tests/data/msmpeg4/v3-div3-mp3.avi",
    ]
}

#[cfg(not(windows))]
#[test]
fn raw_video_readers_match_bridge_demuxer() {
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
    for rel in [
        "rpv-vp8/tests/data/tiny.ivf",
        "rpv-av1sw/tests/data/tiny.ivf",
        "rpv-hevcsw/tests/data/tiny.hevc",
        "rpv-h264sw/tests/data/hi10-weighted-fade.h264",
        "rpv-h264sw/tests/data/synth-high8-cabac.h264",
        "rpv-h264sw/tests/data/yuv422p10le-cabac.h264",
        "rpv-h264sw/tests/data/yuv444p10le-cavlc-tools.h264",
        "rpv-h264sw/tests/data/yuv444p-cabac-lossless.h264",
        "../test-data/conformance/h264/fate/BA1_Sony_D.jsv",
        "../test-data/conformance/h264/fate/BA_MW_D.264",
        "../test-data/conformance/h264/fate/CABA1_Sony_D.jsv",
        "../test-data/conformance/h264/fate/FRext/HPCV_BRCM_A.264",
        "../test-data/conformance/h264/fate/MIDR_MW_D.264",
    ] {
        let path = manifest_dir.join(rel);
        let (raw_info, raw_packets) = raw_video_inputs(&path).expect(rel);
        let mut bridge = rpv_bridge::BridgeDemuxer::open(&path).unwrap();
        let b_info = bridge
            .streams()
            .iter()
            .find(|s| s.kind == StreamKind::Video)
            .unwrap()
            .clone();
        let mut b_packets = Vec::new();
        while let Some(pkt) = bridge.read_packet().unwrap() {
            if pkt.stream == b_info.index {
                b_packets.push(pkt);
            }
        }
        assert_eq!(raw_info.codec, b_info.codec, "{rel}: codec");
        assert_eq!(raw_packets.len(), b_packets.len(), "{rel}: packet count");
        for (i, (a, b)) in raw_packets.iter().zip(&b_packets).enumerate() {
            assert_eq!(a.data, b.data, "{rel}: packet {i} bytes");
            assert_eq!(a.keyframe, b.keyframe, "{rel}: packet {i} keyframe");
            assert_eq!(a.pts, b.pts, "{rel}: packet {i} pts");
        }
    }

    // FM1_BT_B.h264 uses FMO slice groups; FFmpeg's h264_parser reports
    // "non-existing PPS referenced" and splits it into 582 fragments.
    let fm1_path = manifest_dir.join("../test-data/conformance/h264/fate/FM1_BT_B.h264");
    let fm1_bytes = std::fs::read(&fm1_path).unwrap();
    let first_start = annex_b_start_codes(&fm1_bytes)[0].0;
    let (fm1_info, fm1_packets) = raw_video_inputs(&fm1_path).unwrap();
    assert_eq!(fm1_info.codec, Codec::H264);
    assert_eq!(fm1_packets.len(), 400);
    assert!(fm1_packets.iter().all(|p| !p.data.is_empty()));
    let joined: Vec<u8> = fm1_packets
        .iter()
        .flat_map(|p| p.data.iter().copied())
        .collect();
    assert_eq!(joined, fm1_bytes[first_start..]);
}
const AV1: &str = "rpv-av1sw/tests/data/tiny.ivf";
const H264: &str = "rpv-h264sw/tests/data/synth-high10-cabac.h264";
#[test]
fn approved_cpu_formats_do_not_enter_the_bridge() {
    for path in fixtures() {
        let (info, _) = inputs(path);
        let video = Video::new(&info, None).unwrap();
        assert_eq!(video.backend(), "native", "{path}: {:?}", info.codec);
    }
}

type Record = (i64, u32, u32, String, (u8, u8, u8, bool), String);
pub(super) fn record(frame: VideoFrame) -> Record {
    let bytes: Vec<u8> = frame
        .planes
        .iter()
        .flat_map(|p| p.data.iter().copied())
        .collect();
    (
        frame.pts,
        frame.width,
        frame.height,
        format!("{:?}", frame.format),
        (
            frame.color.matrix,
            frame.color.primaries,
            frame.color.transfer,
            frame.color.full_range,
        ),
        frame_md5(&bytes),
    )
}
fn reference<D: VideoDecoder>(
    mut decoder: D,
    info: &StreamInfo,
    packets: &[Packet],
    bootstrap: bool,
    finish: impl FnOnce(&mut D) -> Result<()>,
) -> Vec<Record> {
    let mut frames = Vec::new();
    if bootstrap && !info.extradata.is_empty() {
        decoder
            .send(&Packet {
                stream: info.index,
                pts: None,
                dts: None,
                duration: None,
                keyframe: false,
                data: info.extradata.clone(),
            })
            .unwrap();
    }
    for packet in packets {
        decoder.send(packet).unwrap();
        while let Some(frame) = decoder.receive().unwrap() {
            frames.push(record(frame));
        }
    }
    finish(&mut decoder).unwrap();
    while let Some(frame) = decoder.receive().unwrap() {
        frames.push(record(frame));
    }
    assert!(!frames.is_empty());
    frames
}
pub(super) fn expected(info: &StreamInfo, packets: &[Packet]) -> Vec<Record> {
    match &info.codec {
        Codec::Vp8 => reference(rpv_vp8::Decoder::new(), info, packets, false, |_| Ok(())),
        Codec::Mpeg1 | Codec::Mpeg2 => reference(
            rpv_mpeg2v::Decoder::with_time_base(info.time_base),
            info,
            packets,
            true,
            |d| d.drain(),
        ),
        Codec::Mpeg4Asp => reference(rpv_mpeg4v::Decoder::new(), info, packets, true, |d| {
            d.drain()
        }),
        Codec::Theora => reference(
            rpv_theora::Decoder::new(&info.extradata).unwrap(),
            info,
            packets,
            false,
            |_| Ok(()),
        ),
        Codec::ProRes => reference(rpv_prores::Decoder::new(), info, packets, false, |_| Ok(())),
        Codec::Other(name) if matches!(name.as_str(), "h263" | "h263p") => {
            reference(rpv_mpeg4v::Decoder::new(), info, packets, false, |d| {
                d.drain()
            })
        }
        Codec::Other(name) if name == "dnxhd" => {
            reference(rpv_dnxhd::Decoder::new(), info, packets, false, |_| Ok(()))
        }
        Codec::Other(_) if rpv_mpeg4v::msmpeg4::Version::from_codec(&info.codec).is_some() => {
            let version = rpv_mpeg4v::msmpeg4::Version::from_codec(&info.codec).unwrap();
            reference(
                rpv_mpeg4v::msmpeg4::Decoder::new(version, info.width, info.height).unwrap(),
                info,
                packets,
                false,
                |_| Ok(()),
            )
        }
        Codec::Vc1 => reference(
            rpv_vc1::Decoder::new(info).unwrap(),
            info,
            packets,
            false,
            |d| d.drain(),
        ),
        Codec::Other(name) if name == "wmv3" => reference(
            rpv_vc1::Decoder::new(info).unwrap(),
            info,
            packets,
            false,
            |d| d.drain(),
        ),
        Codec::Vp9 => reference(rpv_vp9sw::Decoder::new(), info, packets, false, |_| Ok(())),
        // Serial construction: independent of the player's worker count.
        Codec::Hevc => reference(
            rpv_hevcsw::Decoder::with_threads(info, 1).unwrap(),
            info,
            packets,
            false,
            |d| d.drain(),
        ),
        // The direct crate with one thread: the player runs it with frame
        // threads, whose output must be identical.
        Codec::Av1 => reference(
            rpv_av1sw::Decoder::new(info).unwrap(),
            info,
            packets,
            false,
            |d| d.drain(),
        ),
        // The direct crate with one thread: the player runs it with frame
        // threads, whose output must be identical.
        Codec::H264 => reference(
            rpv_h264sw::Decoder::new(info).unwrap(),
            info,
            packets,
            false,
            |d| d.finish(),
        ),
        other => panic!("missing direct crate oracle {other:?}"),
    }
}
fn actual(video: &mut Video, packets: &[Packet]) -> Vec<Record> {
    let mut frames = Vec::new();
    for packet in packets {
        video.send(packet).unwrap();
        while let Some(frame) = video.receive().unwrap() {
            let Frame::Cpu(frame) = frame else {
                panic!("CPU-only proof")
            };
            frames.push(record(frame));
        }
        assert_eq!(video.backend(), "native");
    }
    video.finish().unwrap();
    while let Some(frame) = video.receive().unwrap() {
        let Frame::Cpu(frame) = frame else {
            panic!("CPU-only proof")
        };
        frames.push(record(frame));
    }
    frames
}
#[test]
fn player_framemd5_pts_formats_and_flush_equal_the_direct_crates() {
    for path in fixtures() {
        let (info, packets) = inputs(path);
        let want = expected(&info, &packets);
        let mut video = Video::new(&info, None).unwrap();
        assert_eq!(actual(&mut video, &packets), want, "{path}");
        video.flush();
        assert!(video.receive().unwrap().is_none());
        assert_eq!(
            actual(&mut video, &packets),
            want,
            "{path} after seek/flush"
        );
        println!(
            "{path}: {} identical frames, PTS/format/color/drain/flush equal",
            want.len()
        );
    }
}
#[test]
fn corrupt_native_packet_waits_for_a_keyframe_without_permanent_fallback() {
    let (info, packets) = inputs(fixtures()[0]);
    let mut video = Video::new(&info, None).unwrap();
    video.send(&packets[0]).unwrap();
    let Frame::Cpu(first) = video.receive().unwrap().unwrap() else {
        panic!()
    };
    let want = record(first).5;
    let mut bad = packets[1].clone();
    bad.data = vec![0];
    assert!(matches!(video.send(&bad), Err(Error::Invalid(_))));
    assert_eq!(video.backend(), "native");
    for packet in &packets[1..] {
        assert!(!packet.keyframe);
        video.send(packet).unwrap();
        assert!(video.receive().unwrap().is_none());
    }
    let mut key = packets[0].clone();
    key.pts = Some(9999);
    video.send(&key).unwrap();
    let Frame::Cpu(frame) = video.receive().unwrap().unwrap() else {
        panic!()
    };
    let got = record(frame);
    assert_eq!(got.0, 9999);
    assert_eq!(got.5, want);
}

#[cfg(feature = "ffmpeg")]
#[test]
fn empty_packets_cannot_grow_the_replay_without_bound() {
    let (info, packets) = inputs(fixtures()[0]);
    let mut video = Video::new(&info, None).unwrap();
    video.remember(&packets[0], 16384);
    let mut empty = packets[1].clone();
    empty.data.clear();
    for _ in 0..16385 {
        video.remember(&empty, 16384);
    }
    assert!(video.replay.is_empty());
    video.fallback("test").unwrap();
    video.send(&packets[1]).unwrap();
    assert!(video.receive().unwrap().is_none());
    video.send(&packets[0]).unwrap();
    assert!(!video.waiting_keyframe);
    video.finish().unwrap();
    assert!(video.receive().unwrap().is_some());
}

#[path = "../../../tests/support/video_oracle.rs"]
mod corpus;
#[test]
#[ignore = "external: approved pinned video corpora through the CPU player facade"]
fn approved_external_vectors_equal_direct_crates() {
    use std::{fs, io::Read};
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut cases = Vec::new();
    let mut excluded = Vec::new();
    let mpeg2: String = include_str!("../../rpv-mpeg2v/tests/data/fate-manifest.tsv")
        .lines()
        .filter(|l| !l.starts_with('#'))
        .map(|line| {
            let p: Vec<_> = line.split_whitespace().collect();
            format!("{}  {}\n", p[1], p[0])
        })
        .collect();
    cases.extend(corpus::verify_corpus(&root.join("target/fate/mpeg2"), &mpeg2).unwrap());
    for (directory, manifest) in [
        (
            "target/fate/mpeg4",
            include_str!("../../rpv-mpeg4v/tests/data/fate-manifest.sha256"),
        ),
        (
            "target/281",
            include_str!("../../rpv-mpeg4v/tests/data/feature-manifest.sha256"),
        ),
        (
            "target/fate/vp3",
            include_str!("../../rpv-theora/tests/data/fate-manifest.sha256"),
        ),
        (
            "target/fate/prores",
            include_str!("../../rpv-prores/tests/data/fate-manifest.sha256"),
        ),
        (
            "target/fate/dnxhd",
            include_str!("../../rpv-dnxhd/tests/data/fate-manifest.sha256"),
        ),
        (
            "target/fate/vc1",
            include_str!("../../rpv-vc1/tests/data/fate-manifest.sha256"),
        ),
    ] {
        for path in corpus::verify_corpus(&root.join(directory), manifest).unwrap() {
            let name = path.file_name().unwrap().to_string_lossy();
            let reason = if directory == "target/fate/mpeg4"
                && (name.ends_with(".mp4")
                    || name.contains("sstp")
                    || name.contains("reserved-color-tags")
                    || name == "xvid_vlc_trac7411.h263")
            {
                Some("outside the approved MPEG4 subset")
            } else if name == "SMM0005.rcv" {
                Some(
                    "bridge vc1test demux returns Invalid after all 24 packets at clean EOF; the same 24 packet payloads are tested in the pinned MKV remux",
                )
            } else if name == "vp31.avi" {
                Some("VP3 is not in the authorized player codec list")
            } else {
                None
            };
            if let Some(reason) = reason {
                excluded.push((path, reason));
            } else {
                cases.push(path);
            }
        }
    }
    let remux = root.join("target/phase4-player-20261109/remux/SMM0005.mkv");
    let (_, remux_packets) = inputs_path(&remux);
    let original = fs::read(root.join("target/fate/vc1/SMM0005.rcv")).unwrap();
    let mut offset = 8 + u32::from_le_bytes(original[4..8].try_into().unwrap()) as usize + 24;
    for packet in &remux_packets {
        let length = u32::from_le_bytes([
            original[offset],
            original[offset + 1],
            original[offset + 2],
            0,
        ]) as usize;
        assert_eq!(packet.data, original[offset + 8..offset + 8 + length]);
        offset += 8 + length;
    }
    assert_eq!(remux_packets.len(), 24);
    assert_eq!(offset, original.len());
    cases.push(remux);
    let vp8 = root.join("target/vp8fate");
    for row in include_str!("../../rpv-vp8/tests/data/fate-manifest.tsv")
        .lines()
        .filter(|l| !l.starts_with('#'))
    {
        let fields: Vec<_> = row.split_whitespace().collect();
        let path = vp8.join(fields[0]);
        assert_eq!(
            frame_md5(&fs::read(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))),
            fields[1]
        );
        cases.push(path);
    }
    let mut vp9_members = 0;
    for directory in ["fate", "libvpx"] {
        let prefix = format!("test-data/conformance/vp9/{directory}/");
        let manifest: String = include_str!("../../../scripts/conformance.sha256")
            .lines()
            .filter_map(|line| {
                let (hash, path) = line.split_once("  ")?;
                let name = path.strip_prefix(&prefix)?;
                (!name.ends_with("md5sum")).then(|| format!("{hash}  {name}\n"))
            })
            .collect();
        for path in corpus::verify_corpus(&root.join(&prefix), &manifest).unwrap() {
            vp9_members += 1;
            let mut header = [0; 32];
            fs::File::open(&path)
                .unwrap()
                .read_exact(&mut header)
                .unwrap();
            let count = if &header[..4] == b"DKIF" {
                u32::from_le_bytes(header[24..28].try_into().unwrap())
            } else if header[..4] == [0x1a, 0x45, 0xdf, 0xa3] {
                inputs_path(&path).1.len() as u32
            } else {
                panic!("unexpected pinned VP9 container: {}", path.display())
            };
            if count > 0 && count <= 200 {
                cases.push(path);
            } else {
                excluded.push((path,"VP9 long/unspecified-count vector: existing crate proof retained; player gate uses complete <=200-frame IVF / <=200-packet WebM vectors"));
            }
        }
    }
    assert_eq!(vp9_members, 592);
    let mut results = Vec::new();
    let mut total = 0;
    let out = root.join("target/phase4-player-20261109");
    fs::create_dir_all(&out).unwrap();
    fs::write(
        out.join("external-exclusions.json"),
        serde_json::to_string_pretty(&excluded).unwrap(),
    )
    .unwrap();
    for path in cases {
        let (info, packets) = inputs_path(&path);
        let want = expected(&info, &packets);
        let mut video = Video::new(&info, None).unwrap();
        assert_eq!(video.backend(), "native", "{}", path.display());
        let got = actual(&mut video, &packets);
        assert_eq!(got, want, "{}", path.display());
        total += want.len();
        println!(
            "{}: {} identical complete frames",
            path.display(),
            want.len()
        );
        results.push(serde_json::json!({"path":path,"codec":format!("{:?}",info.codec),"packets":packets.len(),"frames":want.len(),"different":0,"hashes":got}));
        fs::write(
            out.join("external-results.json"),
            serde_json::to_string(&results).unwrap(),
        )
        .unwrap();
    }
    assert!(
        results.len() >= 100 && total >= 2000,
        "incomplete player corpus"
    );
    println!(
        "{} complete files, {total} identical frames, 0 different",
        results.len()
    );
}

#[cfg(feature = "ffmpeg")]
#[test]
fn demux_media_worker_and_eof_preserve_the_native_crate_pictures() {
    for relative in fixtures() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join(relative);
        let (info, packets) = inputs_path(&path);
        // The player counts from the container's start time (1.47 s in FFmpeg's TS).
        let start = crate::playback_source::open(&path)
            .unwrap()
            .demux
            .start_time()
            .map_or(0, |start| {
                crate::playback_source::start_ticks(start, info.time_base)
            });
        let want: Vec<_> = expected(&info, &packets)
            .into_iter()
            .map(|mut picture| {
                picture.0 -= start;
                picture
            })
            .collect();
        let mut media = crate::playback::Decoder::open(&path).unwrap();
        assert_eq!(media.video.as_ref().unwrap().backend(), "native");
        let mut got = Vec::new();
        let mut pumps = 0;
        loop {
            while let Some(frame) = media.pending.pop_front() {
                let Frame::Cpu(frame) = frame else {
                    panic!("CPU-only media proof")
                };
                got.push(record(frame));
            }
            if media.eof {
                break;
            }
            media.pump(1_000_000.0, false, 1).unwrap();
            pumps += 1;
            assert!(pumps < 10000, "media worker failed to reach EOF");
        }
        assert_eq!(got, want, "{relative}: full media worker");
    }
}

#[cfg(feature = "ffmpeg")]
#[test]
fn decoded_replay_output_is_bounded_and_recovers_at_the_next_key() {
    let (info, packets) = inputs(fixtures()[0]);
    let mut video = Video::new(&info, None).unwrap();
    for i in 0..96 {
        let mut key = packets[0].clone();
        key.pts = Some(i);
        key.keyframe = i == 0;
        video.remember(&key, 16384);
    }
    video.fallback("test").unwrap();
    assert!(video.buffered.is_empty());
    assert!(video.waiting_keyframe);
    let mut key = packets[0].clone();
    key.pts = Some(1000);
    video.send(&key).unwrap();
    video.finish().unwrap();
    assert_eq!(video.receive().unwrap().unwrap().pts(), 1000);
}

#[cfg(not(windows))]
#[test]
#[ignore = "external: pinned interlaced VC-1 decodes natively, equal to the bridge"]
fn interlaced_vc1_decodes_natively_equal_to_the_bridge() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/fate/vc1");
    corpus::verify_corpus(
        &root,
        include_str!("../../rpv-vc1/tests/data/fate-manifest.sha256"),
    )
    .unwrap();
    for name in ["SA10143.vc1", "ilaced_twomv.vc1"] {
        let (info, packets) = inputs_path(&root.join(name));
        let want = reference(
            BridgeVideoDecoder::new(&info).unwrap(),
            &info,
            &packets,
            false,
            |d| d.finish(),
        );
        let mut video = Video::new(&info, None).unwrap();
        let mut got = Vec::new();
        for packet in &packets {
            video.send(packet).unwrap();
            while let Some(Frame::Cpu(frame)) = video.receive().unwrap() {
                got.push(record(frame));
            }
        }
        video.finish().unwrap();
        while let Some(Frame::Cpu(frame)) = video.receive().unwrap() {
            got.push(record(frame));
        }
        assert_eq!(video.backend(), "native", "{name}");
        // Pictures, format and color are exact. The bridge stamps SA10143's drained
        // last picture 0 (a backward jump); native keeps the clock, so a pts may
        // differ only where the bridge's goes backward.
        let picture = |r: &Record| (r.1, r.2, r.3.clone(), r.4, r.5.clone());
        assert_eq!(
            got.iter().map(picture).collect::<Vec<_>>(),
            want.iter().map(picture).collect::<Vec<_>>(),
            "{name}"
        );
        assert!(
            got.windows(2).all(|w| w[0].0 < w[1].0),
            "{name}: native pts"
        );
        for (i, (a, b)) in got.iter().zip(&want).enumerate() {
            assert!(
                a.0 == b.0 || (i > 0 && b.0 < want[i - 1].0),
                "{name} pts {i}"
            );
        }
        println!("{name}: {} bridge-identical native frames", got.len());
    }
}

#[cfg(feature = "ffmpeg")]
#[test]
fn corrupt_vc1_packet_preserves_complete_output_before_reference_reset() {
    let (info, packets) = inputs("rpv-vc1/tests/data/SA00040.vc1");
    let want = expected(&info, &packets[..2]);
    assert_eq!(want.len(), 2);
    for fallback in [false, true] {
        let mut video = Video::new(&info, None).unwrap();
        video.send(&packets[0]).unwrap();
        video.send(&packets[1]).unwrap();
        let Some(Frame::Cpu(first)) = video.receive().unwrap() else {
            panic!()
        };
        assert_eq!(record(first), want[0]);
        let mut bad = packets[2].clone();
        bad.data.extend_from_slice(&[0, 0, 1, 0x0e]);
        assert!(matches!(video.send(&bad), Err(Error::Invalid(_))));
        if fallback {
            video.fallback("test").unwrap();
        }
        video.finish().unwrap();
        let Some(Frame::Cpu(held)) = video.receive().unwrap() else {
            panic!("previous complete picture lost")
        };
        assert_eq!(record(held), want[1]);
        assert!(video.receive().unwrap().is_none());
        assert_eq!(video.backend(), if fallback { "ffmpeg" } else { "native" });
    }
}

#[test]
fn corrupt_native_recovery_keeps_bounded_output_and_accepts_a_new_key() {
    let (info, packets) = inputs(fixtures()[0]);
    let mut video = Video::new(&info, None).unwrap();
    for i in 0..96 {
        let mut key = packets[0].clone();
        key.pts = Some(i);
        video.send(&key).unwrap();
    }
    let mut bad = packets[1].clone();
    bad.data = vec![0];
    assert!(matches!(video.send(&bad), Err(Error::Invalid(_))));
    let mut pts = Vec::new();
    while let Some(frame) = video.receive().unwrap() {
        pts.push(frame.pts());
    }
    assert_eq!(pts, (0..64).collect::<Vec<_>>());
    let mut key = packets[0].clone();
    key.pts = Some(1000);
    video.send(&key).unwrap();
    assert_eq!(video.receive().unwrap().unwrap().pts(), 1000);
    assert_eq!(video.backend(), "native");
}

fn facade_records(video: &mut Video, packets: &[Packet]) -> Vec<Record> {
    let mut got = Vec::new();
    for packet in packets {
        video.send(packet).unwrap();
        while let Some(Frame::Cpu(frame)) = video.receive().unwrap() {
            got.push(record(frame));
        }
    }
    video.finish().unwrap();
    while let Some(Frame::Cpu(frame)) = video.receive().unwrap() {
        got.push(record(frame));
    }
    got
}

/// HEVC the software decoder cannot hold (picture area, retained 4:4:4 bytes)
/// starts on it, reports Unsupported and replays into the bridge without
/// losing or repeating a picture.
#[cfg(feature = "ffmpeg")]
#[test]
fn hevc_capacity_limits_replay_into_the_bridge_with_its_complete_output() {
    for path in [
        "rpv-hevcsw/tests/data/area-8192x2064.hevc",
        "rpv-hevcsw/tests/data/rext444-4096x2752.hevc",
    ] {
        let (info, packets) = inputs(path);
        let want = reference(
            BridgeVideoDecoder::new(&info).unwrap(),
            &info,
            &packets,
            false,
            |d| d.finish(),
        );
        let mut video = Video::new(&info, None).unwrap();
        assert_eq!(video.backend(), "native", "{path}");
        let got = facade_records(&mut video, &packets);
        assert_eq!(video.backend(), "ffmpeg", "{path}");
        assert_eq!(got, want, "{path}");
    }
}

#[test]
fn corrupt_hevc_packet_waits_for_a_keyframe_without_permanent_fallback() {
    let (info, packets) = inputs("../test-data/hevc.mkv");
    let first = expected(&info, &packets[..1]);
    let mut video = Video::new(&info, None).unwrap();
    video.send(&packets[0]).unwrap();
    let mut bad = packets[1].clone();
    bad.data = vec![0];
    // Batched access units surface the damage when the batch is decoded:
    // at the latest when the stream is finished.
    let failed = matches!(video.send(&bad), Err(Error::Invalid(_)))
        || matches!(video.finish(), Err(Error::Invalid(_)));
    assert!(failed, "damaged access unit was accepted");
    assert_eq!(video.backend(), "native");
    for packet in packets[1..].iter().filter(|p| !p.keyframe) {
        video.send(packet).unwrap();
    }
    let mut before = Vec::new();
    while let Some(Frame::Cpu(frame)) = video.receive().unwrap() {
        before.push(record(frame));
    }
    // Only the complete picture decoded before the damage survives.
    assert_eq!(before, first);
    let mut key = packets[0].clone();
    key.pts = Some(9999);
    video.send(&key).unwrap();
    video.finish().unwrap();
    let Some(Frame::Cpu(frame)) = video.receive().unwrap() else {
        panic!("no picture after the new keyframe")
    };
    let got = record(frame);
    assert_eq!(got.0, 9999);
    assert_eq!(got.5, first[0].5);
    assert_eq!(video.backend(), "native");
}

#[test]
#[ignore = "external: FLV1 through the CPU player facade vs ffmpeg"]
fn spark_frames_and_seek_match_ffmpeg() {
    let path = std::env::var_os("RPV_SPARK_SAMPLE")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| {
            Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/audio/container.flv")
        });
    let (info, packets) = inputs_path(&path);
    let want = ffmpeg_framemd5(&path);
    assert!(!want.is_empty());
    let mut video = Video::new(&info, None).unwrap();
    for _ in 0..2 {
        let pictures = actual(&mut video, &packets);
        assert_eq!(pictures.len(), want.len());
        for (i, (frame, hash)) in pictures.iter().zip(&want).enumerate() {
            assert_eq!(&frame.5, hash, "frame {i}");
        }
        video.flush();
    }
}

fn ffmpeg_framemd5(path: &Path) -> Vec<String> {
    let out = std::process::Command::new("/usr/bin/ffmpeg")
        .args(["-v", "error", "-threads", "2", "-i"])
        .arg(path)
        .args(["-map", "0:v:0", "-f", "framemd5", "-"])
        .output()
        .unwrap();
    assert!(out.status.success(), "ffmpeg framemd5 {}", path.display());
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter(|l| !l.starts_with('#') && !l.trim().is_empty())
        .map(|l| l.rsplit(',').next().unwrap().trim().to_string())
        .collect()
}

fn ffprobe_format(path: &Path) -> (String, String) {
    let out = std::process::Command::new("/usr/bin/ffprobe")
        .args(["-v", "error", "-select_streams", "v:0"])
        .args([
            "-show_entries",
            "stream=profile,pix_fmt",
            "-of",
            "default=nw=1",
        ])
        .arg(path)
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    let field = |key: &str| {
        text.lines()
            .find_map(|l| l.strip_prefix(key))
            .unwrap_or_default()
            .to_string()
    };
    (field("profile="), field("pix_fmt="))
}

/// Pinned HEVC conformance plus the 8/10-bit fixtures, decoded by the CPU
/// player facade (no card), against `/usr/bin/ffmpeg` 8.1.3 framemd5.
/// Vectors the crate classifies outside its profile set are listed, run
/// through the facade for the record, and never counted as equal.
#[test]
#[ignore = "external: pinned HEVC conformance through the CPU player facade vs /usr/bin/ffmpeg"]
fn hevc_conformance_through_the_player_equals_ffmpeg_framemd5() {
    use std::fs;
    let version = std::process::Command::new("/usr/bin/ffmpeg")
        .arg("-version")
        .output()
        .unwrap();
    let version = String::from_utf8_lossy(&version.stdout);
    assert!(
        version.starts_with("ffmpeg version 8.1.3 "),
        "oracle must be /usr/bin/ffmpeg 8.1.3: {}",
        version.lines().next().unwrap_or_default()
    );
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let prefix = "test-data/conformance/hevc/fate/";
    let manifest: String = include_str!("../../../scripts/conformance.sha256")
        .lines()
        .filter_map(|line| {
            let (hash, path) = line.split_once("  ")?;
            let name = path.strip_prefix(prefix)?;
            (!name.ends_with("md5sum")).then(|| format!("{hash}  {name}\n"))
        })
        .collect();
    let mut cases = corpus::verify_corpus(&root.join(prefix), &manifest).unwrap();
    assert_eq!(cases.len(), 188, "pinned HEVC identities");
    for fixture in [
        "crates/rpv-hevcsw/tests/data/tiny.hevc",
        "test-data/ts-hevc-ac3.ts",
        "test-data/hevc.mkv",
        "test-data/hevc.mp4",
        "test-data/hevc-fragmented.mp4",
    ] {
        cases.push(root.join(fixture));
    }
    let (mut equal, mut different, mut frames) = (0, 0, 0);
    let mut results = Vec::new();
    let mut outside = Vec::new();
    for path in cases {
        let (profile, pix) = ffprobe_format(&path);
        let supported = matches!(
            pix.as_str(),
            "yuv420p"
                | "yuv420p10le"
                | "yuv420p12le"
                | "yuv422p10le"
                | "yuv422p12le"
                | "yuv444p"
                | "yuv444p10le"
                | "yuv444p12le"
        ) && matches!(
            profile.as_str(),
            "Main" | "Main Still Picture" | "Main 10" | "Main 12" | "Rext" | "0" | "5"
        );
        if !supported {
            let (info, packets) = inputs_path(&path);
            let mut video = match Video::new(&info, None) {
                Ok(video) => video,
                Err(e) => {
                    let note = format!("{profile}/{pix}: open {e:?}");
                    println!("{}: fora ({note})", path.display());
                    outside.push(serde_json::json!({"path":path,"note":note}));
                    continue;
                }
            };
            let mut outcome = Ok(0usize);
            for packet in &packets {
                let step = video.send(packet).and_then(|_| {
                    let mut n = 0;
                    while video.receive()?.is_some() {
                        n += 1;
                    }
                    Ok(n)
                });
                outcome = match (outcome, step) {
                    (Ok(a), Ok(b)) => Ok(a + b),
                    (_, Err(e)) | (Err(e), _) => Err(e),
                };
                if outcome.is_err() {
                    break;
                }
            }
            let note = format!("{profile}/{pix}: backend={} {outcome:?}", video.backend());
            println!("{}: fora ({note})", path.display());
            outside.push(serde_json::json!({"path":path,"note":note}));
            continue;
        }
        let (info, packets) = inputs_path(&path);
        let mut video = Video::new(&info, None).unwrap();
        assert_eq!(video.backend(), "native", "{}", path.display());
        let got = facade_records(&mut video, &packets);
        assert_eq!(video.backend(), "native", "{}", path.display());
        let oracle = ffmpeg_framemd5(&path);
        assert!(!oracle.is_empty(), "{}", path.display());
        let ours: Vec<_> = got.iter().map(|r| r.5.clone()).collect();
        let same = ours.len() == oracle.len() && ours == oracle;
        if same {
            equal += 1;
            frames += oracle.len();
        } else {
            different += 1;
        }
        println!(
            "{}: {} ({} frames, oracle {})",
            path.display(),
            if same { "igual" } else { "diferente" },
            ours.len(),
            oracle.len()
        );
        results.push(serde_json::json!({"path":path,"profile":profile,"pix_fmt":pix,"packets":packets.len(),"frames":ours.len(),"oracle_frames":oracle.len(),"equal":same,"records":got}));
    }
    let out = root.join("target/phase4-hevcsw-player-20261109");
    fs::create_dir_all(&out).unwrap();
    fs::write(
        out.join("conformance-results.json"),
        serde_json::to_string(&serde_json::json!({"ffmpeg":version.lines().next(),"equal":equal,"different":different,"frames":frames,"outside":outside,"results":results})).unwrap(),
    )
    .unwrap();
    println!(
        "hevc player: {equal} igual, {different} diferente, {} fora, {frames} frames",
        outside.len()
    );
    assert_eq!(different, 0);
    assert!(equal >= 186 + 5, "HEVC player floor: {equal}");
}

/// Decode speed of a real file through the CPU facade, for the first
/// `RPV_HEVC_PERF_SECONDS` of video. Reports, never asserts real time.
#[cfg(not(windows))]
#[test]
#[ignore = "external: set RPV_HEVC_PERF_FILE (and optionally RPV_HEVC_PERF_SECONDS)"]
fn hevc_cpu_decode_speed_of_a_real_file() {
    let path = std::env::var_os("RPV_HEVC_PERF_FILE").expect("RPV_HEVC_PERF_FILE");
    let seconds: f64 = std::env::var("RPV_HEVC_PERF_SECONDS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(120.0);
    let mut source = crate::playback_source::open(Path::new(&path)).unwrap();
    let info = source
        .demux
        .streams()
        .iter()
        .find(|s| s.kind == StreamKind::Video)
        .unwrap()
        .clone();
    let limit = (seconds * info.time_base.den as f64 / info.time_base.num as f64) as i64;
    let mut packets = Vec::new();
    while let Some(packet) = source.demux.read_packet().unwrap() {
        if packet.stream != info.index {
            continue;
        }
        if packet.pts.is_some_and(|pts| pts >= limit) {
            break;
        }
        packets.push(packet);
    }
    for backend in ["native", "ffmpeg"] {
        let mut video = Video::new(&info, None).unwrap();
        if backend == "ffmpeg" {
            video.inner = Decoder::Cpu(Software::oracle(&info).unwrap());
        }
        let start = std::time::Instant::now();
        let mut frames = 0usize;
        for packet in &packets {
            video.send(packet).unwrap();
            while video.receive().unwrap().is_some() {
                frames += 1;
            }
        }
        video.finish().unwrap();
        while video.receive().unwrap().is_some() {
            frames += 1;
        }
        let wall = start.elapsed().as_secs_f64();
        assert_eq!(video.backend(), backend);
        println!(
            "{backend}: {}x{} {:?} {} packets, {frames} frames in {wall:.2}s = {:.2} fps",
            info.width,
            info.height,
            info.codec,
            packets.len(),
            frames as f64 / wall
        );
    }
}

#[test]
#[ignore = "external: set RPV_ORACLE_FILE (and optionally RPV_ORACLE_FRAMEMD5)"]
fn file_through_native_player_equals_framemd5() {
    let path = std::env::var_os("RPV_ORACLE_FILE").expect("RPV_ORACLE_FILE");
    let path = Path::new(&path);
    let oracle: Vec<String> = match std::env::var_os("RPV_ORACLE_FRAMEMD5") {
        Some(md5_path) => std::fs::read_to_string(md5_path)
            .unwrap()
            .lines()
            .filter(|l| !l.starts_with('#') && !l.trim().is_empty())
            .map(|l| l.rsplit(',').next().unwrap().trim().to_string())
            .collect(),
        None => ffmpeg_framemd5(path),
    };
    assert!(!oracle.is_empty(), "empty oracle for {}", path.display());
    let mut source = crate::playback_source::open(path).unwrap();
    let info = source
        .demux
        .streams()
        .iter()
        .find(|s| s.kind == StreamKind::Video)
        .unwrap()
        .clone();
    let mut video = Video::new(&info, None).unwrap();
    assert_eq!(video.backend(), "native", "{}", path.display());
    let mut ours = Vec::new();
    while let Some(packet) = source.demux.read_packet().unwrap() {
        if packet.stream != info.index {
            continue;
        }
        video.send(&packet).unwrap();
        while let Some(Frame::Cpu(frame)) = video.receive().unwrap() {
            ours.push(record(frame).5);
        }
    }
    video.finish().unwrap();
    while let Some(Frame::Cpu(frame)) = video.receive().unwrap() {
        ours.push(record(frame).5);
    }
    assert_eq!(video.backend(), "native", "{}", path.display());
    assert_eq!(ours.len(), oracle.len(), "frame count {}", path.display());
    assert_eq!(ours, oracle, "framemd5 {}", path.display());
}

#[test]
fn av1_flush_with_frames_in_flight_restarts_cleanly() {
    let (info, packets) = inputs(AV1);
    let want = expected(&info, &packets);
    for cut in [1, packets.len() / 2, packets.len() - 1] {
        let mut video = Video::new(&info, None).unwrap();
        assert_eq!(video.backend(), "native");
        for packet in &packets[..cut] {
            video.send(packet).unwrap();
        }
        video.flush();
        assert!(video.receive().unwrap().is_none(), "cut {cut}");
        assert_eq!(actual(&mut video, &packets), want, "cut {cut}");
    }
}

#[test]
fn av1_corrupt_packet_waits_for_a_keyframe_without_permanent_fallback() {
    let (info, packets) = inputs(AV1);
    let want = expected(&info, &packets);
    let mut video = Video::new(&info, None).unwrap();
    let mut bad = packets[1].clone();
    bad.data = vec![0x12, 0x00, 0x32, 0x01, 0xff];
    video.send(&packets[0]).unwrap();
    assert!(matches!(video.send(&bad), Err(Error::Invalid(_))));
    assert_eq!(video.backend(), "native");
    for packet in &packets[2..] {
        assert!(!packet.keyframe);
        video.send(packet).unwrap();
    }
    video.flush();
    let mut key = packets[0].clone();
    key.pts = Some(9999);
    video.send(&key).unwrap();
    video.finish().unwrap();
    let Some(Frame::Cpu(frame)) = video.receive().unwrap() else {
        panic!("no picture after the new keyframe")
    };
    let got = record(frame);
    assert_eq!(got.0, 9999);
    assert_eq!(got.5, want[0].5);
    assert_eq!(video.backend(), "native");
}

/// Every pinned AV1 vector (and `RPV_AV1SW_EXTRA` clips) through the
/// player's media worker equals `/usr/bin/ffmpeg` with libdav1d frame by
/// frame; monochrome (no gray format in rpv-core) must reach the bridge and
/// be refused there.
#[test]
#[ignore = "external: pinned AV1 corpus and /usr/bin/ffmpeg libdav1d"]
fn av1_vectors_through_the_media_worker_equal_libdav1d() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let manifest = include_str!("../../../scripts/conformance.sha256");
    let mut cases = Vec::new();
    for directory in ["fate", "libaom"] {
        let prefix = format!("test-data/conformance/av1/{directory}/");
        let manifest: String = manifest
            .lines()
            .filter_map(|line| {
                let (hash, path) = line.split_once("  ")?;
                let name = path.strip_prefix(&prefix)?;
                Some(format!("{hash}  {name}\n"))
            })
            .collect();
        cases.extend(corpus::verify_corpus(&root.join(&prefix), &manifest).unwrap());
    }
    assert_eq!(cases.len(), 255, "approved AV1 corpus membership");
    if let Ok(dir) = std::env::var("RPV_AV1SW_EXTRA") {
        let mut extra: Vec<_> = std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().path())
            .filter(|p| p.extension().is_some_and(|x| x == "ivf"))
            .collect();
        extra.sort();
        cases.extend(extra);
    }
    let (mut files, mut frames, mut refused) = (0, 0, 0);
    for path in cases {
        let out = std::process::Command::new("/usr/bin/ffmpeg")
            .args([
                "-v", "error", "-nostdin", "-threads", "2", "-c:v", "libdav1d", "-i",
            ])
            .arg(&path)
            .args([
                "-map",
                "0:v:0",
                "-noautoscale",
                "-fps_mode",
                "passthrough",
                "-f",
                "framemd5",
                "-",
            ])
            .output()
            .unwrap();
        let want = corpus::parse_framemd5(out).unwrap();
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        let mut media = crate::playback::Decoder::open(&path).unwrap();
        let mut got = Vec::new();
        let mut pumps = 0;
        let result = loop {
            while let Some(frame) = media.pending.pop_front() {
                let Frame::Cpu(frame) = frame else {
                    panic!("CPU-only media proof")
                };
                got.push(record(frame).5);
            }
            if media.eof {
                break Ok(());
            }
            if let Err(e) = media.pump(1_000_000.0, false, 1) {
                break Err(e);
            }
            pumps += 1;
            assert!(pumps < 100_000, "{name}: no EOF");
        };
        let backend = media.video.as_ref().unwrap().backend();
        if name.contains("monochrome") {
            // rpv-core has no gray format: the native decoder hands the
            // stream to the bridge, which refuses it instead of showing a
            // wrong picture.
            assert_eq!(backend, "ffmpeg", "{name}");
            assert!(
                matches!(&result, Err(Error::Unsupported(m)) if m.starts_with("pixel format")),
                "{name}: {result:?}"
            );
            assert!(got.is_empty(), "{name}");
            refused += 1;
            println!("{name}: refused by the bridge (gray)");
            continue;
        }
        result.unwrap();
        assert_eq!(backend, "native", "{name}");
        assert_eq!(got, want, "{name}");
        files += 1;
        frames += got.len();
        println!("{name}: {} frames equal", got.len());
    }
    assert_eq!(refused, 2, "the two pinned monochrome vectors");
    println!("{files} files, {frames} frames equal to libdav1d, {refused} gray refused");
}

#[test]
fn h264_flush_with_frames_in_flight_restarts_cleanly() {
    let (info, packets) = inputs(H264);
    let want = expected(&info, &packets);
    for cut in [1, packets.len() / 2, packets.len() - 1] {
        let mut video = Video::new(&info, None).unwrap();
        assert_eq!(video.backend(), "native");
        for packet in &packets[..cut] {
            video.send(packet).unwrap();
        }
        video.flush();
        assert!(video.receive().unwrap().is_none(), "cut {cut}");
        assert_eq!(actual(&mut video, &packets), want, "cut {cut}");
    }
}

#[test]
fn h264_corrupt_packet_waits_for_a_keyframe_without_permanent_fallback() {
    let (info, packets) = inputs(H264);
    let want = expected(&info, &packets);
    let mut video = Video::new(&info, None).unwrap();
    video.send(&packets[0]).unwrap();
    let mut bad = packets[1].clone();
    // A slice header that names a PPS that was never sent.
    bad.data = vec![0, 0, 0, 1, 0x41, 0x9a, 0x7f, 0xff, 0xff];
    // Frame threads report a worker failure on a later call, at the
    // latest when the stream is finished.
    let failed = matches!(video.send(&bad), Err(Error::Invalid(_)))
        || matches!(video.finish(), Err(Error::Invalid(_)));
    assert!(failed, "damaged access unit was accepted");
    assert_eq!(video.backend(), "native");
    for packet in packets[2..].iter().filter(|p| !p.keyframe) {
        video.send(packet).unwrap();
    }
    video.flush();
    let mut key = packets[0].clone();
    key.pts = Some(9999);
    video.send(&key).unwrap();
    video.finish().unwrap();
    let Some(Frame::Cpu(frame)) = video.receive().unwrap() else {
        panic!("no picture after the new keyframe")
    };
    let got = record(frame);
    assert_eq!(got.0, 9999);
    assert_eq!(got.5, want[0].5);
    assert_eq!(video.backend(), "native");
}

/// Elementary streams carry no timestamps (every picture has pts 0): the
/// pictures still pending when a corrupt packet arrives are shown, not
/// taken for repeats of the last one.
#[test]
fn h264_untimed_corrupt_packet_keeps_the_pending_pictures() {
    let (info, packets) = inputs("../test-data/conformance/h264/fate/FRext/HPCV_BRCM_A.264");
    assert!(packets.iter().all(|p| p.pts.is_none()));
    let want = expected(&info, &packets);
    let mut video = Video::new(&info, None).unwrap();
    let mut got = Vec::new();
    let mut sent = 0;
    while got.is_empty() {
        video.send(&packets[sent]).unwrap();
        sent += 1;
        while let Some(Frame::Cpu(frame)) = video.receive().unwrap() {
            got.push(record(frame));
        }
    }
    let shown = got.len();
    for packet in &packets[sent..sent + 2] {
        video.send(packet).unwrap();
    }
    let mut bad = packets[sent + 2].clone();
    bad.data = vec![0, 0, 0, 1, 0x41, 0x9a, 0x7f, 0xff, 0xff];
    let failed = matches!(video.send(&bad), Err(Error::Invalid(_)))
        || matches!(video.finish(), Err(Error::Invalid(_)));
    assert!(failed, "damaged access unit was accepted");
    while let Some(Frame::Cpu(frame)) = video.receive().unwrap() {
        got.push(record(frame));
    }
    assert!(got.len() > shown, "pending pictures dropped");
    // Pictures in display order; the cut may leave out a reordered one.
    let mut rest = want.iter();
    for record in &got {
        assert!(
            rest.any(|w| w == record),
            "{record:?} out of order or wrong"
        );
    }
}

/// Field pictures are outside rpv-h264sw: the stream starts on it and the
/// Unsupported picture replays into the bridge with the bridge's complete
/// output, whether it shows up on a send (whole stream) or only when the
/// stream is finished (its first field alone, which the bridge holds
/// without a picture: nothing may appear or fail).
#[cfg(not(feature = "ffmpeg"))]
#[test]
fn without_ffmpeg_out_of_scope_pictures_end_in_an_error_naming_the_codec() {
    // FMO slice groups remain outside rpv-h264sw (PAFF/MBAFF field pictures are now in scope).
    let (info, packets) = inputs("../test-data/conformance/h264/fate/FM1_BT_B.h264");
    let mut video = Video::new(&info, None).unwrap();
    assert_eq!(video.backend(), "native");
    let mut error = None;
    for packet in &packets {
        let result = video.send(packet).and_then(|()| {
            while video.receive()?.is_some() {}
            Ok(())
        });
        if let Err(e) = result {
            error = Some(e);
            break;
        }
    }
    let error = error.or_else(|| video.finish().err());
    match error {
        Some(Error::Unsupported(message)) => assert!(
            message.starts_with(crate::ffmpeg::WITHOUT_FFMPEG)
                && message.contains("h264")
                && message.contains("FMO"),
            "{message}"
        ),
        other => panic!("{other:?}"),
    }
}

#[cfg(feature = "ffmpeg")]
#[test]
fn h264_out_of_scope_pictures_replay_into_the_bridge_on_send_and_finish() {
    let (info, packets) = inputs("../test-data/conformance/h264/fate/CAFI1_SVA_C.264");
    for (count, switched_on_send) in [(packets.len(), true), (1, false)] {
        let packets = &packets[..count];
        let mut bridge = BridgeVideoDecoder::new(&info).unwrap();
        let mut want = Vec::new();
        for packet in packets {
            bridge.send(packet).unwrap();
            while let Some(frame) = bridge.receive().unwrap() {
                want.push(record(frame));
            }
        }
        bridge.finish().unwrap();
        while let Some(frame) = bridge.receive().unwrap() {
            want.push(record(frame));
        }
        assert_eq!(want.is_empty(), count == 1);
        let mut video = Video::new(&info, None).unwrap();
        assert_eq!(video.backend(), "native");
        let mut got = Vec::new();
        for packet in packets {
            video.send(packet).unwrap();
            while let Some(Frame::Cpu(frame)) = video.receive().unwrap() {
                got.push(record(frame));
            }
        }
        assert_eq!(
            video.backend() == "ffmpeg",
            switched_on_send,
            "{count} packets: phase of the switch"
        );
        video.finish().unwrap();
        while let Some(Frame::Cpu(frame)) = video.receive().unwrap() {
            got.push(record(frame));
        }
        assert_eq!(video.backend(), "ffmpeg", "{count} packets");
        assert_eq!(got, want, "{count} packets");
    }
}

/// Pictures through the facade, skipping packets reported as corrupt like
/// the media worker.
fn tolerant_records(video: &mut Video, packets: &[Packet]) -> Vec<Record> {
    let mut got = Vec::new();
    let mut take = |video: &mut Video| loop {
        match video.receive() {
            Ok(Some(Frame::Cpu(frame))) => got.push(record(frame)),
            Ok(None) | Err(Error::Invalid(_)) => break,
            Ok(Some(Frame::Gpu(_))) => panic!("CPU-only proof"),
            Err(e) => panic!("{e:?}"),
        }
    };
    for packet in packets {
        match video.send(packet) {
            Ok(()) => take(video),
            Err(Error::Invalid(_)) => (),
            Err(e) => panic!("{e:?}"),
        }
    }
    match video.finish() {
        Ok(()) | Err(Error::Invalid(_)) => take(video),
        Err(e) => panic!("{e:?}"),
    }
    got
}

/// SP slices and FMO are outside rpv-h264sw and show up after it already
/// showed pictures, so the replay into the bridge must skip the pictures
/// already shown: by timestamp, or by count in these elementary streams,
/// which carry none. The bridge alone conceals FMO differently from run to
/// run (86 to 91 of 305 frames differed between its own runs), so FM1_FT_E
/// compares the sequence and leaves its pixels out.
#[cfg(feature = "ffmpeg")]
#[test]
fn h264_refused_after_shown_pictures_continues_like_the_bridge_alone() {
    for name in ["FM1_FT_E.264", "sp1_bt_a.h264", "sp2_bt_b.h264"] {
        let path = format!("../test-data/conformance/h264/fate/{name}");
        let (info, packets) = inputs(&path);
        let mut timed = packets.clone();
        for (i, packet) in timed.iter_mut().enumerate() {
            packet.pts = Some(i as i64);
        }
        let mut video = Video::new(&info, None).unwrap();
        assert_eq!(video.backend(), "native");
        let mut cases = vec![(
            "timed",
            tolerant_records(&mut video, &timed),
            bridge_player(&info, &timed),
        )];
        assert_eq!(video.backend(), "ffmpeg", "{name}");
        let full = Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join(&path);
        let (result, backend, got) = media_worker_records(&full);
        result.unwrap();
        assert_eq!(backend, "ffmpeg", "{name}");
        cases.push(("media worker", got, bridge_player(&info, &packets)));
        for (case, mut got, mut want) in cases {
            if name == "FM1_FT_E.264" {
                for record in got.iter_mut().chain(want.iter_mut()) {
                    record.5.clear();
                }
            }
            assert_eq!(got.len(), want.len(), "{name} {case}");
            assert_eq!(got, want, "{name} {case}");
        }
    }
}

/// Transport streams time only the first access unit of each PES; a
/// refusal on an untimed packet with nothing shown yet must replay the
/// whole history (CAFI1 is refused on its first picture).
#[cfg(feature = "ffmpeg")]
#[test]
fn h264_mixed_timestamps_refused_before_anything_shown_play_like_the_bridge() {
    let (info, mut packets) = inputs("../test-data/conformance/h264/fate/CAFI1_SVA_C.264");
    for (i, p) in packets.iter_mut().enumerate() {
        p.pts = (i % 2 == 0).then_some(i as i64 * 10);
    }
    let want = bridge_player(&info, &packets);
    let mut video = Video::new(&info, None).unwrap();
    let got = tolerant_records(&mut video, &packets);
    assert_eq!(video.backend(), "ffmpeg");
    assert_eq!(got.len(), want.len());
    assert_eq!(got, want);
}

/// An in-scope stream followed at an IDR by an out-of-scope one: rpv-h264sw
/// refuses the IDR picture only on the next send, with pictures of the
/// previous GOP still pending, so those must replay into the bridge too.
#[cfg(feature = "ffmpeg")]
#[test]
fn h264_refused_idr_keeps_the_previous_gop_tail() {
    let (info, a) = inputs("rpv-h264sw/tests/data/synth-high8-cabac.h264");
    let (_, b) = inputs("../test-data/conformance/h264/fate/CAFI1_SVA_C.264");
    let mut d = rpv_h264sw::Decoder::new(&info).unwrap();
    let mut order = Vec::new();
    for (i, p) in a.iter().enumerate() {
        d.send(&with_pts(p, i as i64)).unwrap();
        while let Some(f) = d.receive().unwrap() {
            order.push((f.pts, record(f).5));
        }
    }
    d.finish().unwrap();
    while let Some(f) = d.receive().unwrap() {
        order.push((f.pts, record(f).5));
    }
    let mut packets = a.clone();
    for (rank, (index, _)) in order.iter().enumerate() {
        packets[*index as usize].pts = Some(rank as i64 * 10);
    }
    let n = packets.len();
    packets.extend(
        b.iter()
            .enumerate()
            .map(|(i, p)| with_pts(p, (n + i) as i64 * 10)),
    );
    assert!(packets[n].keyframe);
    let a_hashes: Vec<String> = order.into_iter().map(|o| o.1).collect();
    let in_a = |r: &[Record]| r.iter().filter(|r| a_hashes.contains(&r.5)).count();
    let want = bridge_player(&info, &packets);
    let mut video = Video::new(&info, None).unwrap();
    let got = tolerant_records(&mut video, &packets);
    assert_eq!(video.backend(), "ffmpeg");
    assert_eq!(in_a(&want), a_hashes.len());
    assert_eq!(in_a(&got), a_hashes.len());
    assert_eq!(got, want);
}

/// Frame threads report a corrupt picture up to a few sends late, after
/// the next keyframe was accepted; recovery must not drop that keyframe's
/// GOP (nor when one thread reports it on the keyframe's own send).
#[test]
fn h264_corrupt_picture_before_a_keyframe_keeps_the_next_gop() {
    for path in [
        "../test-data/conformance/h264/fate/MIDR_MW_D.264",
        "../test-data/conformance/h264/fate/BA_MW_D.264",
    ] {
        let (info, mut packets) = inputs(path);
        for (i, p) in packets.iter_mut().enumerate() {
            p.pts = Some(i as i64);
        }
        let keys: Vec<usize> = (0..packets.len())
            .filter(|&i| packets[i].keyframe)
            .collect();
        let k = *keys.iter().find(|&&k| k >= 6).unwrap();
        let end = keys
            .iter()
            .find(|&&e| e > k)
            .map_or(i64::MAX, |&e| e as i64);
        let clean = expected(&info, &packets);
        let gop = |r: &[Record]| -> Vec<Record> {
            r.iter()
                .filter(|r| r.0 >= k as i64 && r.0 < end)
                .cloned()
                .collect()
        };
        let want = gop(&clean);
        assert!(!want.is_empty());
        for back in 1..=8usize {
            let mut bad = packets.clone();
            let data = &mut bad[k - back].data;
            let mut x = 0x1234_5678u32;
            let from = data.len() / 3;
            for b in &mut data[from..] {
                x = x.wrapping_mul(1664525).wrapping_add(1013904223);
                *b = (x >> 24) as u8;
            }
            let mut video = Video::new(&info, None).unwrap();
            let got = tolerant_records(&mut video, &bad);
            assert_eq!(video.backend(), "native");
            assert_eq!(
                gop(&got),
                want,
                "{path}: corrupt {back} before keyframe {k}"
            );
            assert!(
                got.windows(2).all(|w| w[0].0 < w[1].0),
                "{path}: pictures repeated or out of order"
            );
            // At most rpv-h264sw's error delay (4 threads + 2) is re-sent.
            assert!(
                video.restart_packets <= 6,
                "{path}: {}",
                video.restart_packets
            );
        }
    }
}

/// A corrupt packet in the middle of a GOP: recovery waits for the next
/// keyframe without decoding the GOP again (the restart only helps a
/// keyframe sent after the damage, within the decoder's error delay).
#[test]
fn corrupt_packet_mid_gop_is_not_decoded_again() {
    for (path, corrupt) in [
        ("../test-data/h264.mkv", 40),
        ("../test-data/conformance/h264/fate/BA_MW_D.264", 45),
        ("../test-data/conformance/h264/fate/MIDR_MW_D.264", 95),
        ("../test-data/hevc.mkv", 36),
        ("../test-data/av1.mkv", 36),
    ] {
        let (info, mut packets) = inputs(path);
        if packets[0].pts.is_none() {
            for (i, p) in packets.iter_mut().enumerate() {
                p.pts = Some(i as i64);
            }
        }
        let data = &mut packets[corrupt].data;
        let mut x = 0x1234_5678u32;
        let from = data.len() / 3;
        for b in &mut data[from..] {
            x = x.wrapping_mul(1664525).wrapping_add(1013904223);
            *b = (x >> 24) as u8;
        }
        let mut video = Video::new(&info, None).unwrap();
        let got = tolerant_records(&mut video, &packets);
        assert_eq!(video.backend(), "native", "{path}");
        assert_eq!(video.restart_packets, 0, "{path}");
        assert!(got.windows(2).all(|w| w[0].0 < w[1].0), "{path}");
    }
}

/// AVI carries only decode timestamps and transport streams time only the
/// first access unit of a PES: a picture without pts takes, like the
/// bridge's best-effort timestamp, the dts of the access unit decoded when
/// FFmpeg outputs it, which stays in display order with B-frames too.
#[test]
#[cfg_attr(windows, ignore = "requires rpv-bridge (libav* not linked on Windows)")]
fn pictures_without_pts_take_the_bridges_timestamps() {
    #[cfg(not(windows))]
    {
        for (name, codec) in [
            ("gen-h264-mp3vbr.avi", "H.264"),
            ("h5-review/h264-bframes.avi", "H.264 B-frames"),
            ("h5-review/hevc-g20.avi", "HEVC B-frames"),
            // No VUI reorder hint: the delay is the reorder seen, not the DPB size.
            ("h5-review/ba-novui.avi", "H.264 without VUI"),
        ] {
            let path = Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../test-data")
                .join(name);
            let (result, backend, got) = media_worker_records(&path);
            result.unwrap();
            assert_eq!(backend, "native", "{codec}");
            let (info, packets) = inputs_path(&path);
            assert!(packets.iter().all(|p| p.pts.is_none() && p.dts.is_some()));
            let want = bridge_player(&info, &packets);
            assert_eq!(got.len(), want.len(), "{codec}");
            // The bridge drains its last pictures without a timestamp (0); they
            // continue the decoded spacing here instead.
            let tail = want.iter().rev().take_while(|r| r.0 == 0).count();
            let shown = want.len() - tail;
            assert!(shown > 1, "{codec}");
            assert_eq!(got[..shown], want[..shown], "{codec}");
            for (g, w) in got[shown..].iter().zip(&want[shown..]) {
                assert_eq!(
                    (g.1, g.2, &g.3, g.4, &g.5),
                    (w.1, w.2, &w.3, w.4, &w.5),
                    "{codec}"
                );
            }
            assert!(got.windows(2).all(|w| w[0].0 < w[1].0), "{codec}");
        }
        let (info, mut packets) = inputs("../test-data/ts-h264-aac.ts");
        for p in packets.iter_mut().skip(1).step_by(2) {
            p.pts = None;
            p.dts = None;
        }
        let mut video = Video::new(&info, None).unwrap();
        let got = tolerant_records(&mut video, &packets);
        assert_eq!(video.backend(), "native");
        assert_eq!(got, bridge_player(&info, &packets), "TS");
    }
}

/// Frames of one GOP in `records`, by the timestamps of its first packet
/// and of the next keyframe.
fn gop_of(packets: &[Packet], key: usize, records: &[Record]) -> Vec<Record> {
    let start = packets[key].pts.unwrap();
    let end = packets[key + 1..]
        .iter()
        .find(|p| p.keyframe)
        .map_or(i64::MAX, |p| p.pts.unwrap());
    records
        .iter()
        .filter(|r| r.0 >= start && r.0 < end)
        .cloned()
        .collect()
}

fn scrambled(packets: &[Packet], index: usize) -> Vec<Packet> {
    let mut bad = packets.to_vec();
    let data = &mut bad[index].data;
    let mut x = 0x1234_5678u32;
    let from = data.len() / 3;
    for b in &mut data[from..] {
        x = x.wrapping_mul(1664525).wrapping_add(1013904223);
        *b = (x >> 24) as u8;
    }
    bad
}

/// rpv-hevcsw batches access units up to a keyframe, so a damaged batch
/// fails on the keyframe's own send: that keyframe's GOP must still play.
#[test]
fn hevc_damaged_batch_reported_on_the_keyframe_keeps_its_gop() {
    let (info, packets) = inputs("../test-data/h5-review/hevc-g20.mkv");
    let keys: Vec<usize> = (0..packets.len())
        .filter(|&i| packets[i].keyframe)
        .collect();
    assert_eq!(keys, [0, 17, 37, 57]);
    let clean = expected(&info, &packets);
    let want = gop_of(&packets, 37, &clean);
    assert_eq!(want.len(), 20);
    for back in [1, 2, 4, 8] {
        let bad = scrambled(&packets, 37 - back);
        let mut video = Video::new(&info, None).unwrap();
        let got = tolerant_records(&mut video, &bad);
        assert_eq!(video.backend(), "native");
        assert_eq!(gop_of(&packets, 37, &got), want, "corrupt {}", 37 - back);
        assert!(
            got.windows(2).all(|w| w[0].0 < w[1].0),
            "corrupt {}",
            37 - back
        );
    }
}

/// Finishing the damaged decoder flushes its reorder buffer: a P picture of
/// the GOP being restarted comes out before its B pictures and must not
/// hide them (1080p, so the error arrives late; timing varies, so repeated).
#[test]
fn h264_restart_keeps_the_b_pictures_of_the_restarted_gop() {
    let (info, packets) = inputs("../test-data/h5-review/h264-1080-g12.mkv");
    let clean = expected(&info, &packets);
    for key in [12, 24, 36] {
        let want = gop_of(&packets, key, &clean);
        for round in 0..3 {
            for back in [1, 2] {
                let bad = scrambled(&packets, key - back);
                let mut video = Video::new(&info, None).unwrap();
                let got = tolerant_records(&mut video, &bad);
                assert_eq!(
                    gop_of(&packets, key, &got),
                    want,
                    "keyframe {key}, corrupt {}, round {round}",
                    key - back
                );
            }
        }
    }
}

#[cfg(feature = "ffmpeg")]
fn with_pts(packet: &Packet, pts: i64) -> Packet {
    Packet {
        pts: Some(pts),
        ..packet.clone()
    }
}

/// What the player showed before rpv-h264sw: the facade on the bridge,
/// skipping packets the bridge reports as corrupt like the media worker.
#[cfg(any(feature = "ffmpeg", not(windows)))]
fn bridge_player(info: &StreamInfo, packets: &[Packet]) -> Vec<Record> {
    let mut video = Video::new(info, None).unwrap();
    video.inner = super::Decoder::Cpu(super::Software::oracle(info).unwrap());
    tolerant_records(&mut video, packets)
}

/// Pictures of `path` through the player's media worker until EOF, and the
/// backend that decoded them.
#[cfg(any(feature = "ffmpeg", not(windows)))]
fn media_worker_records(path: &Path) -> (Result<()>, &'static str, Vec<Record>) {
    let mut media = crate::playback::Decoder::open(path).unwrap();
    let mut got = Vec::new();
    let mut pumps = 0usize;
    let result = loop {
        while let Some(frame) = media.pending.pop_front() {
            let Frame::Cpu(frame) = frame else {
                panic!("CPU-only media proof")
            };
            got.push(record(frame));
        }
        if media.eof {
            break Ok(());
        }
        if let Err(e) = media.pump(1_000_000.0, false, 1) {
            break Err(e);
        }
        pumps += 1;
        assert!(pumps < 1_000_000, "{}: no EOF", path.display());
    };
    (
        result,
        media.video.as_ref().expect("video stream").backend(),
        got,
    )
}

/// Every pinned H.264 conformance vector through the player's media worker:
/// in-scope streams stay on rpv-h264sw (4 frame threads) and equal the
/// direct crate with one thread, which the sweep proves equal to FFmpeg;
/// field, FMO and SP/SI streams replay into the bridge and equal its own
/// output (FM1_FT_E in sequence only, as the bridge alone differs between
/// its own runs); monochrome (no gray format in rpv-core) reaches the bridge and is
/// refused there. `RPV_H264SW_YAMATO=<chunk index>` adds a real Hi10p
/// episode chunk, compared with the complete FFmpeg framemd5 of the episode
/// (segments under `RPV_H264SW_YAMATO_DIR`, default this checkout's target).
#[cfg(not(windows))]
#[test]
#[ignore = "external: pinned H.264 corpus, Yamato chunks and /usr/bin/ffmpeg oracles"]
fn h264_vectors_through_the_media_worker_equal_the_crate_or_the_bridge() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let manifest = include_str!("../../../scripts/conformance.sha256");
    let mut cases = Vec::new();
    for prefix in [
        "test-data/conformance/h264/fate/",
        "test-data/conformance/h264/fate/FRext/",
    ] {
        let manifest: String = manifest
            .lines()
            .filter_map(|line| {
                let (hash, path) = line.split_once("  ")?;
                let name = path.strip_prefix(prefix)?;
                (!name.contains('/') && name != "md5sum").then(|| format!("{hash}  {name}\n"))
            })
            .collect();
        cases.extend(corpus::verify_corpus(&root.join(prefix), &manifest).unwrap());
    }
    assert_eq!(cases.len(), 195, "pinned H.264 corpus membership");
    let (mut native, mut bridged, mut refused, mut frames) = (0, 0, 0, 0);
    let mut mismatched = Vec::new();
    for path in &cases {
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        let (result, backend, mut got) = media_worker_records(path);
        let (info, packets) = inputs_path(path);
        if backend == "native" {
            result.unwrap_or_else(|e| panic!("{name}: {e:?}"));
            assert_eq!(got, expected(&info, &packets), "{name}");
            native += 1;
        } else if let Err(e) = &result {
            assert!(
                matches!(e, Error::Unsupported(m) if m.starts_with("pixel format")),
                "{name}: {e:?}"
            );
            assert!(got.is_empty(), "{name}");
            refused += 1;
            println!("{name}: refused by the bridge ({e:?})");
            continue;
        } else {
            let mut want = bridge_player(&info, &packets);
            if name == "FM1_FT_E.264" {
                // The bridge alone conceals FMO differently from run to run.
                for record in got.iter_mut().chain(want.iter_mut()) {
                    record.5.clear();
                }
            }
            if got != want {
                println!(
                    "{name}: bridge fallback {} frames, bridge alone {}",
                    got.len(),
                    want.len()
                );
                mismatched.push(name.clone());
            }
            bridged += 1;
        }
        frames += got.len();
        println!("{name}: {backend}, {} frames equal", got.len());
    }
    println!(
        "{} files: {native} native, {bridged} bridge fallback, {refused} refused; {frames} frames equal",
        cases.len()
    );
    assert!(native >= 109, "too few H.264 vectors on the own decoder");
    assert!(
        mismatched.is_empty(),
        "bridge fallback differs: {mismatched:?}"
    );
    if let Ok(chunk) = std::env::var("RPV_H264SW_YAMATO") {
        let base = std::env::var_os("RPV_H264SW_YAMATO_DIR").map_or_else(
            || root.join("target/h264-software-20261109/yamato-segmented"),
            std::path::PathBuf::from,
        );
        let segments: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(base.join("segments.json")).unwrap())
                .unwrap();
        let segment = &segments["segments"][chunk.parse::<usize>().unwrap()];
        let first = segment["first_frame"].as_u64().unwrap() as usize;
        let count = segment["pictures"].as_u64().unwrap() as usize;
        let want: Vec<String> = std::fs::read_to_string(base.join("run/ffmpeg-full/full.framemd5"))
            .unwrap()
            .lines()
            .filter(|l| !l.starts_with('#') && !l.trim().is_empty())
            .skip(first)
            .take(count)
            .map(|l| l.rsplit(',').next().unwrap().trim().to_string())
            .collect();
        let path = std::path::PathBuf::from(segment["file"].as_str().unwrap());
        let start = std::time::Instant::now();
        let (result, backend, got) = media_worker_records(&path);
        let seconds = start.elapsed().as_secs_f64();
        result.unwrap();
        assert_eq!(backend, "native");
        assert_eq!(got.len(), count, "Yamato chunk {chunk}: frame count");
        let different = got.iter().zip(&want).filter(|(g, w)| &g.5 != *w).count();
        assert_eq!(different, 0, "Yamato chunk {chunk}");
        println!(
            "Yamato chunk {chunk}: {count} frames equal to FFmpeg through the media worker, {:.1} fps",
            count as f64 / seconds
        );
    }
}

/// rpv-h264sw reports a picture when the next access unit starts, so an
/// Unsupported picture shows up while the following packet is sent. In an
/// intra-only stream that packet is a keyframe as well: the replay must
/// still hold the packet before it, or the bridge never sees that picture.
#[cfg(feature = "ffmpeg")]
#[test]
fn h264_unsupported_picture_reported_on_the_next_keyframe_is_replayed() {
    let (info, packets) = inputs("../test-data/conformance/h264/fate/CAMA1_Sony_C.jsv");
    assert!(packets.iter().all(|p| p.keyframe));
    let mut bridge = BridgeVideoDecoder::new(&info).unwrap();
    let mut want = Vec::new();
    for packet in &packets {
        bridge.send(packet).unwrap();
        while let Some(frame) = bridge.receive().unwrap() {
            want.push(record(frame));
        }
    }
    bridge.finish().unwrap();
    while let Some(frame) = bridge.receive().unwrap() {
        want.push(record(frame));
    }
    let mut video = Video::new(&info, None).unwrap();
    assert_eq!(video.backend(), "native");
    let got = facade_records(&mut video, &packets);
    assert_eq!(video.backend(), "ffmpeg");
    assert_eq!(got, want);
}

/// Records after a seek: `packets[..cut]` played, a flush, then
/// `packets[from..]` to the end.
#[cfg(not(windows))]
fn seek_records(video: &mut Video, packets: &[Packet], cut: usize, from: usize) -> Vec<Record> {
    let mut got = Vec::new();
    for packet in &packets[..cut] {
        video.send(packet).unwrap();
        while let Some(Frame::Cpu(frame)) = video.receive().unwrap() {
            got.push(record(frame));
        }
    }
    video.flush();
    got.clear();
    for packet in &packets[from..] {
        video.send(packet).unwrap();
        while let Some(Frame::Cpu(frame)) = video.receive().unwrap() {
            got.push(record(frame));
        }
    }
    video.finish().unwrap();
    while let Some(Frame::Cpu(frame)) = video.receive().unwrap() {
        got.push(record(frame));
    }
    got
}

/// Whether an Annex B packet carries an IDR slice.
#[cfg(not(windows))]
fn has_idr(data: &[u8]) -> bool {
    data.windows(4)
        .any(|w| w[..3] == [0, 0, 1] && w[3] & 0x9f == 5)
}

/// Demuxers flag plain I pictures as keyframes, so a seek lands on one
/// that is no IDR. The native decoder resumes there like the bridge
/// instead of showing nothing until the next IDR (or the end, when the
/// stream has no other).
#[test]
#[cfg_attr(windows, ignore = "requires rpv-bridge (libav* not linked on Windows)")]
fn h264_seek_to_a_non_idr_keyframe_resumes_like_the_bridge() {
    #[cfg(not(windows))]
    for name in [
        "BA1_Sony_D.jsv",
        "CABA1_Sony_D.jsv",
        "FRext/HPCV_BRCM_A.264",
    ] {
        let (info, mut packets) = inputs(&format!("../test-data/conformance/h264/fate/{name}"));
        // Timed by decode order only, like AVI.
        for (i, packet) in packets.iter_mut().enumerate() {
            packet.pts = None;
            packet.dts = Some(i as i64);
        }
        let from = (packets.len() / 2..packets.len())
            .find(|&i| packets[i].keyframe)
            .unwrap();
        assert!(
            !has_idr(&packets[from].data),
            "{name}: the seek lands on an IDR"
        );
        let cut = (from + 5).min(packets.len());
        let mut video = Video::new(&info, None).unwrap();
        assert_eq!(video.backend(), "native");
        let got = seek_records(&mut video, &packets, cut, from);
        assert_eq!(video.backend(), "native", "{name}");
        let mut bridge = Video::new(&info, None).unwrap();
        bridge.inner = super::Decoder::Cpu(super::Software::oracle(&info).unwrap());
        let want = seek_records(&mut bridge, &packets, cut, from);
        assert!(!want.is_empty(), "{name}");
        assert_eq!(got.len(), want.len(), "{name}: frames after the seek");
        // The bridge stamps 0 on the pictures it drains at the end.
        for (i, (got, want)) in got.iter().zip(&want).enumerate() {
            assert_eq!(got.5, want.5, "{name}: picture {i}");
            if want.0 != 0 {
                assert_eq!(got.0, want.0, "{name}: timestamp of picture {i}");
            }
        }
    }
}
