//! Minimal `.wv` demuxer: a sequence of `wvpk` blocks, grouped into packets the way FFmpeg's
//! `wv` demuxer does (every block up to the one flagged final, so all channels of a sample
//! range travel together). Blocks without samples carry only metadata and are skipped; a
//! trailing APE or ID3 tag ends the stream at the first offset that is not a block header.

use rpv_core::{
    Attachment, Codec, Demuxer, Error, Packet, Rational, Result, SeekMode, StreamInfo, StreamKind,
};
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use std::time::Duration;

const HEADER_LEN: usize = 32;
/// FFmpeg's limit on one block's size.
const BLOCK_LIMIT: u32 = 1 << 20;
const MIN_VERSION: u16 = 0x402;
const MAX_VERSION: u16 = 0x410;

trait Input: Read + Seek + Send {}
impl<T: Read + Seek + Send> Input for T {}

#[derive(Clone, Copy, Debug)]
struct Entry {
    pos: u64,
    len: usize,
    pts: i64,
}

/// Parsed fields of one block header.
#[derive(Clone, Copy, Debug)]
pub struct BlockHeader {
    /// Bytes after the header.
    pub body: u32,
    pub version: u16,
    pub total_samples: u32,
    pub block_index: u32,
    pub samples: u32,
    pub flags: u32,
}

impl BlockHeader {
    pub fn parse(data: &[u8]) -> Option<Self> {
        if data.len() < HEADER_LEN || &data[..4] != b"wvpk" {
            return None;
        }
        let le32 = |at: usize| u32::from_le_bytes(data[at..at + 4].try_into().unwrap());
        let size = le32(4);
        if !(24..=BLOCK_LIMIT).contains(&size) {
            return None;
        }
        Some(Self {
            body: size - 24,
            version: u16::from_le_bytes([data[8], data[9]]),
            total_samples: le32(12),
            block_index: le32(16),
            samples: le32(20),
            flags: le32(24),
        })
    }

    fn is_final(&self) -> bool {
        self.flags & 0x1000 != 0
    }

    fn is_single(&self) -> bool {
        self.flags & 0x1800 == 0x1800
    }
}

const RATES: [u32; 15] = [
    6000, 8000, 9600, 11025, 12000, 16000, 22050, 24000, 32000, 44100, 48000, 64000, 88200, 96000,
    192000,
];

/// Channel count, custom rate and DSD rate multiplier from a block's metadata.
fn block_metadata(body: &[u8]) -> (Option<u16>, Option<u32>, Option<u32>) {
    let (mut channels, mut rate, mut rate_shift) = (None, None, None);
    let mut at = 0;
    while at + 2 <= body.len() {
        let id = body[at];
        let mut size = usize::from(body[at + 1]);
        at += 2;
        if id & 0x80 != 0 {
            let Some(high) = body.get(at..at + 2) else {
                break;
            };
            size |= usize::from(u16::from_le_bytes([high[0], high[1]])) << 8;
            at += 2;
        }
        size <<= 1;
        let padded = size;
        if id & 0x40 != 0 {
            size = size.saturating_sub(1);
        }
        let Some(payload) = body.get(at..at + size) else {
            break;
        };
        match id & 0x3f {
            0xd if size >= 2 => {
                let mut count = u16::from(payload[0]);
                if size >= 6 {
                    count = (count | u16::from(payload[2] & 0xf) << 8) + 1;
                }
                channels = Some(count);
            }
            0xe if size >= 2 => rate_shift = Some(u32::from(payload[0] & 0x1f)),
            0x27 if size >= 3 => {
                rate = Some(
                    u32::from(payload[0])
                        | u32::from(payload[1]) << 8
                        | u32::from(payload[2]) << 16,
                )
            }
            _ => (),
        }
        at += padded;
    }
    (channels, rate, rate_shift)
}

pub struct WvDemuxer {
    input: Box<dyn Input>,
    attachments: Vec<Attachment>,
    streams: Vec<StreamInfo>,
    packets: Vec<Entry>,
    next: usize,
    duration: Option<Duration>,
}

impl WvDemuxer {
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
        let mut packets = Vec::new();
        let mut first: Option<(BlockHeader, Vec<u8>)> = None;
        let mut total = 0u64;
        let mut pos = 0u64;
        let mut open: Option<Entry> = None;
        let mut header = [0u8; HEADER_LEN];
        while pos + HEADER_LEN as u64 <= length {
            input.seek(SeekFrom::Start(pos))?;
            input.read_exact(&mut header)?;
            let Some(block) = BlockHeader::parse(&header) else {
                break;
            };
            let end = pos + HEADER_LEN as u64 + u64::from(block.body);
            if end > length {
                break;
            }
            if block.samples != 0 {
                if !(MIN_VERSION..=MAX_VERSION).contains(&block.version) {
                    return Err(Error::Unsupported(format!(
                        "WavPack version {:#x}",
                        block.version
                    )));
                }
                if first.is_none() {
                    let mut body = vec![0; block.body as usize];
                    input.read_exact(&mut body)?;
                    first = Some((block, body));
                }
                match &mut open {
                    Some(entry) => entry.len += (end - pos) as usize,
                    None => {
                        open = Some(Entry {
                            pos,
                            len: (end - pos) as usize,
                            pts: i64::from(block.block_index),
                        });
                        total += u64::from(block.samples);
                    }
                }
                if block.is_final() {
                    packets.extend(open.take());
                }
            }
            pos = end;
        }
        let Some((block, body)) = first else {
            return Err(Error::Invalid("no WavPack audio blocks".into()));
        };
        let flags = block.flags;
        let dsd = flags & 0x8000_0000 != 0;
        let mut channels = if flags & 4 != 0 { 1 } else { 2 };
        let mut rate = RATES.get(((flags >> 23) & 0xf) as usize).copied();
        let mut rate_shift = if dsd { 2 } else { 0 };
        if rate.is_none() || !block.is_single() || dsd {
            let (count, custom, shift) = block_metadata(&body);
            if !block.is_single() {
                channels = count.ok_or_else(|| {
                    Error::Invalid("multichannel WavPack without channel information".into())
                })?;
            }
            if rate.is_none() {
                rate = custom;
            }
            if dsd && let Some(shift) = shift {
                rate_shift = shift;
            }
        }
        let rate = rate
            .and_then(|rate| rate.checked_shl(rate_shift))
            .filter(|&rate| rate > 0 && rate < i32::MAX as u32)
            .ok_or_else(|| Error::Invalid("WavPack sample rate unknown".into()))?;
        if channels == 0 {
            return Err(Error::Invalid("WavPack without channels".into()));
        }
        let samples = if block.total_samples != u32::MAX {
            u64::from(block.total_samples)
        } else {
            total
        };
        // The front cover of a trailing APEv2 tag, which the player shows.
        let attachments = rpv_core::cover::ape_tag(&mut input).into_iter().collect();
        Ok(Self {
            input,
            attachments,
            streams: vec![StreamInfo {
                index: 0,
                kind: StreamKind::Audio,
                codec: Codec::Other("wavpack".into()),
                time_base: Rational {
                    num: 1,
                    den: i64::from(rate),
                },
                language: None,
                title: None,
                default: true,
                forced: false,
                extradata: block.version.to_le_bytes().to_vec(),
                width: 0,
                height: 0,
                sample_rate: rate,
                channels,
            }],
            packets,
            next: 0,
            duration: Some(Duration::from_secs_f64(samples as f64 / f64::from(rate))),
        })
    }
}

impl Demuxer for WvDemuxer {
    fn streams(&self) -> &[StreamInfo] {
        &self.streams
    }

    fn attachments(&self) -> &[Attachment] {
        &self.attachments
    }

    fn duration(&self) -> Option<Duration> {
        self.duration
    }

    fn read_packet(&mut self) -> Result<Option<Packet>> {
        let Some(entry) = self.packets.get(self.next).copied() else {
            return Ok(None);
        };
        self.next += 1;
        self.input.seek(SeekFrom::Start(entry.pos))?;
        let mut data = vec![0; entry.len];
        self.input.read_exact(&mut data)?;
        let samples = BlockHeader::parse(&data).map_or(0, |block| block.samples);
        Ok(Some(Packet {
            stream: 0,
            pts: Some(entry.pts),
            dts: Some(entry.pts),
            duration: Some(i64::from(samples)),
            keyframe: true,
            data,
        }))
    }

    fn seek(&mut self, to: Duration, _mode: SeekMode) -> Result<()> {
        let rate = self.streams[0].sample_rate;
        let target = (to.as_secs_f64() * f64::from(rate)) as i64;
        self.next = self
            .packets
            .iter()
            .rposition(|entry| entry.pts <= target)
            .unwrap_or(0);
        Ok(())
    }
}
