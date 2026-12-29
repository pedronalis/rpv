//! Transactional OBU assembly and the eight logical AV1 references.
use crate::{
    Event, Params, Picture,
    header::{self, Header, Reference},
    obu,
    sequence::{self, invalid},
};
use ash::vk::native as n;
use rpv_core::{Codec, Error, Packet, Result, StreamInfo, bits::BitReader};
use std::sync::Arc;
#[derive(Clone)]
struct Pending {
    hdr: rpv_core::hdr::HdrState,
    header: Arc<Header>,
    params: Params,
    bytes: Vec<u8>,
    offsets: Vec<u32>,
    sizes: Vec<u32>,
    next: usize,
    pts: i64,
    header_payload: Vec<u8>,
}
#[derive(Clone)]
pub struct Parser {
    initial_hdr: rpv_core::hdr::HdrState,
    hdr: rpv_core::hdr::HdrState,
    seq: Option<Params>,
    seq_bytes: Vec<u8>,
    active: Option<Params>,
    refs: [Option<Reference>; 8],
    live: [bool; 16],
    pending: Option<Pending>,
    presentation: Option<(u8, u8, i64, rpv_core::hdr::HdrState)>,
    recovering: bool,
    discarded: bool,
    skipping_frame: bool,
}
impl Parser {
    pub fn new(info: &StreamInfo) -> Result<Self> {
        if info.codec != Codec::Av1 {
            return Err(Error::Unsupported("not AV1".into()));
        }
        let mut p = Self {
            initial_hdr: Default::default(),
            hdr: rpv_core::hdr::HdrState::default(),
            seq: None,
            seq_bytes: Vec::new(),
            active: None,
            refs: std::array::from_fn(|_| None),
            live: [false; 16],
            pending: None,
            presentation: None,
            recovering: false,
            discarded: false,
            skipping_frame: false,
        };
        let extra = &info.extradata;
        let bytes = if extra.first() == Some(&0x81) {
            if extra.len() < 4 {
                return Err(invalid("truncated av1C"));
            }
            &extra[4..]
        } else {
            extra
        };
        for o in obu::parse(bytes)? {
            if o.kind == 5 {
                p.hdr.av1(o.payload);
            }
            if o.kind == 1 {
                p.sequence(o.payload)?;
            }
        }
        p.initial_hdr = p.hdr;
        Ok(p)
    }
    fn sequence(&mut self, payload: &[u8]) -> Result<()> {
        if self.pending.is_some() {
            return Err(invalid("AV1 sequence interrupts unfinished frame"));
        }
        if self.seq_bytes != payload {
            self.seq = Some(Arc::new(sequence::parse(payload)?));
            self.seq_bytes = payload.to_vec();
        }
        Ok(())
    }
    pub fn start_recovery(&mut self) {
        self.reset();
        self.recovering = true;
    }
    pub fn discarded_frames(&self) -> bool {
        self.discarded
    }
    pub fn initial_params(&self) -> Option<Params> {
        self.seq.clone()
    }
    pub fn push(&mut self, packet: &Packet) -> Result<Vec<Event>> {
        if packet.data.len() > 64 * 1024 * 1024 {
            return Err(invalid("AV1 temporal unit exceeds limit"));
        }
        let mut candidate = self.clone();
        let events = candidate.push_inner(packet)?;
        *self = candidate;
        Ok(events)
    }
    fn push_inner(&mut self, packet: &Packet) -> Result<Vec<Event>> {
        self.discarded = false;
        let mut out = Vec::new();
        for o in obu::parse(&packet.data)? {
            if !matches!(o.kind, 1 | 2)
                && self
                    .seq
                    .as_ref()
                    .is_some_and(|s| !s.includes(o.temporal, o.spatial))
            {
                continue;
            }
            match o.kind {
                1 => self.sequence(o.payload)?,
                5 => {
                    self.hdr.av1(o.payload);
                    if let Some(p) = &mut self.pending {
                        p.hdr = self.hdr;
                    }
                }
                2 => {
                    if !o.payload.is_empty() || self.pending.is_some() {
                        return Err(invalid("AV1 invalid temporal delimiter"));
                    }
                    self.output_presentation(&mut out);
                }
                3 | 6 => {
                    if self.pending.is_some() {
                        return Err(invalid("AV1 frame starts before previous tiles complete"));
                    }
                    let params = self
                        .seq
                        .clone()
                        .ok_or_else(|| invalid("AV1 frame before sequence"))?;
                    self.skipping_frame = false;
                    let h = if self.recovering {
                        match header::parse_recovering(
                            o.payload,
                            &params,
                            &mut self.refs,
                            o.temporal,
                            o.spatial,
                        )? {
                            (Some(h), _) => h,
                            (None, refresh) => {
                                // A lost picture invalidates every mapping it would refresh.
                                for (i, v) in self.refs.iter_mut().enumerate() {
                                    if refresh & (1 << i) != 0 {
                                        *v = None;
                                    }
                                }
                                self.free_unused(&mut out);
                                self.discarded = true;
                                self.skipping_frame = true;
                                continue;
                            }
                        }
                    } else {
                        header::parse(o.payload, &params, &mut self.refs, o.temporal, o.spatial)?
                    };
                    if let Some(idx) = h.show_existing {
                        self.existing(idx, &h, packet.pts.or(packet.dts).unwrap_or(0), &mut out)?;
                        if o.kind == 3 {
                            trailing_at(o.payload, h.header_bits)?;
                        }
                        continue;
                    }
                    for v in &mut self.refs {
                        if v.as_ref().is_some_and(|v| !v.valid) {
                            *v = None;
                        }
                    }
                    self.free_unused(&mut out);
                    let bits = h.header_bits;
                    self.pending = Some(Pending {
                        hdr: self.hdr,
                        header: Arc::new(h),
                        params,
                        bytes: o.bytes.to_vec(),
                        offsets: Vec::new(),
                        sizes: Vec::new(),
                        next: 0,
                        pts: packet.pts.or(packet.dts).unwrap_or(0),
                        header_payload: o.payload.to_vec(),
                    });
                    if o.kind == 6 {
                        self.tiles(o.payload, o.header_size, Some(bits), &mut out)?;
                    } else {
                        trailing_at(o.payload, bits)?;
                    }
                }
                4 => {
                    if self.skipping_frame {
                        continue;
                    }
                    let pending = self
                        .pending
                        .as_mut()
                        .ok_or_else(|| invalid("AV1 tiles without frame header"))?;
                    let offset = pending.bytes.len() + o.header_size;
                    if pending.bytes.len() + o.bytes.len() > 64 * 1024 * 1024 {
                        return Err(invalid("AV1 assembled frame exceeds limit"));
                    }
                    pending.bytes.extend_from_slice(o.bytes);
                    self.tiles(o.payload, offset, None, &mut out)?;
                }
                7 => {
                    if self.skipping_frame {
                        continue;
                    }
                    let pending = self
                        .pending
                        .as_ref()
                        .ok_or_else(|| invalid("AV1 redundant header without original"))?;
                    let bits = pending.header.header_bits;
                    for i in 0..bits {
                        if bit(o.payload, i) != bit(&pending.header_payload, i) {
                            return Err(invalid("AV1 redundant frame header differs"));
                        }
                    }
                    trailing_at(o.payload, bits)?;
                }
                8 => return Err(Error::Unsupported("AV1 external tile-list decoding".into())),
                _ => {}
            }
        }
        if self.pending.is_none() {
            self.output_presentation(&mut out);
        }
        if !self.discarded
            && self
                .refs
                .iter()
                .all(|r| r.as_ref().is_some_and(|r| r.valid))
        {
            self.recovering = false;
        }
        Ok(out)
    }
    fn tiles(
        &mut self,
        payload: &[u8],
        base: usize,
        start_bits: Option<usize>,
        out: &mut Vec<Event>,
    ) -> Result<()> {
        let p = self
            .pending
            .as_mut()
            .ok_or_else(|| invalid("AV1 tiles without pending frame"))?;
        let mut r = BitReader::new(payload);
        if let Some(bits) = start_bits {
            skip(&mut r, bits)?;
            align(&mut r)?;
        }
        let total = p.header.tiles.data.TileCols as usize * p.header.tiles.data.TileRows as usize;
        if total == 0 {
            return Err(invalid("AV1 empty tile grid"));
        }
        let explicit = total > 1 && r.flag()?;
        let bits = (p.header.tiles.col_log + p.header.tiles.row_log) as u32;
        let (first, last) = if explicit {
            (r.u(bits)? as usize, r.u(bits)? as usize)
        } else {
            (0, total - 1)
        };
        if first != p.next || last < first || last >= total {
            return Err(invalid("AV1 tile group is incomplete or out of order"));
        }
        align(&mut r)?;
        let mut at = r.position() / 8;
        for index in first..=last {
            let size = if index == last {
                payload.len() - at
            } else {
                let bytes = p.header.tiles.data.tile_size_bytes_minus_1 as usize + 1;
                let end = at
                    .checked_add(bytes)
                    .filter(|&v| v <= payload.len())
                    .ok_or_else(|| invalid("truncated AV1 tile size"))?;
                let mut v = 0usize;
                for (i, &b) in payload[at..end].iter().enumerate() {
                    v |= (b as usize) << (8 * i);
                }
                at = end;
                v.checked_add(1)
                    .ok_or_else(|| invalid("AV1 tile size overflow"))?
            };
            let end = at
                .checked_add(size)
                .filter(|&v| v <= payload.len())
                .ok_or_else(|| invalid("AV1 tile exceeds OBU"))?;
            if size == 0 {
                return Err(invalid("empty AV1 tile"));
            }
            p.offsets.push((base + at) as u32);
            p.sizes.push(size as u32);
            at = end;
        }
        if at != payload.len() {
            return Err(invalid("AV1 tile group has unconsumed bytes"));
        }
        p.next = last + 1;
        if p.next == total {
            self.finish_picture(out)?;
        }
        Ok(())
    }
    fn finish_picture(&mut self, out: &mut Vec<Event>) -> Result<()> {
        let p = self
            .pending
            .take()
            .ok_or_else(|| invalid("AV1 missing pending frame"))?;
        let h = &p.header;
        let mut references = Vec::new();
        let mut reference_slots = [-1; 7];
        if matches!(h.data.frame_type, 1 | 3) {
            for (i, &idx) in h.refs.iter().enumerate() {
                let reference = self.refs[idx as usize]
                    .as_ref()
                    .filter(|v| v.valid)
                    .ok_or_else(|| invalid("AV1 decode reference absent"))?;
                reference_slots[i] = reference.slot as i32;
                if references.iter().any(|(slot, _)| *slot == reference.slot) {
                    continue;
                }
                let old = &reference.header;
                let mut flags = n::StdVideoDecodeAV1ReferenceInfoFlags {
                    _bitfield_align_1: [],
                    _bitfield_1: n::__BindgenBitfieldUnit::new([0; 4]),
                };
                flags.set_disable_frame_end_update_cdf(
                    old.data.flags.disable_frame_end_update_cdf(),
                );
                flags.set_segmentation_enabled(old.data.flags.segmentation_enabled());
                let mut bias = 0;
                for i in 1..8 {
                    if header::relative(
                        old.data.OrderHints[i],
                        old.data.OrderHint,
                        p.params.order_bits,
                    ) > 0
                    {
                        bias |= 1 << i;
                    }
                }
                references.push((
                    reference.slot,
                    n::StdVideoDecodeAV1ReferenceInfo {
                        flags,
                        frame_type: old.data.frame_type as u8,
                        RefFrameSignBias: bias,
                        OrderHint: old.data.OrderHint,
                        SavedOrderHints: old.data.OrderHints,
                    },
                ));
            }
        }
        if h.show
            && self
                .presentation
                .is_some_and(|(spatial, _, _, _)| h.spatial >= spatial)
        {
            self.presentation = None;
            self.free_unused(out);
        }
        let slot = self
            .live
            .iter()
            .take(9)
            .position(|&v| !v)
            .ok_or_else(|| invalid("AV1 physical DPB full"))? as u8;
        if !self
            .active
            .as_ref()
            .is_some_and(|v| Arc::ptr_eq(v, &p.params))
        {
            out.push(Event::Params(p.params.clone()));
            self.active = Some(p.params);
        }
        self.live[slot as usize] = true;
        out.push(Event::Decode(Picture {
            hdr: p.hdr,
            header: p.header.clone(),
            bitstream: p.bytes,
            offsets: p.offsets,
            sizes: p.sizes,
            frame_header_offset: 0,
            slot,
            references,
            reference_slots,
            pts: p.pts,
            missing: false,
        }));
        for (i, ref_slot) in self.refs.iter_mut().enumerate() {
            if h.data.refresh_frame_flags & (1 << i) != 0 {
                *ref_slot = Some(Reference {
                    slot,
                    header: p.header.clone(),
                    valid: true,
                });
            }
        }
        if h.show {
            self.present(h.spatial, slot, p.pts);
        }
        self.free_unused(out);
        Ok(())
    }
    fn existing(&mut self, idx: u8, h: &Header, pts: i64, out: &mut Vec<Event>) -> Result<()> {
        let source = self.refs[idx as usize]
            .clone()
            .filter(|v| v.valid)
            .ok_or_else(|| invalid("AV1 existing reference absent"))?;
        if !self.live[source.slot as usize] {
            return Err(invalid("AV1 existing physical slot inactive"));
        }
        if h.data.frame_type == 0 {
            let mut updated = source.clone();
            updated.header = Arc::new(h.clone());
            self.refs = std::array::from_fn(|_| Some(updated.clone()));
        }
        self.present(h.spatial, source.slot, pts);
        self.free_unused(out);
        Ok(())
    }
    fn present(&mut self, spatial: u8, slot: u8, pts: i64) {
        if self
            .presentation
            .is_none_or(|(old, _, _, _)| spatial >= old)
        {
            self.presentation = Some((spatial, slot, pts, self.hdr));
        }
    }
    fn output_presentation(&mut self, out: &mut Vec<Event>) {
        if let Some((_, slot, pts, hdr)) = self.presentation.take() {
            out.push(Event::Output { slot, pts, hdr });
        }
        self.free_unused(out);
    }
    fn free_unused(&mut self, out: &mut Vec<Event>) {
        for slot in 0..16 {
            if self.live[slot]
                && self
                    .presentation
                    .is_none_or(|(_, pending, _, _)| pending as usize != slot)
                && !self.refs.iter().flatten().any(|v| v.slot as usize == slot)
            {
                self.live[slot] = false;
                out.push(Event::Free { slot: slot as u8 });
            }
        }
    }
    pub fn flush(&mut self) -> Vec<Event> {
        self.pending = None;
        self.refs = std::array::from_fn(|_| None);
        let mut out = Vec::new();
        self.output_presentation(&mut out);
        out
    }
    pub fn reset(&mut self) {
        self.hdr = self.initial_hdr;
        self.recovering = false;
        self.discarded = false;
        self.skipping_frame = false;
        self.pending = None;
        self.presentation = None;
        self.refs = std::array::from_fn(|_| None);
        self.live.fill(false);
        self.active = None;
    }
}
fn skip(r: &mut BitReader<'_>, bits: usize) -> Result<()> {
    let mut left = bits;
    while left != 0 {
        let n = left.min(32);
        r.u(n as u32)?;
        left -= n;
    }
    Ok(())
}
fn align(r: &mut BitReader<'_>) -> Result<()> {
    while !r.position().is_multiple_of(8) {
        if r.flag()? {
            return Err(invalid("AV1 nonzero byte alignment"));
        }
    }
    Ok(())
}
fn trailing_at(payload: &[u8], bits: usize) -> Result<()> {
    let mut r = BitReader::new(payload);
    skip(&mut r, bits)?;
    sequence::trailing(&mut r)
}
fn bit(bytes: &[u8], index: usize) -> Option<bool> {
    bytes
        .get(index / 8)
        .map(|v| v & (1 << (7 - index % 8)) != 0)
}

#[cfg(test)]
mod slot_tests {
    use super::*;
    use rpv_core::{Demuxer, StreamKind};
    #[test]
    fn replacing_a_lower_spatial_output_does_not_require_a_tenth_dpb_slot() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../test-data/av1.mkv");
        let mut d = rpv_bridge::BridgeDemuxer::open(&root).unwrap();
        let info = d
            .streams()
            .iter()
            .find(|s| s.kind == StreamKind::Video)
            .unwrap()
            .clone();
        let mut parser = Parser::new(&info).unwrap();
        let params = parser.initial_params().unwrap();
        let mut first = None;
        while let Some(pkt) = d.read_packet().unwrap() {
            if pkt.stream != info.index {
                continue;
            }
            for e in parser.push(&pkt).unwrap() {
                if let Event::Decode(p) = e {
                    first = Some(p);
                    break;
                }
            }
            if first.is_some() {
                break;
            }
        }
        let first = first.unwrap();
        parser.reset();
        parser.refs = std::array::from_fn(|i| {
            Some(Reference {
                slot: i as u8,
                header: first.header.clone(),
                valid: true,
            })
        });
        parser.live[..9].fill(true);
        parser.presentation = Some((0, 8, 0, Default::default()));
        let mut h = (*first.header).clone();
        h.data.frame_type = 1;
        h.data.refresh_frame_flags = 0;
        h.refs = [0, 1, 2, 3, 4, 5, 6];
        h.show = true;
        h.spatial = 1;
        parser.pending = Some(Pending {
            hdr: rpv_core::hdr::HdrState::default(),
            header: Arc::new(h),
            params,
            bytes: first.bitstream,
            offsets: first.offsets,
            sizes: first.sizes,
            next: 1,
            pts: 1,
            header_payload: Vec::new(),
        });
        let mut events = Vec::new();
        parser.finish_picture(&mut events).unwrap();
        let slot = events
            .iter()
            .find_map(|e| {
                if let Event::Decode(p) = e {
                    Some(p.slot)
                } else {
                    None
                }
            })
            .unwrap();
        assert!(slot < 9, "requested physical slot {slot}");
        parser.output_presentation(&mut events);
        assert!(
            events
                .iter()
                .any(|e| matches!(e,Event::Output{slot:s,pts:1,..} if *s==slot))
        );
    }
}
