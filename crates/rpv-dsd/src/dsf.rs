//! `.dsf` demuxer, following FFmpeg's `dsf` reader: the 28 byte `DSD ` chunk, the 52 byte
//! `fmt ` chunk and the `data` chunk, read as packets of one block per channel (planar).
//! The final block group is zero padded; when the sample count says so, its packet keeps
//! only the valid bytes of each channel. A file shorter than its `data` chunk ends early.

use crate::{BitOrder, Layout};
use rpv_core::{
    Attachment, AudioCoding, Demuxer, Error, Packet, Rational, Result, SeekMode, StreamInfo,
    StreamKind,
};
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use std::time::Duration;

trait Input: Read + Seek + Send {}
impl<T: Read + Seek + Send> Input for T {}

/// Where packets start: after the `DSD `, `fmt ` and `data` chunk headers.
const DATA_OFFSET: u64 = 92;

fn invalid(message: &str) -> Error {
    Error::Invalid(format!("DSF file: {message}"))
}

/// Channel counts of DSF channel types 1 to 7 (type 0 and others carry their own count).
const TYPE_CHANNELS: [u32; 8] = [0, 1, 2, 3, 4, 4, 5, 6];

pub struct DsfDemuxer {
    input: Box<dyn Input>,
    streams: Vec<StreamInfo>,
    attachments: Vec<Attachment>,
    channels: u64,
    block_align: u64,
    audio_size: u64,
    data_size: u64,
    data_end: u64,
    pos: u64,
    ended: bool,
    duration: Option<Duration>,
}

impl DsfDemuxer {
    pub fn open(path: &Path) -> Result<Self> {
        Self::from_input(Box::new(std::io::BufReader::new(std::fs::File::open(
            path,
        )?)))
    }

    pub fn from_bytes(data: Vec<u8>) -> Result<Self> {
        Self::from_input(Box::new(std::io::Cursor::new(data)))
    }

    fn from_input(mut input: Box<dyn Input>) -> Result<Self> {
        input.seek(SeekFrom::Start(0))?;
        let mut head = [0u8; DATA_OFFSET as usize];
        input
            .read_exact(&mut head)
            .map_err(|_| invalid("header truncated"))?;
        let le32 = |at: usize| u32::from_le_bytes(head[at..at + 4].try_into().unwrap());
        let le64 = |at: usize| u64::from_le_bytes(head[at..at + 8].try_into().unwrap());
        if &head[..4] != b"DSD " || le64(4) != 28 {
            return Err(invalid("missing DSD chunk"));
        }
        if &head[28..32] != b"fmt " || le64(32) != 52 {
            return Err(invalid("missing fmt chunk"));
        }
        if le32(40) != 1 {
            return Err(invalid("unknown format version"));
        }
        if le32(44) != 0 {
            return Err(invalid("unknown format id"));
        }
        let channel_type = le32(48);
        let channels = le32(52);
        let declared = TYPE_CHANNELS
            .get(channel_type as usize)
            .copied()
            .unwrap_or(0);
        if declared != 0 && channels != declared {
            return Err(invalid("channel count does not match the channel type"));
        }
        if channels == 0 || channels > u32::from(u16::MAX) {
            return Err(invalid("invalid channel count"));
        }
        let sample_rate = le32(56) / 8;
        if sample_rate == 0 || sample_rate > i32::MAX as u32 {
            return Err(invalid("invalid sampling frequency"));
        }
        let order = match le32(60) {
            1 => BitOrder::Lsbf,
            8 => BitOrder::Msbf,
            _ => return Err(invalid("unknown bits per sample")),
        };
        let audio_size = (le64(64) / 8).wrapping_mul(u64::from(channels));
        let block = le32(72);
        if block == 0 || block > i32::MAX as u32 / channels {
            return Err(invalid("invalid block size"));
        }
        let block_align = u64::from(block) * u64::from(channels);
        if &head[80..84] != b"data" {
            return Err(invalid("missing data chunk"));
        }
        let data_size = le64(84).wrapping_sub(12);
        let data_end = 80u64.wrapping_add(le64(84));

        let samples = le64(64) / 8;
        let layout = Layout {
            order,
            planar: true,
        };
        // The `DSD ` chunk points at an ID3v2 tag, whose front cover the player shows.
        let attachments = match le64(20) {
            0 => vec![],
            at => rpv_core::cover::id3v2_at(&mut input, at)
                .into_iter()
                .collect(),
        };
        Ok(Self {
            input,
            attachments,
            streams: vec![StreamInfo {
                index: 0,
                kind: StreamKind::Audio,
                codec: layout.codec(),
                time_base: Rational {
                    num: 1,
                    den: i64::from(sample_rate),
                },
                language: None,
                title: None,
                default: true,
                forced: false,
                extradata: Vec::new(),
                width: 0,
                height: 0,
                sample_rate,
                channels: channels as u16,
            }],
            channels: u64::from(channels),
            block_align,
            audio_size,
            data_size,
            data_end,
            pos: DATA_OFFSET,
            ended: false,
            duration: Some(Duration::from_secs_f64(
                samples as f64 / f64::from(sample_rate),
            )),
        })
    }

    fn packet(&self, data: Vec<u8>, at: u64) -> Packet {
        let pts = ((at - DATA_OFFSET) / self.channels) as i64;
        Packet {
            stream: 0,
            pts: Some(pts),
            dts: Some(pts),
            duration: Some((data.len() as u64 / self.channels) as i64),
            keyframe: true,
            data,
        }
    }

    /// The trimmed last block group: the valid bytes of every channel, concatenated.
    fn last_packet(&mut self) -> Result<Option<Packet>> {
        let at = self.pos;
        let data_pos = at - DATA_OFFSET;
        let size = self.audio_size.wrapping_sub(data_pos) as i64;
        let skip = self
            .data_size
            .wrapping_sub(data_pos)
            .wrapping_sub(size as u64) as i64;
        if size <= 0 || skip <= 0 {
            return Err(invalid("sample count beyond the last block"));
        }
        let (per_channel, skip) = (size as u64 / self.channels, skip as u64 / self.channels);
        let mut data = Vec::with_capacity((per_channel * self.channels) as usize);
        for _ in 0..self.channels {
            let start = data.len();
            let read = (&mut self.input).take(per_channel).read_to_end(&mut data)?;
            if (read as u64) < per_channel {
                data.truncate(start);
                self.ended = true;
                return Ok(None);
            }
            self.input.seek(SeekFrom::Current(skip as i64))?;
            self.pos += per_channel + skip;
        }
        self.pos = self.input.stream_position()?;
        Ok(Some(self.packet(data, at)))
    }
}

impl Demuxer for DsfDemuxer {
    fn streams(&self) -> &[StreamInfo] {
        &self.streams
    }

    fn attachments(&self) -> &[Attachment] {
        &self.attachments
    }

    fn duration(&self) -> Option<Duration> {
        self.duration
    }

    fn audio_coding(&self, _stream: u32) -> AudioCoding {
        AudioCoding {
            block_align: self.block_align as u32,
            bit_rate: self.channels * 8 * u64::from(self.streams[0].sample_rate),
            bits_per_sample: 8,
        }
    }

    fn read_packet(&mut self) -> Result<Option<Packet>> {
        if self.ended || self.pos >= self.data_end {
            return Ok(None);
        }
        if self.data_size > self.audio_size
            && Some(self.pos) == self.data_end.checked_sub(self.block_align)
        {
            return self.last_packet();
        }
        let at = self.pos;
        let size = (self.data_end - at).min(self.block_align);
        let mut data = Vec::with_capacity(size.min(1 << 20) as usize);
        let read = (&mut self.input).take(size).read_to_end(&mut data)? as u64;
        self.pos += read;
        if read == 0 {
            self.ended = true;
            return Ok(None);
        }
        Ok(Some(self.packet(data, at)))
    }

    fn seek(&mut self, to: Duration, _mode: SeekMode) -> Result<()> {
        let rate = u64::from(self.streams[0].sample_rate);
        let target = (to.as_secs_f64() * rate as f64) as u64;
        let group = target.saturating_mul(self.channels) / self.block_align;
        let last = self.data_end.saturating_sub(DATA_OFFSET).saturating_sub(1) / self.block_align;
        self.pos = DATA_OFFSET + group.min(last) * self.block_align;
        self.input.seek(SeekFrom::Start(self.pos))?;
        self.ended = false;
        Ok(())
    }
}
