use crate::{
    DeviceContext, GpuFrame,
    av1_session::{self as session, Session},
    av1_validate as validate,
    session::MAX_BITSTREAM,
    validate::Limits,
};
use rpv_av1::{Event, Parser};
use rpv_core::{Codec, Error, Packet, Result, StreamInfo};
use std::{collections::VecDeque, sync::Arc};

pub struct Av1Decoder {
    ctx: Arc<DeviceContext>,
    parser: Parser,
    session: Option<Session>,
    output: VecDeque<GpuFrame>,
    previous: Option<GpuFrame>,
    live: [bool; 16],
    recovery: crate::recovery::Recovery,
    headers: [Option<Arc<rpv_av1::header::Header>>; 16],
    grain: Option<crate::grain::Engine>,
}
impl Av1Decoder {
    pub fn new(ctx: &Arc<DeviceContext>, info: &StreamInfo) -> Result<Self> {
        if info.codec != Codec::Av1 {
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
            headers: std::array::from_fn(|_| None),
            grain: None,
        })
    }
    // Validate the whole event batch before any command from this packet reaches the queue.
    fn events(&mut self, events: Vec<Event>, reset: bool) -> Result<()> {
        let mut live = if reset { [false; 16] } else { self.live };
        let mut caps = self.session.as_ref().map(|s| s.caps.clone());
        let mut params = self.session.as_ref().map(|s| s.params.clone());
        for e in &events {
            match e {
                Event::Params(p) => {
                    if params.as_ref().is_some_and(|old| {
                        session::extent(old) != session::extent(p)
                            || old.profile != p.profile
                            || old.depth != p.depth
                    }) && live.iter().any(|&v| v)
                    {
                        return Err(Error::Invalid(
                            "AV1 coded format changed with live DPB slots".into(),
                        ));
                    }
                    caps = Some(session::capabilities(&self.ctx, p)?);
                    params = Some(p.clone());
                }
                Event::Decode(p) => {
                    let c = caps
                        .as_ref()
                        .ok_or_else(|| Error::Invalid("picture before parameters".into()))?;
                    session::frame_extent(c, &p.header)?;
                    if p.header.data.flags.apply_grain() != 0 {
                        crate::grain::validate(
                            &self.ctx,
                            p.header.upscaled,
                            p.header.height,
                            c.bit_depth,
                            &p.header.grain,
                        )?;
                    }
                    validate::picture(
                        p,
                        &Limits {
                            bytes: MAX_BITSTREAM,
                            slots: c.max_dpb_slots,
                            refs: c.max_active_refs,
                        },
                        &live,
                        params
                            .as_ref()
                            .ok_or_else(|| Error::Invalid("picture before parameters".into()))?,
                    )?;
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
                }
            }
        }
        if reset {
            self.session = None;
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
                    let random_access = p.header.data.frame_type == 0
                        || (p.header.data.frame_type == 2 && p.references.is_empty());
                    let was_concealing = self.recovery.concealing();
                    if self.recovery.may_decode(random_access) {
                        let session = self
                            .session
                            .as_mut()
                            .ok_or_else(|| Error::Invalid("no video session".into()))?;
                        if was_concealing && random_access {
                            session.reset();
                        }
                        let success = session.picture(&p)?;
                        self.recovery.status(success);
                    }
                    self.headers[p.slot as usize] = Some(p.header.clone());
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
                            let header = self.headers[slot as usize].as_ref().ok_or_else(|| {
                                Error::Invalid("AV1 output without header".into())
                            })?;
                            if header.data.flags.apply_grain() != 0 {
                                if self.grain.is_none() {
                                    self.grain = Some(crate::grain::Engine::new(&self.ctx)?);
                                }
                                f = self.grain.as_mut().unwrap().apply(&f, &header.grain)?;
                            }
                            self.previous = Some(f.clone());
                        }
                        self.output.push_back(f);
                    } else if !self.recovery.concealing() {
                        return Err(Error::Invalid("inactive output slot".into()));
                    }
                }
                Event::Free { slot } => {
                    self.live[slot as usize] = false;
                    self.headers[slot as usize] = None;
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
        self.headers.fill(None);
        self.live.fill(false);
        self.session = None;
    }
    pub fn send(&mut self, pkt: &Packet) -> Result<()> {
        let reset = self.recovery.concealing() && packet_starts_random_access(&self.parser, pkt);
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
        self.headers.fill(None);
        self.live.fill(false);
        self.recovery = Default::default();
        self.parser.reset();
        if let Some(s) = &mut self.session {
            s.reset();
        }
    }
}

fn packet_starts_random_access(parser: &Parser, pkt: &Packet) -> bool {
    let Ok(obus) = rpv_av1::obu::parse(&pkt.data) else {
        return false;
    };
    let mut seq = parser.initial_params();
    for o in obus {
        if o.kind == 1 {
            let Ok(s) = rpv_av1::sequence::parse(o.payload) else {
                return false;
            };
            seq = Some(Arc::new(s));
        }
        if matches!(o.kind, 3 | 6) {
            let Some(seq) = seq else {
                return false;
            };
            return rpv_av1::header::parse(
                o.payload,
                &seq,
                &mut std::array::from_fn(|_| None),
                o.temporal,
                o.spatial,
            )
            .is_ok_and(|h| {
                h.data.frame_type == 0
                    || h.data.frame_type == 2 && h.data.flags.error_resilient_mode() != 0
            });
        }
    }
    false
}
