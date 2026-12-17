use crate::{
    DeviceContext, GpuFrame,
    session::MAX_BITSTREAM,
    validate::Limits,
    vp9_session::{self as session, Session},
    vp9_validate as validate,
};
use rpv_core::{Codec, Error, Packet, Result, StreamInfo};
use rpv_vp9::{Event, Parser};
use std::{collections::VecDeque, sync::Arc};

pub struct Vp9Decoder {
    ctx: Arc<DeviceContext>,
    parser: Parser,
    session: Option<Session>,
    output: VecDeque<GpuFrame>,
    previous: Option<GpuFrame>,
    live: [bool; 16],
    recovery: crate::recovery::Recovery,
}
impl Vp9Decoder {
    pub fn new(ctx: &Arc<DeviceContext>, info: &StreamInfo) -> Result<Self> {
        if info.codec != Codec::Vp9 {
            return Err(Error::Unsupported(
                "Vulkan codec backend not implemented".into(),
            ));
        }
        if std::env::var("RPV_VKVIDEO_OUTPUT").is_ok_and(|v| v != "coincide") {
            return Err(Error::Unsupported(
                "only coincident Vulkan output is implemented".into(),
            ));
        }
        let parser = Parser::new(info)?;
        if let Some(p) = parser.initial_params() {
            session::capabilities(ctx, &p)?;
        }
        Ok(Self {
            ctx: ctx.clone(),
            parser,
            session: None,
            output: VecDeque::new(),
            previous: None,
            live: [false; 16],
            recovery: Default::default(),
        })
    }
    // Validate the whole event batch before any command from this packet reaches the queue.
    fn events(&mut self, events: Vec<Event>, reset: bool) -> Result<()> {
        let mut live = if reset { [false; 16] } else { self.live };
        let mut dimensions: [Option<(u32, u32)>; 16] = if reset {
            [None; 16]
        } else {
            std::array::from_fn(|i| {
                self.session.as_ref().and_then(|s| {
                    s.slots
                        .get(i)
                        .and_then(Option::as_ref)
                        .map(|f| (f.width, f.height))
                })
            })
        };
        let mut updated_caps: Option<crate::CodecCaps> = None;
        let mut updated_params: Option<rpv_vp9::Params> = None;
        let mut reserved = self.session.as_ref().map(|s| s.reserved);
        for e in &events {
            match e {
                Event::Params(p) => {
                    let changed = updated_params
                        .as_ref()
                        .or_else(|| self.session.as_ref().map(|s| &s.params))
                        .is_some_and(|old| old.profile != p.profile || old.depth != p.depth);
                    if changed && live.iter().any(|&v| v) {
                        return Err(Error::Invalid(
                            "VP9 format changed with live reference slots".into(),
                        ));
                    }
                    let c = session::capabilities(&self.ctx, p)?;
                    let grows = reserved.is_some_and(|r| p.width > r.width || p.height > r.height);
                    if grows && live.iter().any(|&v| v) {
                        return Err(Error::Invalid(
                            "VP9 resize requires preserving references".into(),
                        ));
                    }
                    if reserved.is_none() || changed || grows {
                        reserved = Some(session::reservation(c.max_extent, p.width, p.height));
                    }
                    session::within_reservation(reserved.unwrap(), p.width, p.height)?;
                    updated_caps = Some(c);
                    updated_params = Some(p.clone());
                }
                Event::Decode(p) => {
                    let c = updated_caps
                        .as_ref()
                        .or_else(|| self.session.as_ref().map(|s| &s.caps))
                        .ok_or_else(|| Error::Invalid("picture before parameters".into()))?;
                    let cur_params = updated_params
                        .as_ref()
                        .or_else(|| self.session.as_ref().map(|s| &s.params))
                        .ok_or_else(|| Error::Invalid("picture before parameters".into()))?;
                    crate::validate::reference_sizes(
                        p.header.width,
                        p.header.height,
                        p.references.iter().copied(),
                        &dimensions,
                    )?;
                    validate::picture(
                        p,
                        &Limits {
                            bytes: MAX_BITSTREAM,
                            slots: c.max_dpb_slots,
                            refs: c.max_active_refs,
                        },
                        &live,
                        cur_params,
                    )?;
                    dimensions[p.slot as usize] = Some((p.header.width, p.header.height));
                    live[p.slot as usize] = true;
                }
                Event::Output { slot, .. } => {
                    if !live.get(*slot as usize).copied().unwrap_or(false) {
                        return Err(Error::Invalid("output from inactive picture slot".into()));
                    }
                }
                Event::Free { slot } => {
                    let l = live
                        .get_mut(*slot as usize)
                        .ok_or_else(|| Error::Invalid("free outside DPB".into()))?;
                    *l = false;
                    dimensions[*slot as usize] = None;
                }
            }
        }
        if reset {
            if let Some(session) = &mut self.session {
                session.reset();
            }
            self.live.fill(false);
        }
        for e in events {
            match e {
                Event::Params(p) => {
                    if let Some(s) = &mut self.session {
                        s.set_params(p)?;
                    } else {
                        self.session = Some(Session::new(&self.ctx, p)?);
                    }
                }
                Event::Decode(p) => {
                    let random_access = p.header.random_access();
                    let was_concealing = self.recovery.concealing();
                    if self.recovery.may_decode(random_access) {
                        let session = self
                            .session
                            .as_mut()
                            .ok_or_else(|| Error::Invalid("no video session".into()))?;
                        if was_concealing && random_access {
                            session.reset();
                        }
                        let success = session.picture(&p, !was_concealing)?;
                        self.recovery.status(success);
                    }
                    self.live[p.slot as usize] = true;
                }
                Event::Output { slot, pts } => {
                    let frame = if self.recovery.concealing() {
                        self.previous.clone()
                    } else {
                        self.session
                            .as_ref()
                            .and_then(|s| s.slots[slot as usize].clone())
                    };
                    if let Some(mut f) = frame {
                        f.pts = pts;
                        if !self.recovery.concealing() {
                            self.previous = Some(f.clone());
                        }
                        self.output.push_back(f);
                    } else if !self.recovery.concealing() {
                        return Err(Error::Invalid("inactive output slot".into()));
                    }
                }
                Event::Free { slot } => {
                    self.live[slot as usize] = false;
                    if let Some(s) = &mut self.session {
                        s.slots[slot as usize] = None;
                    }
                }
            }
        }
        Ok(())
    }
    fn reject_batch(&mut self) {
        self.recovery.status(false);
        self.parser.reset();
        self.live.fill(false);
        if let Some(session) = &mut self.session {
            session.reset();
        }
    }
    pub fn send(&mut self, pkt: &Packet) -> Result<()> {
        let reset = self.recovery.concealing()
            && rpv_vp9::superframes(&pkt.data)
                .ok()
                .and_then(|frames| {
                    frames.first().and_then(|bytes| {
                        rpv_vp9::header::parse(bytes, None, &std::array::from_fn(|_| None)).ok()
                    })
                })
                .is_some_and(|h| h.random_access());
        let mut candidate = self.parser.clone();
        if reset {
            candidate.reset();
        }
        let result = candidate
            .push(pkt)
            .and_then(|events| self.events(events, reset));
        match result {
            Ok(()) => {
                self.parser = candidate;
                Ok(())
            }
            Err(e) => {
                self.reject_batch();
                Err(e)
            }
        }
    }
    pub(crate) fn recover_packet(&mut self, pkt: &Packet) {
        self.reject_batch();
        if let Some(mut f) = self.previous.clone() {
            f.pts = pkt.pts.or(pkt.dts).unwrap_or(f.pts);
            self.output.push_back(f);
        }
    }
    pub fn receive(&mut self) -> Result<Option<GpuFrame>> {
        Ok(self.output.pop_front())
    }
    /// Drains delayed pictures at end of stream; flush is reserved for seek/reset.
    pub fn finish(&mut self) -> Result<()> {
        let mut candidate = self.parser.clone();
        let events = candidate.flush();
        match self.events(events, false) {
            Ok(()) => {
                self.parser = candidate;
                Ok(())
            }
            Err(e) => {
                self.reject_batch();
                Err(e)
            }
        }
    }
    pub fn flush(&mut self) {
        self.output.clear();
        self.previous = None;
        self.live.fill(false);
        self.recovery = Default::default();
        self.parser.reset();
        if let Some(s) = &mut self.session {
            s.reset();
        }
    }
}
