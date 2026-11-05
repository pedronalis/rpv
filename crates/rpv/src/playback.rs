use rpv_bridge::{BridgeDemuxer, BridgeVideoDecoder};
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
}
impl Playback {
    pub fn open(path: &Path) -> Result<Self> {
        let demux = Box::new(BridgeDemuxer::open(path)?);
        let info = demux.streams().iter().find(|s| s.kind == StreamKind::Video).ok_or_else(|| Error::Invalid("no video stream".into()))?;
        let video = BridgeVideoDecoder::new(info)?;
        Ok(Self { video_index: info.index, time_base: info.time_base, demux, video, current: None, pending: VecDeque::new(), eof: false })
    }
    pub fn advance(&mut self, time: f64) -> Result<()> {
        loop {
            while self.pending.front().is_some_and(|f| self.current.is_none() || seconds(f.pts, self.time_base) <= time) { self.current = self.pending.pop_front(); }
            if !self.pending.is_empty() || self.eof { return Ok(()); }
            match self.demux.read_packet()? {
                Some(packet) if packet.stream == self.video_index => {
                    self.video.send(&packet)?;
                    while let Some(frame) = self.video.receive()? { self.pending.push_back(frame); }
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
