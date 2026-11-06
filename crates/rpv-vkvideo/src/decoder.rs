use crate::{
    DeviceContext, GpuFrame,
    session::{self, MAX_BITSTREAM, Session},
    validate::{self, Limits},
};
use rpv_core::{Codec, Error, Packet, Result, StreamInfo};
use rpv_h264::{Event, Parser};
use std::{collections::VecDeque, sync::Arc};

pub struct VkDecoder {
    ctx: Arc<DeviceContext>,
    parser: Parser,
    session: Option<Session>,
    output: VecDeque<GpuFrame>,
    previous: Option<GpuFrame>,
}
impl VkDecoder {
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
        })
    }
    // Validate the whole event batch before any command from this packet reaches the queue.
    fn events(&mut self, events: Vec<Event>) -> Result<()> {
        let mut live = self.session.as_ref().map_or(vec![false; 17], |s| {
            s.slots.iter().map(Option::is_some).collect()
        });
        let mut caps = self.session.as_ref().map(|s| s.caps.clone());
        let mut params = self.session.as_ref().map(|s| s.params.clone());
        for e in &events {
            match e {
                Event::Params(p) => {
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
                Event::Decode(p) => self
                    .session
                    .as_mut()
                    .ok_or_else(|| Error::Invalid("no video session".into()))?
                    .picture(&p)?,
                Event::Output { slot, pts } => {
                    let mut f = self
                        .session
                        .as_ref()
                        .and_then(|s| s.slots[slot as usize].clone())
                        .ok_or_else(|| Error::Invalid("inactive output slot".into()))?;
                    f.pts = pts;
                    self.previous = Some(f.clone());
                    self.output.push_back(f);
                }
                Event::Free { slot } => {
                    if let Some(s) = &mut self.session {
                        s.slots[slot as usize] = None;
                    }
                }
            }
        }
        Ok(())
    }
    pub fn send(&mut self, pkt: &Packet) -> Result<()> {
        let events = self.parser.push(pkt)?;
        self.events(events)
    }
    pub fn receive(&mut self) -> Result<Option<GpuFrame>> {
        Ok(self.output.pop_front())
    }
    /// Drains delayed pictures at end of stream; flush is reserved for seek/reset.
    pub fn finish(&mut self) -> Result<()> {
        let events = self.parser.flush();
        self.events(events)
    }
    pub fn flush(&mut self) {
        self.output.clear();
        self.previous = None;
        self.parser.reset();
        if let Some(s) = &mut self.session {
            s.reset();
        }
    }
}
