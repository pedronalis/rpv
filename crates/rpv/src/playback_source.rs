//! Container selection shared by the player's opening path.
use rpv_core::*;
use std::{path::Path, time::Duration};

pub(super) struct Source {
    pub demux: Box<dyn Demuxer>,
    pub matroska: bool,
    pub backend: &'static str,
}
#[derive(Clone, Copy)]
enum Kind {
    Mkv,
    Mp4,
    Ts,
    Ps,
    Avi,
    Flv,
    Asf,
    Ogg,
    WavPack,
    Tta,
    Ape,
    Amr,
    Dsf,
    Dff,
    Flac,
    Mpa,
    Wav,
    Aiff,
    /// Raw ADTS AAC, AC-3/E-AC-3 or DTS.
    Raw,
}

/// The first 4 KiB after any ID3v2 tags at the start of an already-opened file.
fn after_id3_file(file: &mut std::fs::File, initial: &[u8]) -> Result<Vec<u8>> {
    use std::io::{Read, Seek, SeekFrom};
    let Some(mut at) = rpv_core::cover::id3v2_size(initial) else {
        return Ok(initial.to_vec());
    };
    let mut bytes = Vec::new();
    for _ in 0..15 {
        bytes.clear();
        file.seek(SeekFrom::Start(at as u64))?;
        file.take(4096).read_to_end(&mut bytes)?;
        match rpv_core::cover::id3v2_size(&bytes) {
            Some(size) => at += size,
            None => break,
        }
    }
    Ok(bytes)
}

fn detect(path: &Path) -> Result<Option<Kind>> {
    use std::io::Read;
    let mut file = std::fs::File::open(path)?;
    let mut buf = [0u8; 4096];
    let length = file.read(&mut buf)?;
    let initial = &buf[..length];
    let header = &initial[..length.min(512)];
    let audio = if rpv_core::cover::id3v2_size(initial).is_some() {
        after_id3_file(&mut file, initial)?
    } else {
        initial.to_vec()
    };
    Ok(if audio.starts_with(b"fLaC") {
        Some(Kind::Flac)
    } else if header.starts_with(&[0x1a, 0x45, 0xdf, 0xa3]) {
        Some(Kind::Mkv)
    } else if header.starts_with(b"OggS") {
        Some(Kind::Ogg)
    } else if audio.starts_with(b"TTA1") {
        Some(Kind::Tta)
    } else if header.starts_with(b"wvpk") {
        Some(Kind::WavPack)
    } else if header.starts_with(b"MAC ") {
        Some(Kind::Ape)
    } else if rpv_amr::is_amr(header) {
        Some(Kind::Amr)
    } else if header.starts_with(b"DSD ") && header.get(4..12) == Some(&28u64.to_le_bytes()) {
        Some(Kind::Dsf)
    } else if header.starts_with(b"FRM8") && header.get(12..16) == Some(b"DSD ") {
        Some(Kind::Dff)
    } else if header.starts_with(b"FLV") {
        Some(Kind::Flv)
    } else if header.starts_with(&[
        0x30, 0x26, 0xb2, 0x75, 0x8e, 0x66, 0xcf, 0x11, 0xa6, 0xd9, 0, 0xaa, 0, 0x62, 0xce, 0x6c,
    ]) {
        Some(Kind::Asf)
    } else if rpv_pcm::is_aiff(header) {
        Some(Kind::Aiff)
    } else if rpv_pcm::is_wav(header) {
        Some(Kind::Wav)
    } else if header.starts_with(b"RIFF") && header.get(8..12) == Some(b"AVI ") {
        Some(Kind::Avi)
    } else if header.starts_with(&[0, 0, 1, 0xba]) {
        Some(Kind::Ps)
    } else if rpv_mp3::probe(&audio) {
        // Before the transport stream sniff: three 0x47 bytes 188 apart turn up in long MP3s.
        Some(Kind::Mpa)
    } else if rpv_ts::raw::probe(path)?.is_some() {
        Some(Kind::Raw)
    } else if rpv_ts::is_transport_stream(path)? {
        Some(Kind::Ts)
    } else if header.get(4..8).is_some_and(|tag| {
        [b"ftyp", b"moov", b"mdat", b"free", b"wide"]
            .iter()
            .any(|kind| tag == *kind)
    }) {
        Some(Kind::Mp4)
    } else {
        None
    })
}
fn native(kind: Kind, path: &Path) -> Result<Source> {
    let mut matroska = false;
    let demux: Box<dyn Demuxer> = match kind {
        Kind::Mkv => {
            let demux = rpv_mkv::LinkedMkvDemuxer::open(path)?;
            matroska = !demux.is_linked();
            Box::new(demux)
        }
        Kind::Mp4 => {
            let demux = rpv_mp4::Mp4Demuxer::open(path)?;
            if demux.has_unsupported_edits() {
                return Err(Error::Unsupported("non-continuous MP4 edit program".into()));
            }
            Box::new(demux)
        }
        Kind::Ts => Box::new(rpv_ts::TsDemuxer::open(path)?),
        Kind::Ps => Box::new(rpv_ps::PsDemuxer::open(path)?),
        Kind::Avi => Box::new(rpv_avi::AviDemuxer::open_unpacked(path)?),
        Kind::Flv => Box::new(rpv_flv::FlvDemuxer::open(path)?),
        Kind::Asf => Box::new(rpv_asf::AsfDemuxer::open(path)?),
        Kind::WavPack => Box::new(rpv_wavpack::WvDemuxer::open(path)?),
        Kind::Tta => Box::new(rpv_tta::TtaDemuxer::open(path)?),
        Kind::Ape => Box::new(rpv_ape::ApeDemuxer::open(path)?),
        Kind::Amr => Box::new(rpv_amr::AmrDemuxer::open(path)?),
        Kind::Dsf => Box::new(rpv_dsd::DsfDemuxer::open(path)?),
        Kind::Dff => Box::new(rpv_dsd::DffDemuxer::open(path)?),
        Kind::Flac => Box::new(rpv_flac::FlacDemuxer::open(path)?),
        Kind::Mpa => Box::new(rpv_mp3::Mp3Demuxer::open(path)?),
        Kind::Wav | Kind::Aiff => Box::new(rpv_pcm::WavDemuxer::open(path)?),
        Kind::Raw => Box::new(rpv_ts::raw::RawAudioDemuxer::open(path)?),
        Kind::Ogg => {
            let demux = rpv_ogg::OggDemuxer::open(path)?;
            #[cfg(feature = "ffmpeg")]
            if demux.has_unsupported_streams() {
                return Err(Error::Unsupported(
                    "Ogg catalog contains unsupported codecs".into(),
                ));
            }
            Box::new(demux)
        }
    };
    Ok(Source {
        demux,
        matroska,
        backend: "native",
    })
}
/// `start` in ticks of `time_base`, rounded to the nearest tick.
pub(crate) fn start_ticks(start: Duration, time_base: Rational) -> i64 {
    let scale = time_base.num as i128 * 1_000_000_000;
    if scale <= 0 {
        return 0;
    }
    let ticks = (start.as_nanos() as i128 * time_base.den as i128 + scale / 2) / scale;
    ticks.clamp(0, i64::MAX as i128) as i64
}

/// Puts the player's clock at zero where the container's begins (FFmpeg's `start_time`, mpv's
/// `--rebase-start-time`). Every timestamp the player reads from the file comes through here,
/// so video, audio, embedded subtitles, seeking, the resume position, the end of the file and
/// the time bar all count from the first sample. A file that starts at zero is returned as is.
pub(crate) fn rebase(demux: Box<dyn Demuxer>) -> Box<dyn Demuxer> {
    match demux.start_time().filter(|start| !start.is_zero()) {
        Some(start) => {
            eprintln!("rpv: start={:.6}", start.as_secs_f64());
            let chapters = demux
                .chapters()
                .iter()
                .map(|c| Chapter {
                    start: c.start.saturating_sub(start),
                    end: c.end.map(|e| e.saturating_sub(start)),
                    name: c.name.clone(),
                })
                .collect();
            Box::new(Rebased {
                inner: demux,
                start,
                chapters,
            })
        }
        None => demux,
    }
}

struct Rebased {
    inner: Box<dyn Demuxer>,
    start: Duration,
    chapters: Vec<Chapter>,
}
impl Rebased {
    fn offset(&self, stream: u32) -> Option<i64> {
        self.inner
            .streams()
            .iter()
            .find(|s| s.index == stream)
            .map(|s| start_ticks(self.start, s.time_base))
    }
}
// Every method is forwarded: a default left in place would silently drop the container's answer.
impl Demuxer for Rebased {
    fn streams(&self) -> &[StreamInfo] {
        self.inner.streams()
    }
    fn attachments(&self) -> &[Attachment] {
        self.inner.attachments()
    }
    /// Rebased like the packets.
    fn chapters(&self) -> &[Chapter] {
        &self.chapters
    }
    fn duration(&self) -> Option<Duration> {
        self.inner.duration()
    }
    fn read_packet(&mut self) -> Result<Option<Packet>> {
        let Some(mut packet) = self.inner.read_packet()? else {
            return Ok(None);
        };
        if let Some(offset) = self.offset(packet.stream) {
            packet.pts = packet.pts.map(|t| t.saturating_sub(offset));
            packet.dts = packet.dts.map(|t| t.saturating_sub(offset));
        }
        Ok(Some(packet))
    }
    fn seek(&mut self, to: Duration, mode: SeekMode) -> Result<()> {
        self.inner.seek(to.saturating_add(self.start), mode)
    }
    /// Already applied: the rebased clock starts at zero.
    fn start_time(&self) -> Option<Duration> {
        None
    }
    fn has_stream_segments(&self) -> bool {
        self.inner.has_stream_segments()
    }
    fn packet_stream_info(&self, selected: u32) -> Option<PacketStreamInfo<'_>> {
        self.inner.packet_stream_info(selected)
    }
    fn video_metadata(&self, stream: u32) -> Option<video_metadata::FrameMetadata> {
        self.inner.video_metadata(stream)
    }
    fn display_shape(&self, stream: u32) -> Option<[u32; 2]> {
        self.inner.display_shape(stream)
    }
    fn rotation_degrees(&self, stream: u32) -> u16 {
        self.inner.rotation_degrees(stream)
    }
    fn audio_coding(&self, stream: u32) -> AudioCoding {
        self.inner.audio_coding(stream)
    }
    fn audio_trim(&self, stream: u32) -> Option<AudioTrim> {
        self.inner.audio_trim(stream)
    }
    fn audio_presentation_end(&self, stream: u32) -> Option<i64> {
        let end = self.inner.audio_presentation_end(stream)?;
        Some(end.saturating_sub(self.offset(stream).unwrap_or(0)))
    }
    fn packet_discard_padding(&self) -> Option<u64> {
        self.inner.packet_discard_padding()
    }
    fn attached_picture(&self, stream: u32) -> Option<&[u8]> {
        self.inner.attached_picture(stream)
    }
    fn audio_channel_mask(&self, stream: u32) -> Option<u64> {
        self.inner.audio_channel_mask(stream)
    }
    fn dolby_vision_profile(&self, stream: u32) -> Option<u8> {
        self.inner.dolby_vision_profile(stream)
    }
    fn packet_block_addition(&self, id: u64) -> Option<&[u8]> {
        self.inner.packet_block_addition(id)
    }
    fn is_webm_subtitle(&self, stream: u32) -> bool {
        self.inner.is_webm_subtitle(stream)
    }
    fn stream_byte_position(&self) -> Option<u64> {
        self.inner.stream_byte_position()
    }
    fn default_frame_duration(&self, stream: u32) -> Option<Duration> {
        self.inner.default_frame_duration(stream)
    }
    /// Rebased like the packets.
    fn keyframe_times(&self) -> Option<Vec<Duration>> {
        let mut times = self.inner.keyframe_times()?;
        for t in &mut times {
            *t = t.saturating_sub(self.start);
        }
        times.dedup();
        Some(times)
    }
}

/// The container format of `path` by its leading bytes, as the player names it; `None` when
/// only the ffmpeg bridge recognizes it.
pub(super) fn container(path: &Path) -> Option<&'static str> {
    Some(match detect(path).ok()?? {
        Kind::Mkv => "Matroska",
        Kind::Mp4 => "MP4",
        Kind::Ts => "MPEG-TS",
        Kind::Ps => "MPEG-PS",
        Kind::Avi => "AVI",
        Kind::Flv => "FLV",
        Kind::Asf => "ASF",
        Kind::Ogg => "Ogg",
        Kind::WavPack => "WavPack",
        Kind::Tta => "True Audio",
        Kind::Ape => "Monkey's Audio",
        Kind::Amr => "AMR",
        Kind::Dsf => "DSF",
        Kind::Dff => "DSDIFF",
        Kind::Flac => "FLAC",
        Kind::Mpa => "MPEG áudio",
        Kind::Wav => "WAV",
        Kind::Aiff => "AIFF",
        Kind::Raw => return None,
    })
}

pub(super) fn open(path: &Path) -> Result<Source> {
    let mut refused = None;
    if let Some(kind) = detect(path)? {
        match native(kind, path) {
            Ok(source) => return Ok(source),
            Err(Error::Unsupported(reason)) => refused = Some(reason),
            Err(error) => return Err(error),
        }
    }
    let demux = crate::ffmpeg::BridgeDemuxer::open(path).map_err(|error| match &refused {
        Some(reason) => crate::ffmpeg::because(error, reason),
        None => error,
    })?;
    Ok(Source {
        demux: Box::new(demux),
        matroska: false,
        backend: "ffmpeg",
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        fs,
        time::{SystemTime, UNIX_EPOCH},
    };
    #[cfg(feature = "ffmpeg")]
    #[test]
    fn rate_adjusted_mp4_edits_delegate_without_dropping_the_track() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/audio/alac-tail.m4a");
        let mut bytes = fs::read(path).unwrap();
        let at = bytes.windows(4).position(|w| w == b"elst").unwrap();
        bytes[at + 20..at + 24].copy_from_slice(&0x20000u32.to_be_bytes());
        let tmp = std::env::temp_dir().join(format!("rpv-edit-rate-{}.mp4", std::process::id()));
        fs::write(&tmp, bytes).unwrap();
        let source = open(&tmp);
        fs::remove_file(tmp).unwrap();
        let source = source.unwrap();
        assert_eq!(source.backend, "ffmpeg");
        assert_eq!(source.demux.streams().len(), 1);
    }
    #[test]
    fn rebased_keyframe_times_count_from_the_first_sample() {
        struct Late;
        impl Demuxer for Late {
            fn streams(&self) -> &[StreamInfo] {
                &[]
            }
            fn attachments(&self) -> &[Attachment] {
                &[]
            }
            fn duration(&self) -> Option<Duration> {
                None
            }
            fn read_packet(&mut self) -> Result<Option<Packet>> {
                Ok(None)
            }
            fn seek(&mut self, _: Duration, _: SeekMode) -> Result<()> {
                Ok(())
            }
            fn start_time(&self) -> Option<Duration> {
                Some(Duration::from_millis(1500))
            }
            fn keyframe_times(&self) -> Option<Vec<Duration>> {
                Some([1000, 1500, 4000].map(Duration::from_millis).to_vec())
            }
        }
        assert_eq!(
            rebase(Box::new(Late)).keyframe_times(),
            Some(vec![Duration::ZERO, Duration::from_millis(2500)])
        );
    }
    #[test]
    fn dvhs_and_prefixed_transport_streams_ignore_the_wrong_extension() {
        let fixture = fs::read(
            Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/audio/container.ts"),
        )
        .unwrap();
        for (size, prefix) in [(204, 0), (188, 511)] {
            let mut bytes = vec![0; prefix];
            for packet in fixture.as_chunks::<188>().0 {
                bytes.extend_from_slice(packet);
                bytes.resize(bytes.len() + size - 188, 0);
            }
            let tmp = std::env::temp_dir()
                .join(format!("rpv-transport-{}-{size}.mp4", std::process::id()));
            fs::write(&tmp, bytes).unwrap();
            assert!(rpv_ts::TsDemuxer::open(&tmp).is_ok());
            let source = open(&tmp);
            fs::remove_file(tmp).unwrap();
            assert_eq!(source.unwrap().backend, "native");
        }
    }
    #[test]
    fn mp3_with_transport_stream_like_bytes_stays_mpeg_audio() {
        let fixture = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/loose-audio/mp3-cbr-info.mp3");
        let mut bytes = fs::read(fixture).unwrap();
        for at in [9000, 9188, 9376] {
            bytes[at] = 0x47;
        }
        let tmp = std::env::temp_dir().join(format!("rpv-ts-like-{}.mp3", std::process::id()));
        fs::write(&tmp, bytes).unwrap();
        let source = open(&tmp);
        fs::remove_file(tmp).unwrap();
        let source = source.unwrap();
        assert_eq!(source.backend, "native");
        assert_eq!(source.demux.streams()[0].codec, rpv_core::Codec::Mp3);
    }

    /// The Speex fixture's first page turned into a CELT header (a codec FFmpeg's Ogg
    /// demuxer knows and the native one does not): 60 bytes, magic `CELT    `, the rate and
    /// channel count where CELT keeps them and no extra headers.
    fn celt_ogg() -> Vec<u8> {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/audio");
        let speex = fs::read(root.join("speex-sine.spx")).unwrap();
        assert_eq!(speex[26], 1, "the Speex header page has one segment");
        let (header, rest) = speex.split_at(28 + speex[27] as usize);
        let mut page = header[..27].to_vec();
        page.push(60);
        let mut body = header[28..28 + 60].to_vec();
        body[..8].copy_from_slice(b"CELT    ");
        body[40..44].copy_from_slice(&1u32.to_le_bytes());
        body[56..60].fill(0);
        page.extend(body);
        page[22..26].fill(0);
        let mut crc = 0u32;
        for &byte in &page {
            crc ^= u32::from(byte) << 24;
            for _ in 0..8 {
                crc = if crc & 0x8000_0000 != 0 {
                    (crc << 1) ^ 0x04c1_1db7
                } else {
                    crc << 1
                };
            }
        }
        page[22..26].copy_from_slice(&crc.to_le_bytes());
        [page, rest.to_vec()].concat()
    }

    #[cfg(feature = "ffmpeg")]
    #[test]
    fn valid_ogg_with_an_unknown_codec_uses_bridge_without_hiding_tracks() {
        let tmp = std::env::temp_dir().join(format!("rpv-celt-{}.ogg", std::process::id()));
        fs::write(&tmp, celt_ogg()).unwrap();
        let source = open(&tmp);
        fs::remove_file(tmp).unwrap();
        let source = source.unwrap();
        assert_eq!(source.backend, "ffmpeg");
        assert_eq!(source.demux.streams().len(), 1);
    }

    #[cfg(not(feature = "ffmpeg"))]
    #[test]
    fn mixed_ogg_keeps_the_supported_stream() {
        let tmp = std::env::temp_dir().join(format!("rpv-mixed-{}.ogg", std::process::id()));
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let mut bytes = fs::read(root.join("../rpv-opus/tests/data/trim.opus")).unwrap();
        let header = 27 + bytes[26] as usize;
        let offset = header
            + bytes[27..header]
                .iter()
                .map(|b| usize::from(*b))
                .sum::<usize>();
        bytes.splice(offset..offset, celt_ogg()[..88].iter().copied());
        fs::write(&tmp, bytes).unwrap();
        let result = open(&tmp);
        fs::remove_file(tmp).unwrap();
        let mut mux = result.unwrap().demux;
        assert!(mux.streams().iter().any(|s| s.codec == Codec::Opus));
        assert!(mux.read_packet().unwrap().is_some());
    }

    #[test]
    fn ogg_speex_is_native() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/audio");
        let source = open(&root.join("speex-sine.spx")).unwrap();
        assert_eq!(source.backend, "native");
        let streams = source.demux.streams();
        assert_eq!(streams.len(), 1);
        assert_eq!(streams[0].codec, Codec::Other("speex".into()));
        assert_eq!((streams[0].sample_rate, streams[0].channels), (16000, 1));
    }

    /// A Sun AU file (a container without a native demuxer): 0.06 s of 16 bit mono at 8 kHz.
    fn au(name: &str) -> std::path::PathBuf {
        let mut bytes = b".snd".to_vec();
        for value in [24u32, 960, 3, 8000, 1] {
            bytes.extend_from_slice(&value.to_be_bytes());
        }
        bytes.extend((0..480u32).flat_map(|i| (((i * 97) % 2000) as i16 - 1000).to_be_bytes()));
        let path = std::env::temp_dir().join(format!("rpv-{name}-{}", std::process::id()));
        fs::write(&path, bytes).unwrap();
        path
    }

    #[cfg(feature = "ffmpeg")]
    #[test]
    fn unsupported_container_uses_the_bridge_but_known_bad_input_fails() {
        let path = au("fallback.au");
        let source = open(&path);
        fs::remove_file(&path).unwrap();
        assert_eq!(source.unwrap().backend, "ffmpeg");
        let tmp = std::env::temp_dir().join(format!("rpv-native-bad-{}.flv", std::process::id()));
        fs::write(&tmp, b"FLV").unwrap();
        let result = open(&tmp);
        fs::remove_file(tmp).unwrap();
        assert!(matches!(result, Err(Error::Invalid(_))));
    }

    #[cfg(feature = "ffmpeg")]
    #[test]
    fn an_unsupported_container_renamed_mp4_still_uses_the_bridge() {
        let tmp = au("renamed-au.mp4");
        let result = open(&tmp);
        fs::remove_file(tmp).unwrap();
        let source = result.unwrap();
        assert_eq!(source.backend, "ffmpeg");
        assert_eq!(source.demux.streams().len(), 1);
        assert_eq!(source.demux.streams()[0].kind, StreamKind::Audio);
    }

    /// The error a build without FFmpeg gives instead of the bridge.
    #[cfg(not(feature = "ffmpeg"))]
    fn refusal(result: Result<Source>) -> String {
        match result {
            Err(Error::Unsupported(message)) => {
                assert!(
                    message.starts_with(crate::ffmpeg::WITHOUT_FFMPEG),
                    "{message}"
                );
                message
            }
            Err(error) => panic!("{error}"),
            Ok(source) => panic!("opened through {}", source.backend),
        }
    }

    #[cfg(not(feature = "ffmpeg"))]
    #[test]
    fn without_ffmpeg_containers_without_a_native_path_are_named_in_the_error() {
        let path = au("plain.au");
        let result = open(&path);
        fs::remove_file(&path).unwrap();
        assert!(refusal(result).contains("contêiner .au"));
        let tmp = std::env::temp_dir().join(format!("rpv-celt-plain-{}.ogg", std::process::id()));
        fs::write(&tmp, celt_ogg()).unwrap();
        let result = open(&tmp);
        fs::remove_file(tmp).unwrap();
        let message = refusal(result);
        assert!(
            message.contains(".ogg") && message.contains("Ogg"),
            "{message}"
        );
        // Known bad input still reports the native demuxer's own error.
        let tmp = std::env::temp_dir().join(format!("rpv-plain-bad-{}.flv", std::process::id()));
        fs::write(&tmp, b"FLV").unwrap();
        let result = open(&tmp);
        fs::remove_file(tmp).unwrap();
        assert!(matches!(result, Err(Error::Invalid(_))));
    }

    #[test]
    fn approved_containers_use_native_demuxing_even_with_a_wrong_extension() {
        for extension in ["ts", "vob", "avi", "flv", "asf", "ogg"] {
            let fixture = Path::new(env!("CARGO_MANIFEST_DIR"))
                .join(format!("tests/fixtures/audio/container.{extension}"));
            let tmp = std::env::temp_dir().join(format!(
                "rpv-native-{}-{}.mp4",
                std::process::id(),
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            fs::copy(&fixture, &tmp).unwrap();
            let result = open(&tmp);
            fs::remove_file(&tmp).unwrap();
            let mut source = result.unwrap();
            assert_eq!(source.backend, "native", "{extension}");
            assert!(
                source
                    .demux
                    .streams()
                    .iter()
                    .any(|s| s.kind == StreamKind::Video),
                "{extension}"
            );
            assert!(source.demux.read_packet().unwrap().is_some(), "{extension}");
        }
    }
}
