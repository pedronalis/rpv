use rpv_bridge::{BridgeDemuxer, BridgeVideoDecoder, BridgeAudioDecoder};
use rpv_core::*;
use std::{collections::VecDeque, path::Path, time::Duration};

pub fn seconds(pts: i64, tb: Rational) -> f64 { pts as f64 * tb.num as f64 / tb.den as f64 }
pub struct Playback {
    pub demux: Box<dyn Demuxer>,
    pub video: BridgeVideoDecoder,
    pub video_index: u32,
    pub time_base: Rational,
    pub current: Option<VideoFrame>,
    pending: VecDeque<VideoFrame>,
    pub eof: bool,
    pub subtitle_index: Option<u32>,
    pub subtitles_visible: bool,
    pub subtitle_cues: Vec<crate::subtitle::Cue>,
    sidecar: Vec<crate::subtitle::Cue>,
    pub audio: crate::audio::Audio,
    pub audio_decoder: Option<BridgeAudioDecoder>,
    pub audio_index: Option<u32>,
    pub audio_time_base: Rational,
}
impl Playback {
    pub fn open(path: &Path) -> Result<Self> {
        let demux = Box::new(BridgeDemuxer::open(path)?);
        let info = demux.streams().iter().find(|s| s.kind == StreamKind::Video).ok_or_else(|| Error::Invalid("no video stream".into()))?;
        let video = BridgeVideoDecoder::new(info)?;
        let prefs = crate::tracks::Preferences::load()?;
        let audio_index = crate::tracks::choose(demux.streams(), StreamKind::Audio, &prefs.audio);
        let subtitle_index = crate::tracks::choose(demux.streams(), StreamKind::Subtitle, &prefs.subtitle);
        let audio_info = demux.streams().iter().find(|s| Some(s.index) == audio_index);
        let audio_decoder = audio_info.map(BridgeAudioDecoder::new).transpose()?;
        let audio_index = audio_info.map(|s| s.index);
        let audio_time_base = audio_info.map_or(Rational { num: 1, den: 1 }, |s| s.time_base);
        let audio = crate::audio::Audio::new(audio_index.is_none() || std::env::var_os("RPV_TEST_AUDIO_CLOCK").is_some());
        let sidecar = match std::fs::read_to_string(path.with_extension("srt")) {
            Ok(text) => crate::subtitle::parse_srt(&text).cues, Err(e) if e.kind() == std::io::ErrorKind::NotFound => vec![], Err(e) => return Err(e.into())
        };
        Ok(Self { subtitle_cues: vec![], sidecar, subtitle_index, subtitles_visible: true, audio, audio_decoder, audio_index, audio_time_base, video_index: info.index, time_base: info.time_base, demux, video, current: None, pending: VecDeque::new(), eof: false })
    }
    pub fn advance(&mut self, time: f64) -> Result<()> {
        loop {
            self.subtitle_cues.retain(|c| c.end > time-120.0);
            while self.pending.front().is_some_and(|f| self.current.is_none() || seconds(f.pts, self.time_base) <= time) { self.current = self.pending.pop_front(); }
            if !self.pending.is_empty() || self.eof { return Ok(()); }
            match self.demux.read_packet()? {
                Some(packet) if packet.stream == self.video_index => {
                    self.video.send(&packet)?;
                    while let Some(frame) = self.video.receive()? { self.pending.push_back(frame); }
                }
                Some(packet) if Some(packet.stream) == self.audio_index => {
                    if let Some(decoder) = &mut self.audio_decoder {
                        decoder.send(&packet)?;
                        while let Some(frame) = decoder.receive()? { self.audio.enqueue(&frame, seconds(frame.pts, self.audio_time_base)); }
                    }
                }
                Some(packet) if Some(packet.stream) == self.subtitle_index => {
                    let stream = self.demux.streams().iter().find(|s| s.index == packet.stream).unwrap();
                    let text = String::from_utf8_lossy(&packet.data);
                    let text = if stream.codec == Codec::Ass { crate::subtitle::ass_text(&text) } else { text.into_owned() };
                    if let (Some(pts),Some(duration)) = (packet.pts,packet.duration) {
                        let start = seconds(pts,stream.time_base); let end = start+seconds(duration,stream.time_base);
                        if end > start { self.subtitle_cues.push(crate::subtitle::Cue { start,end,text }); }
                    }
                }
                Some(_) => (),
                None => {
                    self.video.finish()?;
                    while let Some(frame) = self.video.receive()? { self.pending.push_back(frame); }
                    self.eof = true;
                }
            }
        }
    }
    pub fn duration(&self) -> Option<Duration> { self.demux.duration() }
}

impl Playback {
    pub fn seek(&mut self, time: f64) -> Result<()> {
        let time = time.max(0.0).min(self.duration().map_or(f64::MAX, |d| d.as_secs_f64()));
        self.demux.seek(Duration::from_secs_f64(time), SeekMode::Keyframe)?;
        self.video.flush();
        if let Some(a) = &mut self.audio_decoder { a.flush(); }
        self.subtitle_cues.clear();
        self.pending.clear(); self.current = None; self.eof = false;
        self.audio.reset(time);
        self.advance(time)
    }
}

impl Playback {
    pub fn select_audio(&mut self, index: u32) -> Result<()> {
        let info = self.demux.streams().iter().find(|s| s.index == index && s.kind == StreamKind::Audio).ok_or_else(|| Error::Invalid("audio stream index".into()))?;
        self.audio_decoder = Some(BridgeAudioDecoder::new(info)?); self.audio_index = Some(index); self.audio_time_base = info.time_base;
        self.seek(self.audio.clock())
    }
    pub fn cycle_audio(&mut self) -> Result<()> {
        let indices: Vec<_> = self.demux.streams().iter().filter(|s| s.kind == StreamKind::Audio).map(|s| s.index).collect();
        if !indices.is_empty() { let next = self.audio_index.and_then(|id| indices.iter().position(|i| *i == id)).map_or(0, |i| (i+1)%indices.len()); self.select_audio(indices[next])?; }
        Ok(())
    }
    pub fn cycle_subtitle(&mut self) -> Result<()> {
        let mut indices = vec![None];
        indices.extend(self.demux.streams().iter().filter(|s| s.kind == StreamKind::Subtitle).map(|s| Some(s.index)));
        let next = indices.iter().position(|i| *i == self.subtitle_index).map_or(0, |i| (i+1)%indices.len());
        self.subtitle_index = indices[next];
        self.seek(self.audio.clock())
    }
}

impl Playback {
    pub fn subtitle(&self, time: f64) -> String {
        if !self.subtitles_visible { return String::new(); }
        crate::subtitle::active(if self.sidecar.is_empty() { &self.subtitle_cues } else { &self.sidecar }, time)
    }
}
