use crate::{
    DeviceContext, GpuFrame,
    hevc_session::{self as session, Session},
    hevc_validate as validate,
    session::MAX_BITSTREAM,
    validate::Limits,
};
use rpv_core::{Codec, Error, Packet, Result, StreamInfo};
use rpv_hevc::{Event, Parser};
use std::{collections::VecDeque, sync::Arc};

pub struct HevcDecoder {
    ctx: Arc<DeviceContext>,
    parser: Parser,
    session: Option<Session>,
    output: VecDeque<GpuFrame>,
    previous: Option<GpuFrame>,
    live: [bool; 16],
    recovery: crate::recovery::Recovery,
    length_size: usize,
}
impl HevcDecoder {
    pub fn new(ctx: &Arc<DeviceContext>, info: &StreamInfo) -> Result<Self> {
        if info.codec != Codec::Hevc {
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
            length_size: if info.extradata.first() == Some(&1) {
                (info.extradata[21] & 3) as usize + 1
            } else {
                0
            },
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
                            || old.sps.profile.general_profile_idc
                                != p.sps.profile.general_profile_idc
                            || old.sps.depth != p.sps.depth
                    }) && live.iter().any(|&v| v)
                    {
                        return Err(Error::Invalid(
                            "HEVC coded format changed with live DPB slots".into(),
                        ));
                    }
                    caps = Some(session::capabilities(&self.ctx, p)?);
                    params = Some(p.clone());
                }
                Event::Decode(p) => {
                    let c = caps
                        .as_ref()
                        .ok_or_else(|| Error::Invalid("picture before parameters".into()))?;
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
                    let random_access = p.header.flags.IrapPicFlag() != 0;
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
        self.session = None;
    }
    pub fn send(&mut self, pkt: &Packet) -> Result<()> {
        let reset = self.recovery.concealing()
            && rpv_hevc::nal_units(&pkt.data, self.length_size)?
                .iter()
                .any(|nal| {
                    nal.len() >= 2
                        && nal[0] & 0x81 == 0
                        && nal[1] >> 3 == 0
                        && matches!(nal[0] >> 1 & 63, 16..=21)
                });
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
        self.live.fill(false);
        self.recovery = Default::default();
        self.parser.reset();
        if let Some(s) = &mut self.session {
            s.reset();
        }
    }
}
