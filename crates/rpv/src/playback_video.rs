//! Native video first, with a bounded GOP replay when a later format needs software.
use super::*;
#[path = "playback_video_cpu.rs"]
mod cpu;
use cpu::Software;
#[cfg(all(test, any(feature = "ffmpeg", not(windows))))]
use rpv_bridge::BridgeVideoDecoder;
const REPLAY_LIMIT: usize = 64 * 1024 * 1024;

/// The picture of the video stream at `at` seconds, or the last one before the file ends,
/// decoded in software from the keyframe before it. `None` when there is no video the
/// software decoders take.
pub(super) fn picture_at(path: &Path, at: f64) -> Option<VideoFrame> {
    let source = crate::playback_source::open(path).ok()?;
    let mut demux = crate::playback_source::rebase(source.demux);
    let info = demux
        .streams()
        .iter()
        .find(|s| s.kind == StreamKind::Video && demux.attached_picture(s.index).is_none())?
        .clone();
    let mut decoder = Software::new(&info).ok()?;
    decoder.set_seeking(true);
    if at > 0.25 && info.time_base.num > 0 && info.time_base.den > 0 {
        let target_ticks =
            ((at - 1e-3) * info.time_base.den as f64 / info.time_base.num as f64).floor() as i64;
        decoder.set_seek_target(Some(target_ticks));
    }
    let shape = demux.display_shape(info.index);
    let shaped = |mut f: VideoFrame| {
        f.set_display_shape(shape);
        f
    };
    demux
        .seek(Duration::from_secs_f64(at.max(0.0)), SeekMode::Keyframe)
        .ok()?;
    first_picture_at(demux.as_mut(), &mut decoder, &info, at, || true).map(shaped)
}

/// Look at the selected video without touching the playing decoder or its audio queue.
pub(super) fn startup_picture(
    path: &Path,
    stream: u32,
    cleanup_codec: Option<rpv_core::video_metadata::CleanupCodec>,
    still_current: impl Fn() -> bool,
) -> Option<Frame> {
    // A long audio-only introduction must be allowed to start while the real decoder catches up.
    let deadline = Instant::now() + Duration::from_millis(250);
    let keep_reading = || still_current() && Instant::now() < deadline;
    if !keep_reading() {
        return None;
    }
    let source = crate::playback_source::open(path).ok()?;
    if !keep_reading() {
        return None;
    }
    let mut demux = crate::playback_source::rebase(source.demux);
    let info = demux
        .streams()
        .iter()
        .find(|s| s.index == stream && s.kind == StreamKind::Video)?
        .clone();
    if !keep_reading() {
        return None;
    }
    let mut decoder = Software::new(&info).ok()?;
    decoder.set_seeking(true);
    let picture = first_picture_at(
        demux.as_mut(),
        &mut decoder,
        &info,
        f64::NEG_INFINITY,
        keep_reading,
    )?;
    let mut picture = Frame::Cpu(picture);
    picture.set_cleanup_codec(cleanup_codec);
    picture.set_container_metadata(demux.video_metadata(stream));
    picture.set_display_shape(demux.display_shape(stream));
    picture.set_rotation(demux.rotation_degrees(stream));
    Some(picture)
}

fn first_picture_at(
    demux: &mut dyn Demuxer,
    decoder: &mut Software,
    info: &StreamInfo,
    at: f64,
    keep_reading: impl Fn() -> bool,
) -> Option<VideoFrame> {
    let mut last = None;
    // A GOP of ten seconds at 60 fps, with room for the other streams' packets.
    for _ in 0..20_000 {
        if !keep_reading() {
            break;
        }
        let packet = match demux.read_packet() {
            Ok(Some(p)) => p,
            _ => {
                let _ = decoder.finish();
                while let Ok(Some(f)) = decoder.receive() {
                    last = Some(f);
                }
                return last;
            }
        };
        if packet.stream != info.index || decoder.send(&packet).is_err() {
            continue;
        }
        while let Ok(Some(f)) = decoder.receive() {
            let reached = seconds(f.pts, info.time_base) >= at;
            last = Some(f);
            if reached {
                return last;
            }
        }
    }
    last
}
enum Decoder {
    Pending,
    Cpu(Software),
    Gpu(Box<VkDecoder>),
}
pub(super) struct Video {
    inner: Decoder,
    info: StreamInfo,
    replay: VecDeque<Packet>,
    replay_bytes: usize,
    /// Packets in `replay` without a timestamp.
    replay_untimed: usize,
    /// Packets at the front of `replay` from before its latest keyframe,
    /// kept until a picture at or after that keyframe comes out: a decoder
    /// can refuse the keyframe late, with earlier pictures still pending.
    replay_previous: usize,
    /// Timestamp of that keyframe.
    key_pts: Option<i64>,
    /// `replay` starts where the decoder had no pending output and
    /// `produced` counts every frame it produced since, so a replay can skip
    /// the frames already taken by count when timestamps are missing.
    whole: bool,
    produced: usize,
    /// A packet without timestamp arrived since the decoder was last idle.
    untimed_seen: bool,
    /// Recovery already restarted the decoder at the latest keyframe.
    restarted: bool,
    last_pts: Option<i64>,
    discard_through: Option<i64>,
    seek_discard_before: Option<f64>,
    /// A seek is on its way (`set_seeking`); a replacement decoder takes it over.
    seeking: bool,
    av1_probe: Option<rpv_av1sw::SeekProbe>,
    /// Packets handed to the decoder and packets skipped by the seek discard, since last taken.
    packet_counts: (usize, usize),
    buffered: VecDeque<Frame>,
    waiting_keyframe: bool,
    /// Packets re-sent by recovery restarts.
    #[cfg(test)]
    restart_packets: usize,
}
fn frame_bytes(f: &Frame) -> usize {
    match f {
        Frame::Cpu(f) => f.planes.iter().map(|p| p.data.len()).sum(),
        Frame::Gpu(_) => 0,
    }
}
/// What a replay into a software decoder gave.
struct Replayed {
    result: Result<()>,
    kept: VecDeque<Frame>,
    produced: usize,
    /// Frames from the first one at or after the marked keyframe on.
    since_key: Option<usize>,
}
/// Sends `packets` and keeps the frames `keep(frame, index from 1)` accepts,
/// within the output bounds shared with `held` frames.
fn replay_into<'a>(
    cpu: &mut Software,
    packets: impl IntoIterator<Item = &'a Packet>,
    held: &VecDeque<Frame>,
    key_pts: Option<i64>,
    mut keep: impl FnMut(&VideoFrame, usize) -> bool,
) -> Replayed {
    let mut bytes: usize = held.iter().map(frame_bytes).sum();
    let mut out = Replayed {
        result: Ok(()),
        kept: VecDeque::new(),
        produced: 0,
        since_key: None,
    };
    out.result = (|| {
        for p in packets {
            cpu.send(p)?;
            while let Some(f) = cpu.receive()? {
                out.produced += 1;
                if let Some(n) = &mut out.since_key {
                    *n += 1;
                } else if key_pts.is_some_and(|k| f.pts >= k) {
                    out.since_key = Some(1);
                }
                if keep(&f, out.produced) {
                    let f = Frame::Cpu(f);
                    bytes = bytes.saturating_add(frame_bytes(&f));
                    if bytes > 128 << 20 || held.len() + out.kept.len() >= 64 {
                        return Err(Error::Invalid("video replay output limit".into()));
                    }
                    out.kept.push_back(f);
                }
            }
        }
        Ok(())
    })();
    out
}
/// Takes the pictures a finished decoder still holds, after `last_pts` and
/// what `buffered` holds, and before `before` when given.
fn drain_finished(
    d: &mut Software,
    buffered: &mut VecDeque<Frame>,
    last_pts: Option<i64>,
    untimed: bool,
    before: Option<i64>,
) {
    let mut bytes: usize = buffered.iter().map(frame_bytes).sum();
    for _ in 0..=64 {
        let Ok(Some(frame)) = d.receive() else {
            break;
        };
        let taken = buffered.back().map(Frame::pts).or(last_pts);
        if !untimed && taken.is_some_and(|last| frame.pts <= last)
            || before.is_some_and(|key| frame.pts >= key)
        {
            continue;
        }
        let frame = Frame::Cpu(frame);
        let size = frame_bytes(&frame);
        if buffered.len() >= 64 || size > (128usize << 20).saturating_sub(bytes) {
            break;
        }
        bytes += size;
        buffered.push_back(frame);
    }
}
/// `main` has glibc map every block of 1 MB or more on its own, so a freed picture leaves memory.
/// Above 1080p in software, zeroing those pages again for each picture costs more than the memory is
/// worth, and they stay in the heap.
fn map_pictures(inner: &Decoder, info: &StreamInfo) {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    {
        let large = u64::from(info.width) * u64::from(info.height) > 1920 * 1088;
        let keep = large && matches!(inner, Decoder::Cpu(_));
        let threshold = if keep { 32 << 20 } else { 1 << 20 };
        // SAFETY: mallopt takes plain integers and locks the heap it changes.
        unsafe { libc::mallopt(libc::M_MMAP_THRESHOLD, threshold) };
    }
    #[cfg(not(all(target_os = "linux", target_env = "gnu")))]
    let _ = (inner, info);
}
impl Video {
    pub fn backend(&self) -> &'static str {
        match self.inner {
            Decoder::Pending => "native",
            Decoder::Gpu(_) => "vulkan",
            Decoder::Cpu(ref d) if d.is_native() => "native",
            Decoder::Cpu(_) => "ffmpeg",
        }
    }
    #[cfg(test)]
    pub fn is_deferred(&self) -> bool {
        matches!(self.inner, Decoder::Pending)
    }
    pub fn new_deferred(info: &StreamInfo) -> Result<Self> {
        if !Software::supports_deferred(info)? {
            return Self::new(info, None);
        }
        Ok(Self::from_parts(Decoder::Pending, info))
    }
    fn from_parts(inner: Decoder, info: &StreamInfo) -> Self {
        Self {
            inner,
            info: info.clone(),
            replay: VecDeque::new(),
            replay_bytes: 0,
            replay_untimed: 0,
            replay_previous: 0,
            key_pts: None,
            whole: true,
            produced: 0,
            untimed_seen: false,
            restarted: false,
            #[cfg(test)]
            restart_packets: 0,
            last_pts: None,
            discard_through: None,
            seek_discard_before: None,
            seeking: false,
            av1_probe: (info.codec == Codec::Av1)
                .then(|| rpv_av1sw::SeekProbe::new(&info.extradata)),
            packet_counts: (0, 0),
            buffered: VecDeque::new(),
            waiting_keyframe: false,
        }
    }
    fn ensure_cpu(&mut self) -> Result<()> {
        if !matches!(self.inner, Decoder::Pending) {
            return Ok(());
        }
        let mut cpu = Software::new(&self.info)?;
        if self.seeking {
            cpu.set_seeking(true);
        }
        self.inner = Decoder::Cpu(cpu);
        map_pictures(&self.inner, &self.info);
        Ok(())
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
        map_pictures(&inner, info);
        let video = Self::from_parts(inner, info);
        eprintln!("rpv: video backend={}", video.backend());
        Ok(video)
    }
    /// Continues after the current decoder refused the stream for `reason`.
    fn fallback(&mut self, reason: &str) -> Result<()> {
        let bridge = |info: &StreamInfo, reason: &str| {
            Software::bridge(info).map_err(|error| crate::ffmpeg::because(error, reason))
        };
        let mut cpu = match self.inner {
            Decoder::Gpu(_) | Decoder::Pending => Software::new(&self.info)?,
            Decoder::Cpu(_) => bridge(&self.info, reason)?,
        };
        cpu.set_seeking(self.seeking);
        let timed = !self.replay.is_empty() && self.replay_untimed == 0;
        let by_count = !timed && self.whole && !self.replay.is_empty();
        if !timed && !by_count {
            // Neither timestamps nor a complete history tell which pictures
            // were already taken: continue from the next keyframe.
            self.clear_replay(false);
        }
        let cutoff = self.buffered.back().map(Frame::pts).or(self.last_pts);
        let skip = self.produced;
        loop {
            let mut replayed = replay_into(
                &mut cpu,
                &self.replay,
                &self.buffered,
                self.key_pts,
                |f, n| {
                    if by_count {
                        n > skip
                    } else {
                        cutoff.is_none_or(|last| f.pts > last)
                    }
                },
            );
            match replayed.result {
                Err(Error::Unsupported(why)) if cpu.is_native() => {
                    cpu = bridge(&self.info, &why)?;
                    cpu.set_seeking(self.seeking);
                    continue;
                }
                Err(Error::Invalid(_)) => {
                    cpu.flush();
                    replayed.kept.clear();
                    self.waiting_keyframe = true;
                }
                Err(e) => return Err(e),
                Ok(()) => self.waiting_keyframe = self.replay.is_empty(),
            }
            self.buffered.append(&mut replayed.kept);
            let native = cpu.is_native();
            self.inner = Decoder::Cpu(cpu);
            map_pictures(&self.inner, &self.info);
            self.discard_through = if self.untimed_seen {
                None
            } else {
                self.buffered.back().map(Frame::pts).or(self.last_pts)
            };
            if native && !self.waiting_keyframe {
                // The new decoder started on `replay`: a later refusal
                // replays the same packets into the bridge.
                self.whole = true;
                self.produced = replayed.produced;
                if let Some(n) = replayed.since_key {
                    self.forget_previous(true);
                    self.produced = n;
                }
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
    fn replay_packet_limit(&self) -> Option<usize> {
        if cfg!(feature = "ffmpeg") || matches!(&self.inner, Decoder::Gpu(_)) {
            Some(16384)
        } else if let Decoder::Cpu(d) = &self.inner
            && d.is_native()
            && d.error_delay() > 0
        {
            Some(d.error_delay() + 1)
        } else {
            None
        }
    }
    /// Restarts a native decoder after a corrupt picture. Returns whether it
    /// resumed at the latest remembered keyframe instead of waiting for the
    /// next one (frame threads report a picture's failure a few packets
    /// late, after that keyframe was already accepted).
    fn recover_native(&mut self) -> bool {
        let Decoder::Cpu(d) = &mut self.inner else {
            return false;
        };
        if !d.is_native() {
            return false;
        }
        // Restart only at a keyframe sent after the damaged packet could have
        // been: within the decoder's error delay (one restart per keyframe;
        // timestamps tell which pictures of the restarted GOP were taken).
        let window = self.replay.len().saturating_sub(d.error_delay());
        let key = (!self.restarted && !self.untimed_seen)
            .then(|| self.replay.iter().rposition(|p| p.keyframe))
            .flatten()
            .filter(|&key| key >= window);
        // Publish complete pending pictures before discarding damaged
        // references. Finishing flushes the reorder buffer, so pictures of the
        // GOP to restart may come out early, ahead of earlier ones: the
        // restart produces those instead.
        let _ = d.finish();
        let restart_pts = key.and_then(|key| self.replay[key].pts);
        drain_finished(
            d,
            &mut self.buffered,
            self.last_pts,
            self.untimed_seen,
            restart_pts,
        );
        d.flush();
        if let Some(key) = key {
            #[cfg(test)]
            {
                self.restart_packets += self.replay.len() - key;
            }
            for p in self.replay.drain(..key) {
                self.replay_bytes -= p.data.len() + std::mem::size_of::<Packet>();
            }
            self.replay_previous = 0;
            self.key_pts = None;
            let cutoff = self.buffered.back().map(Frame::pts).or(self.last_pts);
            let Decoder::Cpu(d) = &mut self.inner else {
                unreachable!()
            };
            let mut replayed = replay_into(d, &self.replay, &self.buffered, None, |f, _| {
                cutoff.is_none_or(|last| f.pts > last)
            });
            self.buffered.append(&mut replayed.kept);
            if replayed.result.is_ok() {
                self.discard_through = self.buffered.back().map(Frame::pts).or(self.last_pts);
                self.whole = true;
                self.produced = replayed.produced;
                self.restarted = true;
                self.waiting_keyframe = false;
                return true;
            }
            // The damage was at or after the keyframe: keep what decoded before it.
            let _ = d.finish();
            drain_finished(
                d,
                &mut self.buffered,
                self.last_pts,
                self.untimed_seen,
                None,
            );
            d.flush();
        }
        self.waiting_keyframe = true;
        self.clear_replay(true);
        false
    }
    /// Empties the replay; `idle` when the decoder has no pending output, so
    /// the next packets form a complete history again.
    fn clear_replay(&mut self, idle: bool) {
        self.replay.clear();
        self.replay_bytes = 0;
        self.replay_untimed = 0;
        self.replay_previous = 0;
        self.key_pts = None;
        self.produced = 0;
        self.whole = idle;
        if idle {
            self.untimed_seen = false;
        }
    }
    fn remember(&mut self, p: &Packet, max_packets: usize) {
        if p.keyframe {
            self.restarted = false;
            if self.replay_bytes == usize::MAX {
                self.clear_replay(false);
            }
            // An earlier keyframe whose picture has not come out yet keeps
            // its mark: pictures before it may still be pending. One without
            // a timestamp is never recognised, so the next keyframe replaces it.
            if self.key_pts.is_none() {
                self.forget_previous(false);
            }
            // A complete history keeps growing past keyframes without one.
            if self.replay_previous == 0
                && !self.replay.is_empty()
                && (p.pts.is_some() || !self.whole)
            {
                self.replay_previous = self.replay.len();
                self.key_pts = p.pts;
            }
        }
        self.untimed_seen |= p.pts.is_none();
        let size = p.data.len() + std::mem::size_of::<Packet>();
        if max_packets < 16384 {
            while self.replay.len() >= max_packets
                && let Some(old) = self.replay.pop_front()
            {
                self.replay_bytes -= old.data.len() + std::mem::size_of::<Packet>();
                self.replay_untimed -= usize::from(old.pts.is_none());
                if self.replay_previous > 0 {
                    self.replay_previous -= 1;
                    if self.replay_previous == 0 {
                        self.key_pts = None;
                    }
                }
                self.whole = false;
            }
        }
        let fits = |v: &Self| {
            v.replay.len() < max_packets && v.replay_bytes.saturating_add(size) <= REPLAY_LIMIT
        };
        if !fits(self) && self.replay_previous > 0 {
            self.forget_previous(false);
        }
        if fits(self) {
            self.replay_bytes += size;
            self.replay_untimed += usize::from(p.pts.is_none());
            self.replay.push_back(p.clone());
        } else {
            self.clear_replay(false);
            self.replay_bytes = usize::MAX;
        }
    }
    /// Drops the packets from before the latest keyframe: `reached` when a
    /// frame at or after it just came out, so every earlier picture did too
    /// and the count restarts at that frame.
    fn forget_previous(&mut self, reached: bool) {
        for p in self.replay.drain(..self.replay_previous) {
            self.replay_bytes -= p.data.len() + std::mem::size_of::<Packet>();
            self.replay_untimed -= usize::from(p.pts.is_none());
        }
        if reached {
            self.produced = 1;
        } else if self.replay_previous > 0 {
            self.whole = false;
        }
        self.replay_previous = 0;
        self.key_pts = None;
    }
    pub(super) fn set_seek_discard_before(&mut self, cutoff: Option<f64>) {
        self.seek_discard_before = cutoff;
    }
    /// The time (seconds) an exact seek lands on: a software decoder may then skip outputting
    /// the frames before it that a later frame at or before it replaces. 1 ms of margin keeps
    /// the frame the seek shows on the safe side of the rounding.
    pub(super) fn set_seek_target(&mut self, target: Option<f64>) {
        if target.is_some() && matches!(self.inner, Decoder::Pending) {
            let _ = self.ensure_cpu();
        }
        if let Decoder::Cpu(d) = &mut self.inner {
            if target.is_some() {
                // Skipped frames leave `produced` short: a replay may no longer pick up by
                // count, only by timestamp or at the next keyframe.
                self.whole = false;
            }
            let tb = self.info.time_base;
            d.set_seek_target(
                target
                    .filter(|_| tb.num > 0 && tb.den > 0)
                    .map(|time| ((time - 1e-3) * tb.den as f64 / tb.num as f64).floor() as i64),
            );
        }
    }
    /// Decoders that can spend more threads on a seek's way to its target do so until it ends.
    pub(super) fn set_seeking(&mut self, seeking: bool) {
        self.seeking = seeking;
        if let Decoder::Cpu(d) = &mut self.inner {
            d.set_seeking(seeking);
        }
    }
    /// (delivered, discarded) since the last call.
    pub(super) fn take_packet_counts(&mut self) -> (usize, usize) {
        std::mem::take(&mut self.packet_counts)
    }
    pub fn send(&mut self, p: &Packet) -> Result<()> {
        if self.waiting_keyframe {
            if !p.keyframe {
                return Ok(());
            }
            self.waiting_keyframe = false;
        }
        if let Some(probe) = self.av1_probe.as_mut() {
            probe.observe(&p.data);
        }
        if let Some(cutoff) = self.seek_discard_before
            && p.pts
                .is_some_and(|pts| seconds(pts, self.info.time_base) < cutoff)
            && is_disposable_packet_with_probe(&self.info, p, self.av1_probe.as_ref())
        {
            self.packet_counts.1 += 1;
            return Ok(());
        }
        self.ensure_cpu()?;
        self.packet_counts.0 += 1;
        if let Some(limit) = self.replay_packet_limit() {
            self.remember(p, limit);
        }
        let result = match &mut self.inner {
            Decoder::Pending => unreachable!(),
            Decoder::Cpu(d) => d.send(p),
            Decoder::Gpu(d) => d.send(p),
        };
        match result {
            Err(Error::Unsupported(reason)) if self.can_fallback() => self.fallback(&reason),
            Err(e @ Error::Invalid(_)) => {
                self.recover_native();
                Err(e)
            }
            other => other,
        }
    }
    // Deferred packets can outlive the demuxer's current stream metadata.
    pub(super) fn is_theora(&self) -> bool {
        self.info.codec == Codec::Theora
    }

    pub(super) fn cleanup_codec(&self) -> Option<rpv_core::video_metadata::CleanupCodec> {
        use rpv_core::video_metadata::CleanupCodec;
        match self.info.codec {
            Codec::H264 => Some(CleanupCodec::H264),
            Codec::Hevc => Some(CleanupCodec::Hevc),
            Codec::Vp9 => Some(CleanupCodec::Vp9),
            Codec::Av1 => Some(CleanupCodec::Av1),
            Codec::Mpeg2 | Codec::Mpeg1 => Some(CleanupCodec::Mpeg2),
            Codec::Mpeg4Asp => Some(CleanupCodec::Mpeg4),
            Codec::Other(ref name)
                if matches!(
                    name.as_str(),
                    "h263" | "flv1" | "msmpeg4v1" | "msmpeg4v2" | "msmpeg4v3" | "mpeg4"
                ) =>
            {
                Some(CleanupCodec::Mpeg4)
            }
            _ => None,
        }
    }

    pub fn receive(&mut self) -> Result<Option<Frame>> {
        loop {
            let f = if let Some(f) = self.buffered.pop_front() {
                Some(f)
            } else {
                let result = match &mut self.inner {
                    Decoder::Pending => return Ok(None),
                    Decoder::Cpu(d) => d.receive().map(|f| f.map(Frame::Cpu)),
                    Decoder::Gpu(d) => d.receive().map(|f| f.map(Frame::Gpu)),
                };
                let f = match result {
                    Err(Error::Unsupported(reason)) if self.can_fallback() => {
                        self.fallback(&reason)?;
                        continue;
                    }
                    Err(e @ Error::Invalid(_)) => {
                        self.recover_native();
                        return Err(e);
                    }
                    other => other?,
                };
                if let Some(f) = &f {
                    self.produced += 1;
                    if self.key_pts.is_some_and(|k| f.pts() >= k) {
                        self.forget_previous(true);
                    }
                    // Pictures a replaced or restarted decoder repeats.
                    if self.discard_through.is_some_and(|p| f.pts() <= p) {
                        continue;
                    }
                    self.discard_through = None;
                }
                f
            };
            if let Some(f) = &f {
                self.last_pts = Some(f.pts());
            }
            return Ok(f);
        }
    }
    pub fn finish(&mut self) -> Result<()> {
        let result = match &mut self.inner {
            Decoder::Pending => return Ok(()),
            Decoder::Cpu(d) => d.finish(),
            Decoder::Gpu(d) => d.finish(),
        };
        match result {
            Err(Error::Unsupported(reason)) if self.can_fallback() => {
                self.fallback(&reason)?;
                self.finish()
            }
            Err(e @ Error::Invalid(_)) => {
                if self.recover_native() {
                    // The restarted decoder must still reach EOF.
                    self.finish()?;
                }
                Err(e)
            }
            other => other,
        }
    }
    pub fn flush(&mut self) {
        self.clear_replay(true);
        self.restarted = false;
        self.buffered.clear();
        self.waiting_keyframe = false;
        self.last_pts = None;
        self.discard_through = None;
        self.seek_discard_before = None;
        self.set_seek_target(None);
        match &mut self.inner {
            Decoder::Pending => {}
            Decoder::Cpu(d) => d.flush(),
            Decoder::Gpu(d) => d.flush(),
        }
    }
}
// Both replay into the bridge.
#[cfg(all(test, feature = "ffmpeg"))]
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
        video.remember(&oversized, 16384);
        let mut empty = packets[1].clone();
        empty.data.clear();
        video.remember(&empty, 16384);
        video.fallback("test").unwrap();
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
        video.fallback("test").unwrap();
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

fn nal_prefix_size(info: &StreamInfo) -> Option<usize> {
    match info.codec {
        Codec::H264 if info.extradata.first() == Some(&1) && info.extradata.len() >= 5 => {
            Some((info.extradata[4] & 3) as usize + 1)
        }
        Codec::Hevc if info.extradata.first() == Some(&1) && info.extradata.len() >= 22 => {
            Some((info.extradata[21] & 3) as usize + 1)
        }
        _ => None,
    }
}

fn check_disposable_nal(codec: &Codec, nal: &[u8], saw_vcl: &mut bool) -> bool {
    match codec {
        Codec::Hevc => {
            if nal.len() < 2 || (nal[0] & 0x80) != 0 {
                return false;
            }
            let ty = (nal[0] >> 1) & 0x3F;
            match ty {
                0 | 2 | 4 | 6 | 8 => {
                    *saw_vcl = true;
                    true
                }
                35 | 38 | 39 | 40 => true,
                _ => false,
            }
        }
        Codec::H264 => {
            if nal.is_empty() || (nal[0] & 0x80) != 0 {
                return false;
            }
            let nri = (nal[0] >> 5) & 3;
            let ty = nal[0] & 0x1F;
            match (nri, ty) {
                (0, 1) => {
                    *saw_vcl = true;
                    true
                }
                (_, 6 | 9 | 12) => true,
                _ => false,
            }
        }
        _ => false,
    }
}

fn find_annexb_start(data: &[u8], from: usize) -> Option<(usize, usize)> {
    let mut i = from;
    while i + 2 < data.len() {
        if i + 3 < data.len() && data[i..i + 4] == [0, 0, 0, 1] {
            return Some((i, 4));
        }
        if data[i..i + 3] == [0, 0, 1] {
            return Some((i, 3));
        }
        i += 1;
    }
    None
}

/// Returns `true` only when `p` is guaranteed to be a non-reference packet whose skipping cannot
/// affect any later reference picture or parameter set in the GOP.
#[cfg(test)]
fn is_disposable_packet(info: &StreamInfo, p: &Packet) -> bool {
    let probe = (info.codec == Codec::Av1).then(|| rpv_av1sw::SeekProbe::new(&info.extradata));
    is_disposable_packet_with_probe(info, p, probe.as_ref())
}

fn is_disposable_packet_with_probe(
    info: &StreamInfo,
    p: &Packet,
    av1_probe: Option<&rpv_av1sw::SeekProbe>,
) -> bool {
    if p.keyframe || p.data.is_empty() {
        return false;
    }
    match info.codec {
        Codec::Vp9 => return rpv_vp9sw::is_disposable_packet(&p.data),
        Codec::Av1 => return av1_probe.is_some_and(|probe| probe.is_disposable(&p.data)),
        Codec::Hevc | Codec::H264 => {}
        _ => return false,
    }
    let mut saw_vcl = false;
    if let Some(len_size) = nal_prefix_size(info) {
        let mut pos = 0usize;
        while pos < p.data.len() {
            if pos + len_size > p.data.len() {
                return false;
            }
            let mut n = 0usize;
            for &b in &p.data[pos..pos + len_size] {
                n = (n << 8) | usize::from(b);
            }
            pos += len_size;
            if n == 0 || pos + n > p.data.len() {
                return false;
            }
            if !check_disposable_nal(&info.codec, &p.data[pos..pos + n], &mut saw_vcl) {
                return false;
            }
            pos += n;
        }
        return saw_vcl;
    }
    let Some((first_at, first_sc)) = find_annexb_start(&p.data, 0) else {
        return false;
    };
    if p.data[..first_at].iter().any(|&b| b != 0) {
        return false;
    }
    let mut cursor = first_at + first_sc;
    loop {
        if let Some((next_at, next_sc)) = find_annexb_start(&p.data, cursor) {
            if !check_disposable_nal(&info.codec, &p.data[cursor..next_at], &mut saw_vcl) {
                return false;
            }
            cursor = next_at + next_sc;
        } else {
            if !check_disposable_nal(&info.codec, &p.data[cursor..], &mut saw_vcl) {
                return false;
            }
            return saw_vcl;
        }
    }
}

#[cfg(test)]
mod seek_skip_tests {
    use super::*;

    fn stream(codec: Codec, extradata: Vec<u8>) -> StreamInfo {
        StreamInfo {
            index: 0,
            kind: StreamKind::Video,
            codec,
            time_base: Rational { num: 1, den: 1000 },
            language: None,
            title: None,
            default: false,
            forced: false,
            extradata,
            width: 1920,
            height: 1080,
            sample_rate: 0,
            channels: 0,
        }
    }

    fn pkt(data: Vec<u8>, keyframe: bool) -> Packet {
        Packet {
            stream: 0,
            pts: Some(100),
            dts: Some(100),
            duration: Some(41),
            keyframe,
            data,
        }
    }

    fn len4_pack(nals: &[&[u8]]) -> Vec<u8> {
        let mut out = Vec::new();
        for nal in nals {
            out.extend_from_slice(&(nal.len() as u32).to_be_bytes());
            out.extend_from_slice(nal);
        }
        out
    }

    #[test]
    fn hvcc_and_annexb_disposable_nals_are_classified_strictly() {
        let mut hvcc_extra = vec![0u8; 23];
        hvcc_extra[0] = 1;
        hvcc_extra[21] = 3; // 4-byte length prefix
        let hevc = stream(Codec::Hevc, hvcc_extra);
        // TRAIL_N (type 0 => byte0 = 0x00) + AUD (type 35 => 0x46) -> disposable
        let disp_b = len4_pack(&[&[0x46, 0x01, 0x50], &[0x00, 0x01, 0xAA, 0xBB]]);
        assert!(is_disposable_packet(&hevc, &pkt(disp_b.clone(), false)));
        // Keyframe flag always keeps
        assert!(!is_disposable_packet(&hevc, &pkt(disp_b, true)));
        // TRAIL_R (type 1 => byte0 = 0x02) -> reference, must keep
        let ref_p = len4_pack(&[&[0x02, 0x01, 0xAA]]);
        assert!(!is_disposable_packet(&hevc, &pkt(ref_p, false)));
        // SPS (type 33 => byte0 = 0x42) mixed with TRAIL_N -> must keep
        let sps_mix = len4_pack(&[&[0x42, 0x01, 0x01], &[0x00, 0x01, 0xAA]]);
        assert!(!is_disposable_packet(&hevc, &pkt(sps_mix, false)));
        // Truncated length prefix -> must keep
        assert!(!is_disposable_packet(
            &hevc,
            &pkt(vec![0, 0, 0, 10, 0, 1], false)
        ));

        // Annex-B HEVC
        let hevc_annexb = stream(Codec::Hevc, Vec::new());
        let annexb_disp = vec![0, 0, 0, 1, 0x0C, 0x01, 0x99]; // type 6 (RADL_N)
        assert!(is_disposable_packet(&hevc_annexb, &pkt(annexb_disp, false)));
        let annexb_sei_only = vec![0, 0, 1, 0x4E, 0x01, 0x05]; // prefix SEI without VCL
        assert!(!is_disposable_packet(
            &hevc_annexb,
            &pkt(annexb_sei_only, false)
        ));
    }

    #[test]
    fn avcc_and_annexb_h264_nals_keep_references_and_skip_non_ref_b_slices() {
        let h264_avcc = stream(Codec::H264, vec![1, 100, 0, 41, 0xFF]); // 4-byte length prefix
        let disp = len4_pack(&[&[0x09, 0x10], &[0x01, 0x9A, 0x22]]); // AUD + nri=0 slice
        assert!(is_disposable_packet(&h264_avcc, &pkt(disp, false)));
        // nri=1 slice -> reference
        let ref_slice = len4_pack(&[&[0x21, 0x9A, 0x22]]);
        assert!(!is_disposable_packet(&h264_avcc, &pkt(ref_slice, false)));
        // IDR (type 5) or SPS (type 7) -> keep
        let idr = len4_pack(&[&[0x65, 0x88]]);
        assert!(!is_disposable_packet(&h264_avcc, &pkt(idr, false)));

        let h264_annexb = stream(Codec::H264, Vec::new());
        assert!(is_disposable_packet(
            &h264_annexb,
            &pkt(vec![0, 0, 0, 1, 0x01, 0x77], false)
        ));
        assert!(!is_disposable_packet(
            &h264_annexb,
            &pkt(vec![0, 0, 1, 0x41, 0x77], false)
        ));
    }

    #[test]
    fn vp9_and_av1_disposable_packets_are_classified_conservatively() {
        let vp9 = stream(Codec::Vp9, Vec::new());
        // VP9 show_existing_frame = 1 (profile 0): safe to skip when not marked keyframe
        assert!(is_disposable_packet(&vp9, &pkt(vec![0x88], false)));
        assert!(!is_disposable_packet(&vp9, &pkt(vec![0x88], true)));
        // VP9 normal inter frame (show_existing_frame = 0): updates previous/last_frame -> keep
        assert!(!is_disposable_packet(
            &vp9,
            &pkt(vec![0x80, 0x00, 0x00], false)
        ));

        // Inspect real AV1 packets from test-data/av1.mkv: keyframes and sequence headers are
        // never disposable, and any disposable inter packets pass the strict OBU check.
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../test-data/av1.mkv");
        let mut demux = rpv_mkv::MkvDemuxer::open(&path).unwrap();
        let info = demux
            .streams()
            .iter()
            .find(|s| s.kind == StreamKind::Video)
            .unwrap()
            .clone();
        let mut probe = rpv_av1sw::SeekProbe::new(&info.extradata);
        let mut total = 0usize;
        let mut keyframes = 0usize;
        while let Some(p) = demux.read_packet().unwrap() {
            if p.stream != info.index {
                continue;
            }
            probe.observe(&p.data);
            total += 1;
            if p.keyframe {
                keyframes += 1;
                assert!(
                    !is_disposable_packet_with_probe(&info, &p, Some(&probe)),
                    "AV1 keyframe must never be disposable"
                );
            }
        }
        assert!(total > 10 && keyframes >= 1);
    }
}
