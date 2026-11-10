//! Native video first, with a bounded GOP replay when a later format needs software.
use super::*;
#[path = "playback_video_cpu.rs"]
mod cpu;
use cpu::Software;
#[cfg(test)]
use rpv_bridge::BridgeVideoDecoder;
const REPLAY_LIMIT: usize = 64 * 1024 * 1024;
enum Decoder {
    Cpu(Software),
    Gpu(Box<VkDecoder>),
}
pub(super) struct Video {
    inner: Decoder,
    info: StreamInfo,
    replay: VecDeque<Packet>,
    replay_bytes: usize,
    /// Packets at the front of `replay` from before its latest keyframe,
    /// kept until that keyframe is sent: a decoder can report the previous
    /// packet's picture while the next one is sent.
    replay_previous: usize,
    /// `replay` holds every packet since the decoder last had no pending
    /// output, and none of them has a timestamp: a fallback then skips the
    /// `produced` pictures already taken by count instead of by timestamp.
    untimed_whole: bool,
    /// Frames the current decoder produced since `replay` starts.
    produced: usize,
    /// The latest packet had no timestamp.
    untimed: bool,
    last_pts: Option<i64>,
    discard_through: Option<i64>,
    buffered: VecDeque<Frame>,
    waiting_keyframe: bool,
}
impl Video {
    pub fn backend(&self) -> &'static str {
        match self.inner {
            Decoder::Gpu(_) => "vulkan",
            Decoder::Cpu(ref d) if d.is_native() => "native",
            Decoder::Cpu(_) => "ffmpeg",
        }
    }
    pub fn new(info: &StreamInfo, ctx: Option<&Arc<DeviceContext>>) -> Result<Self> {
        let inner = match ctx.map(|ctx| VkDecoder::new(ctx, info)) {
            Some(Ok(gpu)) => {
                eprintln!("rpv: video decoder=Vulkan");
                Decoder::Gpu(Box::new(gpu))
            }
            Some(Err(Error::Unsupported(reason))) => {
                eprintln!("rpv: video decoder=software ({reason})");
                Decoder::Cpu(Software::new(info)?)
            }
            Some(Err(e)) => return Err(e),
            None => Decoder::Cpu(Software::new(info)?),
        };
        let video = Self {
            inner,
            info: info.clone(),
            replay: VecDeque::new(),
            replay_bytes: 0,
            replay_previous: 0,
            untimed_whole: true,
            produced: 0,
            untimed: false,
            last_pts: None,
            discard_through: None,
            buffered: VecDeque::new(),
            waiting_keyframe: false,
        };
        eprintln!("rpv: video backend={}", video.backend());
        Ok(video)
    }
    fn fallback(&mut self) -> Result<()> {
        let mut cpu = if matches!(self.inner, Decoder::Gpu(_)) {
            Software::new(&self.info)?
        } else {
            Software::bridge(&self.info)?
        };
        let cutoff = self.buffered.back().map(Frame::pts).or(self.last_pts);
        let by_count = self.untimed_whole && !self.replay.is_empty();
        if self.untimed && !by_count {
            // No timestamps and no complete history: continue from the next
            // keyframe rather than repeat or drop pictures by a zero timestamp.
            self.replay.clear();
        }
        let pending_bytes: usize = self
            .buffered
            .iter()
            .map(|f| match f {
                Frame::Cpu(f) => f.planes.iter().map(|p| p.data.len()).sum::<usize>(),
                Frame::Gpu(_) => 0,
            })
            .sum();
        loop {
            let mut buffered = VecDeque::new();
            let mut bytes = pending_bytes;
            let mut produced = 0;
            let result = (|| {
                for p in &self.replay {
                    cpu.send(p)?;
                    while let Some(f) = cpu.receive()? {
                        produced += 1;
                        let new = if by_count {
                            produced > self.produced
                        } else {
                            cutoff.is_none_or(|last| f.pts > last)
                        };
                        if new {
                            bytes = bytes.saturating_add(
                                f.planes.iter().map(|p| p.data.len()).sum::<usize>(),
                            );
                            if bytes > 128 << 20 || self.buffered.len() + buffered.len() >= 64 {
                                return Err(Error::Invalid("video replay output limit".into()));
                            }
                            buffered.push_back(Frame::Cpu(f));
                        }
                    }
                }
                Ok(())
            })();
            match result {
                Err(Error::Unsupported(_)) if cpu.is_native() => {
                    cpu = Software::bridge(&self.info)?;
                    continue;
                }
                Err(Error::Invalid(_)) => {
                    cpu.flush();
                    buffered.clear();
                    self.waiting_keyframe = true;
                }
                Err(e) => return Err(e),
                Ok(()) => self.waiting_keyframe = self.replay.is_empty(),
            }
            self.buffered.append(&mut buffered);
            let keep = by_count && !self.waiting_keyframe && cpu.is_native();
            self.inner = Decoder::Cpu(cpu);
            self.discard_through = if self.untimed { None } else { self.last_pts };
            if keep {
                // A later refusal replays the same history into the bridge.
                self.produced = produced;
            } else {
                self.clear_replay(self.waiting_keyframe);
            }
            eprintln!("rpv: video backend={} (stream changed)", self.backend());
            return Ok(());
        }
    }
    fn can_fallback(&self) -> bool {
        matches!(&self.inner, Decoder::Gpu(_))
            || matches!(&self.inner, Decoder::Cpu(d) if d.is_native())
    }
    fn recover_native(&mut self) {
        if let Decoder::Cpu(d) = &mut self.inner
            && d.is_native()
        {
            // Publish complete pending pictures before discarding damaged references.
            let _ = d.finish();
            let mut bytes: usize = self
                .buffered
                .iter()
                .map(|f| match f {
                    Frame::Cpu(f) => f.planes.iter().map(|p| p.data.len()).sum::<usize>(),
                    Frame::Gpu(_) => 0,
                })
                .sum();
            for _ in 0..=64 {
                let Ok(Some(frame)) = d.receive() else {
                    break;
                };
                if !self.untimed && self.last_pts.is_some_and(|last| frame.pts <= last) {
                    continue;
                }
                let size = frame.planes.iter().map(|p| p.data.len()).sum::<usize>();
                if self.buffered.len() >= 64 || size > (128usize << 20).saturating_sub(bytes) {
                    break;
                }
                bytes += size;
                self.buffered.push_back(Frame::Cpu(frame));
            }
            d.flush();
            self.waiting_keyframe = true;
            self.clear_replay(true);
        }
    }
    /// Empties the replay; `idle` when the decoder has no pending output, so
    /// the next packets form a complete history again.
    fn clear_replay(&mut self, idle: bool) {
        self.replay.clear();
        self.replay_previous = 0;
        self.replay_bytes = 0;
        self.produced = 0;
        self.untimed_whole = idle;
    }
    fn remember(&mut self, p: &Packet) {
        self.untimed = p.pts.is_none();
        self.untimed_whole &= self.untimed;
        if p.keyframe && !self.untimed_whole {
            if self.replay_bytes == usize::MAX {
                self.replay.clear();
                self.replay_previous = 0;
                self.replay_bytes = 0;
            }
            self.forget_previous();
            self.replay_previous = self.replay.len();
        }
        if self.replay.len() < 16384
            && self
                .replay_bytes
                .saturating_add(p.data.len())
                .saturating_add(std::mem::size_of::<Packet>())
                <= REPLAY_LIMIT
        {
            self.replay_bytes += p.data.len() + std::mem::size_of::<Packet>();
            self.replay.push_back(p.clone());
        } else {
            self.replay.clear();
            self.replay_bytes = usize::MAX;
            self.replay_previous = 0;
            self.untimed_whole = false;
        }
    }
    /// Drops the packets from before the latest keyframe once it was sent.
    fn forget_previous(&mut self) {
        for p in self.replay.drain(..self.replay_previous) {
            self.replay_bytes -= p.data.len() + std::mem::size_of::<Packet>();
        }
        self.replay_previous = 0;
    }
    pub fn send(&mut self, p: &Packet) -> Result<()> {
        if self.waiting_keyframe {
            if !p.keyframe {
                return Ok(());
            }
            self.waiting_keyframe = false;
        }
        if self.can_fallback() {
            self.remember(p);
        }
        let result = match &mut self.inner {
            Decoder::Cpu(d) => d.send(p),
            Decoder::Gpu(d) => d.send(p),
        };
        if result.is_ok() {
            self.forget_previous();
        }
        match result {
            Err(Error::Unsupported(_)) if self.can_fallback() => self.fallback(),
            Err(e @ Error::Invalid(_)) => {
                self.recover_native();
                Err(e)
            }
            other => other,
        }
    }
    pub fn receive(&mut self) -> Result<Option<Frame>> {
        loop {
            let f = if let Some(f) = self.buffered.pop_front() {
                Some(f)
            } else {
                let result = match &mut self.inner {
                    Decoder::Cpu(d) => d.receive().map(|f| f.map(Frame::Cpu)),
                    Decoder::Gpu(d) => d.receive().map(|f| f.map(Frame::Gpu)),
                };
                match result {
                    Err(Error::Unsupported(_)) if self.can_fallback() => {
                        self.fallback()?;
                        continue;
                    }
                    Err(e @ Error::Invalid(_)) => {
                        self.recover_native();
                        return Err(e);
                    }
                    other => other?,
                }
                .inspect(|_| self.produced += 1)
            };
            if let Some(f) = &f {
                if self.discard_through.is_some_and(|p| f.pts() <= p) {
                    continue;
                }
                self.discard_through = None;
                self.last_pts = Some(f.pts());
            }
            return Ok(f);
        }
    }
    pub fn finish(&mut self) -> Result<()> {
        let result = match &mut self.inner {
            Decoder::Cpu(d) => d.finish(),
            Decoder::Gpu(d) => d.finish(),
        };
        match result {
            Err(Error::Unsupported(_)) if self.can_fallback() => {
                self.fallback()?;
                self.finish()
            }
            Err(e @ Error::Invalid(_)) => {
                self.recover_native();
                Err(e)
            }
            other => other,
        }
    }
    pub fn flush(&mut self) {
        self.clear_replay(true);
        self.buffered.clear();
        self.waiting_keyframe = false;
        self.last_pts = None;
        self.discard_through = None;
        match &mut self.inner {
            Decoder::Cpu(d) => d.flush(),
            Decoder::Gpu(d) => d.flush(),
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn replay_overflow_then_empty_packet_waits_for_a_real_keyframe() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../test-data/h264.mp4");
        let mut demux = rpv_mp4::Mp4Demuxer::open(&path).unwrap();
        let info = demux
            .streams()
            .iter()
            .find(|s| s.kind == StreamKind::Video)
            .unwrap()
            .clone();
        let mut packets = Vec::new();
        while let Some(p) = demux.read_packet().unwrap() {
            if p.stream == info.index {
                packets.push(p);
            }
        }
        assert!(packets[0].keyframe);
        assert!(!packets[1].keyframe);
        let mut video = Video::new(&info, None).unwrap();
        let mut oversized = packets[0].clone();
        oversized.data = vec![0; REPLAY_LIMIT + 1];
        video.remember(&oversized);
        let mut empty = packets[1].clone();
        empty.data.clear();
        video.remember(&empty);
        video.fallback().unwrap();
        video.send(&packets[1]).unwrap();
        assert!(video.receive().unwrap().is_none());
        let mut count = 0;
        for p in &packets {
            video.send(p).unwrap();
            while video.receive().unwrap().is_some() {
                count += 1;
            }
        }
        video.finish().unwrap();
        while video.receive().unwrap().is_some() {
            count += 1;
        }
        assert_eq!(count, 48);
    }
    #[test]
    fn gop_replay_drains_software_and_does_not_repeat_already_queued_frames() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../test-data/h264.mp4");
        let mut demux = rpv_mp4::Mp4Demuxer::open(&path).unwrap();
        let info = demux
            .streams()
            .iter()
            .find(|s| s.kind == StreamKind::Video)
            .unwrap()
            .clone();
        let mut packets = Vec::new();
        while let Some(p) = demux.read_packet().unwrap() {
            if p.stream == info.index {
                packets.push(p);
            }
        }
        let mut video = Video::new(&info, None).unwrap();
        let mut already = Vec::new();
        for p in &packets[..20] {
            video.send(p).unwrap();
            while let Some(f) = video.receive().unwrap() {
                already.push(f.pts());
            }
        }
        let last = *already.last().unwrap();
        video.replay = packets.iter().cloned().collect();
        video.fallback().unwrap();
        video.finish().unwrap();
        let mut recovered = Vec::new();
        while let Some(f) = video.receive().unwrap() {
            recovered.push(f.pts());
        }
        let mut oracle = BridgeVideoDecoder::new(&info).unwrap();
        let mut want = Vec::new();
        for p in &packets {
            oracle.send(p).unwrap();
            while let Some(f) = oracle.receive().unwrap() {
                if f.pts > last {
                    want.push(f.pts);
                }
            }
        }
        oracle.finish().unwrap();
        while let Some(f) = oracle.receive().unwrap() {
            if f.pts > last {
                want.push(f.pts);
            }
        }
        assert!(!want.is_empty());
        assert_eq!(recovered, want);
        assert_eq!(already.len() + recovered.len(), 48);
    }
}

#[cfg(test)]
#[path = "playback_video_oracle.rs"]
mod oracle;
