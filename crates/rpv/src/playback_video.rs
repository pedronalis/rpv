//! Native video first, with a bounded GOP replay when a later format needs software.
use super::*;
use rpv_bridge::BridgeVideoDecoder;
const REPLAY_LIMIT: usize = 64 * 1024 * 1024;
enum Decoder {
    Cpu(BridgeVideoDecoder),
    Gpu(Box<VkDecoder>),
}
pub(super) struct Video {
    inner: Decoder,
    info: StreamInfo,
    replay: VecDeque<Packet>,
    replay_bytes: usize,
    last_pts: Option<i64>,
    discard_through: Option<i64>,
    buffered: VecDeque<Frame>,
    waiting_keyframe: bool,
}
impl Video {
    pub fn new(info: &StreamInfo, ctx: Option<&Arc<DeviceContext>>) -> Result<Self> {
        let inner = match ctx.map(|ctx| VkDecoder::new(ctx, info)) {
            Some(Ok(gpu)) => {
                eprintln!("rpv: video decoder=Vulkan");
                Decoder::Gpu(Box::new(gpu))
            }
            Some(Err(Error::Unsupported(reason))) => {
                eprintln!("rpv: video decoder=software ({reason})");
                Decoder::Cpu(BridgeVideoDecoder::new(info)?)
            }
            Some(Err(e)) => return Err(e),
            None => Decoder::Cpu(BridgeVideoDecoder::new(info)?),
        };
        Ok(Self {
            inner,
            info: info.clone(),
            replay: VecDeque::new(),
            replay_bytes: 0,
            last_pts: None,
            discard_through: None,
            buffered: VecDeque::new(),
            waiting_keyframe: false,
        })
    }
    fn fallback(&mut self) -> Result<()> {
        let mut cpu = BridgeVideoDecoder::new(&self.info)?;
        self.waiting_keyframe = self.replay.is_empty();
        for p in &self.replay {
            cpu.send(p)?;
            while let Some(f) = cpu.receive()? {
                if self.last_pts.is_none_or(|last| f.pts > last) {
                    self.buffered.push_back(Frame::Cpu(f));
                }
            }
        }
        self.inner = Decoder::Cpu(cpu);
        self.discard_through = self.last_pts;
        self.replay.clear();
        self.replay_bytes = 0;
        eprintln!("rpv: video decoder=software (stream changed)");
        Ok(())
    }
    fn remember(&mut self, p: &Packet) {
        if p.keyframe {
            self.replay.clear();
            self.replay_bytes = 0;
        }
        if self.replay_bytes.saturating_add(p.data.len()) <= REPLAY_LIMIT {
            self.replay_bytes += p.data.len();
            self.replay.push_back(p.clone());
        } else {
            self.replay.clear();
            self.replay_bytes = usize::MAX;
        }
    }
    pub fn send(&mut self, p: &Packet) -> Result<()> {
        if self.waiting_keyframe {
            if !p.keyframe {
                return Ok(());
            }
            self.waiting_keyframe = false;
        }
        if matches!(self.inner, Decoder::Gpu(_)) {
            self.remember(p);
        }
        match &mut self.inner {
            Decoder::Cpu(d) => d.send(p),
            Decoder::Gpu(d) => match d.send(p) {
                Err(Error::Unsupported(_)) => self.fallback(),
                result => result,
            },
        }
    }
    pub fn receive(&mut self) -> Result<Option<Frame>> {
        loop {
            let f = if let Some(f) = self.buffered.pop_front() {
                Some(f)
            } else {
                match &mut self.inner {
                    Decoder::Cpu(d) => d.receive()?.map(Frame::Cpu),
                    Decoder::Gpu(d) => d.receive()?.map(Frame::Gpu),
                }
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
        match &mut self.inner {
            Decoder::Cpu(d) => d.finish(),
            Decoder::Gpu(d) => match d.finish() {
                Err(Error::Unsupported(_)) => {
                    self.fallback()?;
                    self.finish()
                }
                result => result,
            },
        }
    }
    pub fn flush(&mut self) {
        self.replay.clear();
        self.buffered.clear();
        self.waiting_keyframe = false;
        self.replay_bytes = 0;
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
