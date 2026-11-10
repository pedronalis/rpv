//! `.dff` (DSDIFF) demuxer, following the DSD part of FFmpeg's `iff` reader: a `FRM8` form
//! of type `DSD ` whose `FVER`, `PROP`/`SND ` (`FS  `, `CHNL`, `CMPR`, `LSCO`) and `DSD `
//! chunks give the rate, the channels and the byte-interleaved, most significant bit first
//! sound data, read as packets of 8192 bytes per channel. DST compression and the chunks of
//! FFmpeg's other IFF formats are [`Error::Unsupported`]; ID3 tags are skipped.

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

/// Largest `PROP` chunk read; a larger one (a huge ID3 tag) is left to FFmpeg.
const MAX_PROP: u64 = 16 << 20;
/// Bytes per channel in one packet: FFmpeg's 1024 block aligns of 8 bits per channel.
const PACKET_BYTES: u64 = 8192;
/// Chunks that make FFmpeg's `iff` reader treat the file as another IFF format.
const FOREIGN: [&[u8; 4]; 17] = [
    b"ABIT", b"ANHD", b"BMHD", b"BODY", b"CAMG", b"CHAN", b"CMAP", b"DBOD", b"DGBL", b"DLOC",
    b"DPAN", b"DPEL", b"MDAT", b"MHDR", b"SXHD", b"TVDC", b"VHDR",
];

fn invalid(message: &str) -> Error {
    Error::Invalid(format!("DSDIFF file: {message}"))
}

fn be64(data: &[u8], at: usize) -> u64 {
    u64::from_be_bytes(data[at..at + 8].try_into().unwrap())
}

#[derive(Default)]
struct Props {
    sample_rate: u32,
    channels: u32,
    compression: Option<[u8; 4]>,
}

/// The `SND ` property chunks of `prop`, which starts after the `SND ` tag.
fn parse_props(prop: &[u8], props: &mut Props) -> Result<()> {
    let mut at = 0usize;
    while at + 12 <= prop.len() {
        let tag: [u8; 4] = prop[at..at + 4].try_into().unwrap();
        let size = be64(prop, at + 4);
        at += 12;
        if size >= i64::MAX as u64 {
            return Err(invalid("property size overflow"));
        }
        // Reads beyond the chunk or the file see zeros, as FFmpeg's do past its end.
        let body = &prop[at..prop.len().min(at.saturating_add(size as usize))];
        let byte = |i: usize| body.get(i).copied().unwrap_or(0);
        let be16 = |i: usize| u16::from_be_bytes([byte(i), byte(i + 1)]);
        match &tag {
            b"ABSS" if size < 8 => return Err(invalid("short ABSS chunk")),
            b"CHNL" => {
                if size < 2 {
                    return Err(invalid("short CHNL chunk"));
                }
                let channels = u32::from(be16(0));
                if channels == 0 || size < 2 + u64::from(channels) * 4 {
                    return Err(invalid("invalid channel list"));
                }
                props.channels = channels;
            }
            b"CMPR" => {
                if size < 4 {
                    return Err(invalid("short CMPR chunk"));
                }
                let kind = [byte(0), byte(1), byte(2), byte(3)];
                if &kind != b"DSD " && &kind != b"DST " {
                    return Err(invalid("unknown compression"));
                }
                props.compression = Some(kind);
            }
            b"FS  " => {
                if size < 4 {
                    return Err(invalid("short FS chunk"));
                }
                props.sample_rate = u32::from_be_bytes([byte(0), byte(1), byte(2), byte(3)]) / 8;
            }
            b"LSCO" => {
                if size < 2 {
                    return Err(invalid("short LSCO chunk"));
                }
                let config = be16(0);
                if config != 0xffff {
                    // Stereo, two undefined entries, 5.0 and 5.1.
                    if let Some(&channels) = [2, 0, 0, 5, 6].get(usize::from(config)) {
                        props.channels = channels;
                    }
                    if props.channels == 0 {
                        return Err(invalid("unknown loudspeaker configuration"));
                    }
                }
            }
            _ => (),
        }
        let next = at as u64 + size + (size & 1);
        if next > prop.len() as u64 {
            break;
        }
        at = next as usize;
    }
    Ok(())
}

pub struct DffDemuxer {
    input: Box<dyn Input>,
    streams: Vec<StreamInfo>,
    channels: u64,
    body_start: u64,
    body_end: u64,
    pos: u64,
    duration: Option<Duration>,
}

impl DffDemuxer {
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
        let mut head = [0u8; 16];
        input
            .read_exact(&mut head)
            .map_err(|_| invalid("header truncated"))?;
        if &head[..4] != b"FRM8" || &head[12..] != b"DSD " {
            return Err(invalid("missing FRM8 DSD form"));
        }
        let (mut version, mut props, mut body) = (false, None, None);
        let mut pos = 16u64;
        let mut chunk = [0u8; 12];
        while pos.saturating_add(12) <= length {
            input.seek(SeekFrom::Start(pos))?;
            input.read_exact(&mut chunk)?;
            let tag: [u8; 4] = chunk[..4].try_into().unwrap();
            let size = be64(&chunk, 4);
            let data = pos + 12;
            if size >= i64::MAX as u64 || data + size > i64::MAX as u64 {
                return Err(invalid("chunk size overflow"));
            }
            match &tag {
                b"FVER" if size < 4 => return Err(invalid("short FVER chunk")),
                b"FVER" => version = true,
                b"PROP" => {
                    if size < 4 {
                        return Err(invalid("short PROP chunk"));
                    }
                    let available = size.min(length - data);
                    if available > MAX_PROP {
                        return Err(Error::Unsupported("DSDIFF PROP chunk too large".into()));
                    }
                    let mut prop = vec![0u8; available as usize];
                    input.read_exact(&mut prop)?;
                    if prop.get(..4) == Some(b"SND ") {
                        if !version {
                            return Err(invalid("properties before the version"));
                        }
                        parse_props(&prop[4..], props.get_or_insert_with(Props::default))?;
                    }
                }
                b"DSD " | b"DST " => body = Some((data, data + size)),
                b"DIIN" if !version => return Err(invalid("information before the version")),
                b"COMT" if size < 2 || !version => return Err(invalid("invalid COMT chunk")),
                tag if FOREIGN.contains(&tag) => {
                    return Err(Error::Unsupported("IFF chunk outside DSDIFF".into()));
                }
                _ => (),
            }
            pos = data + size + (size & 1);
        }
        if !version {
            return Err(invalid("no FVER chunk"));
        }
        let props = props.unwrap_or_default();
        match props.compression.as_ref() {
            Some(b"DSD ") => (),
            Some(_) => return Err(Error::Unsupported("DST compressed DSDIFF".into())),
            None => return Err(invalid("no compression type")),
        }
        if props.sample_rate == 0 || props.sample_rate > i32::MAX as u32 {
            return Err(invalid("invalid sample rate"));
        }
        if props.channels == 0 || props.channels > u32::from(u16::MAX) {
            return Err(invalid("no channels"));
        }
        let Some((body_start, body_end)) = body else {
            return Err(invalid("no sound data"));
        };
        input.seek(SeekFrom::Start(body_start))?;
        let channels = u64::from(props.channels);
        let frames = (body_end.min(length) - body_start.min(length)) / channels;
        let layout = Layout {
            order: BitOrder::Msbf,
            planar: false,
        };
        Ok(Self {
            input,
            streams: vec![StreamInfo {
                index: 0,
                kind: StreamKind::Audio,
                codec: layout.codec(),
                time_base: Rational {
                    num: 1,
                    den: i64::from(props.sample_rate),
                },
                language: None,
                title: None,
                default: true,
                forced: false,
                extradata: Vec::new(),
                width: 0,
                height: 0,
                sample_rate: props.sample_rate,
                channels: props.channels as u16,
            }],
            channels,
            body_start,
            body_end,
            pos: body_start,
            duration: Some(Duration::from_secs_f64(
                frames as f64 / f64::from(props.sample_rate),
            )),
        })
    }
}

impl Demuxer for DffDemuxer {
    fn streams(&self) -> &[StreamInfo] {
        &self.streams
    }

    fn attachments(&self) -> &[Attachment] {
        &[]
    }

    fn duration(&self) -> Option<Duration> {
        self.duration
    }

    fn audio_coding(&self, _stream: u32) -> AudioCoding {
        AudioCoding {
            block_align: (self.channels * 8) as u32,
            bit_rate: self.channels * 8 * u64::from(self.streams[0].sample_rate),
            bits_per_sample: 8,
        }
    }

    fn read_packet(&mut self) -> Result<Option<Packet>> {
        if self.pos >= self.body_end {
            return Ok(None);
        }
        let at = self.pos;
        let size = (self.body_end - at).min(PACKET_BYTES * self.channels);
        let mut data = Vec::with_capacity(size.min(1 << 20) as usize);
        let read = (&mut self.input).take(size).read_to_end(&mut data)? as u64;
        if read == 0 {
            self.pos = self.body_end;
            return Ok(None);
        }
        self.pos += read;
        let pts = ((at - self.body_start) / self.channels) as i64;
        Ok(Some(Packet {
            stream: 0,
            pts: Some(pts),
            dts: Some(pts),
            duration: Some((read / self.channels) as i64),
            keyframe: true,
            data,
        }))
    }

    fn seek(&mut self, to: Duration, _mode: SeekMode) -> Result<()> {
        let rate = u64::from(self.streams[0].sample_rate);
        let target = (to.as_secs_f64() * rate as f64) as u64;
        let packet = PACKET_BYTES * self.channels;
        let offset = target.saturating_mul(self.channels) / packet * packet;
        let last = (self.body_end - self.body_start).saturating_sub(1) / packet * packet;
        self.pos = self.body_start + offset.min(last);
        self.input.seek(SeekFrom::Start(self.pos))?;
        Ok(())
    }
}
