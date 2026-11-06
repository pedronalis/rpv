//! Materializes an inferred, non-output reference using a valid all-PCM intra picture.
use rpv_core::{Error, Result};
use rpv_h264::{Params, Picture};
pub(crate) fn materialize(params: &Params, p: &Picture) -> Result<Picture> {
    crate::validate::h264_params(params)?;
    if params.pps.entropy {
        return Err(Error::Invalid(
            "PCM materialization requires a temporary CAVLC PPS".into(),
        ));
    }
    let a = &params.sps;
    let b = &params.pps;
    let count =
        u64::from(a.width_mbs) * u64::from(a.height_map_units) * if a.frame_only { 1 } else { 2 };
    if count * 386 + 128 > crate::session::MAX_BITSTREAM as u64 {
        return Err(Error::Invalid(
            "inferred PCM reference exceeds bitstream capacity".into(),
        ));
    }
    let mut w = Writer {
        bytes: Vec::with_capacity((count * 386 + 128) as usize),
        bits: 0,
    };
    w.ue(0);
    w.ue(2);
    w.ue(u32::from(b.id));
    w.u(u32::from(p.header.frame_num), u32::from(a.log2_frame_num));
    if !a.frame_only {
        w.u(0, 1);
    }
    if a.poc_type == 0 {
        w.u(
            p.header.PicOrderCnt[0] as u32 & ((1u32 << a.log2_poc) - 1),
            u32::from(a.log2_poc),
        );
        if b.bottom_poc {
            w.se(0);
        }
    } else if a.poc_type == 1 && !a.delta_always_zero {
        w.se(0);
        if b.bottom_poc {
            w.se(0);
        }
    }
    if b.redundant {
        w.ue(0);
    }
    w.u(0, 1); // adaptive_ref_pic_marking_mode_flag: sliding-window reference setup
    w.se(0); // slice_qp_delta; I_PCM samples bypass transform and quantization
    if b.deblock {
        w.ue(1);
    }
    for mb in 0..count {
        if a.mbaff && !a.frame_only && mb % 2 == 0 {
            w.u(0, 1);
        }
        w.ue(25);
        w.align();
        w.bytes.extend_from_slice(&[128; 384]);
    }
    w.u(1, 1);
    w.align();
    let mut bitstream = vec![0, 0, 1, 0x41];
    let mut zeros = 0;
    for v in w.bytes {
        if zeros == 2 && v <= 3 {
            bitstream.push(3);
            zeros = 0;
        }
        bitstream.push(v);
        zeros = if v == 0 { zeros + 1 } else { 0 };
    }
    let mut generated = p.clone();
    generated.missing = false;
    generated.header.flags.set_is_intra(1);
    generated.header.flags.set_is_reference(1);
    generated.header.flags.set_IdrPicFlag(0);
    generated.header.flags.set_field_pic_flag(0);
    generated.header.flags.set_bottom_field_flag(0);
    generated.header.flags.set_complementary_field_pair(0);
    generated.bitstream = bitstream;
    generated.offsets = vec![0];
    generated.references.clear();
    Ok(generated)
}
struct Writer {
    bytes: Vec<u8>,
    bits: u8,
}
impl Writer {
    fn u(&mut self, v: u32, n: u32) {
        for i in (0..n).rev() {
            if self.bits == 0 {
                self.bytes.push(0);
            }
            let last = self.bytes.len() - 1;
            self.bytes[last] |= (((v >> i) & 1) as u8) << (7 - self.bits);
            self.bits = (self.bits + 1) % 8;
        }
    }
    fn ue(&mut self, v: u32) {
        let code = v + 1;
        let n = 32 - code.leading_zeros();
        self.u(0, n - 1);
        self.u(code, n);
    }
    fn se(&mut self, v: i32) {
        self.ue(if v <= 0 {
            (-v as u32) * 2
        } else {
            v as u32 * 2 - 1
        });
    }
    fn align(&mut self) {
        while self.bits != 0 {
            self.u(0, 1);
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use rpv_core::{Demuxer, Packet, StreamKind, VideoDecoder};
    #[test]
    fn inferred_picture_is_a_valid_neutral_pcm_frame_with_the_requested_identity() {
        let path =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../test-data/h264.mp4");
        let demux = rpv_mp4::Mp4Demuxer::open(&path).unwrap();
        let info = demux
            .streams()
            .iter()
            .find(|s| s.kind == StreamKind::Video)
            .unwrap()
            .clone();
        let mut parser = rpv_h264::Parser::new(&info).unwrap();
        let params = parser.initial_params().unwrap();
        let mut input = rpv_mp4::Mp4Demuxer::open(&path).unwrap();
        let mut first_packet = None;
        let p = loop {
            let pkt = input.read_packet().unwrap().unwrap();
            if pkt.stream != info.index {
                continue;
            }
            if first_packet.is_none() {
                first_packet = Some(pkt.clone());
            }
            if let Some(p) = parser.push(&pkt).unwrap().into_iter().find_map(|e| {
                if let rpv_h264::Event::Decode(p) = e {
                    Some(p)
                } else {
                    None
                }
            }) {
                break p;
            }
        };
        let mut p = p;
        p.header.flags.set_IdrPicFlag(0);
        p.header.frame_num = 1;
        p.header.PicOrderCnt = [2; 2];
        p.missing = true;
        let picture = materialize(&params, &p).unwrap();
        assert!(!picture.missing);
        assert_eq!(picture.slot, p.slot);
        let nal = &picture.bitstream[3..];
        let slice = rpv_h264::syntax::parse_slice(nal, &params.sps, &params.pps).unwrap();
        assert_eq!(slice.kind, 2);
        assert_eq!(slice.frame_num, 1);
        assert!(slice.reference);
        let mut decoder = rpv_bridge::BridgeVideoDecoder::new(&info).unwrap();
        decoder.send(&first_packet.unwrap()).unwrap();
        // Bridge packets use AVCC, whereas Vulkan consumes Annex B.
        let mut bytes = (nal.len() as u32).to_be_bytes().to_vec();
        bytes.extend_from_slice(nal);
        decoder
            .send(&Packet {
                stream: info.index,
                pts: Some(17),
                dts: Some(17),
                duration: None,
                keyframe: false,
                data: bytes,
            })
            .unwrap();
        decoder.finish().unwrap();
        let _first = decoder.receive().unwrap().unwrap();
        let frame = decoder.receive().unwrap().unwrap();
        assert_eq!((frame.width, frame.height), (320, 180));
        assert!(
            frame
                .planes
                .iter()
                .all(|p| p.data.iter().all(|&v| v == 128))
        );
        assert!(decoder.receive().unwrap().is_none());
    }
    #[test]
    fn mixed_intra_predictive_slices_are_not_reported_as_an_intra_picture() {
        let path =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../test-data/h264.mp4");
        let demux = rpv_mp4::Mp4Demuxer::open(&path).unwrap();
        let info = demux
            .streams()
            .iter()
            .find(|s| s.kind == StreamKind::Video)
            .unwrap()
            .clone();
        let mut parser = rpv_h264::Parser::new(&info).unwrap();
        let params = parser.initial_params().unwrap();
        assert!(!params.pps.entropy && !params.pps.weighted);
        let mut bytes = Vec::new();
        for (first, kind) in [(0, 2), (1, 0)] {
            let a = &params.sps;
            let b = &params.pps;
            let mut w = Writer {
                bytes: Vec::new(),
                bits: 0,
            };
            w.ue(first);
            w.ue(kind);
            w.ue(u32::from(b.id));
            w.u(1, u32::from(a.log2_frame_num));
            if !a.frame_only {
                w.u(0, 1);
            }
            if a.poc_type == 0 {
                w.u(2, u32::from(a.log2_poc));
                if b.bottom_poc {
                    w.se(0);
                }
            } else if a.poc_type == 1 && !a.delta_always_zero {
                w.se(0);
                if b.bottom_poc {
                    w.se(0);
                }
            }
            if b.redundant {
                w.ue(0);
            }
            if kind == 0 {
                w.u(0, 1);
                w.u(0, 1);
            }
            w.u(0, 1);
            w.se(0);
            if b.deblock {
                w.ue(1);
            }
            w.u(1, 1);
            w.align();
            let mut nal = vec![0x41];
            let mut zeros = 0;
            for v in w.bytes {
                if zeros == 2 && v <= 3 {
                    nal.push(3);
                    zeros = 0;
                }
                nal.push(v);
                zeros = if v == 0 { zeros + 1 } else { 0 };
            }
            bytes.extend_from_slice(&(nal.len() as u32).to_be_bytes());
            bytes.extend_from_slice(&nal);
        }
        bytes.extend_from_slice(&[0, 0, 0, 2, 9, 0xf0]);
        let events = parser
            .push(&Packet {
                stream: info.index,
                pts: Some(7),
                dts: Some(7),
                duration: None,
                keyframe: false,
                data: bytes,
            })
            .unwrap();
        let picture = events
            .into_iter()
            .find_map(|e| {
                if let rpv_h264::Event::Decode(p) = e {
                    Some(p)
                } else {
                    None
                }
            })
            .unwrap();
        assert_eq!(picture.offsets.len(), 2);
        assert_eq!(picture.header.flags.is_intra(), 0);
    }
}
