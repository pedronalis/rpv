//! Minimal `.amr` / `.awb` demuxer for the RFC 4867 storage format, following FFmpeg's `amr`
//! reader with its frame parser: the `#!AMR\n` or `#!AMR-WB\n` magic, then frames of a header
//! octet (frame type and quality bit) and a payload whose size follows from the frame type.
//! Every packet is one frame; a truncated last frame is still returned, as FFmpeg does, and
//! the decoder rejects it. Multichannel files (`#!AMR_MC1.0`, `#!AMR-WB_MC1.0`) are
//! [`Error::Unsupported`].

use crate::Band;
use rpv_core::{
    Attachment, Codec, Demuxer, Error, Packet, Rational, Result, SeekMode, StreamInfo, StreamKind,
};
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use std::time::Duration;

const MAGIC_NB: &[u8] = b"#!AMR\n";
const MAGIC_WB: &[u8] = b"#!AMR-WB\n";

/// Bytes of a stored frame (header octet included) per frame type.
const PACKED_NB: [u8; 16] = [13, 14, 16, 18, 20, 21, 27, 32, 6, 1, 1, 1, 1, 1, 1, 1];
const PACKED_WB: [u8; 16] = [18, 24, 33, 37, 41, 47, 51, 59, 61, 6, 1, 1, 1, 1, 1, 1];

trait Input: Read + Seek + Send {}
impl<T: Read + Seek + Send> Input for T {}

/// Whether `header` starts with an AMR storage format magic (multichannel included).
pub fn is_amr(header: &[u8]) -> bool {
    header.starts_with(b"#!AMR")
}

pub struct AmrDemuxer {
    input: Box<dyn Input>,
    streams: Vec<StreamInfo>,
    /// File offset of every frame start; the last entry may be a truncated frame.
    frames: Vec<u64>,
    length: u64,
    frame_samples: i64,
    next: usize,
}

impl AmrDemuxer {
    pub fn open(path: &Path) -> Result<Self> {
        Self::from_input(Box::new(std::io::BufReader::new(std::fs::File::open(
            path,
        )?)))
    }

    pub fn from_bytes(data: Vec<u8>) -> Result<Self> {
        Self::from_input(Box::new(std::io::Cursor::new(data)))
    }

    fn from_input(mut input: Box<dyn Input>) -> Result<Self> {
        let length = input.seek(SeekFrom::End(0))?;
        input.seek(SeekFrom::Start(0))?;
        let mut header = [0u8; 15];
        let read = read_up_to(&mut input, &mut header)?;
        let header = &header[..read];
        let (band, start) = if header.starts_with(MAGIC_WB) {
            (Band::Wide, MAGIC_WB.len())
        } else if header.starts_with(MAGIC_NB) {
            (Band::Narrow, MAGIC_NB.len())
        } else if header.starts_with(b"#!AMR_MC1.0\n") || header.starts_with(b"#!AMR-WB_MC1.0\n") {
            return Err(Error::Unsupported("multichannel AMR storage".into()));
        } else {
            return Err(Error::Invalid("not an AMR storage file".into()));
        };
        let sizes = match band {
            Band::Narrow => &PACKED_NB,
            Band::Wide => &PACKED_WB,
        };
        // One pass over the frame headers builds the seek index.
        input.seek(SeekFrom::Start(start as u64))?;
        let mut frames = Vec::new();
        let mut at = start as u64;
        let mut reader = std::io::BufReader::new(&mut input);
        while at < length {
            frames.push(at);
            let mut octet = [0u8; 1];
            reader.read_exact(&mut octet)?;
            let size = u64::from(sizes[usize::from((octet[0] >> 3) & 15)]);
            at += size;
            if size > 1 {
                reader.seek_relative(size as i64 - 1)?;
            }
        }
        drop(reader);
        let sample_rate = band.sample_rate();
        let frame_samples = band.frame_len() as i64;
        let info = StreamInfo {
            index: 0,
            kind: StreamKind::Audio,
            codec: Codec::Other(band.codec_name().into()),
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
            channels: 1,
        };
        Ok(Self {
            input,
            streams: vec![info],
            frames,
            length,
            frame_samples,
            next: 0,
        })
    }
}

fn read_up_to(input: &mut dyn Input, buf: &mut [u8]) -> Result<usize> {
    let mut filled = 0;
    while filled < buf.len() {
        let n = input.read(&mut buf[filled..])?;
        if n == 0 {
            break;
        }
        filled += n;
    }
    Ok(filled)
}

impl Demuxer for AmrDemuxer {
    fn streams(&self) -> &[StreamInfo] {
        &self.streams
    }

    fn attachments(&self) -> &[Attachment] {
        &[]
    }

    fn duration(&self) -> Option<Duration> {
        let samples = self.frames.len() as f64 * self.frame_samples as f64;
        Some(Duration::from_secs_f64(
            samples / f64::from(self.streams[0].sample_rate),
        ))
    }

    fn read_packet(&mut self) -> Result<Option<Packet>> {
        let Some(&start) = self.frames.get(self.next) else {
            return Ok(None);
        };
        let end = self
            .frames
            .get(self.next + 1)
            .copied()
            .unwrap_or(self.length);
        let pts = self.next as i64 * self.frame_samples;
        self.next += 1;
        self.input.seek(SeekFrom::Start(start))?;
        let mut data = vec![0; (end - start) as usize];
        self.input.read_exact(&mut data)?;
        Ok(Some(Packet {
            stream: 0,
            pts: Some(pts),
            dts: Some(pts),
            duration: Some(self.frame_samples),
            keyframe: true,
            data,
        }))
    }

    fn seek(&mut self, to: Duration, _mode: SeekMode) -> Result<()> {
        let rate = f64::from(self.streams[0].sample_rate);
        let frame = (to.as_secs_f64() * rate / self.frame_samples as f64) as usize;
        self.next = frame.min(self.frames.len());
        Ok(())
    }
}
