//! Audio frame splitting for AVI chunks.
//!
//! AVI usually stores one codec frame per chunk, but the FFmpeg demuxer runs the audio
//! parsers over each chunk (`AVSTREAM_PARSE_TIMESTAMPS`), so a chunk may contain several
//! MP3/AC-3/AAC frames and a frame may straddle a chunk boundary. The packet boundaries and
//! the byte-offset timestamp correction implemented here follow that parser pipeline.
use rpv_core::{Codec, StreamInfo};

use crate::{Rational, rescale, rescale_down};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Kind {
    #[default]
    None,
    MpegAudio,
    Ac3,
    Aac,
}

#[derive(Clone, Debug)]
pub struct Splitter {
    kind: Kind,
    buffer: Vec<u8>,
    /// Decode timestamp of the chunk where `buffer` starts.
    base: i64,
    /// Byte offset of `buffer`'s first byte inside that chunk.
    offset: usize,
    time_base: Rational,
    /// AC-3/AAC parsers need the next header before releasing the previous frame.
    held: Option<Frame>,
}

impl Default for Splitter {
    fn default() -> Self {
        Self {
            kind: Kind::None,
            buffer: Vec::new(),
            base: 0,
            offset: 0,
            time_base: Rational { num: 0, den: 1 },
            held: None,
        }
    }
}

#[derive(Clone, Debug)]
pub struct Frame {
    pub data: Vec<u8>,
    pub dts: i64,
    pub duration: i64,
}

impl Splitter {
    pub fn push(&mut self, data: &[u8], base: i64, info: &StreamInfo) -> Vec<Frame> {
        if self.kind == Kind::None {
            self.kind = match info.codec {
                Codec::Mp3 => Kind::MpegAudio,
                Codec::Other(ref name) if name == "mp2" || name == "mp1" => Kind::MpegAudio,
                Codec::Ac3 | Codec::Eac3 => Kind::Ac3,
                // AAC with AudioSpecificConfig stores raw frames, not ADTS; FFmpeg turns
                // parsing off in that case too.
                Codec::Aac if info.extradata.is_empty() => Kind::Aac,
                _ => Kind::None,
            };
            self.time_base = info.time_base;
        }
        if self.kind == Kind::None {
            return Vec::new();
        }
        let leftover = self.buffer.len();
        let old_base = self.base;
        let old_offset = self.offset;
        self.buffer.extend_from_slice(data);
        let mut frames = Vec::new();
        let mut pos = 0usize;
        let mut dropped = 0usize;
        loop {
            let Some(header) = header(self.kind, &self.buffer[pos..], info.sample_rate) else {
                if pos == self.buffer.len() {
                    break;
                }
                // Resynchronise one byte at a time; only a malformed chunk pays this.
                pos += 1;
                dropped += 1;
                if dropped > 4096 {
                    break;
                }
                continue;
            };
            if header.size == 0 || pos + header.size > self.buffer.len() {
                break;
            }
            let (frame_base, frame_offset) = if pos < leftover {
                (old_base, old_offset + pos)
            } else {
                (base, pos - leftover)
            };
            let duration = rescale_down(
                i64::from(header.samples),
                1,
                i64::from(info.sample_rate.max(1)),
                self.time_base.num,
                self.time_base.den,
            )
            .max(1);
            let correction = rescale(frame_offset as i64, duration, header.size as i64, 1, 1);
            let frame = Frame {
                data: self.buffer[pos..pos + header.size].to_vec(),
                dts: frame_base + correction,
                duration,
            };
            if matches!(self.kind, Kind::Ac3 | Kind::Aac) {
                if let Some(previous) = self.held.replace(frame) {
                    frames.push(previous);
                }
            } else {
                frames.push(frame);
            }
            pos += header.size;
        }
        let remaining = self.buffer.len() - pos;
        if pos < leftover {
            self.base = old_base;
            self.offset = old_offset + pos;
        } else {
            self.base = base;
            self.offset = pos - leftover;
        }
        if remaining == 0 {
            self.buffer.clear();
            self.offset = 0;
        } else {
            self.buffer.drain(..pos);
        }
        // A stream that never resynchronises would otherwise grow forever; give up and let
        // the caller hand chunks through untouched.
        if self.buffer.len() > 8 << 20 {
            self.buffer.clear();
            self.kind = Kind::None;
        }
        frames
    }

    pub fn active(&self) -> bool {
        self.kind != Kind::None
    }

    /// Release the frame the AC-3/AAC parser was holding for lookahead.
    pub fn flush(&mut self) -> Option<Frame> {
        self.held.take()
    }
}

#[derive(Clone, Copy)]
struct Header {
    size: usize,
    samples: u32,
}

fn header(kind: Kind, data: &[u8], sample_rate: u32) -> Option<Header> {
    match kind {
        Kind::MpegAudio => mpeg_audio(data),
        Kind::Ac3 => ac3(data),
        Kind::Aac => aac(data, sample_rate),
        Kind::None => None,
    }
}

fn mpeg_audio(data: &[u8]) -> Option<Header> {
    if data.len() < 4 {
        return None;
    }
    let h = u32::from_be_bytes([data[0], data[1], data[2], data[3]]);
    if h & 0xffe0_0000 != 0xffe0_0000 {
        return None;
    }
    let version = (h >> 19) & 3; // 3 = MPEG1, 2 = MPEG2, 0 = MPEG2.5
    let layer = (h >> 17) & 3; // 3 = I, 2 = II, 1 = III
    let bitrate_index = ((h >> 12) & 0xf) as usize;
    let rate_index = ((h >> 10) & 3) as usize;
    let padding = (h >> 9) & 1;
    if version == 1 || layer == 0 || bitrate_index == 0 || bitrate_index == 15 || rate_index == 3 {
        return None;
    }
    let sample_rate = match version {
        3 => [44100, 48000, 32000][rate_index],
        2 => [22050, 24000, 16000][rate_index],
        _ => [11025, 12000, 8000][rate_index],
    };
    let bitrate = match (version, layer) {
        (3, 3) => [
            0, 32, 64, 96, 128, 160, 192, 224, 256, 288, 320, 352, 384, 416, 448,
        ][bitrate_index],
        (3, 2) => [
            0, 32, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320, 384,
        ][bitrate_index],
        (3, 1) => [
            0, 32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320,
        ][bitrate_index],
        (_, 3) => [
            0, 32, 48, 56, 64, 80, 96, 112, 128, 144, 160, 176, 192, 224, 256,
        ][bitrate_index],
        (_, _) => [0, 8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160][bitrate_index],
    };
    let (size, samples) = if layer == 3 {
        let size = (12 * bitrate * 1000 / sample_rate + padding) * 4;
        (size as usize, 384)
    } else if layer == 1 && version != 3 {
        let size = 72 * bitrate * 1000 / sample_rate + padding;
        (size as usize, 576)
    } else {
        let size = 144 * bitrate * 1000 / sample_rate + padding;
        (size as usize, 1152)
    };
    (size >= 4).then_some(Header { size, samples })
}

const AC3_BITRATES: [u32; 19] = [
    32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320, 384, 448, 512, 576, 640,
];

fn ac3(data: &[u8]) -> Option<Header> {
    if data.len() < 6 || data[0] != 0x0b || data[1] != 0x77 {
        return None;
    }
    let byte4 = data[4];
    let fscod = byte4 >> 6;
    if fscod == 3 {
        // E-AC-3: frmsiz is an 11-bit field after strmtyp/substreamid.
        let frmsiz = (u16::from(data[2] & 0x07) << 8) | u16::from(data[3]);
        let size = (usize::from(frmsiz) + 1) * 2;
        let numblks = match (byte4 >> 4) & 3 {
            0 => 1,
            1 => 2,
            2 => 3,
            _ => 6,
        };
        return Some(Header {
            size,
            samples: 256 * numblks,
        });
    }
    let frmsizecod = usize::from(byte4 & 0x3f);
    let bitrate = *AC3_BITRATES.get(frmsizecod >> 1)?;
    let sample_rate = [48000u32, 44100, 32000][usize::from(fscod)];
    let words = bitrate * 1000 * 1536 / (sample_rate * 16);
    Some(Header {
        size: (words * 2) as usize,
        samples: 1536,
    })
}

fn aac(data: &[u8], _sample_rate: u32) -> Option<Header> {
    if data.len() < 7 || data[0] != 0xff || data[1] & 0xf0 != 0xf0 {
        return None;
    }
    let protection_absent = data[1] & 1;
    let header_len = if protection_absent == 1 { 7 } else { 9 };
    let size = ((usize::from(data[3] & 3)) << 11)
        | (usize::from(data[4]) << 3)
        | (usize::from(data[5]) >> 5);
    if size < header_len {
        return None;
    }
    Some(Header {
        size,
        samples: 1024,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mp3_frame_size_and_samples() {
        // MPEG-1 Layer III, 128 kbps, 48 kHz, no padding.
        let h = [0xff, 0xfb, 0x94, 0x00];
        let header = mpeg_audio(&h).unwrap();
        assert_eq!(header.size, 384);
        assert_eq!(header.samples, 1152);
    }

    #[test]
    fn ac3_frame_size_and_samples() {
        // 48 kHz, 192 kbps (frmsizecod 20), so 768 bytes per frame.
        let h = [0x0b, 0x77, 0x00, 0x00, 0x14, 0x00];
        let header = ac3(&h).unwrap();
        assert_eq!(header.size, 768);
        assert_eq!(header.samples, 1536);
    }

    #[test]
    fn adts_frame_length_is_read() {
        // ADTS, protection absent, frame length 7 + 100 = 107.
        let h = [0xff, 0xf1, 0x50, 0x80, 0x0d, 0x60, 0x00];
        let header = aac(&h, 48000).unwrap();
        assert_eq!(header.size, 107);
        assert_eq!(header.samples, 1024);
    }
}
