//! POC, reference marking and output bumping; no device access.
use crate::{
    Event, Params, Picture, nal_units,
    slice::{self, Slice},
    syntax::{self, Sps, Vps, invalid},
};
use ash::vk::native as n;
use rpv_core::{Codec, Error, Packet, Result, StreamInfo};
use std::{collections::BTreeMap, sync::Arc};
#[derive(Clone, Debug)]
struct Entry {
    slot: u8,
    poc: i32,
    pts: i64,
    /// The access unit carried a pts (else `pts` is its dts or 0).
    timed: bool,
    reference: bool,
    long: bool,
    output: bool,
    age: u64,
}
#[derive(Clone)]
struct Pending {
    hdr: rpv_core::hdr::HdrState,
    slice: Slice,
    params: Params,
    bytes: Vec<u8>,
    offsets: Vec<u32>,
    addresses: Vec<u32>,
    pts: i64,
    timed: bool,
    dts: Option<i64>,
}
impl Pending {
    fn append(&mut self, nal: &[u8], address: u32) -> Result<()> {
        if self.offsets.len() >= slice::slice_limit(&self.params.sps)?
            || address >= slice::ctb_count(&self.params.sps)?
            || self.addresses.contains(&address)
            || self.bytes.len() + nal.len() + 3 > 64 * 1024 * 1024
        {
            return Err(invalid("HEVC picture bitstream exceeds limit"));
        }
        self.addresses.push(address);
        self.offsets.push(self.bytes.len() as u32);
        self.bytes.extend_from_slice(&[0, 0, 1]);
        self.bytes.extend_from_slice(nal);
        Ok(())
    }
}
#[derive(Clone)]
pub struct Parser {
    initial_hdr: rpv_core::hdr::HdrState,
    hdr: rpv_core::hdr::HdrState,
    vps: BTreeMap<u8, Arc<Vps>>,
    sps: BTreeMap<u8, Arc<Sps>>,
    pps: BTreeMap<u8, Vec<u8>>,
    length_size: usize,
    dpb: Vec<Entry>,
    prev_poc: i32,
    first: bool,
    no_rasl: bool,
    irap_poc: i32,
    decode_count: u64,
    generation: u64,
    active: Option<(u64, u8)>,
    pending: Option<Pending>,
    /// Output timestamps of pictures without pts.
    best_effort: rpv_core::best_effort::BestEffort,
}
impl Parser {
    pub fn new(info: &StreamInfo) -> Result<Self> {
        if info.codec != Codec::Hevc {
            return Err(Error::Unsupported("not HEVC".into()));
        }
        let mut out = Self {
            initial_hdr: Default::default(),
            hdr: rpv_core::hdr::HdrState::default(),
            vps: BTreeMap::new(),
            sps: BTreeMap::new(),
            pps: BTreeMap::new(),
            length_size: 0,
            dpb: Vec::new(),
            prev_poc: 0,
            first: true,
            no_rasl: false,
            irap_poc: 0,
            decode_count: 0,
            generation: 0,
            active: None,
            pending: None,
            best_effort: Default::default(),
        };
        let data = &info.extradata;
        if data.first() == Some(&1) {
            if data.len() < 23 {
                return Err(invalid("truncated hvcC"));
            }
            out.length_size = (data[21] & 3) as usize + 1;
            let mut at = 23;
            for _ in 0..data[22] {
                let head = rpv_core::container::take(data, &mut at, 3)?;
                let count = u16::from_be_bytes([head[1], head[2]]);
                for _ in 0..count {
                    let len =
                        rpv_core::container::uint(rpv_core::container::take(data, &mut at, 2)?)?
                            as usize;
                    let nal = rpv_core::container::take(data, &mut at, len)?;
                    out.parameter(nal)?;
                }
            }
            if at != data.len() {
                return Err(invalid("trailing hvcC data"));
            }
        } else if !data.is_empty() {
            for nal in nal_units(data, 0)? {
                out.parameter(nal)?;
            }
        }
        out.initial_hdr = out.hdr;
        Ok(out)
    }
    fn parameter(&mut self, nal: &[u8]) -> Result<()> {
        if nal.len() >= 2 && (nal[0] & 1 != 0 || nal[1] >> 3 != 0) {
            return Ok(());
        }
        match syntax::nal_header(nal)?.0 {
            39 | 40 => {
                self.hdr.sei(&nal[2..]);
            }
            32 => {
                let v = syntax::vps(nal)?;
                self.vps
                    .insert(v.data.vps_video_parameter_set_id, Arc::new(v));
            }
            33 => {
                let s = syntax::sps(nal)?;
                self.sps.insert(s.id, Arc::new(s));
            }
            34 => {
                if nal.len() > 1024 * 1024 {
                    return Err(invalid("HEVC PPS exceeds limit"));
                }
                let data = rpv_core::bits::unescape(&nal[2..]);
                let mut r = rpv_core::bits::BitReader::new(&data);
                let pid = syntax::bounded(&mut r, 63)? as u8;
                syntax::bounded(&mut r, 15)?;
                self.pps.insert(pid, nal.to_vec());
            }
            _ => return Ok(()),
        }
        self.generation = self.generation.wrapping_add(1);
        Ok(())
    }
    fn params(&self, pid: u8) -> Result<Params> {
        let raw = self
            .pps
            .get(&pid)
            .ok_or_else(|| invalid("HEVC PPS is absent"))?;
        let data = rpv_core::bits::unescape(&raw[2..]);
        let mut r = rpv_core::bits::BitReader::new(&data);
        syntax::bounded(&mut r, 63)?;
        let sid = syntax::bounded(&mut r, 15)? as u8;
        let sps = self
            .sps
            .get(&sid)
            .ok_or_else(|| invalid("HEVC SPS is absent"))?
            .clone();
        let pps = Arc::new(syntax::pps_with_sps(raw, &sps)?);
        let vps = self
            .vps
            .get(&sps.vps_id)
            .ok_or_else(|| invalid("HEVC VPS is absent"))?
            .clone();
        Ok(Params { vps, sps, pps })
    }
    pub fn initial_params(&self) -> Option<Params> {
        self.pps.keys().find_map(|&pid| self.params(pid).ok())
    }
    pub fn push(&mut self, pkt: &Packet) -> Result<Vec<Event>> {
        if pkt.data.len() > 64 * 1024 * 1024 {
            return Err(invalid("HEVC access unit exceeds 64 MiB"));
        }
        let mut next = self.clone();
        let events = next.push_inner(pkt)?;
        *self = next;
        Ok(events)
    }
    fn push_inner(&mut self, pkt: &Packet) -> Result<Vec<Event>> {
        let mut out = Vec::new();
        for nal in nal_units(&pkt.data, self.length_size)? {
            if nal.len() >= 2 && (nal[0] & 1 != 0 || nal[1] >> 3 != 0) {
                continue;
            }
            let (kind, _) = syntax::nal_header(nal)?;
            match kind {
                32..=34 => {
                    self.finish_picture(&mut out)?;
                    self.parameter(nal)?;
                }
                0..=31 => {
                    let (first, pid) = slice::ids(nal)?;
                    if first {
                        self.finish_picture(&mut out)?;
                    }
                    let params = self.params(pid)?;
                    let parsed = slice::parse(nal, &params.sps, &params.pps)?;
                    if !first
                        && !self
                            .pending
                            .as_ref()
                            .is_some_and(|p| same_picture(&p.slice, &parsed))
                    {
                        return Err(invalid("HEVC slices disagree about picture"));
                    }
                    if first {
                        self.pending = Some(Pending {
                            hdr: self.hdr,
                            slice: parsed.clone(),
                            params,
                            bytes: Vec::new(),
                            offsets: Vec::new(),
                            addresses: Vec::new(),
                            pts: pkt.pts.or(pkt.dts).unwrap_or(0),
                            timed: pkt.pts.is_some(),
                            dts: pkt.dts,
                        });
                    }
                    let pending = self
                        .pending
                        .as_mut()
                        .ok_or_else(|| invalid("HEVC slice has no first segment"))?;
                    pending.append(nal, parsed.address)?;
                }
                39 => {
                    self.finish_picture(&mut out)?;
                    self.hdr.sei(&nal[2..]);
                }
                40 => {
                    if self.hdr.sei(&nal[2..])
                        && let Some(p) = &mut self.pending
                    {
                        p.hdr = self.hdr;
                    }
                }
                36 | 37 => {
                    self.finish_picture(&mut out)?;
                    // EOS changes the next IRAP's output decision; it does not drain the DPB.
                    self.first = true;
                    self.prev_poc = 0;
                }
                _ => {}
            }
        }
        self.finish_picture(&mut out)?;
        Ok(out)
    }
    fn finish_picture(&mut self, out: &mut Vec<Event>) -> Result<()> {
        let Some(p) = self.pending.take() else {
            return Ok(());
        };
        let s = &p.params.sps;
        let h = &p.slice;
        let idr = matches!(h.kind, 19 | 20);
        let bla = (16..=18).contains(&h.kind);
        let irap = (16..=23).contains(&h.kind);
        let reset = idr || bla || self.first;
        let max_poc = 1i32 << (s.data.log2_max_pic_order_cnt_lsb_minus4 + 4);
        let prev_lsb = self.prev_poc.rem_euclid(max_poc);
        let prev_msb = self.prev_poc - prev_lsb;
        let lsb = h.poc_lsb as i32;
        let msb = if reset {
            0
        } else if lsb < prev_lsb && prev_lsb - lsb >= max_poc / 2 {
            prev_msb
                .checked_add(max_poc)
                .ok_or_else(|| invalid("HEVC POC overflow"))?
        } else if lsb > prev_lsb && lsb - prev_lsb > max_poc / 2 {
            prev_msb
                .checked_sub(max_poc)
                .ok_or_else(|| invalid("HEVC POC overflow"))?
        } else {
            prev_msb
        };
        let poc = if idr {
            0
        } else {
            msb.checked_add(lsb)
                .ok_or_else(|| invalid("HEVC POC overflow"))?
        };
        if irap {
            self.no_rasl = reset;
            self.irap_poc = poc;
            if reset {
                if !h.no_output_prior && h.kind != 21 {
                    self.output_all(out);
                }
                self.clear(out);
            }
        }
        self.first = false;
        if matches!(h.kind, 8 | 9) && self.no_rasl && poc < self.irap_poc {
            return Ok(());
        }
        if h.temporal_id == 0 && !matches!(h.kind, 6..=9) && (h.kind >= 16 || h.kind & 1 != 0) {
            self.prev_poc = poc;
        }
        let mut needed = Vec::new();
        if !idr {
            if let Some(rps) = &h.rps {
                for &(delta, used) in &rps.deltas {
                    let wanted = poc
                        .checked_add(delta)
                        .ok_or_else(|| invalid("HEVC reference POC overflow"))?;
                    needed.push((Some(wanted), None, used, false));
                }
            }
            for long in &h.long {
                let full = if let Some(cycle) = long.cycle {
                    let v = poc as i64 - h.poc_lsb as i64 + long.lsb as i64
                        - cycle as i64 * max_poc as i64;
                    Some(i32::try_from(v).map_err(|_| invalid("HEVC long-term POC overflow"))?)
                } else {
                    None
                };
                needed.push((full, Some(long.lsb as i32), long.used, true));
            }
        }
        let eligible: Vec<_> = self
            .dpb
            .iter()
            .filter(|e| e.reference)
            .map(|e| e.slot)
            .collect();
        for e in &mut self.dpb {
            e.reference = false;
            e.long = false;
        }
        let mut references = Vec::new();
        let mut before = Vec::new();
        let mut after = Vec::new();
        let mut lt = Vec::new();
        let mut incomplete = h.rps.as_ref().is_some_and(|r| !r.native_complete);
        for (wanted, lsb, used, long) in needed {
            let matched = self.dpb.iter_mut().find(|e| {
                eligible.contains(&e.slot)
                    && wanted.map_or_else(|| lsb == Some(e.poc.rem_euclid(max_poc)), |v| e.poc == v)
            });
            if let Some(e) = matched {
                e.reference = true;
                e.long = long;
                if used {
                    if !references.iter().any(|&(slot, _)| slot == e.slot) {
                        let mut flags = n::StdVideoDecodeH265ReferenceInfoFlags {
                            _bitfield_align_1: [],
                            _bitfield_1: n::__BindgenBitfieldUnit::new([0; 1]),
                            __bindgen_padding_0: [0; 3],
                        };
                        flags.set_used_for_long_term_reference(long as u32);
                        references.push((
                            e.slot,
                            n::StdVideoDecodeH265ReferenceInfo {
                                flags,
                                PicOrderCntVal: e.poc,
                            },
                        ));
                    }
                    let list = if long {
                        &mut lt
                    } else if e.poc < poc {
                        &mut before
                    } else {
                        &mut after
                    };
                    if !list.contains(&e.slot) {
                        list.push(e.slot);
                    }
                }
            } else if used {
                incomplete = true;
            }
        }
        self.free_unused(out);
        while self.dpb.len() >= 16 {
            if !self.bump(out) {
                return Err(invalid("HEVC DPB has no free picture slot"));
            }
            self.free_unused(out);
        }
        let slot = (0..16)
            .find(|&v| !self.dpb.iter().any(|e| e.slot == v))
            .ok_or_else(|| invalid("HEVC DPB exhausted"))?;
        let mut flags = n::StdVideoDecodeH265PictureInfoFlags {
            _bitfield_align_1: [],
            _bitfield_1: n::__BindgenBitfieldUnit::new([0; 1]),
            __bindgen_padding_0: [0; 3],
        };
        // SLNR pictures can still be referenced by higher temporal sub-layers.
        let is_ref = true;
        flags.set_IrapPicFlag(irap as u32);
        flags.set_IdrPicFlag(idr as u32);
        flags.set_IsReference(is_ref as u32);
        flags.set_short_term_ref_pic_set_sps_flag(h.rps_from_sps as u32);
        let fill = |v: &[u8]| {
            let mut a = [255; 8];
            for (i, &slot) in v.iter().take(8).enumerate() {
                a[i] = slot;
            }
            a
        };
        incomplete |= before.len() > 8 || after.len() > 8 || lt.len() > 8;
        let header = n::StdVideoDecodeH265PictureInfo {
            flags,
            sps_video_parameter_set_id: s.vps_id,
            pps_seq_parameter_set_id: s.id,
            pps_pic_parameter_set_id: h.pps_id,
            NumDeltaPocsOfRefRpsIdx: h.rps.as_ref().map_or(0, |v| v.source_count),
            PicOrderCntVal: poc,
            NumBitsForSTRefPicSetInSlice: h.rps_bits,
            reserved: 0,
            RefPicSetStCurrBefore: fill(&before),
            RefPicSetStCurrAfter: fill(&after),
            RefPicSetLtCurr: fill(&lt),
        };
        if self.active != Some((self.generation, h.pps_id)) {
            out.push(Event::Params(p.params.clone()));
            self.active = Some((self.generation, h.pps_id));
        }
        out.push(Event::Decode(Picture {
            hdr: p.hdr,
            header,
            bitstream: p.bytes,
            offsets: p.offsets,
            slot,
            references,
            pts: p.pts,
            missing: false,
            incomplete_refs: incomplete,
        }));
        if h.output {
            self.best_effort.decoded(p.dts);
        }
        self.dpb.push(Entry {
            slot,
            poc,
            pts: p.pts,
            timed: p.timed,
            reference: is_ref,
            long: false,
            output: h.output,
            age: self.decode_count,
        });
        self.decode_count = self
            .decode_count
            .checked_add(1)
            .ok_or_else(|| invalid("HEVC decode count overflow"))?;
        let layer = s.max_sub_layers as usize;
        let reorder = s.dpb.max_num_reorder_pics[layer] as usize;
        self.best_effort.depth = reorder;
        let capacity = s.dpb.max_dec_pic_buffering_minus1[layer] as usize + 1;
        let latency = s.dpb.max_latency_increase_plus1[layer];
        while self.dpb.iter().filter(|e| e.output).count() > reorder
            || self.dpb.len() > capacity
            || (latency != 0
                && self.dpb.iter().any(|e| {
                    e.output && self.decode_count - 1 - e.age >= reorder as u64 + latency as u64 - 1
                }))
        {
            if !self.bump(out) {
                break;
            }
            self.free_unused(out);
        }
        self.free_unused(out);
        Ok(())
    }
    fn free_unused(&mut self, out: &mut Vec<Event>) {
        self.dpb.retain(|e| {
            if !e.output && !e.reference {
                out.push(Event::Free { slot: e.slot });
                false
            } else {
                true
            }
        });
    }
    fn bump(&mut self, out: &mut Vec<Event>) -> bool {
        let Some(i) = self
            .dpb
            .iter()
            .enumerate()
            .filter(|(_, e)| e.output)
            .min_by_key(|(_, e)| e.poc)
            .map(|(i, _)| i)
        else {
            return false;
        };
        let e = &mut self.dpb[i];
        out.push(Event::Output {
            slot: e.slot,
            pts: if e.timed {
                e.pts
            } else {
                self.best_effort.stamp(0)
            },
        });
        self.best_effort.output();
        e.output = false;
        true
    }
    fn output_all(&mut self, out: &mut Vec<Event>) {
        while self.bump(out) {}
    }
    fn clear(&mut self, out: &mut Vec<Event>) {
        for e in self.dpb.drain(..) {
            out.push(Event::Free { slot: e.slot });
        }
    }
    pub fn flush(&mut self) -> Vec<Event> {
        let mut out = Vec::new();
        self.output_all(&mut out);
        self.best_effort.reset();
        self.clear(&mut out);
        out
    }
    pub fn reset(&mut self) {
        self.hdr = self.initial_hdr;
        self.dpb.clear();
        self.pending = None;
        self.prev_poc = 0;
        self.first = true;
        self.no_rasl = false;
        self.irap_poc = 0;
        self.active = None;
        self.decode_count = 0;
        self.best_effort.reset();
    }
}
fn same_picture(first: &Slice, next: &Slice) -> bool {
    first.kind == next.kind
        && first.pps_id == next.pps_id
        && first.temporal_id == next.temporal_id
        && (next.dependent
            || (first.poc_lsb == next.poc_lsb
                && first.output == next.output
                && first.no_output_prior == next.no_output_prior
                && first.rps_from_sps == next.rps_from_sps
                && first.rps.as_ref().map(|r| &r.deltas) == next.rps.as_ref().map(|r| &r.deltas)
                && first.long == next.long))
}
#[cfg(test)]
mod tests {
    use super::*;
    fn header() -> Slice {
        Slice {
            kind: 1,
            temporal_id: 0,
            first: true,
            dependent: false,
            address: 0,
            pps_id: 0,
            slice_type: 1,
            output: true,
            no_output_prior: false,
            poc_lsb: 10,
            rps: None,
            rps_from_sps: false,
            rps_bits: 0,
            long: Vec::new(),
            header_bits: 8,
            sao_luma: false,
            sao_chroma: false,
            qp_delta: 0,
            cu_chroma_qp_offset: false,
            cb_qp_offset: 0,
            cr_qp_offset: 0,
            deblocking_disabled: false,
            beta_offset_div2: 0,
            tc_offset_div2: 0,
            loop_filter_across_slices: true,
            entry_points: Vec::new(),
            num_ref_l0: 1,
            num_ref_l1: 1,
            list_l0: Vec::new(),
            list_l1: Vec::new(),
            mvd_l1_zero: false,
            cabac_init: false,
            temporal_mvp: false,
            collocated_from_l0: true,
            collocated_ref: 0,
            max_merge: 5,
            weighted: false,
            weight_l0: crate::slice::Weight::default(),
            weight_l1: crate::slice::Weight::default(),
        }
    }
    #[test]
    fn slice_addresses_are_unique_and_count_is_bounded_by_level_and_ctbs() {
        use rpv_core::{Demuxer, StreamKind};
        let d = rpv_bridge::BridgeDemuxer::open(
            &std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../test-data/hevc.mkv"),
        )
        .unwrap();
        let parser = Parser::new(
            d.streams()
                .iter()
                .find(|s| s.kind == StreamKind::Video)
                .unwrap(),
        )
        .unwrap();
        let mut params = parser.initial_params().unwrap();
        let s = Arc::make_mut(&mut params.sps);
        s.coded_width = 1920;
        s.coded_height = 1080;
        s.profile.general_level_idc = 0;
        let mut p = Pending {
            hdr: rpv_core::hdr::HdrState::default(),
            slice: header(),
            params,
            bytes: Vec::new(),
            offsets: Vec::new(),
            addresses: Vec::new(),
            pts: 0,
            timed: true,
            dts: None,
        };
        p.append(&[2, 1, 0x80], 0).unwrap();
        assert!(p.append(&[2, 1, 0x80], 0).is_err());
        for i in 1..16 {
            p.append(&[2, 1, 0x80], i).unwrap();
        }
        assert!(p.append(&[2, 1, 0x80], 16).is_err());
        let mut params = p.params.clone();
        let s = Arc::make_mut(&mut params.sps);
        s.coded_width = 8;
        s.coded_height = 8;
        let mut p = Pending {
            hdr: rpv_core::hdr::HdrState::default(),
            slice: header(),
            params,
            bytes: Vec::new(),
            offsets: Vec::new(),
            addresses: Vec::new(),
            pts: 0,
            timed: true,
            dts: None,
        };
        p.append(&[2, 1, 0x80], 0).unwrap();
        assert!(p.append(&[2, 1, 0x80], 1).is_err());
    }
    #[test]
    fn rps_cannot_revive_an_output_only_picture_as_short_or_long_reference() {
        use rpv_core::{Demuxer, StreamKind};
        let root =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../test-data/hevc.mkv");
        let d = rpv_bridge::BridgeDemuxer::open(&root).unwrap();
        let info = d
            .streams()
            .iter()
            .find(|s| s.kind == StreamKind::Video)
            .unwrap();
        for long in [false, true] {
            let mut parser = Parser::new(info).unwrap();
            let params = parser.initial_params().unwrap();
            parser.first = false;
            parser.dpb.push(Entry {
                slot: 0,
                poc: 0,
                pts: 0,
                timed: true,
                reference: false,
                long: false,
                output: true,
                age: 0,
            });
            let mut h = header();
            h.poc_lsb = 1;
            if long {
                h.long.push(slice::LongRef {
                    lsb: 0,
                    used: true,
                    cycle: None,
                });
            } else {
                h.rps = Some(
                    crate::rps::parse(&mut rpv_core::bits::BitReader::new(&[0x5c]), &[], false)
                        .unwrap(),
                );
            }
            parser.pending = Some(Pending {
                hdr: rpv_core::hdr::HdrState::default(),
                slice: h,
                params,
                bytes: vec![0, 0, 1, 2, 1, 0x80],
                offsets: vec![0],
                addresses: vec![0],
                pts: 1,
                timed: true,
                dts: None,
            });
            let mut events = Vec::new();
            parser.finish_picture(&mut events).unwrap();
            let p = events
                .iter()
                .find_map(|e| {
                    if let Event::Decode(p) = e {
                        Some(p)
                    } else {
                        None
                    }
                })
                .unwrap();
            assert!(
                p.incomplete_refs,
                "output-only picture was revived ({long})"
            );
            assert!(p.references.is_empty());
        }
    }
    #[test]
    fn independent_slices_must_agree_on_poc_and_reference_marking() {
        let a = header();
        let mut b = a.clone();
        b.first = false;
        b.address = 1;
        assert!(same_picture(&a, &b));
        b.poc_lsb = 11;
        assert!(!same_picture(&a, &b));
        b.poc_lsb = 10;
        b.output = false;
        assert!(!same_picture(&a, &b));
        b.output = true;
        b.temporal_id = 1;
        assert!(!same_picture(&a, &b));
        b.temporal_id = 0;
        b.long.push(slice::LongRef {
            lsb: 9,
            used: true,
            cycle: Some(0),
        });
        assert!(!same_picture(&a, &b));
    }
    #[test]
    fn dependent_slice_inherits_the_independent_picture_fields() {
        let a = header();
        let mut b = a.clone();
        b.first = false;
        b.address = 1;
        b.dependent = true;
        b.poc_lsb = 0;
        b.output = false;
        assert!(same_picture(&a, &b));
        b.kind = 0;
        assert!(!same_picture(&a, &b));
    }
}
