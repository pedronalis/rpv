//! Approved software decoders; the bridge remains the last backend.
use crate::ffmpeg::BridgeVideoDecoder;
use rpv_core::*;

trait Native: VideoDecoder {
    fn finish(&mut self) -> Result<()> {
        Ok(())
    }
    /// How many packets after a damaged one its error can still be
    /// reported; 0 when it fails on its own send.
    fn error_delay(&self) -> usize {
        0
    }
    /// A seek is decoding toward its target, whose pictures nobody watches being made.
    fn set_seeking(&mut self, _seeking: bool) {}
    /// The presentation time (stream time base) the seek lands on: frames before it that a
    /// later frame at or before it replaces need not be output.
    fn set_seek_target(&mut self, _target: Option<i64>) {}
}
struct Mjpeg(Option<VideoFrame>);
impl Native for Mjpeg {}
fn mark_progressive(mut f: VideoFrame) -> VideoFrame {
    if f.scan_mode() == ScanMode::Unknown {
        f.set_scan_mode(ScanMode::Progressive);
    }
    f
}
impl VideoDecoder for Mjpeg {
    fn send(&mut self, packet: &Packet) -> Result<()> {
        if !packet.data.starts_with(&[0xff, 0xd8]) {
            return Err(Error::Invalid("MJPEG packet has no JPEG header".into()));
        }
        let mut frame = rpv_still::mjpeg(&packet.data)?;
        frame.pts = packet.pts.or(packet.dts).unwrap_or_default();
        self.0 = Some(frame);
        Ok(())
    }
    fn receive(&mut self) -> Result<Option<VideoFrame>> {
        Ok(self.0.take().map(mark_progressive))
    }
    fn flush(&mut self) {
        self.0 = None
    }
}
impl Native for rpv_vp8::Decoder {}
impl Native for rpv_theora::Decoder {}
impl Native for rpv_prores::Decoder {}
impl Native for rpv_dnxhd::Decoder {}
impl Native for rpv_vp9sw::Decoder {
    fn finish(&mut self) -> Result<()> {
        self.drain()
    }
    fn error_delay(&self) -> usize {
        VP9_SEEK_THREADS + 2
    }
    fn set_seeking(&mut self, seeking: bool) {
        self.set_threads(if seeking {
            VP9_SEEK_THREADS
        } else {
            VP9_THREADS
        });
    }
    fn set_seek_target(&mut self, target: Option<i64>) {
        rpv_vp9sw::Decoder::set_seek_target(self, target);
    }
}
impl Native for rpv_av1sw::Decoder {
    fn finish(&mut self) -> Result<()> {
        self.drain()
    }
    /// Up to `threads` reconstruction jobs run concurrently before the oldest is joined;
    /// surfacing a worker error can lag by at most `threads + 1` packets.
    fn error_delay(&self) -> usize {
        AV1_SEEK_THREADS + 2
    }
    fn set_seeking(&mut self, seeking: bool) {
        self.set_threads(if seeking {
            AV1_SEEK_THREADS
        } else {
            AV1_THREADS
        });
    }
    fn set_seek_target(&mut self, target: Option<i64>) {
        rpv_av1sw::Decoder::set_seek_target(self, target);
    }
}
impl Native for rpv_h264sw::Decoder {
    /// Reports every error still pending from the frame threads at once.
    fn finish(&mut self) -> Result<()> {
        rpv_h264sw::Decoder::finish(self)
    }
    /// Picture k is decoded when packet k+1 starts it; its worker is joined
    /// at the latest when the picture `threads` later spawns (packet
    /// k+1+threads), and the failure surfaces on the next send; a seek runs
    /// the most threads.
    fn error_delay(&self) -> usize {
        H264_SEEK_THREADS + 2
    }
    fn set_seeking(&mut self, seeking: bool) {
        let threads = if seeking {
            H264_SEEK_THREADS
        } else {
            H264_THREADS
        };
        // Both counts are in range, the only failure `set_threads` has.
        let _ = self.set_threads(threads);
        rpv_h264sw::Decoder::set_seeking(self, seeking);
    }
    fn set_seek_target(&mut self, target: Option<i64>) {
        rpv_h264sw::Decoder::set_seek_target(self, target);
    }
}
impl Native for rpv_vc1::Decoder {
    fn finish(&mut self) -> Result<()> {
        self.drain()
    }
}
impl Native for rpv_mpeg2v::Decoder {
    fn finish(&mut self) -> Result<()> {
        self.drain()
    }
}
impl Native for rpv_mpeg4v::Decoder {
    fn finish(&mut self) -> Result<()> {
        self.drain()
    }
}
impl Native for rpv_mpeg4v::msmpeg4::Decoder {}

/// Feeds `rpv-hevcsw` several access units per call, so pictures that do not
/// depend on each other are reconstructed in parallel. The batch never spans
/// a keyframe (the facade's replay starts at the last one), is sized so its
/// output fits the decoder's 64 MiB queue, and a failed batch is replayed
/// packet by packet so earlier pictures survive exactly as with single sends.
struct HevcBatch {
    inner: rpv_hevcsw::Decoder,
    pending: Vec<Packet>,
    limit: usize,
    draining: bool,
    seeking: bool,
    seek_preview_pending: bool,
}
/// Most access units one batch holds.
const HEVC_BATCH: usize = 24;
/// Smaller batch ceiling while seeking so decoding finishes right after the target without
/// stalling behind 24-packet barriers.
const HEVC_SEEK_BATCH: usize = 8;
/// Decoder output queue and per-batch reconstruction budget. Fewer, larger
/// batches mean fewer barriers between frame-parallel decodes; 1080p 10-bit
/// fits 24 pictures, 4K 10-bit six.
const HEVC_BUDGET: usize = 160 << 20;
/// Output bytes one batch may produce, below the budget.
const HEVC_BATCH_BYTES: usize = 150 << 20;
impl HevcBatch {
    fn new(info: &StreamInfo) -> Result<Self> {
        // Until a picture reveals the real format, assume 4:4:4 stored in
        // 16-bit samples, the largest output per luma sample.
        let worst = (info.width as usize)
            .saturating_mul(info.height as usize)
            .saturating_mul(6);
        let mut inner = rpv_hevcsw::Decoder::with_threads(info, HEVC_THREADS)?;
        inner.set_budget(HEVC_BUDGET);
        Ok(Self {
            inner,
            pending: Vec::new(),
            limit: Self::limit_for(worst),
            draining: false,
            seeking: false,
            seek_preview_pending: false,
        })
    }
    fn effective_limit(&self) -> usize {
        if self.seeking {
            self.limit.min(HEVC_SEEK_BATCH)
        } else {
            self.limit
        }
    }
    fn limit_for(frame_bytes: usize) -> usize {
        if frame_bytes == 0 {
            return 1;
        }
        (HEVC_BATCH_BYTES / frame_bytes).clamp(1, HEVC_BATCH)
    }
    fn submit(&mut self) -> Result<()> {
        if self.pending.is_empty() {
            return Ok(());
        }
        let batch = std::mem::take(&mut self.pending);
        match self.inner.send_batch(&batch) {
            Err(Error::Invalid(_)) => {
                // Commit the access units before the damaged one; its error
                // reaches the facade, which waits for the next keyframe.
                for packet in &batch {
                    self.inner.send(packet)?;
                }
                Ok(())
            }
            other => other,
        }
    }
}
impl VideoDecoder for HevcBatch {
    fn send(&mut self, packet: &Packet) -> Result<()> {
        if packet.keyframe || self.seek_preview_pending {
            self.submit()?;
        }
        self.draining = false;
        if self.seek_preview_pending {
            // The keyframe can stay in reorder until later packets reach the decoder.
            return self.inner.send(packet);
        }
        self.pending.push(packet.clone());
        if self.pending.len() >= self.effective_limit() {
            self.submit()?;
        }
        Ok(())
    }
    fn receive(&mut self) -> Result<Option<VideoFrame>> {
        let mut frame = self.inner.receive()?;
        if frame.is_none() && self.draining {
            // EOF drain runs only once the batch output was consumed, so the
            // delayed pictures never share the output queue with it.
            self.draining = false;
            self.inner.drain()?;
            frame = self.inner.receive()?;
        }
        if let Some(frame) = &frame {
            self.seek_preview_pending = false;
            let bytes = frame.planes.iter().map(|p| p.data.len()).sum();
            self.limit = Self::limit_for(bytes);
        }
        Ok(frame)
    }
    fn flush(&mut self) {
        self.pending.clear();
        self.draining = false;
        self.seek_preview_pending = self.seeking;
        self.inner.flush();
    }
}
impl Native for HevcBatch {
    fn finish(&mut self) -> Result<()> {
        self.submit()?;
        self.draining = true;
        Ok(())
    }
    /// A batch never crosses a keyframe: the keyframe's send submits the
    /// batch before it, so a damaged one fails on the keyframe itself.
    fn error_delay(&self) -> usize {
        1
    }
    fn set_seeking(&mut self, seeking: bool) {
        self.seeking = seeking;
        self.seek_preview_pending = seeking;
        let threads = if seeking {
            HEVC_SEEK_THREADS
        } else {
            HEVC_THREADS
        };
        let _ = self.inner.set_threads(threads);
    }
    fn set_seek_target(&mut self, target: Option<i64>) {
        self.inner.set_seek_target(target);
    }
}

/// Fixed like VP9: the player must not depend on `RPV_THREADS`.
const HEVC_THREADS: usize = 4;
/// Extra threads while seeking toward a target in software HEVC; playback keeps 4.
const HEVC_SEEK_THREADS: usize = 8;
const VP9_THREADS: usize = 4;
const VP9_SEEK_THREADS: usize = 8;
const AV1_THREADS: usize = 4;
const AV1_SEEK_THREADS: usize = 8;
/// Frame threads of `rpv-h264sw`: the Hi10p real-time acceptance (77 fps on
/// a 1440x1080 episode) was measured with 4; the output equals one thread.
const H264_THREADS: usize = 4;
/// While a seek decodes toward its target: a Hi10 jump landed in 330-538 ms
/// instead of 539-687 ms with 8 (05/12), and playback keeps 4.
const H264_SEEK_THREADS: usize = 8;

enum Inner {
    Native(Box<dyn Native>),
    Bridge(BridgeVideoDecoder),
    /// FFmpeg as the tests' reference, in builds with or without the `ffmpeg` feature.
    #[cfg(all(test, not(windows)))]
    Oracle(rpv_bridge::BridgeVideoDecoder),
}
pub(super) struct Software {
    inner: Inner,
    initialization: Option<Packet>,
    needs_initialization: bool,
    progressive: bool,
}
impl Software {
    /// Checks whether a heavy native codec can initialize without allocating worker thread pools
    /// yet. Returns `Ok(false)` when native initialization refused `info` and needs `Software::new`.
    pub fn supports_deferred(info: &StreamInfo) -> Result<bool> {
        let supported = match &info.codec {
            Codec::Vp9 => true,
            Codec::H264 => match rpv_h264sw::Decoder::new(info) {
                Ok(_) => true,
                Err(Error::Unsupported(_)) => false,
                Err(e) => return Err(e),
            },
            Codec::Hevc => match rpv_hevcsw::Decoder::with_threads(info, 1) {
                Ok(_) => true,
                Err(Error::Unsupported(_)) => false,
                Err(e) => return Err(e),
            },
            Codec::Av1 => match rpv_av1sw::Decoder::new(info) {
                Ok(_) => true,
                Err(Error::Unsupported(_)) => false,
                Err(e) => return Err(e),
            },
            _ => false,
        };
        Ok(supported)
    }
    pub fn new(info: &StreamInfo) -> Result<Self> {
        let progressive = matches!(
            &info.codec,
            Codec::Vp8 | Codec::Theora | Codec::Av1 | Codec::Vp9
        ) || matches!(&info.codec, Codec::Other(codec) if codec == "mjpeg");
        let decoder: Box<dyn Native> = match &info.codec {
            Codec::Other(codec) if codec == "mjpeg" => Box::new(Mjpeg(None)),
            Codec::Vp8 => Box::new(rpv_vp8::Decoder::new()),
            Codec::Mpeg1 | Codec::Mpeg2 => {
                Box::new(rpv_mpeg2v::Decoder::with_time_base(info.time_base))
            }
            Codec::Mpeg4Asp => Box::new(rpv_mpeg4v::Decoder::new()),
            Codec::Theora => match rpv_theora::Decoder::new(&info.extradata) {
                Ok(d) => Box::new(d),
                Err(Error::Unsupported(reason)) => return Self::refused(info, &reason),
                Err(e) => return Err(e),
            },
            Codec::Vc1 => match rpv_vc1::Decoder::new(info) {
                Ok(d) => Box::new(d),
                Err(Error::Unsupported(reason)) => return Self::refused(info, &reason),
                Err(e) => return Err(e),
            },
            Codec::Other(name) if name == "wmv3" => match rpv_vc1::Decoder::new(info) {
                Ok(d) => Box::new(d),
                Err(Error::Unsupported(reason)) => return Self::refused(info, &reason),
                Err(e) => return Err(e),
            },
            Codec::ProRes => Box::new(rpv_prores::Decoder::new()),
            Codec::Vp9 => {
                let mut decoder = rpv_vp9sw::Decoder::new();
                decoder.set_threads(VP9_THREADS);
                Box::new(decoder)
            }
            // Progressive 4:2:0/4:2:2/4:4:4 8/10 bit; interlaced or other
            // out-of-scope pictures and budget limits surface as Unsupported
            // while decoding and replay into the bridge.
            Codec::H264 => match rpv_h264sw::Decoder::new(info) {
                Ok(mut d) => {
                    d.set_threads(H264_THREADS)?;
                    Box::new(d)
                }
                Err(Error::Unsupported(reason)) => return Self::refused(info, &reason),
                Err(e) => return Err(e),
            },
            // Main/Main 10/RExt 8-12 bit; depth, chroma and capacity limits
            // surface as Unsupported while decoding and replay into the bridge.
            Codec::Hevc => match HevcBatch::new(info) {
                Ok(d) => Box::new(d),
                Err(Error::Unsupported(reason)) => return Self::refused(info, &reason),
                Err(e) => return Err(e),
            },
            Codec::Av1 => match rpv_av1sw::Decoder::new(info) {
                Ok(mut d) => {
                    d.set_threads(AV1_THREADS);
                    Box::new(d)
                }
                Err(Error::Unsupported(reason)) => return Self::refused(info, &reason),
                Err(e) => return Err(e),
            },
            Codec::Other(name) if name == "dnxhd" => Box::new(rpv_dnxhd::Decoder::new()),
            Codec::Other(name) if name == "flv1" => Box::new(rpv_mpeg4v::Decoder::spark()),
            Codec::Other(name) if matches!(name.as_str(), "h263" | "h263p") => {
                Box::new(rpv_mpeg4v::Decoder::new())
            }
            // MS-MPEG-4 v1/v2/v3 (MP41/MP42/MP43/DIV3 and relatives).
            Codec::Other(_) if rpv_mpeg4v::msmpeg4::Version::from_codec(&info.codec).is_some() => {
                let version = rpv_mpeg4v::msmpeg4::Version::from_codec(&info.codec).unwrap();
                match rpv_mpeg4v::msmpeg4::Decoder::new(version, info.width, info.height) {
                    Ok(d) => Box::new(d),
                    Err(error) => return Self::refused(info, &error.to_string()),
                }
            }
            _ => return Self::bridge(info),
        };
        let initialization = (!info.extradata.is_empty()
            && matches!(info.codec, Codec::Mpeg1 | Codec::Mpeg2 | Codec::Mpeg4Asp))
        .then(|| Packet {
            stream: info.index,
            pts: None,
            dts: None,
            duration: None,
            keyframe: false,
            data: info.extradata.clone(),
        });
        Ok(Self {
            inner: Inner::Native(decoder),
            initialization,
            needs_initialization: true,
            progressive,
        })
    }
    /// The bridge after the native decoder refused `info` for `reason`.
    fn refused(info: &StreamInfo, reason: &str) -> Result<Self> {
        Self::bridge(info).map_err(|error| crate::ffmpeg::because(error, reason))
    }
    pub fn bridge(info: &StreamInfo) -> Result<Self> {
        Ok(Self {
            inner: Inner::Bridge(BridgeVideoDecoder::new(info)?),
            initialization: None,
            needs_initialization: false,
            progressive: false,
        })
    }
    /// The real FFmpeg decoder the tests compare with.
    #[cfg(all(test, not(windows)))]
    pub fn oracle(info: &StreamInfo) -> Result<Self> {
        Ok(Self {
            inner: Inner::Oracle(rpv_bridge::BridgeVideoDecoder::new(info)?),
            initialization: None,
            needs_initialization: false,
            progressive: false,
        })
    }
    pub fn is_native(&self) -> bool {
        matches!(self.inner, Inner::Native(_))
    }
    /// See `Native::error_delay`.
    pub fn error_delay(&self) -> usize {
        match &self.inner {
            Inner::Native(d) => d.error_delay(),
            Inner::Bridge(_) => 0,
            #[cfg(all(test, not(windows)))]
            Inner::Oracle(_) => 0,
        }
    }
    pub fn send(&mut self, packet: &Packet) -> Result<()> {
        match &mut self.inner {
            Inner::Native(d) => {
                if self.needs_initialization {
                    if let Some(initialization) = &self.initialization {
                        d.send(initialization)?;
                    }
                    self.needs_initialization = false;
                }
                d.send(packet)
            }
            Inner::Bridge(d) => d.send(packet),
            #[cfg(all(test, not(windows)))]
            Inner::Oracle(d) => d.send(packet),
        }
    }
    pub fn receive(&mut self) -> Result<Option<VideoFrame>> {
        match &mut self.inner {
            Inner::Native(d) => {
                let frame = d.receive()?;
                Ok(if self.progressive {
                    frame.map(mark_progressive)
                } else {
                    frame
                })
            }
            Inner::Bridge(d) => d.receive(),
            #[cfg(all(test, not(windows)))]
            Inner::Oracle(d) => d.receive(),
        }
    }
    pub fn finish(&mut self) -> Result<()> {
        match &mut self.inner {
            Inner::Native(d) => d.finish(),
            Inner::Bridge(d) => d.finish(),
            #[cfg(all(test, not(windows)))]
            Inner::Oracle(d) => d.finish(),
        }
    }
    pub fn set_seeking(&mut self, seeking: bool) {
        if let Inner::Native(d) = &mut self.inner {
            d.set_seeking(seeking);
        }
    }
    /// See `Native::set_seek_target`.
    pub fn set_seek_target(&mut self, target: Option<i64>) {
        if let Inner::Native(d) = &mut self.inner {
            d.set_seek_target(target);
        }
    }
    pub fn flush(&mut self) {
        match &mut self.inner {
            Inner::Native(d) => d.flush(),
            Inner::Bridge(d) => d.flush(),
            #[cfg(all(test, not(windows)))]
            Inner::Oracle(d) => d.flush(),
        }
        self.needs_initialization = self.is_native();
    }
}

#[cfg(test)]
mod tests {
    use super::super::{Decoder as Backend, Video, oracle};
    use super::*;
    #[cfg(feature = "ffmpeg")]
    enum Stage {
        Send,
        Receive,
        Finish,
    }
    #[cfg(feature = "ffmpeg")]
    struct FormatChange {
        inner: rpv_vp8::Decoder,
        stage: Stage,
        packets: usize,
        signaled: bool,
    }
    #[cfg(feature = "ffmpeg")]
    impl VideoDecoder for FormatChange {
        fn send(&mut self, packet: &Packet) -> Result<()> {
            self.packets += 1;
            if matches!(self.stage, Stage::Send) && self.packets == 3 {
                return Err(Error::Unsupported("test format change".into()));
            }
            self.inner.send(packet)
        }
        fn receive(&mut self) -> Result<Option<VideoFrame>> {
            if matches!(self.stage, Stage::Receive) && self.packets == 3 && !self.signaled {
                self.signaled = true;
                return Err(Error::Unsupported("test deferred format change".into()));
            }
            VideoDecoder::receive(&mut self.inner)
        }
        fn flush(&mut self) {
            self.inner.flush();
        }
    }
    #[cfg(feature = "ffmpeg")]
    impl Native for FormatChange {
        fn finish(&mut self) -> Result<()> {
            if matches!(self.stage, Stage::Finish) {
                return Err(Error::Unsupported("test EOF format change".into()));
            }
            Ok(())
        }
    }
    /// rpv-h264sw on one thread, reporting a damaged picture `lag` sends
    /// late without taking the reporting packet (the frame threads' case).
    struct LateError {
        inner: rpv_h264sw::Decoder,
        sends: usize,
        report_on: usize,
        delay: usize,
    }
    impl VideoDecoder for LateError {
        fn send(&mut self, packet: &Packet) -> Result<()> {
            self.sends += 1;
            if self.sends == self.report_on {
                return Err(Error::Invalid("test late error".into()));
            }
            self.inner.send(packet)
        }
        fn receive(&mut self) -> Result<Option<VideoFrame>> {
            VideoDecoder::receive(&mut self.inner)
        }
        fn flush(&mut self) {
            VideoDecoder::flush(&mut self.inner);
        }
    }
    impl Native for LateError {
        fn finish(&mut self) -> Result<()> {
            rpv_h264sw::Decoder::finish(&mut self.inner)
        }
        fn error_delay(&self) -> usize {
            self.delay
        }
    }
    /// Recovery restarts at a keyframe exactly when the error can still
    /// concern a packet before it: reported up to the declared delay after
    /// that packet, the keyframe's GOP plays; one send later it is skipped.
    #[test]
    fn recovery_restarts_at_a_keyframe_up_to_the_declared_error_delay() {
        let (info, mut packets) = oracle::inputs("../test-data/conformance/h264/fate/BA_MW_D.264");
        for (i, p) in packets.iter_mut().enumerate() {
            p.pts = Some(i as i64);
        }
        assert!(packets[30].keyframe && packets[60].keyframe);
        let want = oracle::expected(&info, &packets);
        let delay = Native::error_delay(&rpv_h264sw::Decoder::new(&info).unwrap());
        for lag in 1..=delay + 1 {
            let mut video = Video::new(&info, None).unwrap();
            video.inner = Backend::Cpu(Software {
                inner: Inner::Native(Box::new(LateError {
                    inner: rpv_h264sw::Decoder::new(&info).unwrap(),
                    sends: 0,
                    // The damaged packet is 29, the one before the keyframe.
                    report_on: 29 + lag + 1,
                    delay,
                })),
                initialization: None,
                needs_initialization: false,
                progressive: false,
            });
            let mut got = Vec::new();
            for packet in &packets {
                if video.send(packet).is_ok() {
                    while let Some(crate::playback::Frame::Cpu(f)) = video.receive().unwrap() {
                        got.push(oracle::record(f));
                    }
                }
            }
            video.finish().unwrap();
            while let Some(crate::playback::Frame::Cpu(f)) = video.receive().unwrap() {
                got.push(oracle::record(f));
            }
            if lag <= delay {
                assert_eq!(got, want, "lag {lag}");
                assert_eq!(video.restart_packets, lag, "lag {lag}");
            } else {
                // Pictures decoded before the report come out; the reporting
                // packet and the rest of the GOP wait for the next keyframe.
                assert_eq!(video.restart_packets, 0);
                let lost = (29 + lag) as i64..60;
                let kept: Vec<_> = want
                    .iter()
                    .filter(|r| !lost.contains(&r.0))
                    .cloned()
                    .collect();
                assert_eq!(got, kept);
            }
        }
    }
    #[cfg(feature = "ffmpeg")]
    #[test]
    fn unsupported_send_receive_and_finish_replay_into_bridge_without_duplicates() {
        let (info, packets) = oracle::inputs(oracle::fixtures()[0]);
        let want = oracle::expected(&info, &packets);
        for stage in [Stage::Send, Stage::Receive, Stage::Finish] {
            let mut video = Video::new(&info, None).unwrap();
            video.inner = Backend::Cpu(Software {
                inner: Inner::Native(Box::new(FormatChange {
                    inner: rpv_vp8::Decoder::new(),
                    stage,
                    packets: 0,
                    signaled: false,
                })),
                initialization: None,
                needs_initialization: false,
                progressive: false,
            });
            let mut got = Vec::new();
            for packet in &packets {
                video.send(packet).unwrap();
                while let Some(frame) = video.receive().unwrap() {
                    let crate::playback::Frame::Cpu(frame) = frame else {
                        panic!()
                    };
                    got.push(oracle::record(frame));
                }
            }
            video.finish().unwrap();
            while let Some(frame) = video.receive().unwrap() {
                let crate::playback::Frame::Cpu(frame) = frame else {
                    panic!()
                };
                got.push(oracle::record(frame));
            }
            assert_eq!(video.backend(), "ffmpeg");
            assert_eq!(
                got.iter()
                    .map(|r| (&r.0, &r.1, &r.2, &r.3, &r.5))
                    .collect::<Vec<_>>(),
                want.iter()
                    .map(|r| (&r.0, &r.1, &r.2, &r.3, &r.5))
                    .collect::<Vec<_>>()
            );
        }
    }
}

#[cfg(test)]
mod selection {
    use super::super::oracle;
    use super::*;
    #[test]
    fn h264_prefers_the_own_decoder_over_the_bridge() {
        for path in [
            "rpv-h264sw/tests/data/hi10-weighted-fade.h264",
            "../test-data/h264.mkv",
        ] {
            let (info, _) = oracle::inputs(path);
            assert!(Software::new(&info).unwrap().is_native(), "{path}");
        }
    }
    #[test]
    fn hevc_prefers_the_own_decoder_over_the_bridge() {
        for path in ["../test-data/hevc.mkv", "../test-data/ts-hevc-ac3.ts"] {
            let (info, _) = oracle::inputs(path);
            assert!(Software::new(&info).unwrap().is_native(), "{path}");
        }
    }
    #[test]
    fn hevc_seek_submits_each_packet_until_the_preview_is_ready() {
        let (info, packets) = oracle::inputs("../test-data/hevc.mkv");
        let mut batch = HevcBatch::new(&info).unwrap();
        let mut single = rpv_hevcsw::Decoder::with_threads(&info, 1).unwrap();
        assert!(packets[0].keyframe);
        let (index, expected) = packets
            .iter()
            .enumerate()
            .find_map(|(index, packet)| {
                single.send(packet).unwrap();
                single.receive().unwrap().map(|frame| (index, frame))
            })
            .expect("one-packet decoding must yield a picture before EOF");
        assert!(index > 0, "fixture must delay the keyframe in reorder");
        batch.set_seeking(true);
        assert_eq!(batch.effective_limit(), batch.limit.min(HEVC_SEEK_BATCH));
        for _ in 0..2 {
            batch.send(&packets[0]).unwrap();
            assert!(
                batch.pending.is_empty(),
                "seek must submit its keyframe at once"
            );
            assert!(batch.receive().unwrap().is_none());
            let actual = packets[1..=index]
                .iter()
                .find_map(|packet| {
                    batch.send(packet).unwrap();
                    batch.receive().unwrap()
                })
                .unwrap_or_else(|| panic!("seek withheld its preview after {} packets", index + 1));
            assert_eq!(actual.pts, expected.pts);
            assert_eq!(actual.planes[0].data, expected.planes[0].data);

            assert!(!packets[index + 1].keyframe);
            batch.send(&packets[index + 1]).unwrap();
            assert_eq!(
                batch.pending.len(),
                1,
                "batching must resume after the preview"
            );
            batch.flush();
        }
        batch.set_seeking(false);
        assert_eq!(batch.effective_limit(), batch.limit);
    }
}
