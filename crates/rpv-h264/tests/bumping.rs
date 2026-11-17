//! Output order when the DPB is full of references: a non-reference
//! picture output by the reorder rule frees its buffer, so it must not
//! also count as occupying the DPB and force a second, early output.
use rpv_core::{Codec, Packet, Rational, StreamInfo, StreamKind};
use rpv_h264::{Event, Parser};

#[derive(Default)]
struct Bits {
    bytes: Vec<u8>,
    used: u8,
}
impl Bits {
    fn u(&mut self, v: u32, n: u32) -> &mut Self {
        for i in (0..n).rev() {
            if self.used == 0 {
                self.bytes.push(0);
            }
            *self.bytes.last_mut().unwrap() |= (((v >> i) & 1) as u8) << (7 - self.used);
            self.used = (self.used + 1) % 8;
        }
        self
    }
    fn ue(&mut self, v: u32) -> &mut Self {
        let n = 32 - (v + 1).leading_zeros();
        self.u(0, n - 1).u(v + 1, n)
    }
    /// RBSP stop bit, alignment and emulation prevention after `header`.
    fn nal(&mut self, header: u8) -> Vec<u8> {
        self.u(1, 1);
        while self.used != 0 {
            self.u(0, 1);
        }
        let mut nal = vec![0, 0, 0, 1, header];
        let mut zeros = 0;
        for &b in &self.bytes {
            if zeros == 2 && b <= 3 {
                nal.push(3);
                zeros = 0;
            }
            nal.push(b);
            zeros = if b == 0 { zeros + 1 } else { 0 };
        }
        nal
    }
}

/// Main profile, 16x16, frame_num and POC lsb of 4 and 8 bits, three
/// reference frames, and a VUI declaring a reorder of two pictures in a
/// DPB of three frames.
fn parameter_sets() -> Vec<u8> {
    let mut sps = Bits::default();
    sps.u(77, 8).u(0, 8).u(41, 8).ue(0);
    sps.ue(0).ue(0).ue(4).ue(3).u(0, 1).ue(0).ue(0);
    sps.u(1, 1).u(1, 1).u(0, 1).u(1, 1);
    // VUI: no aspect, overscan, signal, chroma location, timing or HRD.
    sps.u(0, 1)
        .u(0, 1)
        .u(0, 1)
        .u(0, 1)
        .u(0, 1)
        .u(0, 1)
        .u(0, 1)
        .u(0, 1);
    sps.u(1, 1).u(1, 1).ue(0).ue(0).ue(16).ue(16).ue(2).ue(3);
    let mut pps = Bits::default();
    pps.ue(0)
        .ue(0)
        .u(0, 1)
        .u(0, 1)
        .ue(0)
        .ue(0)
        .ue(0)
        .u(0, 1)
        .u(0, 2);
    pps.ue(0).ue(0).ue(0).u(0, 1).u(0, 1).u(0, 1);
    [sps.nal(0x67), pps.nal(0x68)].concat()
}

/// One frame slice header; `kind` 2 is I, 0 is P, 1 is B.
fn picture(kind: u32, frame_num: u32, poc: u32, reference: bool, idr: bool) -> Vec<u8> {
    let mut s = Bits::default();
    s.ue(0).ue(kind).ue(0).u(frame_num, 4);
    if idr {
        s.ue(0);
    }
    s.u(poc, 8);
    if kind == 1 {
        s.u(1, 1);
    }
    if kind != 2 {
        s.u(0, 1);
    }
    for _ in 0..[1, 2, 0][kind as usize] {
        s.u(0, 1);
    }
    // dec_ref_pic_marking: no_output_of_prior_pics and long_term_reference
    // for the IDR, adaptive_ref_pic_marking_mode for other references.
    if idr {
        s.u(0, 1).u(0, 1);
    } else if reference {
        s.u(0, 1);
    }
    s.ue(0);
    let header = match (idr, reference) {
        (true, _) => 0x65,
        (false, true) => 0x41,
        (false, false) => 0x01,
    };
    s.nal(header)
}

#[test]
fn a_reference_full_dpb_outputs_four_pyramid_b_frames_in_display_order() {
    let info = StreamInfo {
        index: 0,
        kind: StreamKind::Video,
        codec: Codec::H264,
        time_base: Rational { num: 1, den: 30 },
        language: None,
        title: None,
        default: true,
        forced: false,
        extradata: parameter_sets(),
        width: 16,
        height: 16,
        sample_rate: 0,
        channels: 0,
    };
    // Display index, slice type, frame_num, reference, in decode order:
    // I0 P5 then a reference B3 and three non-reference B frames, the
    // first decoded B (B1) not the earliest shown of the four.
    let order = [
        (0, 2, 0, true),
        (5, 0, 1, true),
        (3, 1, 2, true),
        (1, 1, 3, false),
        (2, 1, 3, false),
        (4, 1, 3, false),
    ];
    let mut parser = Parser::new(&info).unwrap();
    let mut shown = Vec::new();
    let mut take = |events: Vec<Event>| {
        shown.extend(events.into_iter().filter_map(|e| match e {
            Event::Output { pts, .. } => Some(pts),
            _ => None,
        }))
    };
    for (i, &(display, kind, frame_num, reference)) in order.iter().enumerate() {
        let data = picture(kind, frame_num, 2 * display as u32, reference, i == 0);
        take(
            parser
                .push(&Packet {
                    stream: 0,
                    pts: Some(display),
                    dts: Some(i as i64),
                    duration: None,
                    keyframe: i == 0,
                    data,
                })
                .unwrap(),
        );
        take(parser.end_access_unit().unwrap());
    }
    take(parser.flush());
    assert_eq!(shown, [0, 1, 2, 3, 4, 5]);
}
