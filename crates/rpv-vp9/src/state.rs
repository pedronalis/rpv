//! Transactional superframes and the eight persistent VP9 reference mappings.
use crate::{
    Event, Parameters, Params, Picture,
    header::{self, Header},
    invalid, superframes,
};
use rpv_core::{Codec, Packet, Result, StreamInfo};
use std::sync::Arc;
#[derive(Clone)]
struct Reference {
    slot: u8,
    header: Arc<Header>,
}
#[derive(Clone)]
pub struct Parser {
    refs: [Option<Reference>; 8],
    live: [bool; 16],
    previous: Option<Arc<Header>>,
    params: Option<Params>,
    spatial_scalable: bool,
}
impl Parser {
    pub fn new(info: &StreamInfo) -> Result<Self> {
        if info.codec != Codec::Vp9 {
            return Err(rpv_core::Error::Unsupported("not VP9".into()));
        }
        Ok(Self {
            refs: std::array::from_fn(|_| None),
            live: [false; 16],
            previous: None,
            params: None,
            spatial_scalable: false,
        })
    }
    pub fn initial_params(&self) -> Option<Params> {
        self.params.clone()
    }
    pub fn push(&mut self, pkt: &Packet) -> Result<Vec<Event>> {
        let mut candidate = self.clone();
        let mut out = Vec::new();
        let frames = superframes(&pkt.data)?;
        let layers = frames.len() > 1;
        for bytes in frames {
            candidate.frame(bytes, pkt.pts.or(pkt.dts).unwrap_or(0), &mut out, layers)?;
        }
        *self = candidate;
        Ok(out)
    }
    fn frame(&mut self, bytes: &[u8], pts: i64, out: &mut Vec<Event>, layers: bool) -> Result<()> {
        let refs = std::array::from_fn(|i| self.refs[i].as_ref().map(|v| v.header.clone()));
        let h = header::parse(bytes, self.previous.as_deref(), &refs)?;
        if let Some(idx) = h.show_existing {
            let r = self.refs[idx as usize]
                .as_ref()
                .ok_or_else(|| invalid("VP9 missing show-existing reference"))?;
            out.push(Event::Output { slot: r.slot, pts });
            return Ok(());
        }
        if h.data.frame_type == 0 {
            self.refs.fill(None);
            self.free(out);
        }
        self.spatial_scalable |= layers
            && h.data.frame_type != 0
            && h.data.flags.intra_only() == 0
            && self
                .previous
                .as_ref()
                .is_some_and(|old| h.width > old.width || h.height > old.height);
        let params = Arc::new(Parameters {
            spatial_scalable: self.spatial_scalable,
            profile: h.data.profile as u8,
            depth: h.color.BitDepth,
            width: h.width,
            height: h.height,
            color: h.color,
        });
        self.params = Some(params.clone());
        out.push(Event::Params(params));
        let mut references = Vec::new();
        let mut names = [-1; 3];
        if h.data.frame_type != 0 && h.data.flags.intra_only() == 0 {
            for (i, &idx) in h.refs.iter().enumerate() {
                let r = self.refs[idx as usize]
                    .as_ref()
                    .ok_or_else(|| invalid("VP9 selected reference missing"))?;
                if r.header.color.BitDepth != h.color.BitDepth {
                    return Err(invalid("VP9 reference bit depth mismatch"));
                }
                names[i] = r.slot as i32;
                if !references.contains(&r.slot) {
                    references.push(r.slot);
                }
            }
        }
        let at = h
            .header_bytes
            .checked_add(h.compressed_bytes)
            .ok_or_else(|| invalid("VP9 tile offset overflow"))? as usize;
        let count = 1usize << (h.data.tile_cols_log2 + h.data.tile_rows_log2);
        let mut pos = at;
        let (mut offsets, mut sizes) = (Vec::new(), Vec::new());
        for i in 0..count {
            let size = if i + 1 == count {
                bytes.len() - pos
            } else {
                let end = pos
                    .checked_add(4)
                    .filter(|&v| v <= bytes.len())
                    .ok_or_else(|| invalid("VP9 truncated tile size"))?;
                let n = u32::from_be_bytes(bytes[pos..end].try_into().unwrap()) as usize;
                pos = end;
                n
            };
            let end = pos
                .checked_add(size)
                .filter(|&v| v <= bytes.len())
                .ok_or_else(|| invalid("VP9 tile size overflow"))?;
            if size == 0 {
                return Err(invalid("VP9 empty tile"));
            }
            offsets.push(pos as u32);
            sizes.push(size as u32);
            pos = end;
        }
        let slot = self
            .live
            .iter()
            .position(|&v| !v)
            .ok_or_else(|| invalid("VP9 physical slots exhausted"))? as u8;
        self.live[slot as usize] = true;
        let h = Arc::new(h);
        out.push(Event::Decode(Picture {
            header: h.clone(),
            bitstream: bytes.to_vec(),
            offsets,
            sizes,
            compressed_header_offset: h.header_bytes,
            tiles_offset: at as u32,
            slot,
            references,
            reference_slots: names,
            pts,
            missing: false,
        }));
        for (i, ref_slot) in self.refs.iter_mut().enumerate() {
            if h.data.refresh_frame_flags & (1 << i) != 0 {
                *ref_slot = Some(Reference {
                    slot,
                    header: h.clone(),
                });
            }
        }
        if h.show {
            out.push(Event::Output { slot, pts });
        }
        self.previous = Some(h);
        self.free(out);
        Ok(())
    }
    fn free(&mut self, out: &mut Vec<Event>) {
        for slot in 0..16 {
            if self.live[slot] && !self.refs.iter().flatten().any(|r| r.slot as usize == slot) {
                self.live[slot] = false;
                out.push(Event::Free { slot: slot as u8 });
            }
        }
    }
    pub fn flush(&mut self) -> Vec<Event> {
        self.refs.fill(None);
        let mut out = Vec::new();
        self.free(&mut out);
        out
    }
    pub fn reset(&mut self) {
        self.refs.fill(None);
        self.live.fill(false);
        self.previous = None;
        self.params = None;
        self.spatial_scalable = false;
    }
}
