use crate::{
    DeviceContext, GpuFrame,
    session::{self, MAX_BITSTREAM, Session},
    validate::{self, Limits},
};
use rpv_core::{Codec, Error, Packet, Result, StreamInfo};
use rpv_h264::{Event, Parser};
use std::{collections::VecDeque, sync::Arc};

pub struct H264Decoder {
    ctx: Arc<DeviceContext>,
    parser: Parser,
    session: Option<Session>,
    output: VecDeque<GpuFrame>,
    previous: Option<GpuFrame>,
    live: [bool; 17],
    recovery: crate::recovery::Recovery,
}
impl H264Decoder {
    pub fn new(ctx: &Arc<DeviceContext>, info: &StreamInfo) -> Result<Self> {
        if info.codec != Codec::H264 {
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
            live: [false; 17],
            recovery: Default::default(),
        })
    }
    // Validate the whole event batch before any command from this packet reaches the queue.
    fn events(&mut self, events: Vec<Event>) -> Result<()> {
        let mut live = self.live;
        let mut caps = self.session.as_ref().map(|s| s.caps.clone());
        let mut params = self.session.as_ref().map(|s| s.params.clone());
        for e in &events {
            match e {
                Event::Params(p) => {
                    if params.as_ref().is_some_and(|old| {
                        session::extent(old) != session::extent(p)
                            || old.sps.profile != p.sps.profile
                    }) && live.iter().any(|&v| v)
                    {
                        return Err(Error::Invalid(
                            "H.264 coded format changed with live DPB slots".into(),
                        ));
                    }
                    caps = Some(session::capabilities(&self.ctx, p)?);
                    params = Some(p.clone());
                }
                Event::Decode(p) => {
                    let c = caps
                        .as_ref()
                        .ok_or_else(|| Error::Invalid("picture before parameters".into()))?;
                    validate::h264_picture(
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
                    if p.missing {
                        let mut temporary = params.clone().ok_or_else(|| {
                            Error::Invalid("missing reference before parameters".into())
                        })?;
                        Arc::make_mut(&mut temporary.pps).entropy = false;
                        let generated = crate::missing::materialize(&temporary, p)?;
                        validate::h264_picture(
                            &generated,
                            &Limits {
                                bytes: MAX_BITSTREAM,
                                slots: c.max_dpb_slots,
                                refs: c.max_active_refs,
                            },
                            &live,
                            params.as_ref().ok_or_else(|| {
                                Error::Invalid("picture before parameters".into())
                            })?,
                        )?;
                    }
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
                    let random_access = p.header.flags.IdrPicFlag() != 0
                        && p.header.flags.complementary_field_pair() == 0;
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
        let mut candidate = self.parser.clone();
        let result = candidate.push(pkt).and_then(|events| self.events(events));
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
        match self.events(events) {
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

enum Backend {
    H264(H264Decoder),
    Hevc(crate::hevc_decoder::HevcDecoder),
    Av1(Box<crate::av1_decoder::Av1Decoder>),
    Vp9(crate::vp9_decoder::Vp9Decoder),
}
pub struct VkDecoder {
    backend: Backend,
}
impl VkDecoder {
    pub fn new(ctx: &Arc<DeviceContext>, info: &StreamInfo) -> Result<Self> {
        let backend = match info.codec {
            Codec::H264 => Backend::H264(H264Decoder::new(ctx, info)?),
            Codec::Hevc => Backend::Hevc(crate::hevc_decoder::HevcDecoder::new(ctx, info)?),
            Codec::Av1 => Backend::Av1(Box::new(crate::av1_decoder::Av1Decoder::new(ctx, info)?)),
            Codec::Vp9 => Backend::Vp9(crate::vp9_decoder::Vp9Decoder::new(ctx, info)?),
            _ => {
                return Err(Error::Unsupported(
                    "Vulkan codec backend not implemented".into(),
                ));
            }
        };
        Ok(Self { backend })
    }
    pub fn send(&mut self, pkt: &Packet) -> Result<()> {
        match &mut self.backend {
            Backend::H264(d) => d.send(pkt),
            Backend::Hevc(d) => d.send(pkt),
            Backend::Av1(d) => d.send(pkt),
            Backend::Vp9(d) => d.send(pkt),
        }
    }
    pub fn receive(&mut self) -> Result<Option<GpuFrame>> {
        match &mut self.backend {
            Backend::H264(d) => d.receive(),
            Backend::Hevc(d) => d.receive(),
            Backend::Av1(d) => d.receive(),
            Backend::Vp9(d) => d.receive(),
        }
    }
    pub fn finish(&mut self) -> Result<()> {
        match &mut self.backend {
            Backend::H264(d) => d.finish(),
            Backend::Hevc(d) => d.finish(),
            Backend::Av1(d) => d.finish(),
            Backend::Vp9(d) => d.finish(),
        }
    }
    pub fn flush(&mut self) {
        match &mut self.backend {
            Backend::H264(d) => d.flush(),
            Backend::Hevc(d) => d.flush(),
            Backend::Av1(d) => d.flush(),
            Backend::Vp9(d) => d.flush(),
        }
    }
}
