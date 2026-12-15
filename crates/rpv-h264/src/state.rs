use crate::{
    Event, Params, Picture, nal_units,
    syntax::{self, Poc, Pps, Slice, Sps},
};
use ash::vk::native as stdv;
use rpv_core::{Codec, Error, Packet, Result, StreamInfo};
use std::{collections::BTreeMap, sync::Arc};
use syntax::invalid;

const MAX_BATCH_EVENTS: usize = 16_384;

fn batch_budget(out: &[Event]) -> Result<()> {
    // A single DPB transition can emit at most 17 outputs and 17 frees.
    if out.len() > MAX_BATCH_EVENTS - 64 {
        return Err(Error::Unsupported(
            "H.264 parser batch event budget exceeded".into(),
        ));
    }
    Ok(())
}

#[derive(Clone, Debug)]
struct Entry {
    slot: u8,
    frame_num: u16,
    poc: [i32; 2],
    pts: i64,
    /// The access unit carried a pts (else `pts` is its dts or 0).
    timed: bool,
    reference: bool,
    long: Option<u32>,
    pending: bool,
    fields: [bool; 2],
    field: bool,
    missing: bool,
}
#[derive(Clone)]
struct Pending {
    hdr: rpv_core::hdr::HdrState,
    slice: Slice,
    slices: Vec<Slice>,
    all_intra: bool,
    /// The container flagged the packet that started this access unit
    /// as a keyframe.
    keyframe: bool,
    recovery: Option<crate::sei::RecoveryPoint>,
    x264_build: Option<u32>,
    params: Params,
    bytes: Vec<u8>,
    offsets: Vec<u32>,
    pts: i64,
    timed: bool,
    dts: Option<i64>,
}
/// Largest parameter set NAL kept for re-derivation (a 4096x4096 FMO
/// slice group map fits); 256 ids of each kind bound the retained bytes.
const MAX_RETAINED_PARAMETER_NAL: usize = 64 * 1024;

#[derive(Clone)]
pub struct Parser {
    initial_hdr: rpv_core::hdr::HdrState,
    hdr: rpv_core::hdr::HdrState,
    sps: BTreeMap<u8, Arc<Sps>>,
    pps: BTreeMap<u8, Arc<Pps>>,
    /// The NAL units of the stored SPSs and PPSs: a PPS is interpreted
    /// against the SPS it names (list counts and fall-back lists depend on
    /// its chroma format and matrices), so a changed SPS re-derives it.
    sps_nal: BTreeMap<u8, Arc<[u8]>>,
    pps_nal: BTreeMap<u8, Arc<[u8]>>,
    length_size: usize,
    poc: Poc,
    dpb: Vec<Entry>,
    last_ref: Option<u16>,
    active: Option<(u8, u8, u64)>,
    generation: u64,
    pending: Option<Pending>,
    recovery: Option<crate::sei::RecoveryPoint>,
    /// Output timestamps of pictures without pts.
    best_effort: rpv_core::best_effort::BestEffort,
    /// Most pictures seen waiting to be output ahead of a later-decoded one:
    /// the reorder FFmpeg's has_b_frames grows to without a VUI hint.
    seen_reorder: usize,
    /// The x264 build the latest user-data SEI named, kept across resets.
    x264_build: Option<u32>,
    /// Seeking: the first complete picture after a reset is output as soon as it is decoded,
    /// not when the reorder releases it.
    early_first: bool,
    /// The reset's first complete picture is still to come.
    awaiting_first: bool,
    /// Display order of that picture once output early: until the order restarts, pictures
    /// that would precede it (an IDR's leading pictures) are dropped instead of output late.
    first_order: Option<i32>,
}
impl Parser {
    pub fn new(info: &StreamInfo) -> Result<Self> {
        if info.codec != Codec::H264 {
            return Err(Error::Unsupported("not H.264".into()));
        }
        let mut p = Self {
            initial_hdr: Default::default(),
            hdr: rpv_core::hdr::HdrState::default(),
            sps: BTreeMap::new(),
            pps: BTreeMap::new(),
            sps_nal: BTreeMap::new(),
            pps_nal: BTreeMap::new(),
            length_size: 0,
            poc: Poc::default(),
            dpb: Vec::new(),
            last_ref: None,
            active: None,
            generation: 0,
            pending: None,
            recovery: None,
            best_effort: Default::default(),
            seen_reorder: 0,
            x264_build: None,
            early_first: false,
            awaiting_first: false,
            first_order: None,
        };
        let data = &info.extradata;
        if data.first() == Some(&1) {
            if data.len() < 7 {
                return Err(invalid("truncated avcC"));
            }
            p.length_size = (data[4] & 3) as usize + 1;
            if p.length_size == 3 {
                return Err(invalid("reserved avcC length size"));
            }
            let mut at = 6;
            for _ in 0..data[5] & 31 {
                let n = rpv_core::container::uint(rpv_core::container::take(data, &mut at, 2)?)?
                    as usize;
                p.parameter(rpv_core::container::take(data, &mut at, n)?)?;
            }
            let count = rpv_core::container::take(data, &mut at, 1)?[0];
            for _ in 0..count {
                let n = rpv_core::container::uint(rpv_core::container::take(data, &mut at, 2)?)?
                    as usize;
                p.parameter(rpv_core::container::take(data, &mut at, n)?)?;
            }
        } else if !data.is_empty() {
            for nal in nal_units(data, 0)? {
                p.parameter(nal)?;
            }
        }
        p.initial_hdr = p.hdr;
        Ok(p)
    }
    /// Completed, not-yet-output DPB pictures in the same order as bump().
    /// The pending compressed AU is deliberately excluded. No payload is copied.
    pub fn pending_outputs(&self) -> Vec<(u8, i64)> {
        let mut entries: Vec<_> = self
            .dpb
            .iter()
            .filter(|e| e.pending && e.fields == [true; 2])
            .collect();
        entries.sort_by_key(|e| e.poc[0].min(e.poc[1]));
        entries
            .into_iter()
            .enumerate()
            .map(|(i, e)| {
                let pts = if e.timed {
                    e.pts
                } else {
                    self.best_effort.stamp(i)
                };
                (e.slot, pts)
            })
            .collect()
    }

    pub fn pending_random_access(&self) -> bool {
        self.recovery.is_some()
            || self
                .pending
                .as_ref()
                .is_some_and(|p| p.slice.idr || p.all_intra && p.recovery.is_some())
    }
    /// While on, the first picture after a reset is output when it is decoded (see `early_first`).
    pub fn set_early_first(&mut self, on: bool) {
        self.early_first = on;
    }
    /// Pictures held for output reordering, as observed or signalled
    /// (FFmpeg's has_b_frames); kept across resets like FFmpeg keeps it
    /// across a flush.
    pub fn reorder_depth(&self) -> usize {
        self.best_effort.depth
    }
    /// The pending access unit is an all-intra picture of a packet the
    /// container flags as a keyframe: where a seek resumes when it lands
    /// on no IDR or recovery point.
    pub fn pending_keyframe(&self) -> bool {
        self.pending
            .as_ref()
            .is_some_and(|p| p.all_intra && p.keyframe)
    }
    pub fn initial_params(&self) -> Option<Params> {
        let pps = self.pps.values().next()?.clone();
        let sps = self.sps.get(&pps.sps_id)?.clone();
        Some(Params { sps, pps })
    }
    fn parameter(&mut self, nal: &[u8]) -> Result<()> {
        match nal.first().map(|n| n & 31) {
            Some(6) => {
                self.hdr.sei(&nal[1..]);
            }
            Some(7) => {
                let s = Arc::new(syntax::parse_sps(nal)?);
                let id = s.id;
                let changed = self.sps_nal.get(&id).is_none_or(|old| **old != *nal);
                self.sps.insert(id, s.clone());
                if nal.len() <= MAX_RETAINED_PARAMETER_NAL {
                    self.sps_nal.insert(id, nal.into());
                } else {
                    self.sps_nal.remove(&id);
                }
                if changed {
                    // Re-derive every stored PPS of this SPS (clause
                    // 7.4.2.2: chroma_format_idc decides the number of
                    // 8x8 lists and the SPS matrices the fall-back
                    // lists); one that no longer parses is dropped.
                    let dependents: Vec<u8> = self
                        .pps
                        .iter()
                        .filter(|(_, p)| p.sps_id == id)
                        .map(|(&pid, _)| pid)
                        .collect();
                    for pid in dependents {
                        match self.pps_nal.get(&pid).map(|raw| syntax::parse_pps(raw, &s)) {
                            Some(Ok(p)) => {
                                self.pps.insert(pid, Arc::new(p));
                            }
                            _ => {
                                self.pps.remove(&pid);
                                self.pps_nal.remove(&pid);
                            }
                        }
                    }
                }
                self.generation += 1;
            }
            Some(8) => {
                let (_, sid) = syntax::pps_ids(nal)?;
                let s = self
                    .sps
                    .get(&sid)
                    .ok_or_else(|| invalid("PPS without SPS"))?;
                let p = syntax::parse_pps(nal, s)?;
                if nal.len() <= MAX_RETAINED_PARAMETER_NAL {
                    self.pps_nal.insert(p.id, nal.into());
                } else {
                    // Too large to retain: a later SPS change drops it.
                    self.pps_nal.remove(&p.id);
                }
                self.pps.insert(p.id, Arc::new(p));
                self.generation += 1;
            }
            _ => {}
        }
        Ok(())
    }
    pub fn push(&mut self, pkt: &Packet) -> Result<Vec<Event>> {
        if pkt.data.len() > 64 * 1024 * 1024 {
            return Err(invalid("H.264 packet too large"));
        }
        let mut next = self.clone();
        let out = next.push_inner(pkt)?;
        *self = next;
        Ok(out)
    }
    fn finish_pending(&mut self, out: &mut Vec<Event>) -> Result<()> {
        if let Some(p) = self.pending.take() {
            self.decode(p, out)?;
        }
        Ok(())
    }
    fn push_inner(&mut self, pkt: &Packet) -> Result<Vec<Event>> {
        let mut out = Vec::new();
        for nal in nal_units(&pkt.data, self.length_size)? {
            batch_budget(&out)?;
            match nal[0] & 31 {
                7 | 8 => {
                    self.finish_pending(&mut out)?;
                    self.parameter(nal)?;
                }
                1 | 2 | 5 => {
                    let id = syntax::slice_pps_id(nal)?;
                    let pps = self
                        .pps
                        .get(&id)
                        .ok_or_else(|| invalid("slice without PPS"))?
                        .clone();
                    let sps = self
                        .sps
                        .get(&pps.sps_id)
                        .ok_or_else(|| invalid("slice without SPS"))?
                        .clone();
                    let slice = syntax::parse_slice(nal, &sps, &pps)?;
                    if self
                        .pending
                        .as_ref()
                        .is_some_and(|p| new_picture(&p.slice, &slice))
                    {
                        self.finish_pending(&mut out)?;
                    }
                    let intra = matches!(slice.kind, 2 | 4);
                    let p = self.pending.get_or_insert_with(|| Pending {
                        all_intra: true,
                        keyframe: pkt.keyframe,
                        hdr: self.hdr,
                        recovery: self.recovery.take(),
                        x264_build: self.x264_build,
                        slices: Vec::new(),
                        slice: slice.clone(),
                        params: Params { sps, pps },
                        bytes: Vec::new(),
                        offsets: Vec::new(),
                        // Best effort like FFmpeg: AVI and later access
                        // units of a TS PES carry only a decode timestamp.
                        pts: pkt.pts.or(pkt.dts).unwrap_or(0),
                        timed: pkt.pts.is_some(),
                        dts: pkt.dts,
                    });
                    p.slices.push(slice);
                    p.all_intra &= intra;
                    if p.bytes.len() + nal.len() + 3 > 64 * 1024 * 1024 || p.offsets.len() >= 65536
                    {
                        return Err(invalid("access unit exceeds limit"));
                    }
                    p.offsets.push(p.bytes.len() as u32);
                    p.bytes.extend_from_slice(&[0, 0, 1]);
                    p.bytes.extend_from_slice(nal);
                }
                3 | 4 => return Err(Error::Unsupported("H.264 data partitioning".into())),
                6 => {
                    self.finish_pending(&mut out)?;
                    self.hdr.sei(&nal[1..]);
                    if let Some(point) = crate::sei::recovery_point(nal)? {
                        self.recovery = Some(point);
                    }
                    if let Some(build) = crate::sei::x264_build(nal) {
                        self.x264_build = Some(build);
                    }
                }
                9..=11 => {
                    self.finish_pending(&mut out)?;
                }
                14 | 15 | 20 | 21 => {
                    return Err(Error::Unsupported(
                        "H.264 scalable or multiview extension".into(),
                    ));
                }
                _ => {}
            }
        }
        Ok(out)
    }
    fn decode(&mut self, pending: Pending, out: &mut Vec<Event>) -> Result<()> {
        batch_budget(out)?;
        let Pending {
            slice: s,
            slices,
            params: p,
            bytes: bitstream,
            offsets,
            pts,
            timed,
            dts,
            all_intra,
            keyframe,
            recovery,
            x264_build,
            hdr,
        } = pending;
        let sps = &p.sps;
        let complementary = self
            .dpb
            .iter()
            .find(|e| {
                s.field
                    && e.frame_num == s.frame_num
                    && e.fields[usize::from(!s.bottom)]
                    && !e.fields[usize::from(s.bottom)]
            })
            .map(|e| e.slot);
        // A second field completes a frame already counted.
        if complementary.is_none() {
            self.best_effort.decoded(dts);
        }
        if s.idr && complementary.is_none() {
            if !s.no_prior_output {
                self.output_all(out);
            }
            for e in self.dpb.drain(..) {
                out.push(Event::Free { slot: e.slot });
            }
            self.poc = Poc::default();
            self.last_ref = None;
            self.first_order = None;
        }
        if self.active != Some((sps.id, p.pps.id, self.generation)) {
            self.active = Some((sps.id, p.pps.id, self.generation));
            out.push(Event::Params(p.clone()));
        }
        if let Some(prev) = self.last_ref {
            let max = 1u32 << sps.log2_frame_num;
            if !s.idr && s.frame_num != prev && (s.frame_num as u32 != (prev as u32 + 1) % max) {
                let mut frame = (prev as u32 + 1) % max;
                while frame != s.frame_num as u32 {
                    batch_budget(out)?;
                    self.sliding(sps.max_refs.max(1), frame as u16, max, out);
                    let slot = self.allocate(out)?;
                    let mut inferred = s.clone();
                    inferred.frame_num = frame as u16;
                    inferred.field = false;
                    inferred.reference = true;
                    inferred.mmco.clear();
                    inferred.delta = [0; 2];
                    let poc = if sps.poc_type == 0 {
                        [0; 2]
                    } else {
                        self.poc.compute(sps, &inferred)?
                    };
                    let e = Entry {
                        slot,
                        frame_num: frame as u16,
                        poc,
                        pts: 0,
                        timed: true,
                        reference: true,
                        long: None,
                        pending: false,
                        fields: [true; 2],
                        field: false,
                        missing: true,
                    };
                    let header = picture_header(&inferred, sps.id, p.pps.id, poc);
                    out.push(Event::Decode(Picture {
                        hdr,
                        header,
                        slices: Vec::new(),
                        bitstream: Vec::new(),
                        offsets: Vec::new(),
                        slot,
                        references: Vec::new(),
                        pts: 0,
                        missing: true,
                        keyframe: false,
                        recovery: None,
                        x264_build,
                    }));
                    self.dpb.push(e);
                    frame = (frame + 1) % max;
                }
            }
        }
        let poc = self.poc.compute(sps, &s)?;
        let references = self
            .dpb
            .iter()
            .filter(|e| e.reference)
            .map(|e| (e.slot, reference_info(e)))
            .collect();
        let slot = if let Some(slot) = complementary {
            slot
        } else {
            self.allocate(out)?
        };
        let mut header = picture_header(&s, sps.id, p.pps.id, poc);
        header.flags.set_is_intra(all_intra as u32);
        header
            .flags
            .set_complementary_field_pair(complementary.is_some() as u32);
        // Where a seek can resume: the decoder drops what comes before such a picture.
        let resumable = s.idr || all_intra && (keyframe || recovery.is_some());
        out.push(Event::Decode(Picture {
            hdr,
            header,
            slices,
            bitstream,
            offsets,
            slot,
            references,
            pts,
            missing: false,
            keyframe: all_intra && keyframe,
            recovery: if all_intra { recovery } else { None },
            x264_build,
        }));
        if s.mmco.iter().any(|m| m.0 == 5) {
            self.output_all(out);
            self.first_order = None;
        }
        let long = self.mark(&s, sps, out);
        if let Some(i) = self.dpb.iter().position(|e| e.slot == slot) {
            let e = &mut self.dpb[i];
            e.fields[usize::from(s.bottom)] = true;
            e.poc[usize::from(s.bottom)] = poc[usize::from(s.bottom)];
            e.reference |= s.reference;
            e.pending = true;
        } else {
            self.dpb.push(Entry {
                slot,
                frame_num: if s.mmco.iter().any(|m| m.0 == 5) {
                    0
                } else {
                    s.frame_num
                },
                poc,
                pts,
                timed,
                reference: s.reference,
                long,
                pending: true,
                field: s.field,
                fields: if s.field {
                    if s.bottom {
                        [false, true]
                    } else {
                        [true, false]
                    }
                } else {
                    [true; 2]
                },
                missing: false,
            });
        }
        if s.reference {
            self.last_ref = Some(if s.mmco.iter().any(|m| m.0 == 5) {
                0
            } else {
                s.frame_num
            });
        }
        let order = |e: &Entry| e.poc[0].min(e.poc[1]);
        if let Some(current) = self.dpb.iter().find(|e| e.slot == slot).map(order) {
            let ahead = self
                .dpb
                .iter()
                .filter(|e| e.slot != slot && e.pending && order(e) > current)
                .count();
            self.seen_reorder = self.seen_reorder.max(ahead);
        }
        if let Some(i) = self
            .dpb
            .iter()
            .position(|e| e.slot == slot && e.pending && e.fields == [true; 2])
        {
            let current = order(&self.dpb[i]);
            if self.awaiting_first && resumable {
                self.awaiting_first = false;
                // shortcut: an untimed picture's stamp needs the reorder depth of later
                // pictures, so it waits for the reorder; early output only for timed input.
                if self.early_first && self.dpb[i].timed {
                    self.first_order = Some(current);
                    self.output_at(i, out);
                }
            } else if self.first_order.is_some_and(|first| current < first) {
                self.dpb[i].pending = false;
                self.best_effort.output();
            }
        }
        let hint = if let Some(v) = &sps.vui {
            v.restriction.then_some(v.reorder as usize)
        } else if sps.constraints & 0x10 != 0 && [44, 86, 100, 110, 122, 244].contains(&sps.profile)
        {
            Some(0)
        } else {
            None
        };
        let reorder = hint.unwrap_or_else(|| dpb_limit(sps));
        // Timestamps follow the reorder actually needed, not the DPB size.
        self.best_effort.depth = hint.unwrap_or(0).max(self.seen_reorder);
        while self
            .dpb
            .iter()
            .filter(|e| e.pending && e.fields == [true; 2])
            .count()
            > reorder
        {
            if !self.bump(out) {
                break;
            }
        }
        // A non-reference picture just output by the reorder rule leaves the
        // DPB (C.4.5.3 empties it before bumping); counted as occupied, it
        // would bump the next picture ahead of earlier ones still to come.
        self.collect(out);
        while self.dpb.len() > dpb_limit(sps) {
            if !self.bump(out) {
                break;
            }
            self.collect(out);
            if self.dpb.len() <= dpb_limit(sps) {
                break;
            }
            if self.dpb.iter().all(|e| !e.pending) {
                break;
            }
        }
        self.collect(out);
        Ok(())
    }
    fn mark(&mut self, s: &Slice, sps: &Sps, out: &mut Vec<Event>) -> Option<u32> {
        if !s.reference {
            return None;
        }
        if s.idr {
            return if s.long_term { Some(0) } else { None };
        }
        let max = 1u32 << sps.log2_frame_num;
        if !s.adaptive {
            // A complementary field pair occupies one frame reference.
            if !self
                .dpb
                .iter()
                .any(|e| e.frame_num == s.frame_num && s.field && e.reference)
            {
                self.sliding(sps.max_refs.max(1), s.frame_num, max, out);
            }
            return None;
        }
        let mut current_long = None;
        for &(op, a, b) in &s.mmco {
            match op {
                1 | 3 => {
                    let target = if s.field {
                        ((2 * s.frame_num as u32 + 1).wrapping_sub(a + 1) / 2) % max
                    } else {
                        (s.frame_num as u32 + max - (a + 1) % max) % max
                    };
                    if op == 3 {
                        for e in &mut self.dpb {
                            if e.long == Some(b) {
                                e.reference = false;
                            }
                        }
                    }
                    if let Some(e) = self
                        .dpb
                        .iter_mut()
                        .find(|e| e.reference && e.long.is_none() && e.frame_num as u32 == target)
                    {
                        if op == 1 {
                            e.reference = false;
                        } else {
                            e.long = Some(b);
                        }
                    }
                }
                2 => {
                    for e in &mut self.dpb {
                        if e.long == Some(if s.field { a / 2 } else { a }) {
                            e.reference = false;
                        }
                    }
                }
                4 => {
                    for e in &mut self.dpb {
                        if e.long.is_some_and(|n| n >= a) {
                            e.reference = false;
                        }
                    }
                }
                5 => {
                    for e in &mut self.dpb {
                        e.reference = false;
                    }
                }
                6 => {
                    for e in &mut self.dpb {
                        if e.long == Some(a) {
                            e.reference = false;
                        }
                    }
                    current_long = Some(a);
                }
                _ => {}
            }
        }
        self.collect(out);
        current_long
    }
    fn sliding(&mut self, max_refs: u8, current: u16, max_frame: u32, out: &mut Vec<Event>) {
        if self.dpb.iter().filter(|e| e.reference).count() >= max_refs as usize
            && let Some(i) = self
                .dpb
                .iter()
                .enumerate()
                .filter(|(_, e)| e.reference && e.long.is_none())
                .min_by_key(|(_, e)| {
                    if e.frame_num > current {
                        e.frame_num as i64 - max_frame as i64
                    } else {
                        e.frame_num as i64
                    }
                })
                .map(|(i, _)| i)
        {
            self.dpb[i].reference = false;
        }
        self.collect(out);
    }
    fn collect(&mut self, out: &mut Vec<Event>) {
        self.dpb.retain(|e| {
            if !e.reference && !e.pending {
                out.push(Event::Free { slot: e.slot });
                false
            } else {
                true
            }
        });
    }
    fn allocate(&mut self, out: &mut Vec<Event>) -> Result<u8> {
        self.collect(out);
        loop {
            if let Some(slot) = (0..17u8).find(|slot| self.dpb.iter().all(|e| e.slot != *slot)) {
                return Ok(slot);
            }
            if !self.bump(out) {
                return Err(invalid("H.264 DPB exhausted"));
            }
            self.collect(out);
        }
    }
    fn bump(&mut self, out: &mut Vec<Event>) -> bool {
        if let Some(i) = self
            .dpb
            .iter()
            .enumerate()
            .filter(|(_, e)| e.pending && e.fields == [true; 2])
            .min_by_key(|(_, e)| e.poc[0].min(e.poc[1]))
            .map(|(i, _)| i)
        {
            self.output_at(i, out);
            true
        } else {
            false
        }
    }
    fn output_at(&mut self, i: usize, out: &mut Vec<Event>) {
        let e = &mut self.dpb[i];
        e.pending = false;
        out.push(Event::Output {
            slot: e.slot,
            pts: if e.timed {
                e.pts
            } else {
                self.best_effort.stamp(0)
            },
        });
        self.best_effort.output();
    }
    fn output_all(&mut self, out: &mut Vec<Event>) {
        while self.bump(out) {}
    }
    pub fn flush(&mut self) -> Vec<Event> {
        let mut out = Vec::new();
        // A malformed final picture is discarded without emitting partial decode events.
        let mut final_events = Vec::new();
        if self.finish_pending(&mut final_events).is_ok() {
            out.extend(final_events);
        }
        self.output_all(&mut out);
        self.best_effort.reset();
        for e in self.dpb.drain(..) {
            out.push(Event::Free { slot: e.slot });
        }
        out
    }
    pub fn end_access_unit(&mut self) -> Result<Vec<Event>> {
        let mut next = self.clone();
        let mut events = Vec::new();
        next.finish_pending(&mut events)?;
        *self = next;
        Ok(events)
    }
    /// Reset reference state after a decode error. A valid random-access
    /// AU already buffered after the failed AU can still be reconstructed.
    /// Parse errors must pass false because their partial AU is untrusted.
    pub fn recover_after_error(&mut self, retain_pending_random_access: bool) -> bool {
        if retain_pending_random_access && self.pending_random_access() {
            self.restart_at_pending();
        } else {
            let hdr = self.hdr;
            self.reset();
            self.hdr = hdr;
        }
        self.pending.is_some()
    }
    /// Reset reference state and resume at the pending access unit.
    pub fn restart_at_pending(&mut self) {
        let pending = self.pending.take();
        let hdr = self.hdr;
        self.reset();
        self.hdr = hdr;
        self.pending = pending;
    }

    pub fn reset(&mut self) {
        self.hdr = self.initial_hdr;
        self.recovery = None;
        self.pending = None;
        self.dpb.clear();
        self.poc = Poc::default();
        self.last_ref = None;
        self.active = None;
        self.best_effort.reset();
        self.awaiting_first = true;
        self.first_order = None;
    }
}
fn new_picture(a: &Slice, b: &Slice) -> bool {
    a.frame_num != b.frame_num
        || a.pps_id != b.pps_id
        || a.field != b.field
        || a.bottom != b.bottom
        || a.reference != b.reference
        || a.poc_lsb != b.poc_lsb
        || a.delta_bottom != b.delta_bottom
        || a.delta != b.delta
        || a.idr != b.idr
        || (a.idr && a.idr_id != b.idr_id)
}
fn dpb_limit(s: &Sps) -> usize {
    let max_mbs = match s.level {
        9 | 10 => 396,
        11 => 900,
        12 | 13 | 20 => 2376,
        21 => 4752,
        22 | 30 => 8100,
        31 => 18000,
        32 => 20480,
        40 | 41 => 32768,
        42 => 34816,
        50 => 110400,
        51 | 52 => 184320,
        _ => 696320,
    };
    let frames = (max_mbs / (s.width_mbs * s.height_map_units * if s.frame_only { 1 } else { 2 }))
        .clamp(1, 16) as usize;
    s.vui
        .as_ref()
        .filter(|v| v.restriction)
        .map(|v| v.max_dpb.max(1) as usize)
        .unwrap_or(frames)
}
/// Builds the Vulkan Video picture info view of one slice header; exposed
/// for software decoders that reuse the parser's header representation.
pub fn picture_header(
    s: &Slice,
    sps_id: u8,
    pps_id: u8,
    poc: [i32; 2],
) -> stdv::StdVideoDecodeH264PictureInfo {
    let mut flags = stdv::StdVideoDecodeH264PictureInfoFlags {
        _bitfield_align_1: [],
        _bitfield_1: stdv::__BindgenBitfieldUnit::new([0; 1]),
        __bindgen_padding_0: [0; 3],
    };
    flags.set_field_pic_flag(s.field as u32);
    flags.set_is_intra((s.kind == 2 || s.kind == 4) as u32);
    flags.set_IdrPicFlag(s.idr as u32);
    flags.set_bottom_field_flag(s.bottom as u32);
    flags.set_is_reference(s.reference as u32);
    stdv::StdVideoDecodeH264PictureInfo {
        flags,
        seq_parameter_set_id: sps_id,
        pic_parameter_set_id: pps_id,
        reserved1: 0,
        reserved2: 0,
        frame_num: s.frame_num,
        idr_pic_id: s.idr_id,
        PicOrderCnt: poc,
    }
}
fn reference_info(e: &Entry) -> stdv::StdVideoDecodeH264ReferenceInfo {
    let mut flags = stdv::StdVideoDecodeH264ReferenceInfoFlags {
        _bitfield_align_1: [],
        _bitfield_1: stdv::__BindgenBitfieldUnit::new([0; 1]),
        __bindgen_padding_0: [0; 3],
    };
    flags.set_top_field_flag((e.field && e.fields[0]) as u32);
    flags.set_bottom_field_flag((e.field && e.fields[1]) as u32);
    flags.set_used_for_long_term_reference(e.long.is_some() as u32);
    flags.set_is_non_existing(e.missing as u32);
    stdv::StdVideoDecodeH264ReferenceInfo {
        flags,
        FrameNum: e.long.map(|n| n as u16).unwrap_or(e.frame_num),
        reserved: 0,
        PicOrderCnt: e.poc,
    }
}
