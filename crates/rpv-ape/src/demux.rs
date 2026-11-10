//! Minimal `.ape` demuxer, following FFmpeg's `ape` reader: the descriptor and header of
//! file versions 3.80 to 3.99, the seek table that locates each frame, and packets made of
//! the block count, the frame's byte (or, before 3.81, bit) offset into its first 32 bit
//! word, and the word-aligned frame data. Streams this crate cannot decode (32 bit samples,
//! more than two channels) still demux, so the player can hand their packets to FFmpeg's
//! decoder.

use crate::Header;
use rpv_core::{
    Attachment, AudioCoding, Codec, Demuxer, Error, Packet, Rational, Result, SeekMode, StreamInfo,
    StreamKind,
};
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use std::time::Duration;

const MIN_VERSION: u16 = 3800;
const MAX_VERSION: u16 = 3990;
const FLAG_8_BIT: u16 = 1;
const FLAG_PEAK_LEVEL: u16 = 4;
const FLAG_24_BIT: u16 = 8;
const FLAG_SEEK_ELEMENTS: u16 = 16;
const FLAG_CREATE_WAV_HEADER: u16 = 32;

trait Input: Read + Seek + Send {}
impl<T: Read + Seek + Send> Input for T {}

#[derive(Clone, Copy, Debug)]
struct Frame {
    pos: i64,
    size: i64,
    blocks: u32,
    skip: u32,
    pts: i64,
}

fn invalid(message: &str) -> Error {
    Error::Invalid(format!("APE file: {message}"))
}

pub struct ApeDemuxer {
    input: Box<dyn Input>,
    attachments: Vec<Attachment>,
    length: u64,
    streams: Vec<StreamInfo>,
    bits_per_sample: u32,
    blocks_per_frame: u32,
    frames: Vec<Frame>,
    next: usize,
    ended: bool,
    duration: Option<Duration>,
}

impl ApeDemuxer {
    pub fn open(path: &Path) -> Result<Self> {
        Self::from_input(Box::new(std::io::BufReader::new(std::fs::File::open(
            path,
        )?)))
    }

    pub fn from_bytes(data: Vec<u8>) -> Result<Self> {
        Self::from_input(Box::new(std::io::Cursor::new(data)))
    }

    /// Bits per sample, which the decoder needs from the container.
    pub fn bits_per_sample(&self) -> u32 {
        self.bits_per_sample
    }

    fn from_input(mut input: Box<dyn Input>) -> Result<Self> {
        let length = input.seek(SeekFrom::End(0))?;
        input.seek(SeekFrom::Start(0))?;
        let mut head = vec![0u8; 512.min(length as usize)];
        input.read_exact(&mut head)?;
        let le16 = |at: usize| -> Result<u16> {
            head.get(at..at + 2)
                .map(|b| u16::from_le_bytes([b[0], b[1]]))
                .ok_or_else(|| invalid("header truncated"))
        };
        let le32 = |at: usize| -> Result<u32> {
            head.get(at..at + 4)
                .map(|b| u32::from_le_bytes(b.try_into().unwrap()))
                .ok_or_else(|| invalid("header truncated"))
        };
        if head.get(..4) != Some(b"MAC ") {
            return Err(invalid("missing MAC signature"));
        }
        let version = le16(4)?;
        if !(MIN_VERSION..=MAX_VERSION).contains(&version) {
            return Err(Error::Unsupported(format!("APE file version {version}")));
        }
        let (compression, flags, blocks_per_frame, final_blocks, total_frames, bits, channels);
        let (sample_rate, descriptor, header_length, mut seek_length, wav_header, wav_tail);
        let table_at;
        if version >= 3980 {
            descriptor = le32(8)?;
            header_length = le32(12)?;
            seek_length = le32(16)?;
            wav_header = le32(20)?;
            wav_tail = le32(32)?;
            let at = descriptor.max(52) as usize;
            if at + 24 > head.len() {
                return Err(invalid("header truncated"));
            }
            compression = le16(at)?;
            flags = le16(at + 2)?;
            blocks_per_frame = le32(at + 4)?;
            final_blocks = le32(at + 8)?;
            total_frames = le32(at + 12)?;
            bits = u32::from(le16(at + 16)?);
            channels = le16(at + 18)?;
            sample_rate = le32(at + 20)?;
            table_at = at as u64 + 24;
        } else {
            descriptor = 0;
            let mut header = 32;
            compression = le16(6)?;
            flags = le16(8)?;
            channels = le16(10)?;
            sample_rate = le32(12)?;
            wav_header = le32(16)?;
            wav_tail = le32(20)?;
            total_frames = le32(24)?;
            final_blocks = le32(28)?;
            let mut at = 32;
            if flags & FLAG_PEAK_LEVEL != 0 {
                at += 4;
                header += 4;
            }
            if flags & FLAG_SEEK_ELEMENTS != 0 {
                seek_length = le32(at)?.wrapping_mul(4);
                at += 4;
                header += 4;
            } else {
                seek_length = total_frames.wrapping_mul(4);
            }
            header_length = header;
            bits = if flags & FLAG_8_BIT != 0 {
                8
            } else if flags & FLAG_24_BIT != 0 {
                24
            } else {
                16
            };
            blocks_per_frame = if version >= 3950 {
                73728 * 4
            } else if version >= 3900 || compression >= 4000 {
                73728
            } else {
                9216
            };
            if flags & FLAG_CREATE_WAV_HEADER == 0 {
                at += wav_header as usize;
            }
            table_at = at as u64;
        }
        if total_frames == 0 {
            return Err(invalid("no frames"));
        }
        if channels == 0 || sample_rate == 0 || sample_rate > i32::MAX as u32 {
            return Err(invalid("no channels or sample rate"));
        }
        if u64::from(seek_length / 4) < u64::from(total_frames)
            || table_at + u64::from(total_frames) * 4 > length
        {
            return Err(invalid("seek table shorter than the frame count"));
        }
        let mut table = vec![0u8; total_frames as usize * 4];
        input.seek(SeekFrom::Start(table_at))?;
        input.read_exact(&mut table)?;
        let entry = |i: usize| {
            i64::from(u32::from_le_bytes(
                table[i * 4..i * 4 + 4].try_into().unwrap(),
            ))
        };

        let mut first = i64::from(descriptor)
            + i64::from(header_length)
            + i64::from(seek_length)
            + i64::from(wav_header);
        if version < 3810 {
            first += i64::from(total_frames);
        }
        let count = total_frames as usize;
        let mut frames = vec![
            Frame {
                pos: first,
                size: 0,
                blocks: blocks_per_frame,
                skip: 0,
                pts: 0,
            };
            count
        ];
        for i in 1..count {
            frames[i].pos = entry(i);
            frames[i - 1].size = frames[i].pos - frames[i - 1].pos;
            frames[i].skip = ((frames[i].pos - frames[0].pos) & 3) as u32;
        }
        frames[count - 1].blocks = final_blocks;
        let mut final_size = length as i64 - frames[count - 1].pos - i64::from(wav_tail);
        final_size -= final_size & 3;
        if final_size <= 0 {
            final_size = i64::from(final_blocks) * 8;
        }
        frames[count - 1].size = final_size;
        for frame in &mut frames {
            if frame.skip != 0 {
                frame.pos -= i64::from(frame.skip);
                frame.size += i64::from(frame.skip);
            }
            if frame.size > i64::from(i32::MAX) - 3 {
                return Err(invalid("frame too large"));
            }
            frame.size = (frame.size + 3) & !3;
        }
        if version < 3810 {
            // One byte per frame after the seek table: the bit offset into its first word.
            seek_length = seek_length / 4 - total_frames;
            let at = table_at + u64::from(total_frames) * 4 + u64::from(seek_length);
            let mut bits = vec![0u8; count];
            input.seek(SeekFrom::Start(at))?;
            input
                .read_exact(&mut bits)
                .map_err(|_| invalid("bit table truncated"))?;
            for i in 0..count {
                if i > 0 && bits[i] != 0 {
                    frames[i - 1].size += 4;
                }
                frames[i].skip = (frames[i].skip << 3) + u32::from(bits[i]);
            }
        }
        for (i, frame) in frames.iter_mut().enumerate() {
            frame.pts = i as i64 * i64::from(blocks_per_frame);
        }
        let total =
            u64::from(total_frames - 1) * u64::from(blocks_per_frame) + u64::from(final_blocks);
        let header = Header {
            version,
            compression,
            flags,
        };
        // The front cover of a trailing APEv2 tag, which the player shows.
        let attachments = rpv_core::cover::ape_tag(&mut input).into_iter().collect();
        Ok(Self {
            input,
            attachments,
            length,
            streams: vec![StreamInfo {
                index: 0,
                kind: StreamKind::Audio,
                codec: Codec::Other("ape".into()),
                time_base: Rational {
                    num: 1,
                    den: i64::from(sample_rate),
                },
                language: None,
                title: None,
                default: true,
                forced: false,
                extradata: header.to_extradata(),
                width: 0,
                height: 0,
                sample_rate,
                channels,
            }],
            bits_per_sample: bits,
            blocks_per_frame,
            frames,
            next: 0,
            ended: false,
            duration: Some(Duration::from_secs_f64(
                total as f64 / f64::from(sample_rate),
            )),
        })
    }
}

impl Demuxer for ApeDemuxer {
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
            bits_per_sample: self.bits_per_sample,
            ..AudioCoding::default()
        }
    }

    fn read_packet(&mut self) -> Result<Option<Packet>> {
        if self.ended {
            return Ok(None);
        }
        let Some(frame) = self.frames.get(self.next).copied() else {
            return Ok(None);
        };
        self.next += 1;
        if frame.pos < 0 || frame.pos as u64 >= self.length {
            self.ended = true;
            return Ok(None);
        }
        if frame.size <= 0 {
            return Err(invalid("invalid frame size"));
        }
        self.input.seek(SeekFrom::Start(frame.pos as u64))?;
        let mut data = Vec::with_capacity(8 + frame.size as usize);
        data.extend_from_slice(&frame.blocks.to_le_bytes());
        data.extend_from_slice(&frame.skip.to_le_bytes());
        let read = (&mut self.input)
            .take(frame.size as u64)
            .read_to_end(&mut data)?;
        // A short read is the end of a truncated file, as for FFmpeg.
        if (read as i64) < frame.size {
            self.ended = true;
        }
        Ok(Some(Packet {
            stream: 0,
            pts: Some(frame.pts),
            dts: Some(frame.pts),
            duration: Some(i64::from(frame.blocks)),
            keyframe: true,
            data,
        }))
    }

    fn seek(&mut self, to: Duration, _mode: SeekMode) -> Result<()> {
        let rate = self.streams[0].sample_rate;
        let target = (to.as_secs_f64() * f64::from(rate)) as u64;
        let index = target / u64::from(self.blocks_per_frame.max(1));
        self.next = (index as usize).min(self.frames.len() - 1);
        self.ended = false;
        Ok(())
    }
}
