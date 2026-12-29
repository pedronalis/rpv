//! Audio backend selection shared by opening, seeking and track changes.
#[cfg(test)]
#[path = "playback_loose_audio_tests.rs"]
mod loose_audio_tests;
#[cfg(test)]
#[path = "playback_audio_oracle.rs"]
mod oracle;
use crate::ffmpeg::BridgeAudioDecoder;
use rpv_core::*;
use std::collections::VecDeque;

enum Inner {
    Aac(Box<rpv_aac::Decoder>),
    Opus(Box<rpv_opus::Decoder>),
    Ac3(Box<rpv_ac3::Decoder>),
    Dts(Box<rpv_dts::Decoder>),
    TrueHd(Box<rpv_truehd::Decoder>),
    Vorbis(Box<rpv_vorbis::Decoder>),
    Wma(Box<rpv_wma::Decoder>),
    WmaPro(Box<rpv_wma::pro::Decoder>),
    WmaLossless(Box<rpv_wma::lossless::Decoder>),
    WmaVoice(Box<rpv_wma::voice::Decoder>),
    Native(Box<dyn AudioDecoder>),
    Bridge(BridgeAudioDecoder),
    /// FFmpeg as the tests' reference, in builds with or without the `ffmpeg` feature.
    #[cfg(all(test, not(windows)))]
    Oracle(rpv_bridge::BridgeAudioDecoder),
}
impl Inner {
    fn decoder(&mut self) -> &mut dyn AudioDecoder {
        match self {
            Self::Aac(d) => d.as_mut(),
            Self::Opus(d) => d.as_mut(),
            Self::Ac3(d) => d.as_mut(),
            Self::Dts(d) => d.as_mut(),
            Self::TrueHd(d) => d.as_mut(),
            Self::Vorbis(d) => d.as_mut(),
            Self::Wma(d) => d.as_mut(),
            Self::WmaPro(d) => d.as_mut(),
            Self::WmaLossless(d) => d.as_mut(),
            Self::WmaVoice(d) => d.as_mut(),
            Self::Native(d) => d.as_mut(),
            Self::Bridge(d) => d,
            #[cfg(all(test, not(windows)))]
            Self::Oracle(d) => d,
        }
    }
}

pub(super) struct Decoder {
    inner: Inner,
    info: StreamInfo,
    trim: Option<AudioTrim>,
    coding: AudioCoding,
    pending: VecDeque<(AudioFrame, u64)>,
    head_skip: u64,
    packet_padding: Option<u64>,
    vorbis_priming: bool,
    end_pts: Option<i64>,
    segment: Option<u64>,
    channel_mask: Option<u64>,
}

impl Decoder {
    pub(super) fn check(info: &StreamInfo, demux: &dyn Demuxer) -> Result<()> {
        Self::with_coding(
            info,
            demux.audio_trim(info.index),
            false,
            demux.audio_coding(info.index),
        )
        .map(drop)
    }
    pub fn from_demux(info: &StreamInfo, demux: &dyn Demuxer, at_start: bool) -> Result<Self> {
        let mut decoder = Self::with_coding(
            info,
            demux.audio_trim(info.index),
            at_start,
            demux.audio_coding(info.index),
        )?;
        decoder.end_pts = demux.audio_presentation_end(info.index);
        decoder.channel_mask = demux.audio_channel_mask(info.index);
        eprintln!(
            "rpv: audio stream={} codec={:?} backend={}",
            info.index,
            info.codec,
            decoder.backend()
        );
        Ok(decoder)
    }
    #[cfg(test)]
    pub fn new(info: &StreamInfo, trim: Option<AudioTrim>, at_start: bool) -> Result<Self> {
        Self::with_coding(info, trim, at_start, AudioCoding::default())
    }
    pub(super) fn with_coding(
        info: &StreamInfo,
        trim: Option<AudioTrim>,
        at_start: bool,
        coding: AudioCoding,
    ) -> Result<Self> {
        if info.time_base.num <= 0 || info.time_base.den <= 0 {
            return Err(Error::Invalid("invalid audio time base".into()));
        }
        let inner = match Self::native(info, trim, at_start, coding) {
            Ok(inner) => inner,
            Err(Error::Unsupported(reason)) => Inner::Bridge(
                Self::bridge(info, coding)
                    .map_err(|error| crate::ffmpeg::because(error, &reason))?,
            ),
            Err(error) => return Err(error),
        };
        let head_skip = if at_start {
            if info.codec == Codec::Opus
                && info.extradata.starts_with(b"OpusHead")
                && info.extradata.len() >= 12
            {
                u64::from(u16::from_le_bytes(
                    info.extradata[10..12].try_into().unwrap(),
                ))
                .max(trim.map_or(0, |trim| trim.start))
            } else {
                trim.map_or(0, |trim| trim.start)
            }
        } else {
            0
        };
        Ok(Self {
            inner,
            info: info.clone(),
            trim,
            coding,
            pending: VecDeque::new(),
            head_skip,
            packet_padding: None,
            vorbis_priming: at_start && info.codec == Codec::Vorbis,
            end_pts: None,
            segment: None,
            channel_mask: None,
        })
    }
    /// Route a selected logical track through parameter/state changes between links, preserving
    /// native multichannel speaker layouts `(AudioFrame, channel_mask, time_base)`.
    pub fn send_demuxed_with_mask(
        &mut self,
        packet: &Packet,
        demux: &dyn Demuxer,
        mut emit: impl FnMut(AudioFrame, u64, Rational),
    ) -> Result<bool> {
        let change = demux.packet_stream_info(self.info.index);
        if change.is_none() && packet.stream != self.info.index {
            return Ok(false);
        }
        if let Some(change) = change
            && self.segment != Some(change.epoch)
        {
            let epoch = change.epoch;
            let at_start = change.at_start;
            let info = change.info.clone();
            let replacement = Self::from_demux(&info, demux, at_start)?;
            self.finish()?;
            while let Some((frame, mask)) = self.receive_with_mask()? {
                emit(frame, mask, self.info.time_base);
            }
            *self = replacement;
            self.segment = Some(epoch);
        }
        self.send(packet, demux.packet_discard_padding())?;
        while let Some((frame, mask)) = self.receive_with_mask()? {
            emit(frame, mask, self.info.time_base);
        }
        Ok(true)
    }
    /// Route a selected logical track through parameter/state changes between links, mixing to
    /// unnormalized stereo for FFmpeg bridge oracle comparisons.
    #[cfg(test)]
    pub fn send_demuxed(
        &mut self,
        packet: &Packet,
        demux: &dyn Demuxer,
        mut emit: impl FnMut(AudioFrame, Rational),
    ) -> Result<bool> {
        self.send_demuxed_with_mask(packet, demux, |mut frame, mask, tb| {
            if !(frame.channels == 2 && mask == 3)
                && let Ok(remix) = rpv_resample::Remix::from_mask(mask, 2, false)
            {
                let mut samples =
                    Vec::with_capacity(frame.samples.len() / frame.channels.max(1) as usize * 2);
                if remix.process(&frame.samples, &mut samples).is_ok() {
                    frame.channels = 2;
                    frame.samples = samples;
                }
            }
            emit(frame, tb);
        })
    }
    pub fn stream_index(&self) -> u32 {
        self.info.index
    }
    pub fn time_base(&self) -> Rational {
        self.info.time_base
    }
    /// Maximum priming window (seconds) before a seek target for codecs whose state is
    /// strictly finite-horizon without persistent PRNG or out-of-band sync headers.
    /// `None` means decode every pre-target packet to preserve bit-exact output.
    pub fn seek_priming_seconds(&self) -> Option<f64> {
        match self.info.codec {
            Codec::Pcm | Codec::Flac | Codec::Alac => Some(0.25),
            Codec::Other(ref name) if name.starts_with("pcm_") => Some(0.25),
            _ => None,
        }
    }
    fn bridge(info: &StreamInfo, coding: AudioCoding) -> Result<BridgeAudioDecoder> {
        BridgeAudioDecoder::with_coding(&Self::bridge_info(info), coding)
    }
    /// The real FFmpeg decoder the tests compare with, set up as `bridge` would be.
    #[cfg(all(test, not(windows)))]
    fn oracle(info: &StreamInfo, coding: AudioCoding) -> Result<Inner> {
        rpv_bridge::BridgeAudioDecoder::with_coding(&Self::bridge_info(info), coding)
            .map(Inner::Oracle)
    }
    fn bridge_info(info: &StreamInfo) -> StreamInfo {
        let mut info = info.clone();
        // The wrapper carries the remaining pre-skip across a native fallback.
        // FFmpeg also reads it from OpusHead, so leave a single owner of the trim.
        if info.codec == Codec::Opus
            && info.extradata.starts_with(b"OpusHead")
            && info.extradata.len() >= 12
        {
            info.extradata[10..12].fill(0);
        }
        info
    }
    fn is_bridge(&self) -> bool {
        #[cfg(all(test, not(windows)))]
        if matches!(self.inner, Inner::Oracle(_)) {
            return true;
        }
        matches!(self.inner, Inner::Bridge(_))
    }
    fn native(
        info: &StreamInfo,
        trim: Option<AudioTrim>,
        at_start: bool,
        coding: AudioCoding,
    ) -> Result<Inner> {
        Ok(match &info.codec {
            Codec::Aac => {
                let mut decoder = rpv_aac::Decoder::new(info)?;
                if at_start && let Some(trim) = trim {
                    decoder.set_trim(
                        0,
                        trim.end
                            .map(usize::try_from)
                            .transpose()
                            .map_err(|_| Error::Invalid("AAC trim overflow".into()))?,
                    );
                }
                Inner::Aac(Box::new(decoder))
            }
            Codec::Opus => {
                let mut info = info.clone();
                if info.extradata.starts_with(b"OpusHead") && info.extradata.len() >= 12 {
                    info.extradata[10..12].fill(0);
                }
                Inner::Opus(Box::new(rpv_opus::Decoder::new(&info)?))
            }
            Codec::Ac3 | Codec::Eac3 => Inner::Ac3(Box::new(rpv_ac3::Decoder::new(info)?)),
            Codec::Flac => Inner::Native(Box::new(rpv_flac::Decoder::new(info)?)),
            Codec::Mp3 | Codec::Mp2 => {
                let mut decoder = rpv_mp3::Decoder::new(info)?;
                if trim.is_some() || !at_start {
                    decoder.set_gapless(false);
                }
                Inner::Native(Box::new(decoder))
            }
            // MPEG audio Layer I: the same decoder handles all three layers per frame header.
            Codec::Other(name) if name == "mp1" => {
                let mut decoder = rpv_mp3::Decoder::new(info)?;
                if trim.is_some() || !at_start {
                    decoder.set_gapless(false);
                }
                Inner::Native(Box::new(decoder))
            }
            Codec::Vorbis => Inner::Vorbis(Box::new(rpv_vorbis::Decoder::new(info)?)),
            Codec::Alac => Inner::Native(Box::new(rpv_alac::Decoder::new(info)?)),
            Codec::Dts => Inner::Dts(Box::new(rpv_dts::Decoder::new(info)?)),
            Codec::TrueHd => Inner::TrueHd(Box::new(rpv_truehd::Decoder::new(info)?)),
            Codec::Pcm => Inner::Native(Box::new(rpv_pcm::Decoder::new(info)?)),
            Codec::Other(name) if name == "adpcm_ima_wav" || name == "adpcm_ms" => {
                Inner::Native(Box::new(rpv_adpcm::Decoder::new(info, coding.block_align)?))
            }
            Codec::Other(name) if name == "wmav1" || name == "wmav2" => {
                Inner::Wma(Box::new(rpv_wma::Decoder::new(info, coding)?))
            }
            // Up to 7.1; streams the reference refuses report Unsupported and stay with the
            // bridge.
            Codec::Other(name) if name == "wmapro" => {
                Inner::WmaPro(Box::new(rpv_wma::pro::Decoder::new(info, coding)?))
            }
            Codec::Other(name) if name == "wmalossless" => {
                Inner::WmaLossless(Box::new(rpv_wma::lossless::Decoder::new(info, coding)?))
            }
            // Speech only: a stream with music superframes fails per packet, as in FFmpeg.
            Codec::Other(name) if name == "wmavoice" => Inner::WmaVoice(Box::new(
                rpv_wma::voice::Decoder::new(info, coding.block_align)?,
            )),
            // Mono, stereo and multichannel TTA using FFmpeg's channel layouts.
            Codec::Other(name) if name == "tta" => {
                Inner::Native(Box::new(rpv_tta::Decoder::new(info)?))
            }
            // Mono, stereo and multichannel WavPack; PCM and DSD alike.
            Codec::Other(name) if name == "wavpack" => {
                Inner::Native(Box::new(rpv_wavpack::Decoder::new(info)?))
            }
            // DSF, DSDIFF and DSD in other containers (including multichannel).
            Codec::Other(name) if name.starts_with("dsd_") => {
                Inner::Native(Box::new(rpv_dsd::Decoder::new(info)?))
            }
            // 32 bit samples, more than two channels and versions before 3.80 report
            // Unsupported and fall back with the same coding.
            Codec::Other(name) if name == "ape" => Inner::Native(Box::new(rpv_ape::Decoder::new(
                info,
                coding.bits_per_sample,
            )?)),
            Codec::Other(name) if name.starts_with("pcm_") => {
                Inner::Native(Box::new(rpv_pcm::Decoder::new(info)?))
            }
            // Mono AMR-NB/WB speech; multichannel storage reports Unsupported.
            Codec::Other(name) if name == "amr_nb" || name == "amr_wb" => {
                Inner::Native(Box::new(rpv_amr::Decoder::new(info)?))
            }
            // Speex from Ogg, FLV and Matroska; a frame size FFmpeg would mangle reports
            // Unsupported and stays with the bridge.
            Codec::Other(name) if name == "speex" => {
                Inner::Native(Box::new(rpv_speex::Decoder::new(info)?))
            }
            codec => return Err(Error::Unsupported(format!("native audio {codec:?}"))),
        })
    }
    pub fn backend(&self) -> &'static str {
        if self.is_bridge() { "ffmpeg" } else { "native" }
    }
    pub fn send(&mut self, packet: &Packet, padding: Option<u64>) -> Result<()> {
        // Bound single-packet allocations as well as retained decoded output.
        if packet.data.len() > 8 * 1024 * 1024 {
            return Err(Error::Invalid("audio input packet limit".into()));
        }
        if self.pending.len() >= 64 {
            return Err(Error::Invalid("audio output queue full".into()));
        }
        self.packet_padding = padding;
        if let Inner::Opus(decoder) = &mut self.inner
            && let Some(padding) = padding
        {
            decoder.set_discard_padding_ns(padding);
        }
        let head_skip = self.head_skip;
        let sent = match &mut self.inner {
            Inner::Opus(decoder) => decoder.send_or_conceal(packet),
            inner => inner.decoder().send(packet),
        };
        let result = sent.and_then(|()| {
            if self.vorbis_priming
                && let Inner::Vorbis(decoder) = &self.inner
            {
                self.head_skip = self
                    .head_skip
                    .saturating_sub(decoder.initial_padding() as u64);
                self.vorbis_priming = false;
            }
            self.collect()
        });
        let result = if let Err(Error::Unsupported(reason)) = &result
            && self.backend() == "native"
        {
            self.fallback(packet, head_skip, reason)
        } else {
            result
        };
        if result.is_err() {
            self.recover();
        }
        result
    }
    fn fallback(&mut self, packet: &Packet, head_skip: u64, reason: &str) -> Result<()> {
        let mut bridge = Self::bridge(&self.info, self.coding)
            .map_err(|error| crate::ffmpeg::because(error, reason))?;
        bridge.send(packet)?;
        self.inner = Inner::Bridge(bridge);
        self.head_skip = head_skip;
        eprintln!(
            "rpv: audio fallback for unsupported native variant {:?}: {reason}",
            self.info.codec,
        );
        self.collect()
    }
    fn recover(&mut self) {
        // The WMA decoders drop their bit reservoir themselves and keep the overlap, as
        // FFmpeg does; a fresh one would lose that overlap and skip more frames of start
        // delay. AMR, Speex and WMA Voice keep their predictors across a bad frame, as
        // FFmpeg does, and still hold the frames decoded before it.
        let keeps_state = matches!(
            self.inner,
            Inner::Wma(_) | Inner::WmaPro(_) | Inner::WmaLossless(_) | Inner::WmaVoice(_)
        ) || matches!(self.inner, Inner::Native(_))
            && (rpv_amr::Band::of(&self.info.codec).is_some()
                || rpv_speex::is_speex(&self.info.codec));
        if !keeps_state {
            if self.backend() == "native"
                && let Ok(inner) = Self::native(&self.info, self.trim, false, self.coding)
            {
                self.inner = inner;
            } else {
                self.inner.decoder().flush();
            }
        }
        self.head_skip = 0;
        self.packet_padding = None;
        self.vorbis_priming = false;
    }
    fn layout(&self, channels: u16) -> Option<u64> {
        let common = || match channels {
            1 => Some(4),
            2 => Some(3),
            3 => Some(7),
            4 => Some(0x33),
            5 => Some(0x37),
            6 => Some(0x3f),
            7 => Some(0x70f),
            8 => Some(0x63f),
            _ => None,
        };
        match &self.inner {
            Inner::Aac(decoder) => Some(decoder.channel_mask()),
            Inner::Ac3(decoder) => Some(decoder.channel_mask()),
            Inner::Dts(decoder) => Some(decoder.channel_mask()),
            Inner::TrueHd(decoder) => Some(decoder.channel_mask()),
            Inner::Opus(decoder) if decoder.head().mapping_family == 255 => None,
            Inner::Opus(_) => common(),
            Inner::Vorbis(_) => common(),
            // Mono or stereo only; WMA Voice is mono.
            Inner::Wma(_) | Inner::WmaVoice(_) => common(),
            // The extradata's speaker mask; streams without one use the common layouts.
            Inner::WmaPro(decoder) => match decoder.channel_mask() {
                0 => common(),
                mask => Some(u64::from(mask)),
            },
            Inner::WmaLossless(decoder) => match decoder.channel_mask() {
                0 => common(),
                mask => Some(u64::from(mask)),
            },
            Inner::Native(decoder) => match self.info.codec {
                Codec::Alac if channels == 4 => Some(0x107),
                Codec::Alac | Codec::Flac | Codec::Vorbis | Codec::Mp2 | Codec::Mp3 => common(),
                // A speaker mask the stream (Blu-ray LPCM) or the container (WAV) states.
                _ if decoder.channel_mask().is_some() => decoder.channel_mask(),
                _ if self.channel_mask.is_some() => self.channel_mask,
                _ if channels <= 2 => common(),
                // Uncompressed sound without a stated layout takes FFmpeg's default for its
                // channel count; there is no FFmpeg fallback in the shipped player.
                _ if rpv_pcm::SampleFormat::from_codec(&self.info.codec).is_ok() => common(),
                Codec::Other(ref name)
                    if name == "wavpack" || name == "tta" || name.starts_with("dsd_") =>
                {
                    common()
                }
                _ => None,
            },
            Inner::Bridge(_) => Some(3),
            #[cfg(all(test, not(windows)))]
            Inner::Oracle(_) => Some(3),
        }
    }
    fn collect(&mut self) -> Result<()> {
        let mut frames: Vec<(AudioFrame, u64)> = Vec::new();
        let mut samples: usize = self.pending.iter().map(|(f, _)| f.samples.len()).sum();
        while let Some(mut frame) = self.inner.decoder().receive()? {
            if frame.channels == 0
                || frame.sample_rate == 0
                || !frame.samples.len().is_multiple_of(frame.channels as usize)
            {
                return Err(Error::Invalid("invalid decoded audio shape".into()));
            }
            if let Some(end) = self.end_pts {
                let ticks = i128::from(end) - i128::from(frame.pts);
                let keep = (ticks.max(0)
                    * i128::from(frame.sample_rate)
                    * i128::from(self.info.time_base.num)
                    + i128::from(self.info.time_base.den) / 2)
                    / i128::from(self.info.time_base.den);
                let keep = usize::try_from(keep)
                    .unwrap_or(usize::MAX)
                    .saturating_mul(frame.channels as usize);
                frame.samples.truncate(keep);
                if frame.samples.is_empty() {
                    continue;
                }
            }
            if self.head_skip > 0 && frame.channels > 0 && frame.sample_rate > 0 {
                let dropped = self
                    .head_skip
                    .min((frame.samples.len() / frame.channels as usize) as u64);
                self.head_skip -= dropped;
                frame
                    .samples
                    .drain(..dropped as usize * frame.channels as usize);
                let denominator =
                    i128::from(frame.sample_rate) * i128::from(self.info.time_base.num);
                let pts = i128::from(frame.pts)
                    + ((i128::from(dropped) * i128::from(self.info.time_base.den)
                        + denominator / 2)
                        / denominator);
                frame.pts = i64::try_from(pts)
                    .map_err(|_| Error::Invalid("trimmed audio timestamp overflow".into()))?;
                if frame.samples.is_empty() {
                    continue;
                }
            }
            let layout = if self.backend() == "native" {
                let layout = self
                    .layout(frame.channels)
                    .ok_or_else(|| Error::Unsupported("native audio speaker layout".into()))?;
                if layout.count_ones() != u32::from(frame.channels)
                    || layout & !rpv_resample::remix::MAX_CHANNEL_MASK != 0
                    || frame.channels == 0
                {
                    return Err(Error::Unsupported("native audio speaker layout".into()));
                }
                layout
            } else {
                rpv_resample::remix::default_channel_mask(frame.channels)
            };
            samples = samples.saturating_add(frame.samples.len());
            if frames.len() + self.pending.len() >= 64 || samples > 16 * 1024 * 1024 {
                return Err(Error::Invalid("audio output queue limit".into()));
            }
            frames.push((frame, layout));
        }
        if !matches!(self.inner, Inner::Opus(_))
            && let Some(padding) = self.packet_padding.take()
            && let Some((last, _)) = frames.last()
        {
            let mut remaining =
                (u128::from(padding) * u128::from(last.sample_rate) + 500_000_000) / 1_000_000_000;
            for (frame, _) in frames.iter_mut().rev() {
                let samples = frame.samples.len() / frame.channels.max(1) as usize;
                let drop = remaining.min(samples as u128) as usize;
                frame
                    .samples
                    .truncate((samples - drop) * frame.channels as usize);
                remaining -= drop as u128;
                if remaining == 0 {
                    break;
                }
            }
        }
        self.packet_padding = None;
        self.pending.extend(
            frames
                .into_iter()
                .filter(|(frame, _)| !frame.samples.is_empty()),
        );
        Ok(())
    }
    /// Returns the next decoded frame together with its `WAVE_FORMAT_EXTENSIBLE` speaker mask,
    /// preserving full multichannel layouts (5.1/7.1/height) for the audio output device.
    pub fn receive_with_mask(&mut self) -> Result<Option<(AudioFrame, u64)>> {
        Ok(self.pending.pop_front())
    }
    /// Returns the next decoded frame mixed to unnormalized stereo (matching the FFmpeg bridge
    /// float stereo oracle used by parity tests).
    #[cfg(test)]
    pub fn receive(&mut self) -> Result<Option<AudioFrame>> {
        let Some((mut frame, mask)) = self.pending.pop_front() else {
            return Ok(None);
        };
        if !(frame.channels == 2 && mask == 3) {
            let remix = rpv_resample::Remix::from_mask(mask, 2, false)?;
            let mut samples =
                Vec::with_capacity(frame.samples.len() / frame.channels.max(1) as usize * 2);
            remix.process(&frame.samples, &mut samples)?;
            frame.channels = 2;
            frame.samples = samples;
        }
        Ok(Some(frame))
    }
    pub fn finish(&mut self) -> Result<()> {
        let result = match &mut self.inner {
            Inner::Bridge(decoder) => decoder.finish(),
            #[cfg(all(test, not(windows)))]
            Inner::Oracle(decoder) => decoder.finish(),
            // The overlap tail of the last frame, as FFmpeg's drain.
            Inner::Wma(decoder) => {
                decoder.finish();
                Ok(())
            }
            // The frames still in the bit reservoir, as FFmpeg's drain.
            Inner::WmaLossless(decoder) => {
                decoder.finish();
                Ok(())
            }
            // The superframe still in the spillover cache, as FFmpeg's drain.
            Inner::WmaVoice(decoder) => {
                decoder.finish();
                Ok(())
            }
            _ => Ok(()),
        }
        .and_then(|()| self.collect());
        if result.is_err() {
            self.recover();
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    fn opus_packets() -> (StreamInfo, Vec<Packet>) {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/audio/opus.mka");
        let mut demux = rpv_mkv::MkvDemuxer::open(&path).unwrap();
        let info = demux.streams()[0].clone();
        let mut packets = Vec::new();
        while let Some(packet) = demux.read_packet().unwrap() {
            packets.push(packet);
        }
        assert!(packets.len() >= 6);
        (info, packets)
    }
    fn drain_pcm(decoder: &mut Decoder) -> Vec<AudioFrame> {
        let mut frames = Vec::new();
        while let Some(frame) = decoder.receive().unwrap() {
            frames.push(frame);
        }
        frames
    }
    #[test]
    fn opus_corrupt_packet_uses_loss_history_and_keeps_the_next_frame() {
        let (info, packets) = opus_packets();
        let mut actual = Decoder::new(&info, None, true).unwrap();
        let mut expected = Decoder::new(&info, None, true).unwrap();
        for packet in &packets[..3] {
            for decoder in [&mut actual, &mut expected] {
                decoder.send(packet, None).unwrap();
                drain_pcm(decoder);
            }
        }
        let mut lost = packets[3].clone();
        lost.data.clear();
        expected.send(&lost, None).unwrap();
        let mut corrupt = packets[3].clone();
        corrupt.data = vec![0xff, 0xff];
        actual
            .send(&corrupt, None)
            .expect("corrupt Opus packet must be concealed");
        let a = drain_pcm(&mut actual);
        let e = drain_pcm(&mut expected);
        assert_eq!(a.len(), 1);
        assert_eq!(e.len(), 1);
        assert_eq!(a[0].samples, e[0].samples);
        assert_eq!(a[0].pts, e[0].pts);
        assert!(
            a[0].samples.iter().any(|x| x.abs() > 1e-6),
            "concealment became silence"
        );
        for decoder in [&mut actual, &mut expected] {
            decoder.send(&packets[4], None).unwrap();
        }
        let a = drain_pcm(&mut actual);
        let e = drain_pcm(&mut expected);
        assert_eq!(a.len(), e.len());
        assert_eq!(
            a[0].samples, e[0].samples,
            "corruption reset the Opus history"
        );
        assert_eq!(a[0].pts, e[0].pts);
        assert_eq!(actual.backend(), "native");
    }
    #[test]
    fn opus_corrupt_synthesis_rolls_back_before_loss_concealment() {
        let (info, packets) = opus_packets();
        let mut actual = Decoder::new(&info, None, true).unwrap();
        let mut expected = Decoder::new(&info, None, true).unwrap();
        for packet in &packets[..3] {
            for decoder in [&mut actual, &mut expected] {
                decoder.send(packet, None).unwrap();
                drain_pcm(decoder);
            }
        }
        let mut corrupt = packets[3].clone();
        corrupt.data = vec![
            252, 108, 43, 214, 111, 30, 16, 205, 140, 87, 203, 1, 37, 168, 196, 65, 83, 255, 208,
            128, 129, 136, 209, 130, 96, 171, 66, 194, 123, 187, 154, 125, 92, 153, 131, 95, 80,
        ];
        let mut head = info.clone();
        head.extradata[10..12].fill(0);
        let mut probe = rpv_opus::Decoder::new(&head).unwrap();
        assert!(
            rpv_opus::packet::parse_streams(probe.head(), &corrupt.data).is_ok(),
            "must reach synthesis"
        );
        assert!(
            probe.send(&corrupt).is_err(),
            "truncated entropy payload must fail"
        );
        let mut lost = packets[3].clone();
        lost.data.clear();
        expected.send(&lost, None).unwrap();
        actual.send(&corrupt, None).unwrap();
        let a = drain_pcm(&mut actual);
        let e = drain_pcm(&mut expected);
        assert!(
            a[0].samples == e[0].samples,
            "failed synthesis contaminated PLC history"
        );
        for decoder in [&mut actual, &mut expected] {
            decoder.send(&packets[4], None).unwrap();
        }
        let a = drain_pcm(&mut actual);
        let e = drain_pcm(&mut expected);
        assert!(
            a[0].samples == e[0].samples,
            "failed synthesis contaminated the following frame"
        );
    }

    #[test]
    fn opus_missing_packet_gap_matches_explicit_loss_before_the_following_packet() {
        let (info, packets) = opus_packets();
        let mut actual = Decoder::new(&info, None, true).unwrap();
        let mut expected = Decoder::new(&info, None, true).unwrap();
        for packet in &packets[..3] {
            for decoder in [&mut actual, &mut expected] {
                decoder.send(packet, None).unwrap();
                drain_pcm(decoder);
            }
        }
        let mut lost = packets[3].clone();
        lost.data.clear();
        expected.send(&lost, None).unwrap();
        expected.send(&packets[4], None).unwrap();
        actual.send(&packets[4], None).unwrap();
        let a = drain_pcm(&mut actual);
        let e = drain_pcm(&mut expected);
        assert_eq!(a.len(), 2, "missing packet left a timeline hole");
        assert_eq!(a.len(), e.len());
        for (a, e) in a.iter().zip(&e) {
            assert_eq!(a.samples, e.samples);
            assert_eq!(a.pts, e.pts);
        }
    }

    #[test]
    fn truehd_short_final_access_unit_keeps_its_speaker_layout() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/audio/truehd-short-tail.mka");
        let mut demux = rpv_mkv::MkvDemuxer::open(&path).unwrap();
        let stream = demux.streams()[0].clone();
        let mut decoder = Decoder::from_demux(&stream, &demux, true).unwrap();
        let mut count = 0;
        while let Some(packet) = demux.read_packet().unwrap() {
            decoder.send(&packet, None).unwrap();
            assert_eq!(decoder.backend(), "native");
            while let Some(frame) = decoder.receive().unwrap() {
                count += frame.samples.len() / 2;
            }
        }
        assert_eq!(count, 5808);
    }

    #[test]
    fn wma_in_asf_avi_and_matroska_decodes_natively_within_tolerance_of_the_bridge() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/audio");
        for (name, codec) in [
            ("container.asf", "wmav2"),
            ("wma.avi", "wmav2"),
            ("wma.mka", "wmav2"),
            ("wma-lsp-reservoir.asf", "wmav2"),
            ("wmav1-lsp-reservoir.asf", "wmav1"),
        ] {
            let path = root.join(name);
            // Every container carries the WAVEFORMATEX block alignment and bit rate.
            let source = crate::playback_source::open(&path).unwrap();
            let audio = |streams: &[StreamInfo]| {
                streams
                    .iter()
                    .find(|s| s.kind == StreamKind::Audio)
                    .unwrap()
                    .index
            };
            assert_eq!(source.backend, "native");
            let coding = source.demux.audio_coding(audio(source.demux.streams()));
            assert!(
                coding.block_align > 0 && coding.bit_rate > 0,
                "{name}: {coding:?}"
            );
            assert_eq!(source.demux.audio_coding(u32::MAX), AudioCoding::default());
            #[cfg(not(windows))]
            {
                let reference = rpv_bridge::BridgeDemuxer::open(&path).unwrap();
                assert_eq!(
                    coding,
                    reference.audio_coding(audio(reference.streams())),
                    "{name}"
                );
                assert_eq!(reference.audio_coding(u32::MAX), AudioCoding::default());
            }
            let (native, bridge) = native_and_bridge_pcm(&path, codec);
            assert!(native.len() > 10_000, "{name}");
            assert!(native.iter().any(|sample| sample.abs() > 0.05), "{name}");
            assert_eq!(native.len(), bridge.len(), "{name}");
            // MDCT float decoding: a few ULPs from FFmpeg (see rpv-wma's oracle).
            let peak = native
                .iter()
                .zip(&bridge)
                .map(|(a, b)| (a - b).abs())
                .fold(0.0f32, f32::max);
            assert!(peak <= 2e-6, "{name}: peak {peak}");
        }
    }

    #[test]
    fn a_corrupt_wma_packet_keeps_the_decoder_state_like_ffmpeg() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/audio/wma-lsp-reservoir.asf");
        let mut source = crate::playback_source::open(&path).unwrap();
        let info = source
            .demux
            .streams()
            .iter()
            .find(|s| s.kind == StreamKind::Audio)
            .unwrap()
            .clone();
        let coding = source.demux.audio_coding(info.index);
        let mut packets = Vec::new();
        while let Some(packet) = source.demux.read_packet().unwrap() {
            if packet.stream == info.index {
                packets.push(packet);
            }
        }
        let corrupt = packets.len() / 2;
        packets[corrupt].data.fill(0xff);
        // rpv-wma continuing past the error is what FFmpeg outputs (rpv-wma's oracle).
        let mut reference = rpv_wma::Decoder::new(&info, coding).unwrap();
        let mut expected = Vec::new();
        for (index, packet) in packets.iter().enumerate() {
            match reference.decode_packet(&packet.data) {
                Ok(samples) => expected.extend(samples),
                Err(Error::Invalid(_)) => assert_eq!(index, corrupt),
                Err(error) => panic!("{error}"),
            }
        }
        expected.extend(reference.drain());
        let mut decoder = Decoder::with_coding(&info, None, true, coding).unwrap();
        let mut actual = Vec::new();
        for (index, packet) in packets.iter().enumerate() {
            let result = decoder.send(packet, None);
            assert_eq!(result.is_err(), index == corrupt, "packet {index}");
            while let Some(frame) = decoder.receive().unwrap() {
                actual.extend(frame.samples);
            }
        }
        decoder.finish().unwrap();
        while let Some(frame) = decoder.receive().unwrap() {
            actual.extend(frame.samples);
        }
        assert_eq!(decoder.backend(), "native");
        assert_eq!(actual.len(), expected.len());
        assert!(actual == expected);
    }

    #[cfg(feature = "ffmpeg")]
    #[test]
    fn wma_without_container_parameters_or_with_undefined_layouts_defers_to_the_bridge() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/audio/container.asf");
        let source = crate::playback_source::open(&path).unwrap();
        let info = source
            .demux
            .streams()
            .iter()
            .find(|s| s.kind == StreamKind::Audio)
            .unwrap()
            .clone();
        let coding = source.demux.audio_coding(info.index);
        let decoder = Decoder::with_coding(&info, None, true, coding).unwrap();
        assert_eq!(decoder.backend(), "native");
        // Without block alignment the native decoder defers to the bridge, which FFmpeg
        // rejects as well: the result is the bridge's error, as before the native decoder.
        assert!(Decoder::bridge(&info, AudioCoding::default()).is_err());
        assert!(Decoder::with_coding(&info, None, true, AudioCoding::default()).is_err());
        // WMA v1 with variable blocks and VLC exponents: FFmpeg reads band tables it never
        // fills, so the bridge keeps its behaviour.
        let mut info = info;
        info.codec = Codec::Other("wmav1".into());
        info.extradata = vec![0, 0, 0x05, 0];
        let decoder = Decoder::with_coding(&info, None, true, coding).unwrap();
        assert_eq!(decoder.backend(), "ffmpeg");
    }

    #[test]
    fn trim_timestamp_overflow_is_recoverable_without_stale_samples() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/audio/pcm.mka");
        let demux = rpv_mkv::MkvDemuxer::open(&path).unwrap();
        let mut stream = demux.streams()[0].clone();
        stream.time_base = Rational { num: 1, den: 48000 };
        let mut decoder = Decoder::new(
            &stream,
            Some(AudioTrim {
                start: 1,
                end: None,
            }),
            true,
        )
        .unwrap();
        let mut packet = Packet {
            stream: stream.index,
            pts: Some(i64::MAX),
            dts: None,
            duration: None,
            keyframe: true,
            data: vec![0; 12],
        };
        assert!(matches!(
            decoder.send(&packet, None),
            Err(Error::Invalid(_))
        ));
        assert!(decoder.receive().unwrap().is_none());
        packet.pts = Some(100);
        decoder.send(&packet, None).unwrap();
        let frame = decoder.receive().unwrap().unwrap();
        assert_eq!(frame.pts, 100);
        assert_eq!(frame.samples.len(), 4);
    }

    #[cfg(feature = "ffmpeg")]
    #[test]
    fn finishing_the_bridge_applies_the_same_edit_end_to_delayed_output() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/audio/alac-tail.m4a");
        let mut demux = rpv_mp4::Mp4Demuxer::open(&path).unwrap();
        let stream = demux.streams()[0].clone();
        let mut decoder = Decoder::from_demux(&stream, &demux, true).unwrap();
        let mut bridge = Decoder::bridge(&stream, AudioCoding::default()).unwrap();
        bridge.send(&demux.read_packet().unwrap().unwrap()).unwrap();
        decoder.inner = Inner::Bridge(bridge);
        decoder.finish().unwrap();
        let frame = decoder.receive().unwrap().unwrap();
        assert_eq!(frame.samples.len() / 2, 2880);
        assert!(decoder.receive().unwrap().is_none());
    }

    #[test]
    fn container_mp3_trim_does_not_add_xing_lame_priming_twice() {
        let data = include_bytes!("../../rpv-mp3/tests/data/sine.mp3");
        let mut frames = Vec::new();
        let mut offset = 0;
        while offset + 4 <= data.len() {
            let Some(header) = rpv_mp3::Header::parse(&data[offset..]) else {
                offset += 1;
                continue;
            };
            if offset + header.frame_size > data.len() {
                break;
            }
            frames.push((offset, header.frame_size));
            offset += header.frame_size;
        }
        let header = rpv_mp3::Header::parse(&data[frames[0].0..]).unwrap();
        let mut payload = data[frames[0].0..frames[0].0 + frames[0].1].to_vec();
        let tag = 4 + header.side_info_len();
        payload[tag..tag + 4].copy_from_slice(b"Info");
        payload[tag + 4..tag + 8].copy_from_slice(&1u32.to_be_bytes());
        payload[tag + 8..tag + 12].copy_from_slice(&4u32.to_be_bytes());
        payload[tag + 12..tag + 16].copy_from_slice(b"LAME");
        payload[tag + 33..tag + 36].copy_from_slice(&((100u32 << 12) | 1000).to_be_bytes()[1..]);
        for &(at, size) in &frames[1..5] {
            payload.extend_from_slice(&data[at..at + size]);
        }
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/audio/mp3.mka");
        let demux = rpv_mkv::MkvDemuxer::open(&path).unwrap();
        let mut stream = demux.streams()[0].clone();
        stream.sample_rate = 44100;
        stream.channels = header.channels;
        stream.time_base = Rational { num: 1, den: 44100 };
        let packet = Packet {
            stream: stream.index,
            pts: Some(0),
            dts: None,
            duration: None,
            keyframe: true,
            data: payload,
        };
        let mut decoder = Decoder::new(
            &stream,
            Some(AudioTrim {
                start: 2000,
                end: None,
            }),
            true,
        )
        .unwrap();
        decoder.send(&packet, None).unwrap();
        let mut count = 0;
        while let Some(frame) = decoder.receive().unwrap() {
            count += frame.samples.len() / 2;
        }
        assert_eq!(count, 5 * 1152 - 2000);
    }

    #[test]
    fn oversized_pcm_input_is_rejected_before_decode_and_keeps_prior_output() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/audio/pcm.mka");
        let mut demux = rpv_mkv::MkvDemuxer::open(&path).unwrap();
        let stream = demux.streams()[0].clone();
        let packet = demux.read_packet().unwrap().unwrap();
        let mut decoder = Decoder::new(&stream, None, true).unwrap();
        decoder.send(&packet, None).unwrap();
        let mut huge = packet.clone();
        huge.data = vec![0; 8 * 1024 * 1024 + 4];
        assert!(decoder.send(&huge, None).is_err());
        assert_eq!(decoder.receive().unwrap().unwrap().pts, packet.pts.unwrap());
        assert!(decoder.receive().unwrap().is_none());
        decoder.send(&packet, None).unwrap();
        assert!(decoder.receive().unwrap().is_some());
    }

    #[test]
    fn mp4_edit_end_cuts_audio_and_keeps_leading_empty_time() {
        for (name, pts) in [("alac-tail.m4a", 0), ("alac-leading-tail.m4a", 960)] {
            let path = Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("tests/fixtures/audio")
                .join(name);
            let mut demux = rpv_mp4::Mp4Demuxer::open(&path).unwrap();
            let stream = demux.streams()[0].clone();
            let mut decoder = Decoder::from_demux(&stream, &demux, true).unwrap();
            while let Some(packet) = demux.read_packet().unwrap() {
                decoder.send(&packet, None).unwrap();
            }
            decoder.finish().unwrap();
            let first = decoder.receive().unwrap().unwrap();
            assert_eq!(first.pts, pts, "{name}");
            assert_eq!(first.samples.len() / 2, 2880, "{name}");
            assert!(decoder.receive().unwrap().is_none(), "{name}");
            // Reconstructing after a seek must retain the edited presentation end.
            let mut demux = rpv_mp4::Mp4Demuxer::open(&path).unwrap();
            demux.read_packet().unwrap(); // The late packet a seek would resume from.
            let mut decoder = Decoder::from_demux(&stream, &demux, false).unwrap();
            while let Some(packet) = demux.read_packet().unwrap() {
                decoder.send(&packet, None).unwrap();
            }
            decoder.finish().unwrap();
            assert!(
                decoder.receive().unwrap().is_none(),
                "{name}: audio beyond edit after seek"
            );
        }
    }

    #[test]
    fn container_edits_beyond_intrinsic_opus_and_vorbis_delay_are_applied() {
        for (name, trim, extra) in [("opus.mka", 1272, 960), ("vorbis.mka", 384, 256)] {
            let path = Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("tests/fixtures/audio")
                .join(name);
            let mut demux = rpv_mkv::MkvDemuxer::open(&path).unwrap();
            let stream = demux.streams()[0].clone();
            let mut baseline = Decoder::from_demux(&stream, &demux, true).unwrap();
            let mut edited = Decoder::new(
                &stream,
                Some(AudioTrim {
                    start: trim,
                    end: None,
                }),
                true,
            )
            .unwrap();
            let (mut reference, mut actual) = (Vec::new(), Vec::new());
            while let Some(packet) = demux.read_packet().unwrap() {
                for (decoder, samples) in
                    [(&mut baseline, &mut reference), (&mut edited, &mut actual)]
                {
                    decoder
                        .send(&packet, demux.packet_discard_padding())
                        .unwrap();
                    while let Some(frame) = decoder.receive().unwrap() {
                        samples.extend(frame.samples);
                    }
                }
            }
            assert_eq!(actual.len() + extra * 2, reference.len(), "{name}");
            assert_eq!(actual, reference[extra * 2..], "{name}");
        }
    }

    #[cfg(feature = "ffmpeg")]
    #[test]
    fn unsupported_opus_mapping_fallback_preserves_priming_padding_and_seek() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/audio/opus.mka");
        let mut demux = rpv_mkv::MkvDemuxer::open(&path).unwrap();
        let mut stream = demux.streams()[0].clone();
        stream.time_base = Rational { num: 1, den: 48000 };
        assert_eq!(stream.extradata.len(), 19);
        stream.extradata[18] = 255;
        stream.extradata.extend_from_slice(&[1, 1, 0, 1]);
        let mut packet = demux.read_packet().unwrap().unwrap();
        packet.pts = Some(0);
        packet.duration = None;
        for (at_start, pts, count) in [(true, 312, 552), (false, 0, 864)] {
            let mut decoder = Decoder::new(&stream, None, at_start).unwrap();
            decoder.send(&packet, Some(2_000_000)).unwrap();
            assert_eq!(decoder.backend(), "ffmpeg");
            let frame = decoder.receive().unwrap().unwrap();
            assert_eq!(frame.pts, pts);
            assert_eq!(frame.samples.len() / 2, count);
            assert!(decoder.receive().unwrap().is_none());
        }
    }

    #[test]
    fn mp4_edit_ticks_are_converted_to_samples_before_audio_trim() {
        let path =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/audio/alac-timescale.m4a");
        let mut demux = rpv_mp4::Mp4Demuxer::open(&path).unwrap();
        let stream = demux.streams()[0].clone();
        assert_eq!(stream.time_base.den, 96000);
        assert_eq!(stream.sample_rate, 48000);
        let trim = demux.audio_trim(stream.index).unwrap();
        assert_eq!(trim.start, 4800);
        let mut decoder = Decoder::new(&stream, Some(trim), true).unwrap();
        while let Some(packet) = demux.read_packet().unwrap() {
            decoder.send(&packet, None).unwrap();
        }
        let frame = decoder.receive().unwrap().unwrap();
        assert_eq!(frame.samples.len() / 2, 960);
        assert_eq!(frame.pts, 0);
        assert!(decoder.receive().unwrap().is_none());
    }

    #[test]
    fn aiff_keeps_center_dialogue_and_obeys_explicit_channel_layouts() {
        fn stereo(samples: &[i16], layout: Option<u32>) -> Vec<f32> {
            let mut data = b"FORM\0\0\0\0AIFFCOMM\0\0\0\x12".to_vec();
            data.extend((samples.len() as u16).to_be_bytes());
            data.extend(b"\0\0\0\x01\0\x10\x40\x0e\xac\x44\0\0\0\0\0\0SSND");
            data.extend((8 + 2 * samples.len() as u32).to_be_bytes());
            data.extend([0; 8]);
            for sample in samples {
                data.extend(sample.to_be_bytes());
            }
            if let Some(tag) = layout {
                data.extend(b"CHAN\0\0\0\x0c");
                data.extend(tag.to_be_bytes());
                data.extend([0; 8]);
            }
            let size = (data.len() - 8) as u32;
            data[4..8].copy_from_slice(&size.to_be_bytes());
            let mut demux = rpv_pcm::WavDemuxer::from_bytes(data).unwrap();
            let mut decoder = Decoder::from_demux(&demux.streams()[0], &demux, true).unwrap();
            decoder
                .send(&demux.read_packet().unwrap().unwrap(), None)
                .unwrap();
            decoder.receive().unwrap().unwrap().samples
        }
        let voice = stereo(&[0, 0, 16384], None);
        assert!(voice[0] > 0.3 && voice[0] == voice[1]);
        let right = stereo(&[0, 0, 0, 16384, 0, 0], None);
        assert_eq!(right, [0.0, 0.5]);
        // In explicit MPEG 5.1 A the fourth channel is LFE.
        assert_eq!(stereo(&[0, 0, 0, 16384, 0, 0], Some(0x790006)), [0.0, 0.0]);
    }

    #[test]
    fn receive_with_mask_preserves_multichannel_frames_for_surround_output() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/audio");
        for (name, min_channels) in [("center51.mka", 6_u16), ("center30.mka", 3_u16)] {
            let path = root.join(name);
            let mut demux = rpv_mkv::MkvDemuxer::open(&path).unwrap();
            let stream = demux.streams()[0].clone();
            let mut decoder = Decoder::from_demux(&stream, &demux, true).unwrap();
            let mut saw = false;
            while let Some(packet) = demux.read_packet().unwrap() {
                decoder.send(&packet, None).unwrap();
                while let Some((frame, mask)) = decoder.receive_with_mask().unwrap() {
                    assert!(
                        frame.channels >= min_channels,
                        "{name}: expected >= {min_channels} ch, got {}",
                        frame.channels
                    );
                    assert_eq!(mask.count_ones(), u32::from(frame.channels));
                    saw = true;
                }
            }
            assert!(saw, "{name}: decoded no frames");
        }
        // AAC 5.1 in MOV also preserves all 6 channels natively.
        let mov = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../test-data/mov-aac51.mov");
        let mut demux = rpv_mp4::Mp4Demuxer::open(&mov).unwrap();
        let stream = demux
            .streams()
            .iter()
            .find(|s| s.kind == StreamKind::Audio)
            .unwrap()
            .clone();
        let mut decoder = Decoder::from_demux(&stream, &demux, true).unwrap();
        let mut saw = false;
        while let Some(packet) = demux.read_packet().unwrap() {
            if packet.stream != stream.index {
                continue;
            }
            decoder.send(&packet, None).unwrap();
            while let Some((frame, mask)) = decoder.receive_with_mask().unwrap() {
                assert_eq!(frame.channels, 6);
                assert_eq!(mask.count_ones(), 6);
                saw = true;
            }
        }
        assert!(saw, "mov-aac51.mov decoded no frames");
    }

    #[test]
    fn native_multi_au_packets_reject_unbounded_expansion() {
        for name in ["ac3.mka", "flac.mka", "mp3.mka", "dts.mka", "truehd.mka"] {
            let path = Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("tests/fixtures/audio")
                .join(name);
            let mut demux = rpv_mkv::MkvDemuxer::open(&path).unwrap();
            let stream = demux.streams()[0].clone();
            let mut decoder: Box<dyn AudioDecoder> = match stream.codec {
                Codec::Ac3 => Box::new(rpv_ac3::Decoder::new(&stream).unwrap()),
                Codec::Flac => Box::new(rpv_flac::Decoder::new(&stream).unwrap()),
                Codec::Mp3 => Box::new(rpv_mp3::Decoder::new(&stream).unwrap()),
                Codec::Dts => Box::new(rpv_dts::Decoder::new(&stream).unwrap()),
                Codec::TrueHd => Box::new(rpv_truehd::Decoder::new(&stream).unwrap()),
                _ => unreachable!(),
            };
            let mut packet = demux.read_packet().unwrap().unwrap();
            packet.data = packet.data.repeat(66);
            assert!(decoder.send(&packet).is_err(), "{name}");
            let mut frames = 0;
            while decoder.receive().unwrap().is_some() {
                frames += 1;
            }
            assert!(frames <= 64, "{name}: {frames}");
        }
    }

    #[test]
    fn same_channel_count_layout_changes_keep_each_frames_center() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/audio");
        let mut center = rpv_mkv::MkvDemuxer::open(&root.join("center30.mka")).unwrap();
        let mut lfe = rpv_mkv::MkvDemuxer::open(&root.join("lfe21.mka")).unwrap();
        let stream = center.streams()[0].clone();
        let mut packet = center.read_packet().unwrap().unwrap();
        packet
            .data
            .extend_from_slice(&lfe.read_packet().unwrap().unwrap().data);
        let mut decoder = Decoder::new(&stream, None, true).unwrap();
        decoder.send(&packet, None).unwrap();
        assert_eq!(decoder.backend(), "native");
        let first = decoder.receive().unwrap().unwrap();
        let second = decoder.receive().unwrap().unwrap();
        assert!(first.samples.iter().any(|sample| sample.abs() > 0.01));
        #[cfg(not(windows))]
        {
            let mut bridge = rpv_bridge::BridgeAudioDecoder::new(&stream).unwrap();
            bridge.send(&packet).unwrap();
            let reference_first = bridge.receive().unwrap().unwrap();
            let reference_second = bridge.receive().unwrap().unwrap();
            for (frame, reference) in [(&first, &reference_first), (&second, &reference_second)] {
                assert_eq!(frame.samples.len(), reference.samples.len());
                assert!(
                    frame
                        .samples
                        .iter()
                        .zip(&reference.samples)
                        .all(|(a, b)| (a - b).abs() < 3e-5)
                );
            }
        }
        #[cfg(windows)]
        {
            let mut c_alone = rpv_mkv::MkvDemuxer::open(&root.join("center30.mka")).unwrap();
            let mut l_alone = rpv_mkv::MkvDemuxer::open(&root.join("lfe21.mka")).unwrap();
            let mut d_c = Decoder::new(&c_alone.streams()[0], None, true).unwrap();
            d_c.send(&c_alone.read_packet().unwrap().unwrap(), None)
                .unwrap();
            let reference_first = d_c.receive().unwrap().unwrap();
            let mut d_l = Decoder::new(&l_alone.streams()[0], None, true).unwrap();
            d_l.send(&l_alone.read_packet().unwrap().unwrap(), None)
                .unwrap();
            let reference_second = d_l.receive().unwrap().unwrap();
            for (frame, reference) in [(&first, &reference_first), (&second, &reference_second)] {
                assert_eq!(frame.samples.len(), reference.samples.len());
                assert!(
                    frame
                        .samples
                        .iter()
                        .zip(&reference.samples)
                        .all(|(a, b)| (a - b).abs() < 3e-5)
                );
            }
        }
        assert!(decoder.receive().unwrap().is_none());
    }

    #[test]
    fn overflowing_aac_packet_cannot_leak_samples_into_the_next_packet() {
        let adts = include_bytes!("../../rpv-aac/tests/data/mono.aac");
        let length = (usize::from(adts[3] & 3) << 11)
            | (usize::from(adts[4]) << 3)
            | usize::from(adts[5] >> 5);
        let frame = &adts[..length];
        let stream = StreamInfo {
            index: 0,
            kind: StreamKind::Audio,
            codec: Codec::Aac,
            time_base: Rational { num: 1, den: 48000 },
            language: None,
            title: None,
            default: true,
            forced: false,
            extradata: vec![],
            width: 0,
            height: 0,
            sample_rate: 48000,
            channels: 2,
        };
        for (count, queued) in [(66, false), (64, true)] {
            let mut decoder = Decoder::new(&stream, None, true).unwrap();
            let mut packet = Packet {
                stream: 0,
                pts: Some(0),
                dts: None,
                duration: None,
                keyframe: true,
                data: frame.to_vec(),
            };
            if queued {
                decoder.send(&packet, None).unwrap();
            }
            packet.data = frame.repeat(count);
            assert!(decoder.send(&packet, None).is_err());
            if queued {
                assert_eq!(decoder.receive().unwrap().unwrap().pts, 0);
            }
            assert!(decoder.receive().unwrap().is_none());
            packet.data = frame.to_vec();
            packet.pts = Some(100000);
            decoder.send(&packet, None).unwrap();
            let output = decoder.receive().unwrap().unwrap();
            assert_eq!(output.pts, 100000);
            assert!(decoder.receive().unwrap().is_none());
        }
    }

    #[test]
    fn missing_aac_pts_continue_in_a_non_unit_time_base() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/audio/aac.mka");
        let mut demux = rpv_mkv::MkvDemuxer::open(&path).unwrap();
        let mut stream = demux.streams()[0].clone();
        stream.time_base = Rational { num: 2, den: 48000 };
        let mut decoder = Decoder::new(&stream, None, true).unwrap();
        let packet = demux.read_packet().unwrap().unwrap();
        let mut first = packet.clone();
        first.pts = Some(512);
        decoder.send(&first, None).unwrap();
        decoder.receive().unwrap();
        let mut second = packet;
        second.pts = None;
        decoder.send(&second, None).unwrap();
        assert_eq!(decoder.receive().unwrap().unwrap().pts, 1024);
    }

    #[test]
    fn partial_aac_priming_moves_pts_by_the_trimmed_samples() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/audio/aac.mka");
        let mut demux = rpv_mkv::MkvDemuxer::open(&path).unwrap();
        let mut stream = demux.streams()[0].clone();
        stream.time_base = Rational { num: 1, den: 48000 };
        let mut decoder = rpv_aac::Decoder::new(&stream).unwrap();
        decoder.set_trim(2112, None);
        for index in 0..3 {
            let mut packet = demux.read_packet().unwrap().unwrap();
            packet.pts = Some(index * 1024);
            decoder.send(&packet).unwrap();
        }
        let frame = decoder.receive().unwrap().unwrap();
        assert_eq!(frame.pts, 2112);
        assert_eq!(frame.samples.len() / 2, 960);
    }

    #[cfg(feature = "ffmpeg")]
    #[test]
    fn unsupported_layout_fallback_does_not_lose_head_trim() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/audio/pcm.mka");
        let demux = rpv_mkv::MkvDemuxer::open(&path).unwrap();
        let mut stream = demux.streams()[0].clone();
        stream.channels = 6;
        stream.time_base = Rational { num: 1, den: 48000 };
        let mut decoder = Decoder::new(
            &stream,
            Some(AudioTrim {
                start: 256,
                end: None,
            }),
            true,
        )
        .unwrap();
        let packet = Packet {
            stream: 0,
            pts: Some(0),
            dts: None,
            duration: None,
            keyframe: true,
            data: vec![0; 512 * 6 * 3],
        };
        decoder.send(&packet, None).unwrap();
        assert_eq!(decoder.backend(), "ffmpeg");
        let frame = decoder.receive().unwrap().unwrap();
        assert_eq!(frame.samples.len() / 2, 256);
        assert_eq!(frame.pts, 256);
    }

    #[test]
    fn native_surround_preserves_the_center_in_the_stereo_mix() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/audio/center51.mka");
        let mut demux = rpv_mkv::MkvDemuxer::open(&path).unwrap();
        let stream = demux.streams()[0].clone();
        let mut decoder = Decoder::new(&stream, None, true).unwrap();
        let packet = demux.read_packet().unwrap().unwrap();
        decoder.send(&packet, None).unwrap();
        let frame = decoder.receive().unwrap().unwrap();
        assert_eq!(frame.channels, 2);
        assert!(
            frame
                .samples
                .iter()
                .all(|sample| (*sample - 0.088388346).abs() < 1e-7)
        );
    }

    #[test]
    #[ignore = "CPU PCM oracle needs system FFmpeg; inputs are versioned fixtures"]
    fn native_audio_samples_match_the_bridge_oracle() {
        for name in [
            "aac.mka",
            "ac3.mka",
            "eac3.mka",
            "flac.mka",
            "mp3.mka",
            "mp2.mka",
            "vorbis.mka",
            "opus.mka",
            "opus.ogg",
            "pcm.mka",
            "alac.m4a",
            "alac-timescale.m4a",
            "dts.mka",
            "truehd.mka",
            "truehd-short-tail.mka",
            "center51.mka",
            "mono.mka",
            "container.asf",
            "wma.avi",
            "wma.mka",
            "wma-lsp-reservoir.asf",
            "wmav1-lsp-reservoir.asf",
            "amr-nb.amr",
            "amr-wb.3gp",
            "speex-sine.spx",
        ] {
            let path = Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("tests/fixtures/audio")
                .join(name);
            let mut source = crate::playback_source::open(&path).unwrap();
            let stream = source
                .demux
                .streams()
                .iter()
                .find(|s| s.kind == StreamKind::Audio)
                .unwrap()
                .clone();
            let mut decoder = Decoder::from_demux(&stream, source.demux.as_ref(), true).unwrap();
            let mut samples = Vec::new();
            while let Some(packet) = source.demux.read_packet().unwrap() {
                // `container.asf` also carries video.
                if packet.stream != stream.index {
                    continue;
                }
                decoder
                    .send(&packet, source.demux.packet_discard_padding())
                    .unwrap();
                assert_eq!(decoder.backend(), "native", "{name}");
                while let Some(frame) = decoder.receive().unwrap() {
                    assert_eq!(frame.channels, 2);
                    samples.extend(frame.samples);
                }
            }
            decoder.finish().unwrap();
            while let Some(frame) = decoder.receive().unwrap() {
                samples.extend(frame.samples);
            }
            let mut command = std::process::Command::new(ffmpeg_bin());
            command.args(["-v", "error", "-threads", "1"]);
            // MOV's edit-list skip counter uses ticks as samples in FFmpeg 8/9.
            // Decode the unedited payload, then apply the independently specified
            // 100 ms / 4800-sample edit instead of inheriting that demuxer bug.
            if name == "alac-timescale.m4a" {
                command.args(["-ignore_editlist", "1"]);
            }
            if name.starts_with("opus.") {
                command.args(["-c:a", "opus"]);
            }
            command.arg("-i").arg(&path);
            if name == "alac-timescale.m4a" {
                command.args(["-af", "atrim=start_sample=4800"]);
            }
            let output = command
                .args(["-map", "0:a:0", "-ac", "2", "-f", "f32le", "-"])
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{name}: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            let reference: Vec<f32> = output
                .stdout
                .as_chunks::<4>()
                .0
                .iter()
                .map(|b| f32::from_le_bytes(*b))
                .collect();
            assert_eq!(samples.len(), reference.len(), "{name}: sample count");
            assert!(!samples.is_empty());
            assert!(
                samples
                    .iter()
                    .chain(&reference)
                    .all(|sample| sample.is_finite())
            );
            let peak = samples
                .iter()
                .zip(&reference)
                .map(|(a, b)| (a - b).abs())
                .fold(0.0f32, f32::max);
            let mse = samples
                .iter()
                .zip(&reference)
                .map(|(a, b)| f64::from(a - b).powi(2))
                .sum::<f64>()
                / samples.len() as f64;
            let energy = reference
                .iter()
                .map(|sample| f64::from(*sample).powi(2))
                .sum::<f64>()
                / reference.len() as f64;
            let limit = if name.starts_with("mp2") {
                1e-4
            } else if name.starts_with("mp3") {
                1.0 / 32768.0 + 1e-7
            } else if name.starts_with("aac") {
                2e-5
            } else if name.starts_with("ac3") {
                3e-5
            } else if name.starts_with("opus") {
                0.02
            } else {
                2e-6
            };
            eprintln!(
                "{name}: samples={}, peak={peak:.9}, rms={:.9}, relative={:.9}",
                samples.len(),
                mse.sqrt(),
                (mse / energy.max(1e-30)).sqrt()
            );
            assert!(peak <= limit, "{name}: peak {peak}");
            if name.starts_with("mp2") {
                assert!(mse.sqrt() < 2e-5);
                assert!(samples.iter().zip(&reference).all(|(a, b)| {
                    ((a * 32768.0).round() as i32 - (b * 32768.0).round() as i32).abs() <= 1
                }));
            }
            if name.starts_with("opus") {
                assert!(mse.sqrt() < 1e-4 && (mse / energy.max(1e-30)).sqrt() < 1e-3);
            }
        }
    }

    /// Decodes `path` with the player's decoder selection and with the FFmpeg bridge reading
    /// the same file; returns `(native samples, bridge samples)` and checks both backends.
    fn native_and_bridge_pcm(path: &Path, codec: &str) -> (Vec<f32>, Vec<f32>) {
        player_and_bridge_pcm(path, codec, "native")
    }

    /// The player's decode of `path`, whose decoder starts on `backend`, and the bridge's.
    fn player_and_bridge_pcm(path: &Path, codec: &str, backend: &str) -> (Vec<f32>, Vec<f32>) {
        let (player, bridge, _) = player_bridge_and_final_backend(path, codec, backend);
        (player, bridge)
    }

    fn ffmpeg_bin() -> std::ffi::OsString {
        std::env::var_os("RPV_FFMPEG").unwrap_or_else(|| {
            if cfg!(windows) {
                "ffmpeg".into()
            } else {
                "/usr/bin/ffmpeg".into()
            }
        })
    }

    fn ffmpeg_cli_pcm(path: &Path) -> Vec<f32> {
        let output = std::process::Command::new(ffmpeg_bin())
            .args(["-nostdin", "-v", "error", "-threads", "1", "-i"])
            .arg(path)
            .args(["-map", "0:a:0", "-ac", "2", "-f", "f32le", "-"])
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}: {}",
            path.display(),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(output.stdout.len().is_multiple_of(4), "{}", path.display());
        output
            .stdout
            .as_chunks::<4>()
            .0
            .iter()
            .map(|b| f32::from_le_bytes(*b))
            .collect()
    }

    /// As `player_and_bridge_pcm`, with the backend the player's decoder ended on.
    #[cfg(not(windows))]
    fn player_bridge_and_final_backend(
        path: &Path,
        codec: &str,
        backend: &str,
    ) -> (Vec<f32>, Vec<f32>, &'static str) {
        let mut source = crate::playback_source::open(path).unwrap();
        let mut reference = rpv_bridge::BridgeDemuxer::open(path).unwrap();
        let audio = |streams: &[StreamInfo]| {
            streams
                .iter()
                .find(|s| s.kind == StreamKind::Audio)
                .unwrap()
                .clone()
        };
        let info = audio(source.demux.streams());
        let expected = audio(reference.streams());
        assert_eq!(info.codec, Codec::Other(codec.into()), "{path:?}");
        assert_eq!(expected.codec, info.codec, "{path:?}");
        let mut actual = Decoder::from_demux(&info, source.demux.as_ref(), true).unwrap();
        assert_eq!(actual.backend(), backend, "{path:?}");
        let mut oracle = Decoder::from_demux(&expected, &reference, true).unwrap();
        oracle.inner = Decoder::oracle(&expected, reference.audio_coding(expected.index)).unwrap();
        assert_eq!(oracle.backend(), "ffmpeg");
        let mut outputs = Vec::new();
        for (decoder, demux, index) in [
            (&mut actual, source.demux.as_mut(), info.index),
            (
                &mut oracle,
                &mut reference as &mut dyn Demuxer,
                expected.index,
            ),
        ] {
            let mut pcm = Vec::new();
            while let Some(packet) = demux.read_packet().unwrap() {
                if packet.stream == index {
                    decoder.send(&packet, None).unwrap();
                    while let Some(frame) = decoder.receive().unwrap() {
                        assert_eq!(frame.channels, 2);
                        pcm.extend(frame.samples);
                    }
                }
            }
            decoder.finish().unwrap();
            while let Some(frame) = decoder.receive().unwrap() {
                pcm.extend(frame.samples);
            }
            outputs.push(pcm);
        }
        let reference = outputs.pop().unwrap();
        (outputs.pop().unwrap(), reference, actual.backend())
    }

    #[cfg(windows)]
    fn player_bridge_and_final_backend(
        path: &Path,
        codec: &str,
        backend: &str,
    ) -> (Vec<f32>, Vec<f32>, &'static str) {
        let mut source = crate::playback_source::open(path).unwrap();
        let info = source
            .demux
            .streams()
            .iter()
            .find(|s| s.kind == StreamKind::Audio)
            .unwrap()
            .clone();
        assert_eq!(info.codec, Codec::Other(codec.into()), "{path:?}");
        let mut actual = Decoder::from_demux(&info, source.demux.as_ref(), true).unwrap();
        assert_eq!(actual.backend(), backend, "{path:?}");
        let mut pcm = Vec::new();
        while let Some(packet) = source.demux.read_packet().unwrap() {
            if packet.stream == info.index {
                actual.send(&packet, None).unwrap();
                while let Some(frame) = actual.receive().unwrap() {
                    assert_eq!(frame.channels, 2);
                    pcm.extend(frame.samples);
                }
            }
        }
        actual.finish().unwrap();
        while let Some(frame) = actual.receive().unwrap() {
            pcm.extend(frame.samples);
        }
        let reference = ffmpeg_cli_pcm(path);
        (pcm, reference, actual.backend())
    }

    #[cfg(not(windows))]
    #[test]
    fn ffmpeg_cli_pcm_matches_bridge_across_codec_families() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        for (rel, codec, tol) in [
            ("tests/fixtures/audio/adpcm-ms.avi", "adpcm_ms", 0.0f32),
            ("tests/fixtures/audio/container.asf", "wmav2", 2e-6),
            ("tests/fixtures/audio/tta-stereo16.tta", "tta", 0.0),
            ("tests/fixtures/audio/wavpack-stereo16.wv", "wavpack", 0.0),
            ("tests/fixtures/audio/wavpack-dsd.wv", "wavpack", 0.0),
            (
                "../rpv-dsd/tests/data/stereo-lsbf.dsf",
                "dsd_lsbf_planar",
                0.0,
            ),
            ("../rpv-dsd/tests/data/surround51.dff", "dsd_msbf", 0.0),
            ("tests/fixtures/audio/ape-stereo16.ape", "ape", 0.0),
            ("../rpv-ape/tests/data/old/v3800-c2000.ape", "ape", 0.0),
            ("tests/fixtures/audio/amr-nb.amr", "amr_nb", 0.0),
            ("../rpv-wma/tests/data/pro-48k-7.1.wma", "wmapro", 2e-6),
            (
                "../rpv-wma/tests/data/lossless-44k-16bit.wma",
                "wmalossless",
                0.0,
            ),
            (
                "../rpv-wma/tests/data/voice-8k-cbr-7k.wma",
                "wmavoice",
                1e-4,
            ),
            ("../rpv-speex/tests/data/wb-vbr.spx", "speex", 0.0),
            ("tests/fixtures/audio/mp1.mka", "mp1", 1e-4),
        ] {
            let path = root.join(rel);
            let (native, bridge, _) = player_bridge_and_final_backend(&path, codec, "native");
            let cli = ffmpeg_cli_pcm(&path);
            assert_eq!(cli.len(), bridge.len(), "{rel}: cli vs bridge length");
            let peak_cli_bridge = cli
                .iter()
                .zip(&bridge)
                .map(|(a, b)| (a - b).abs())
                .fold(0.0f32, f32::max);
            assert!(
                peak_cli_bridge <= tol,
                "{rel}: cli vs bridge peak {peak_cli_bridge} > {tol}"
            );
            assert_eq!(native.len(), cli.len(), "{rel}: native vs cli length");
            let peak_native_cli = native
                .iter()
                .zip(&cli)
                .map(|(a, b)| (a - b).abs())
                .fold(0.0f32, f32::max);
            assert!(
                peak_native_cli <= tol,
                "{rel}: native vs cli peak {peak_native_cli} > {tol}"
            );
        }
    }

    #[test]
    fn adpcm_in_wav_avi_matroska_and_asf_decodes_natively_and_equals_the_bridge() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/audio");
        for (name, codec) in [
            ("adpcm-ima.wav", "adpcm_ima_wav"),
            ("adpcm-ms.wav", "adpcm_ms"),
            ("adpcm-ima.avi", "adpcm_ima_wav"),
            ("adpcm-ms.avi", "adpcm_ms"),
            ("adpcm-ima.mka", "adpcm_ima_wav"),
            ("adpcm-ms.mka", "adpcm_ms"),
            ("adpcm-ms.asf", "adpcm_ms"),
        ] {
            let (native, bridge) = native_and_bridge_pcm(&root.join(name), codec);
            assert!(native.len() > 1000, "{name}");
            assert!(native.iter().any(|sample| sample.abs() > 0.1), "{name}");
            assert_eq!(native, bridge, "{name}");
        }
    }

    /// One file per uncompressed-sound defect once found (A-law, µ-law, 64 bit, DVD LPCM, the
    /// container bit depth of AVI, ASF and Matroska), from `generate-pcm-matrix.sh --fixtures`.
    #[cfg(feature = "ffmpeg")]
    #[test]
    fn pcm_fixtures_decode_natively_and_equal_the_bridge() {
        pcm_files_decode_natively_and_equal_the_bridge(
            &Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/pcm"),
        );
    }

    /// Uncompressed sound in every container the player reads: each file written by
    /// `scripts/generate-pcm-matrix.sh` (in `RPV_PCM_MATRIX`, default `target/pcm-matrix`).
    #[cfg(feature = "ffmpeg")]
    #[test]
    #[ignore = "needs the output of scripts/generate-pcm-matrix.sh"]
    fn pcm_matrix_decodes_natively_and_equals_the_bridge() {
        let dir = std::env::var_os("RPV_PCM_MATRIX")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| {
                Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/pcm-matrix")
            });
        pcm_files_decode_natively_and_equal_the_bridge(&dir);
    }

    /// Every media file in `dir` must decode on the native path, with FFmpeg's sample count and
    /// FFmpeg's samples; all files run before the verdict so one report lists every failure.
    #[cfg(feature = "ffmpeg")]
    fn pcm_files_decode_natively_and_equal_the_bridge(dir: &Path) {
        let mut files: Vec<_> = std::fs::read_dir(dir)
            .unwrap_or_else(|error| panic!("{dir:?}: {error}"))
            .map(|entry| entry.unwrap().path())
            .filter(|path| path.extension().is_some_and(|ext| ext != "txt"))
            .collect();
        files.sort();
        assert!(!files.is_empty(), "{dir:?} is empty");
        let mut failures = Vec::new();
        for path in &files {
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            let verdict =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| pcm_matrix_case(path)))
                    .unwrap_or_else(|panic| {
                        Err(panic
                            .downcast_ref::<String>()
                            .cloned()
                            .or_else(|| panic.downcast_ref::<&str>().map(|s| s.to_string()))
                            .unwrap_or_else(|| "panic".into()))
                    });
            match verdict {
                Ok(summary) => eprintln!("PCM-MATRIX ok\t{name}\t{summary}"),
                Err(reason) => {
                    eprintln!("PCM-MATRIX FAIL\t{name}\t{reason}");
                    failures.push(format!("{name}: {reason}"));
                }
            }
        }
        assert!(
            failures.is_empty(),
            "{} of {} failed:\n{}",
            failures.len(),
            files.len(),
            failures.join("\n")
        );
    }

    /// One matrix file: native demux and decode against the bridge demux and FFmpeg decode.
    #[cfg(feature = "ffmpeg")]
    fn pcm_matrix_case(path: &Path) -> std::result::Result<String, String> {
        let mut source =
            crate::playback_source::open(path).map_err(|error| format!("open: {error}"))?;
        let mut reference = rpv_bridge::BridgeDemuxer::open(path)
            .map_err(|error| format!("bridge open: {error}"))?;
        let audio = |streams: &[StreamInfo]| {
            streams
                .iter()
                .find(|s| s.kind == StreamKind::Audio)
                .cloned()
        };
        let info = audio(source.demux.streams()).ok_or("no native audio stream")?;
        let expected = audio(reference.streams()).ok_or("no bridge audio stream")?;
        let mut actual = Decoder::from_demux(&info, source.demux.as_ref(), true)
            .map_err(|error| format!("{:?}: decoder: {error}", info.codec))?;
        if actual.backend() != "native" {
            return Err(format!("{:?} falls back to FFmpeg", info.codec));
        }
        let mut oracle = Decoder::from_demux(&expected, &reference, true).unwrap();
        oracle.inner = Decoder::oracle(&expected, reference.audio_coding(expected.index)).unwrap();
        // Real library files: compare only the first RPV_PCM_MATRIX_SECONDS of sound.
        let seconds: Option<i64> = std::env::var("RPV_PCM_MATRIX_SECONDS")
            .ok()
            .and_then(|value| value.parse().ok());
        let mut outputs = Vec::new();
        for (decoder, demux, index) in [
            (&mut actual, source.demux.as_mut(), info.index),
            (
                &mut oracle,
                &mut reference as &mut dyn Demuxer,
                expected.index,
            ),
        ] {
            let mut pcm = Vec::new();
            while let Some(packet) = demux
                .read_packet()
                .map_err(|error| format!("read: {error}"))?
            {
                if packet.stream == index {
                    let tb = demux
                        .streams()
                        .iter()
                        .find(|s| s.index == index)
                        .unwrap()
                        .time_base;
                    if let (Some(limit), Some(pts)) = (seconds, packet.pts)
                        && i128::from(pts) * i128::from(tb.num)
                            > i128::from(limit) * i128::from(tb.den)
                    {
                        break;
                    }
                    decoder
                        .send(&packet, None)
                        .map_err(|error| format!("decode: {error}"))?;
                    while let Some(frame) = decoder.receive().map_err(|e| e.to_string())? {
                        pcm.extend(frame.samples);
                    }
                }
            }
            decoder
                .finish()
                .map_err(|error| format!("finish: {error}"))?;
            while let Some(frame) = decoder.receive().map_err(|e| e.to_string())? {
                pcm.extend(frame.samples);
            }
            outputs.push(pcm);
        }
        if actual.backend() != "native" {
            return Err(format!(
                "{:?} falls back to FFmpeg while decoding",
                info.codec
            ));
        }
        if seconds.is_some() {
            let common = outputs[0].len().min(outputs[1].len());
            outputs.iter_mut().for_each(|pcm| pcm.truncate(common));
        }
        let (native, bridge) = (&outputs[0], &outputs[1]);
        let codec = format!("{:?}", info.codec);
        if native.len() != bridge.len() {
            return Err(format!(
                "{codec}: {} stereo samples, FFmpeg {}",
                native.len() / 2,
                bridge.len() / 2
            ));
        }
        if !native.iter().any(|sample| sample.abs() > 0.05) {
            return Err(format!("{codec}: silent"));
        }
        let (worst, at) = native
            .iter()
            .zip(bridge)
            .map(|(a, b)| (a - b).abs())
            .enumerate()
            .fold(
                (0f32, 0),
                |best, (i, d)| if d > best.0 { (d, i) } else { best },
            );
        if worst > 0.0 {
            return Err(format!(
                "{codec}: differs by up to {worst:e} (stereo sample {}, native {} FFmpeg {})",
                at / 2,
                native[at],
                bridge[at]
            ));
        }
        Ok(format!(
            "{codec}, {} stereo samples equal",
            native.len() / 2
        ))
    }

    #[cfg(not(feature = "ffmpeg"))]
    #[test]
    fn without_ffmpeg_an_audio_codec_without_a_native_path_is_named_in_the_error() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/audio/adpcm-ms.avi");
        let source = crate::playback_source::open(&path).unwrap();
        let info = source
            .demux
            .streams()
            .iter()
            .find(|s| s.kind == StreamKind::Audio)
            .unwrap()
            .clone();
        match Decoder::with_coding(&info, None, true, AudioCoding::default()) {
            Err(Error::Unsupported(message)) => assert!(
                message.starts_with(crate::ffmpeg::WITHOUT_FFMPEG)
                    && message.contains("adpcm_ms")
                    && message.contains("block alignment"),
                "{message}"
            ),
            Err(error) => panic!("{error}"),
            Ok(decoder) => panic!("decoded through {}", decoder.backend()),
        }
    }

    #[cfg(feature = "ffmpeg")]
    #[test]
    fn adpcm_without_block_alignment_falls_back_to_the_bridge() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/audio/adpcm-ms.avi");
        let source = crate::playback_source::open(&path).unwrap();
        let info = source
            .demux
            .streams()
            .iter()
            .find(|s| s.kind == StreamKind::Audio)
            .unwrap()
            .clone();
        let decoder = Decoder::with_coding(&info, None, true, AudioCoding::default()).unwrap();
        assert_eq!(decoder.backend(), "ffmpeg");
        let mut info = info;
        info.channels = 6;
        let coding = source.demux.audio_coding(info.index);
        assert!(coding.block_align > 0);
        let decoder = Decoder::with_coding(&info, None, true, coding).unwrap();
        assert_eq!(decoder.backend(), "ffmpeg");
    }

    #[test]
    fn tta_surround_decodes_natively() {
        let path =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/audio/tta-surround16.tta");
        let source = crate::playback_source::open(&path).unwrap();
        let info = source
            .demux
            .streams()
            .iter()
            .find(|s| s.kind == StreamKind::Audio)
            .unwrap()
            .clone();
        assert_eq!(info.channels, 6);
        let decoder = Decoder::from_demux(&info, source.demux.as_ref(), true).unwrap();
        assert_eq!(decoder.backend(), "native");
        assert_eq!(decoder.layout(6), Some(0x003f));
    }

    #[cfg(feature = "ffmpeg")]
    #[test]
    fn tta_decodes_natively_and_equals_the_bridge() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/audio");
        for name in [
            "tta-mono8.tta",
            "tta-stereo16.tta",
            "tta-stereo24.tta",
            "tta-surround16.tta",
        ] {
            let (native, bridge) = native_and_bridge_pcm(&root.join(name), "tta");
            assert!(native.len() > 4000, "{name}");
            assert_eq!(native, bridge, "{name}");
        }
    }

    #[test]
    fn wavpack_in_wv_and_matroska_decodes_natively_and_equals_the_bridge() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/audio");
        for name in [
            "wavpack-stereo16.wv",
            "wavpack-stereo24.wv",
            "wavpack-mono8.wv",
            "wavpack-float.wv",
            "wavpack-hybrid.wv",
            "wavpack-stereo16.mka",
            "wavpack-stereo24.mka",
        ] {
            let path = root.join(name);
            let container = crate::playback_source::open(&path).unwrap().backend;
            assert_eq!(container, "native", "{name}");
            let (native, bridge) = native_and_bridge_pcm(&path, "wavpack");
            assert!(native.len() > 4000, "{name}");
            assert_eq!(native, bridge, "{name}");
        }
    }

    #[test]
    fn wavpack_surround_decodes_natively() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/audio");
        let wv_dsd_surround =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../rpv-wavpack/tests/data/dsd-surround.wv");
        let cases = [
            root.join("wavpack-surround.wv"),
            root.join("wavpack-surround.mka"),
            wv_dsd_surround,
        ];
        for path in cases {
            let label = path.file_name().unwrap().to_string_lossy().into_owned();
            let mut source = crate::playback_source::open(&path).unwrap();
            assert_eq!(source.backend, "native", "{label}");
            let info = source
                .demux
                .streams()
                .iter()
                .find(|s| s.kind == StreamKind::Audio)
                .unwrap()
                .clone();
            let mut decoder = Decoder::from_demux(&info, source.demux.as_ref(), true).unwrap();
            assert_eq!(decoder.backend(), "native", "{label}");
            let mut decoded_samples = 0usize;
            while let Some(pkt) = source.demux.read_packet().unwrap() {
                if pkt.stream != info.index {
                    continue;
                }
                decoder
                    .send(&pkt, source.demux.packet_discard_padding())
                    .unwrap();
                assert_eq!(decoder.backend(), "native", "{label}");
                while let Some(frame) = decoder.receive().unwrap() {
                    decoded_samples += frame.samples.len();
                }
                if decoded_samples > 0 {
                    break;
                }
            }
            assert!(decoded_samples > 0, "{label} produced no samples");
            let mask = decoder.layout(info.channels);
            assert!(
                mask.is_some_and(|m| m != 0),
                "{label} returned invalid channel mask {mask:?}"
            );
        }
    }

    #[cfg(feature = "ffmpeg")]
    #[test]
    fn wavpack_surround_decodes_natively_and_equals_the_bridge() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/audio");
        for name in ["wavpack-surround.wv", "wavpack-surround.mka"] {
            let (player, bridge) = player_and_bridge_pcm(&root.join(name), "wavpack", "native");
            assert!(player.len() > 4000, "{name}");
            assert_eq!(player, bridge, "{name}");
        }
    }

    #[test]
    fn wavpack_dsd_decodes_natively_to_the_end_and_equals_the_bridge() {
        let path =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/audio/wavpack-dsd.wv");
        let (player, bridge, backend) = player_bridge_and_final_backend(&path, "wavpack", "native");
        assert_eq!(backend, "native");
        assert!(player.len() > 4000);
        assert_eq!(player, bridge);
    }

    fn dsd_fixture(name: &str) -> std::path::PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../rpv-dsd/tests/data")
            .join(name)
    }

    #[test]
    fn dsf_and_dsdiff_decode_natively_and_equal_the_bridge() {
        for (name, codec) in [
            ("stereo-lsbf.dsf", "dsd_lsbf_planar"),
            ("mono-msbf.dsf", "dsd_msbf_planar"),
            ("dsd128-exact.dsf", "dsd_lsbf_planar"),
            ("tagged.dsf", "dsd_lsbf_planar"),
            ("stereo.dff", "dsd_msbf"),
            ("mono.dff", "dsd_msbf"),
        ] {
            let path = dsd_fixture(name);
            assert_eq!(
                crate::playback_source::open(&path).unwrap().backend,
                "native",
                "{name}"
            );
            let (native, bridge, backend) = player_bridge_and_final_backend(&path, codec, "native");
            assert_eq!(backend, "native", "{name}");
            assert!(native.len() > 4000, "{name}");
            assert_eq!(native, bridge, "{name}");
        }
    }

    #[test]
    fn a_dsf_cover_picture_is_an_attachment_not_a_stream() {
        // FFmpeg exposes it as a video stream; the native demuxer keeps the audio-only
        // catalog and hands the ID3 front cover over as an attachment.
        let path = dsd_fixture("cover.dsf");
        let source = crate::playback_source::open(&path).unwrap();
        assert_eq!(source.backend, "native");
        assert_eq!(source.demux.streams().len(), 1);
        let cover = rpv_core::cover::choose(source.demux.attachments()).unwrap();
        assert_eq!(cover.mime, "image/jpeg");
        assert!(cover.data.starts_with(&[0xff, 0xd8, 0xff]));
        assert!(
            crate::playback_source::open(&dsd_fixture("tagged.dsf"))
                .unwrap()
                .demux
                .attachments()
                .is_empty()
        );
        let (native, bridge, backend) =
            player_bridge_and_final_backend(&path, "dsd_lsbf_planar", "native");
        assert_eq!(backend, "native");
        assert!(native.len() > 4000);
        assert_eq!(native, bridge);
    }

    #[test]
    fn surround_dsd_decodes_natively_with_channel_masks() {
        for (name, expected_mask) in [("surround51.dsf", 0x003f), ("surround51.dff", 0x060f)] {
            let source = crate::playback_source::open(&dsd_fixture(name)).unwrap();
            assert_eq!(source.backend, "native", "{name}");
            let info = source.demux.streams()[0].clone();
            assert_eq!(info.channels, 6, "{name}");
            assert_eq!(
                source.demux.audio_channel_mask(info.index),
                Some(expected_mask),
                "{name}"
            );
            let decoder = Decoder::from_demux(&info, source.demux.as_ref(), true).unwrap();
            assert_eq!(decoder.backend(), "native", "{name}");
            assert_eq!(decoder.layout(6), Some(expected_mask), "{name}");
        }
    }

    #[cfg(feature = "ffmpeg")]
    #[test]
    fn dst_stays_with_the_bridge_and_surround_dsd_decodes_natively() {
        let source = crate::playback_source::open(&dsd_fixture("dst.dff")).unwrap();
        assert_eq!(source.backend, "ffmpeg");
        let info = source.demux.streams()[0].clone();
        assert_eq!(info.codec, Codec::Other("dst".into()));
        let decoder = Decoder::from_demux(&info, source.demux.as_ref(), true).unwrap();
        assert_eq!(decoder.backend(), "ffmpeg");
        for (name, codec) in [
            ("surround51.dsf", "dsd_lsbf_planar"),
            ("surround51.dff", "dsd_msbf"),
        ] {
            let (native, bridge, backend) =
                player_bridge_and_final_backend(&dsd_fixture(name), codec, "native");
            assert_eq!(backend, "native", "{name}");
            assert!(native.len() > 4000, "{name}");
            assert_eq!(native, bridge, "{name}");
        }
    }

    #[test]
    fn ape_decodes_natively_and_equals_the_bridge() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/audio");
        for name in [
            "ape-stereo16.ape",
            "ape-stereo16-extrahigh.ape",
            "ape-stereo24-fast.ape",
            "ape-stereo24-insane.ape",
            "ape-mono8.ape",
        ] {
            let path = root.join(name);
            let source = crate::playback_source::open(&path).unwrap();
            assert_eq!(source.backend, "native", "{name}");
            assert!(source.demux.audio_coding(0).bits_per_sample > 0, "{name}");
            let (native, bridge) = native_and_bridge_pcm(&path, "ape");
            assert!(native.len() > 4000, "{name}");
            assert_eq!(native, bridge, "{name}");
        }
    }

    #[test]
    fn amr_decodes_natively_and_equals_the_bridge() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/audio");
        for (name, codec) in [
            ("amr-nb.amr", "amr_nb"),
            ("amr-wb.awb", "amr_wb"),
            ("amr-nb.3gp", "amr_nb"),
            ("amr-wb.3gp", "amr_wb"),
        ] {
            let path = root.join(name);
            assert_eq!(
                crate::playback_source::open(&path).unwrap().backend,
                "native"
            );
            let (native, bridge) = native_and_bridge_pcm(&path, codec);
            assert!(native.len() > 40000, "{name}");
            assert_eq!(native, bridge, "{name}");
        }
    }

    #[test]
    fn wma_pro_decodes_natively_within_tolerance_of_the_bridge() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../rpv-wma/tests/data");
        for name in [
            "pro-48k-5.1-24bit.wma",
            "pro-48k-7.1.wma",
            "pro-96k-24bit-stereo.wma",
            "pro-16k-mono.wma",
        ] {
            let path = root.join(name);
            assert_eq!(
                crate::playback_source::open(&path).unwrap().backend,
                "native"
            );
            let (native, bridge) = native_and_bridge_pcm(&path, "wmapro");
            assert!(native.len() > 40_000, "{name}");
            assert!(native.iter().any(|sample| sample.abs() > 0.01), "{name}");
            assert_eq!(native.len(), bridge.len(), "{name}");
            // The inverse MDCT rounds a few ULPs from FFmpeg (rpv-wma's pro oracle); the
            // stereo downmix of up to eight channels adds the rest.
            let peak = native
                .iter()
                .zip(&bridge)
                .map(|(a, b)| (a - b).abs())
                .fold(0.0f32, f32::max);
            assert!(peak <= 2e-6, "{name}: peak {peak}");
        }
    }

    #[test]
    fn wma_lossless_decodes_natively_and_equals_the_bridge() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../rpv-wma/tests/data");
        for name in [
            "lossless-44k-16bit.wma",
            "lossless-48k-24bit-mega-weird.wma",
        ] {
            let path = root.join(name);
            assert_eq!(
                crate::playback_source::open(&path).unwrap().backend,
                "native"
            );
            let (native, bridge) = native_and_bridge_pcm(&path, "wmalossless");
            assert!(native.len() > 30_000, "{name}");
            assert!(native.iter().any(|sample| sample.abs() > 0.01), "{name}");
            // Bit exact, including the frames drained from the reservoir at the end.
            assert!(native == bridge, "{name}");
        }
    }

    #[test]
    fn wma_voice_decodes_natively_within_tolerance_of_the_bridge() {
        let path =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../rpv-wma/tests/data/voice-8k-cbr-7k.wma");
        assert_eq!(
            crate::playback_source::open(&path).unwrap().backend,
            "native"
        );
        let (native, bridge) = native_and_bridge_pcm(&path, "wmavoice");
        assert!(native.len() > 30_000);
        assert!(native.iter().any(|sample| sample.abs() > 0.01));
        assert_eq!(native.len(), bridge.len());
        // The postfilter's FFTs round differently from FFmpeg's (rpv-wma's voice oracle
        // allows 5e-3; this file measures 1.7e-6).
        let peak = native
            .iter()
            .zip(&bridge)
            .map(|(a, b)| (a - b).abs())
            .fold(0.0f32, f32::max);
        assert!(peak <= 1e-4, "peak {peak}");
    }

    #[test]
    fn speex_decodes_natively_and_equals_the_bridge() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../rpv-speex/tests/data");
        for name in [
            "nb-q0.spx",
            "nb-dtx.spx",
            "wb-vbr.spx",
            "uwb-stereo.spx",
            "wb.flv",
            "nb-stereo.mkv",
        ] {
            let path = root.join(name);
            assert_eq!(
                crate::playback_source::open(&path).unwrap().backend,
                "native"
            );
            let (native, bridge) = native_and_bridge_pcm(&path, "speex");
            assert!(native.len() > 30000, "{name}");
            assert_eq!(native, bridge, "{name}");
        }
    }

    #[test]
    fn old_ape_versions_decode_natively_and_equal_the_bridge() {
        // Monkey's Audio 3.80 cuts of FFmpeg's FATE files: normal and extra high compression.
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../rpv-ape/tests/data/old");
        for name in ["v3800-c2000.ape", "v3800-c4000.ape"] {
            let path = root.join(name);
            assert_eq!(
                crate::playback_source::open(&path).unwrap().backend,
                "native"
            );
            let (native, bridge, backend) = player_bridge_and_final_backend(&path, "ape", "native");
            assert_eq!(backend, "native", "{name}");
            assert!(native.len() > 30_000, "{name}");
            assert!(native.iter().any(|sample| sample.abs() > 0.01), "{name}");
            assert_eq!(native, bridge, "{name}");
        }
    }

    #[cfg(feature = "ffmpeg")]
    #[test]
    fn ape_versions_before_3_80_fall_back_to_the_bridge_with_their_bit_depth() {
        let path =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/audio/ape-stereo16.ape");
        let source = crate::playback_source::open(&path).unwrap();
        let mut info = source.demux.streams()[0].clone();
        // Version 3.79: the native decoder refuses it, FFmpeg's needs the container's depth.
        info.extradata[..2].copy_from_slice(&3790u16.to_le_bytes());
        let coding = source.demux.audio_coding(info.index);
        let decoder = Decoder::with_coding(&info, None, true, coding).unwrap();
        assert_eq!(decoder.backend(), "ffmpeg");
        assert!(Decoder::with_coding(&info, None, true, AudioCoding::default()).is_err());
    }

    #[test]
    fn mpeg_layer_one_decodes_natively_and_matches_the_bridge() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/audio");
        for name in ["mp1.mka", "mp1.mp1"] {
            let (native, bridge) = native_and_bridge_pcm(&root.join(name), "mp1");
            assert!(native.len() > 1000, "{name}");
            assert_eq!(native.len(), bridge.len(), "{name}");
            let peak = native
                .iter()
                .zip(&bridge)
                .map(|(a, b)| (a - b).abs())
                .fold(0.0f32, f32::max);
            assert!(peak <= 1e-4, "{name}: peak {peak}");
        }
    }

    #[test]
    fn all_approved_audio_codecs_use_native_decoders() {
        for name in [
            "aac.mka",
            "ac3.mka",
            "eac3.mka",
            "flac.mka",
            "mp3.mka",
            "mp2.mka",
            "vorbis.mka",
            "opus.mka",
            "opus.ogg",
            "pcm.mka",
            "alac.m4a",
            "dts.mka",
            "truehd.mka",
            "truehd-short-tail.mka",
            "container.asf",
            "wma-lsp-reservoir.asf",
            "amr-nb.3gp",
            "amr-wb.awb",
            "speex-sine.spx",
        ] {
            let path = Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("tests/fixtures/audio")
                .join(name);
            let mut demux = crate::playback_source::open(&path).unwrap().demux;
            let stream = demux
                .streams()
                .iter()
                .find(|s| s.kind == StreamKind::Audio)
                .unwrap()
                .clone();
            let mut decoder = Decoder::from_demux(&stream, demux.as_ref(), true).unwrap();
            assert_eq!(decoder.backend(), "native", "{name}");
            let mut samples = 0;
            while let Some(packet) = demux.read_packet().unwrap() {
                // `container.asf` also carries video.
                if packet.stream != stream.index {
                    continue;
                }
                decoder
                    .send(&packet, demux.packet_discard_padding())
                    .unwrap();
                while let Some(frame) = decoder.receive().unwrap() {
                    assert!(frame.samples.iter().all(|sample| sample.is_finite()));
                    assert!(frame.sample_rate > 0 && frame.channels > 0);
                    samples += frame.samples.len();
                }
            }
            decoder.finish().unwrap();
            while let Some(frame) = decoder.receive().unwrap() {
                samples += frame.samples.len();
            }
            assert!(samples > 0, "{name}");
        }
    }
}

#[cfg(test)]
mod ogg_segment_tests {
    use super::*;
    fn part(name: &str) -> Vec<u8> {
        std::fs::read(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("tests/fixtures/ogg")
                .join(name),
        )
        .unwrap()
    }
    fn decode(parts: &[&str], follow: bool) -> (Vec<f32>, Vec<f64>) {
        let mut bytes = Vec::new();
        for name in parts {
            bytes.extend(part(name));
        }
        let mut demux = rpv_ogg::OggDemuxer::from_bytes(bytes).unwrap();
        let info = demux
            .streams()
            .iter()
            .find(|s| s.kind == StreamKind::Audio)
            .unwrap()
            .clone();
        let mut decoder = Decoder::from_demux(&info, &demux, true).unwrap();
        let mut pcm = Vec::new();
        let mut pts = Vec::new();
        let mut emit = |frame: AudioFrame, tb: Rational| {
            assert_eq!(frame.channels, 2);
            assert!(frame.samples.iter().all(|s| s.is_finite()));
            pts.push(frame.pts as f64 * tb.num as f64 / tb.den as f64);
            pcm.extend(frame.samples);
        };
        while let Some(packet) = demux.read_packet().unwrap() {
            if follow {
                decoder.send_demuxed(&packet, &demux, &mut emit).unwrap();
            } else if packet.stream == info.index {
                decoder.send(&packet, None).unwrap();
                while let Some(frame) = decoder.receive().unwrap() {
                    emit(frame, info.time_base);
                }
            }
        }
        decoder.finish().unwrap();
        while let Some(frame) = decoder.receive().unwrap() {
            emit(frame, decoder.time_base());
        }
        assert_eq!(decoder.backend(), "native");
        (pcm, pts)
    }
    fn check(parts: &[&str]) {
        let mut expected = Vec::new();
        let mut expected_pts = Vec::new();
        for (link, name) in parts.iter().enumerate() {
            let (pcm, pts) = decode(&[name], false);
            expected.extend(pcm);
            expected_pts.extend(pts.into_iter().map(|pts| pts + link as f64 * 0.5));
        }
        let (actual, pts) = decode(parts, true);
        assert_eq!(actual.len(), expected.len(), "chain output length");
        assert!(
            actual == expected,
            "chain changed PCM compared with independently decoded links"
        );
        assert_eq!(pts.len(), expected_pts.len());
        for (n, (actual, expected)) in pts.iter().zip(expected_pts).enumerate() {
            assert!(
                (actual - expected).abs() < 1.0 / 32000.0,
                "frame {n} PTS {actual} vs {expected}"
            );
        }
    }
    #[test]
    fn chained_audio_rebuilds_for_rate_channels_and_codec_changes() {
        check(&["a.ogv", "b.ogv", "c.ogv"]);
    }
    #[test]
    fn chained_audio_rebuilds_when_only_the_vorbis_headers_change() {
        check(&["a.ogv", "d.ogv"]);
    }
    #[test]
    fn chained_audio_restarts_opus_priming_without_an_inter_link_gap() {
        check(&["c.ogv", "c.ogv"]);
    }
    #[test]
    fn chained_opus_seek_preserves_preroll_before_presenting_the_target() {
        let (continuous, _) = decode(&["e.ogv"], false);
        for target in [1.0, 1.5] {
            let mut bytes = part("a.ogv");
            bytes.extend(part("e.ogv"));
            let mut demux = rpv_ogg::OggDemuxer::from_bytes(bytes).unwrap();
            let info = demux
                .streams()
                .iter()
                .find(|s| s.kind == StreamKind::Audio)
                .unwrap()
                .clone();
            demux
                .seek(
                    std::time::Duration::from_secs_f64(target),
                    SeekMode::Keyframe,
                )
                .unwrap();
            let mut decoder = Decoder::from_demux(&info, &demux, false).unwrap();
            let mut pcm = Vec::new();
            let mut first = None;
            let mut emit = |frame: AudioFrame, tb: Rational| {
                let pts = frame.pts as f64 * tb.num as f64 / tb.den as f64;
                first.get_or_insert(pts);
                let cut = (((target - pts).max(0.0) * frame.sample_rate as f64 - 1e-7).ceil()
                    as usize)
                    .min(frame.samples.len() / 2);
                pcm.extend_from_slice(&frame.samples[cut * 2..]);
            };
            while let Some(packet) = demux.read_packet().unwrap() {
                decoder.send_demuxed(&packet, &demux, &mut emit).unwrap();
            }
            decoder.finish().unwrap();
            while let Some(frame) = decoder.receive().unwrap() {
                emit(frame, decoder.time_base());
            }
            assert!(
                first.unwrap() <= target - 0.08,
                "seek discarded Opus preroll: {:?}",
                first
            );
            let expected = &continuous[((target - 0.5) * 96000.0) as usize..];
            assert_eq!(pcm.len(), expected.len(), "PCM suffix length after seek");
            let peak = pcm
                .iter()
                .zip(expected)
                .map(|(a, b)| (a - b).abs())
                .fold(0f32, f32::max);
            eprintln!(
                "chained seek {target}: first audio {:?}, {} stereo samples, peak {peak}",
                first,
                pcm.len()
            );
            assert!(peak < 1e-5, "warmed seek PCM differs by {peak}");
        }
    }

    #[test]
    #[ignore = "CPU link-by-link PCM oracle requires system FFmpeg; fixtures are versioned"]
    fn chained_pcm_matches_ffmpeg_link_by_link() {
        for parts in [
            &["a.ogv", "b.ogv", "c.ogv"][..],
            &["a.ogv", "d.ogv"][..],
            &["c.ogv", "c.ogv"][..],
        ] {
            let (actual, _) = decode(parts, true);
            let mut reference = Vec::new();
            for name in parts {
                let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("tests/fixtures/ogg")
                    .join(name);
                let mut command = std::process::Command::new(
                    std::env::var_os("RPV_FFMPEG").unwrap_or_else(|| {
                        if cfg!(windows) {
                            "ffmpeg".into()
                        } else {
                            "/usr/bin/ffmpeg".into()
                        }
                    }),
                );
                command.args(["-nostdin", "-v", "error", "-threads", "1"]);
                if *name == "c.ogv" {
                    command.args(["-c:a", "opus"]);
                }
                let output = command
                    .arg("-i")
                    .arg(path)
                    .args(["-map", "0:a:0", "-ac", "2", "-f", "f32le", "-"])
                    .output()
                    .unwrap();
                assert!(
                    output.status.success(),
                    "FFmpeg failed: {}",
                    String::from_utf8_lossy(&output.stderr)
                );
                assert!(output.stdout.len().is_multiple_of(4));
                reference.extend(
                    output
                        .stdout
                        .as_chunks::<4>()
                        .0
                        .iter()
                        .map(|b| f32::from_le_bytes(*b)),
                );
            }
            assert_eq!(actual.len(), reference.len(), "chain {parts:?} length");
            assert!(reference.iter().chain(&actual).all(|x| x.is_finite()));
            let peak = actual
                .iter()
                .zip(&reference)
                .map(|(a, b)| (a - b).abs())
                .fold(0f32, f32::max);
            let rms = (actual
                .iter()
                .zip(&reference)
                .map(|(a, b)| f64::from(a - b).powi(2))
                .sum::<f64>()
                / actual.len() as f64)
                .sqrt();
            eprintln!(
                "{parts:?}: {} samples, peak {peak}, RMS {rms}",
                actual.len()
            );
            let limit = if parts.contains(&"c.ogv") { 0.02 } else { 2e-6 };
            assert!(peak <= limit, "chain {parts:?}: peak {peak}");
            assert!(rms < 1e-3);
        }
    }
}
