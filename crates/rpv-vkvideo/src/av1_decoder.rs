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
        let mut updated_params: Option<rpv_av1::Params> = None;
        for e in &events {
            match e {
                Event::Params(p) => {
                    if let Some(old) = updated_params
                        .as_ref()
                        .or_else(|| self.session.as_ref().map(|s| &s.params))
                    {
                        validate::sequence_change(old, p, live.iter().any(|&v| v))?;
                    }
                    updated_caps = Some(session::capabilities(&self.ctx, p)?);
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
                    crate::validate::reference_sizes(
                        p.header.width,
                        p.header.height,
                        p.references.iter().map(|(slot, _)| *slot),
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
                    dimensions[p.slot as usize] = Some((p.header.upscaled, p.header.height));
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
                        let success = session.picture(&p, !was_concealing)?;
                        self.recovery.status(success);
                    }
                    self.headers[p.slot as usize] = Some(p.header.clone());
                    self.live[p.slot as usize] = true;
                }
                Event::Output { slot, pts, hdr } => {
                    let frame = if self.recovery.concealing() {
                        self.previous.clone()
                    } else {
                        self.session
                            .as_ref()
                            .and_then(|s| s.slots[slot as usize].clone())
                    };
                    if let Some(mut f) = frame {
                        f.pts = pts;
                        let mut metadata = f.metadata();
                        hdr.apply_to(
                            &mut metadata.decoded,
                            rpv_core::video_metadata::Origin::Bitstream,
                        );
                        f = f.with_metadata(metadata);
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
        self.parser.start_recovery();
        self.headers.fill(None);
        self.live.fill(false);
        if let Some(session) = &mut self.session {
            session.reset();
        }
    }
    pub fn send(&mut self, pkt: &Packet) -> Result<()> {
        let reset = self.recovery.concealing() && packet_starts_random_access(&self.parser, pkt);
        let mut candidate = self.parser.clone();
        if reset {
            candidate.start_recovery();
        }
        let mut discarded = false;
        let mut output = false;
        let result = candidate.push(pkt).and_then(|events| {
            discarded = candidate.discarded_frames();
            output = events.iter().any(|e| matches!(e, Event::Output { .. }));
            self.events(events, reset)
        });
        match result {
            Ok(()) => {
                self.parser = candidate;
                if self.recovery.concealing() {
                    self.reject_batch();
                }
                if discarded
                    && !output
                    && let Some(mut f) = self.previous.clone()
                {
                    f.pts = pkt.pts.or(pkt.dts).unwrap_or(f.pts);
                    self.output.push_back(f);
                }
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
            .is_ok_and(|h| h.data.frame_type == 0 || h.data.frame_type == 2);
        }
    }
    false
}

#[cfg(test)]
mod recovery_tests {
    use super::*;
    use rpv_core::{Demuxer, StreamKind};
    #[test]
    #[ignore = "generated non-resilient intra-only AV1 fixture; CPU only"]
    fn a_non_resilient_intra_only_point_resets_parser_and_native_state_together() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/review-av1-intra-only.ivf");
        let mut d = rpv_bridge::BridgeDemuxer::open(&path).unwrap();
        let info = d
            .streams()
            .iter()
            .find(|s| s.kind == StreamKind::Video)
            .unwrap()
            .clone();
        let mut parser = Parser::new(&info).unwrap();
        let mut found = false;
        while let Some(p) = d.read_packet().unwrap() {
            if p.stream != info.index {
                continue;
            }
            let is_point = packet_starts_random_access(&parser, &p);
            let events = parser.push(&p).unwrap();
            if events.iter().any(|e|matches!(e,Event::Decode(q) if q.header.data.frame_type==2 && q.header.data.flags.error_resilient_mode()==0)) {
                assert!(is_point);found=true;
            }
        }
        assert!(
            found,
            "fixture must contain a non-resilient intra-only frame"
        );
    }
}
