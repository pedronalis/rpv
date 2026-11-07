//! Opus packet framing: the TOC byte and the four frame packing codes (RFC 6716, Section 3).
//!
//! The parser also implements the self-delimiting variant (Appendix B), which is how the
//! streams of a multichannel Opus packet are laid out one after another.

use crate::head::{OpusHead, SILENCE};
use rpv_core::{Error, Result};

/// A packet may hold at most 120 ms of audio, i.e. 48 frames of 2.5 ms.
pub const MAX_FRAMES: usize = 48;
/// No frame may exceed 1275 bytes (rule R2).
pub const MAX_FRAME_BYTES: usize = 1275;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Silk,
    Hybrid,
    Celt,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Bandwidth {
    Narrow,
    Medium,
    Wide,
    SuperWide,
    Full,
}

impl Bandwidth {
    pub fn hz(self) -> u32 {
        match self {
            Bandwidth::Narrow => 4_000,
            Bandwidth::Medium => 6_000,
            Bandwidth::Wide => 8_000,
            Bandwidth::SuperWide => 12_000,
            Bandwidth::Full => 20_000,
        }
    }
}

/// The parameters a packet's TOC byte selects; they are shared by all of its frames.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Toc {
    pub config: u8,
    pub stereo: bool,
    /// Frame count code, 0 to 3.
    pub code: u8,
    pub mode: Mode,
    pub bandwidth: Bandwidth,
    /// Samples per channel of one frame, at 48 kHz.
    pub samples: usize,
}

impl Toc {
    pub fn parse(byte: u8) -> Self {
        let config = byte >> 3;
        let (mode, bandwidth, samples) = match config {
            0..=11 => (
                Mode::Silk,
                match config / 4 {
                    0 => Bandwidth::Narrow,
                    1 => Bandwidth::Medium,
                    _ => Bandwidth::Wide,
                },
                [480, 960, 1920, 2880][usize::from(config & 3)],
            ),
            12..=15 => (
                Mode::Hybrid,
                if config < 14 {
                    Bandwidth::SuperWide
                } else {
                    Bandwidth::Full
                },
                480 << (config & 1),
            ),
            _ => (
                Mode::Celt,
                match config / 4 {
                    4 => Bandwidth::Narrow,
                    5 => Bandwidth::Wide,
                    6 => Bandwidth::SuperWide,
                    _ => Bandwidth::Full,
                },
                120 << (config & 3),
            ),
        };
        Self {
            config,
            stereo: byte & 0x04 != 0,
            code: byte & 3,
            mode,
            bandwidth,
            samples,
        }
    }
}

/// One compressed frame inside a packet.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Frame<'a> {
    pub data: &'a [u8],
    /// Offset of the frame inside the packet the parser was given.
    pub offset: usize,
}

/// A parsed Opus packet.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Parsed<'a> {
    pub toc: Toc,
    pub frames: Vec<Frame<'a>>,
    /// Trailing Opus padding bytes (already excluded from the frame slices).
    pub padding: usize,
    /// Total bytes this packet occupies in a self-delimiting layout, padding included.
    pub consumed: usize,
}

/// Reads one of the one- or two-byte frame lengths.
fn size(data: &[u8]) -> Result<(usize, usize)> {
    let first = *data
        .first()
        .ok_or_else(|| Error::Invalid("truncated Opus frame length".into()))?;
    if first < 252 {
        return Ok((usize::from(first), 1));
    }
    let second = *data
        .get(1)
        .ok_or_else(|| Error::Invalid("truncated two-byte Opus frame length".into()))?;
    // RFC 6716, Section 3.2.1: the second byte is multiplied by four and the first added.
    Ok((4 * usize::from(second) + usize::from(first), 2))
}

/// Parses one Opus packet.
///
/// With `self_delimited`, the extra length field of Appendix B is read and the returned
/// `consumed` is the exact transport size of this packet, which is what a multistream packet
/// needs to find the next stream.
pub fn parse(data: &[u8], self_delimited: bool) -> Result<Parsed<'_>> {
    let first = *data
        .first()
        .ok_or_else(|| Error::Invalid("empty Opus packet".into()))?;
    let toc = Toc::parse(first);
    let mut at = 1usize;
    let mut sizes = [0usize; MAX_FRAMES];
    let count;
    let mut padding = 0usize;
    let mut cbr = false;
    let mut end = data.len();

    match toc.code {
        0 => count = 1,
        1 => {
            count = 2;
            cbr = true;
            if !self_delimited {
                let payload = data.len() - at;
                if !payload.is_multiple_of(2) {
                    return Err(Error::Invalid(
                        "code 1 packet has an odd payload length".into(),
                    ));
                }
                sizes[0] = payload / 2;
            }
        }
        2 => {
            count = 2;
            let (len, bytes) = size(&data[at..])?;
            at += bytes;
            if len > data.len() - at {
                return Err(Error::Invalid(
                    "code 2 first frame is larger than the packet".into(),
                ));
            }
            sizes[0] = len;
        }
        _ => {
            let field = *data
                .get(at)
                .ok_or_else(|| Error::Invalid("code 3 packet lacks a frame count".into()))?;
            at += 1;
            count = usize::from(field & 0x3f);
            if count == 0 {
                return Err(Error::Invalid("code 3 packet has zero frames".into()));
            }
            if toc.samples * count > 5_760 {
                return Err(Error::Invalid(
                    "Opus packet holds more than 120 ms of audio".into(),
                ));
            }
            if field & 0x40 != 0 {
                loop {
                    let byte = *data
                        .get(at)
                        .ok_or_else(|| Error::Invalid("truncated Opus padding length".into()))?;
                    at += 1;
                    if byte == 255 {
                        padding += 254;
                    } else {
                        padding += usize::from(byte);
                        break;
                    }
                }
                if padding > data.len() - at {
                    return Err(Error::Invalid("Opus padding exceeds the packet".into()));
                }
                // In a self-delimiting stream the padding follows that stream's frames, not
                // the whole transport packet, so the frame area still runs to the end here.
                if !self_delimited {
                    end = data.len() - padding;
                }
            }
            cbr = field & 0x80 == 0;
            if !cbr {
                for slot in sizes.iter_mut().take(count - 1) {
                    let (len, bytes) = size(&data[at..end])?;
                    at += bytes;
                    if len > end - at {
                        return Err(Error::Invalid(
                            "code 3 frame is larger than the packet".into(),
                        ));
                    }
                    *slot = len;
                }
            } else if !self_delimited {
                let remaining = end - at;
                if !remaining.is_multiple_of(count) {
                    return Err(Error::Invalid(
                        "constant-bitrate code 3 payload does not divide by its frame count".into(),
                    ));
                }
                let each = remaining / count;
                sizes[..count].fill(each);
            }
        }
    }

    let mut frames_end = end;
    if self_delimited {
        if at > end {
            return Err(Error::Invalid(
                "Opus frame headers exceed the packet".into(),
            ));
        }
        let (last, bytes) = size(&data[at..end])?;
        at += bytes;
        let available = end - at;
        if cbr {
            if last
                .checked_mul(count)
                .is_none_or(|total| total > available)
            {
                return Err(Error::Invalid(
                    "self-delimited Opus frames exceed the packet".into(),
                ));
            }
            sizes[..count].fill(last);
        } else {
            if last > available {
                return Err(Error::Invalid(
                    "self-delimited Opus frame exceeds the packet".into(),
                ));
            }
            sizes[count - 1] = last;
        }
        let used: usize = sizes[..count].iter().sum();
        frames_end = at
            .checked_add(used)
            .filter(|&position| position + padding <= data.len())
            .ok_or_else(|| Error::Invalid("self-delimited Opus frames exceed the packet".into()))?;
    } else {
        if at > end {
            return Err(Error::Invalid(
                "Opus frame headers exceed the packet".into(),
            ));
        }
        let explicit: usize = sizes[..count - 1].iter().sum();
        let available = end - at;
        if explicit > available {
            return Err(Error::Invalid(
                "Opus frame lengths exceed the packet".into(),
            ));
        }
        let last = available - explicit;
        if last > MAX_FRAME_BYTES {
            return Err(Error::Invalid(
                "Opus frame is larger than 1275 bytes".into(),
            ));
        }
        sizes[count - 1] = last;
    }

    let mut frames = Vec::with_capacity(count);
    let mut cursor = at;
    for &len in &sizes[..count] {
        let next = cursor
            .checked_add(len)
            .filter(|&next| next <= frames_end)
            .ok_or_else(|| Error::Invalid("Opus frame runs past the packet".into()))?;
        frames.push(Frame {
            data: &data[cursor..next],
            offset: cursor,
        });
        cursor = next;
    }
    if cursor != frames_end {
        return Err(Error::Invalid(
            "Opus packet has bytes after its frames".into(),
        ));
    }
    let consumed = if self_delimited {
        frames_end + padding
    } else {
        data.len()
    };
    Ok(Parsed {
        toc,
        frames,
        padding,
        consumed,
    })
}

/// The per-stream packets of a multichannel Opus packet, in stream order.
///
/// Every stream but the last uses the self-delimiting framing, so the last one has no length
/// prefix and owns the rest of the packet.
pub fn parse_streams<'a>(head: &OpusHead, data: &'a [u8]) -> Result<Vec<Parsed<'a>>> {
    let streams = usize::from(head.stream_count);
    let mut packets = Vec::with_capacity(streams);
    let mut at = 0usize;
    for stream in 0..streams {
        let rest = &data[at..];
        let self_delimited = stream + 1 < streams;
        let parsed = parse(rest, self_delimited)?;
        at += parsed.consumed;
        if at > data.len() {
            return Err(Error::Invalid(
                "multistream packet consumes more bytes than it has".into(),
            ));
        }
        packets.push(parsed);
    }
    if at != data.len() {
        return Err(Error::Invalid(
            "multistream packet has trailing bytes".into(),
        ));
    }
    Ok(packets)
}

/// Validates that a parsed multistream packet has exactly the declared number of streams.
///
/// The stereo flag of an individual packet may disagree with the coupled-stream count: a
/// stereo stream is allowed to send a mono packet, which the decoder duplicates.
pub fn check_streams(head: &OpusHead, packets: &[Parsed<'_>]) -> Result<()> {
    if packets.len() != usize::from(head.stream_count) {
        return Err(Error::Invalid("wrong number of Opus streams".into()));
    }
    Ok(())
}

/// Whether the header maps at least one output channel to a real decoded channel.
pub fn has_audio(head: &OpusHead) -> bool {
    head.mapping.iter().any(|&index| index != SILENCE)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn toc_configurations_cover_all_three_modes() {
        for config in 0..32u8 {
            let toc = Toc::parse(config << 3);
            match config {
                0..=11 => {
                    assert_eq!(toc.mode, Mode::Silk);
                    assert_eq!(toc.samples, [480, 960, 1920, 2880][usize::from(config & 3)]);
                }
                12..=15 => {
                    assert_eq!(toc.mode, Mode::Hybrid);
                    assert_eq!(toc.samples, 480 << (config & 1));
                    assert_eq!(
                        toc.bandwidth,
                        if config < 14 {
                            Bandwidth::SuperWide
                        } else {
                            Bandwidth::Full
                        }
                    );
                }
                _ => {
                    assert_eq!(toc.mode, Mode::Celt);
                    assert_eq!(toc.samples, 120 << (config & 3));
                }
            }
        }
        let stereo = Toc::parse(0b0001_0110);
        assert!(stereo.stereo);
        assert_eq!(stereo.code, 2);
    }

    #[test]
    fn code_zero_and_code_one() {
        let one = [0x08, 1, 2, 3];
        let parsed = parse(&one, false).unwrap();
        assert_eq!(parsed.frames.len(), 1);
        assert_eq!(parsed.frames[0].data, &[1, 2, 3]);
        assert_eq!(parsed.frames[0].offset, 1);

        let two = [0x09, 1, 2, 3, 4];
        let parsed = parse(&two, false).unwrap();
        assert_eq!(parsed.frames.len(), 2);
        assert_eq!(parsed.frames[0].data, &[1, 2]);
        assert_eq!(parsed.frames[1].data, &[3, 4]);
        assert!(parse(&[0x09, 1, 2, 3], false).is_err());
    }

    #[test]
    fn code_two_reads_the_first_length() {
        let packet = [0x0a, 2, 1, 2, 3, 4, 5];
        let parsed = parse(&packet, false).unwrap();
        assert_eq!(parsed.frames[0].data, &[1, 2]);
        assert_eq!(parsed.frames[1].data, &[3, 4, 5]);
        // A two-byte length has to be present in full and fit in the packet.
        assert!(parse(&[0x0a, 252], false).is_err());
        assert!(parse(&[0x0a, 5, 1], false).is_err());
    }

    #[test]
    fn code_three_cbr_and_vbr() {
        // Four equal 2-byte frames.
        let cbr = [0x0b, 0x04, 1, 2, 3, 4, 5, 6, 7, 8];
        let parsed = parse(&cbr, false).unwrap();
        assert_eq!(parsed.frames.len(), 4);
        for frame in &parsed.frames {
            assert_eq!(frame.data.len(), 2);
        }
        // Two VBR frames with a one-byte length for the first.
        let vbr = [0x0b, 0x82, 1, 1, 2, 3, 4];
        let parsed = parse(&vbr, false).unwrap();
        assert_eq!(parsed.frames[0].data, &[1]);
        assert_eq!(parsed.frames[1].data, &[2, 3, 4]);
        // A frame count of zero and more than 120 ms are both invalid.
        assert!(parse(&[0x0b, 0x00], false).is_err());
        assert!(parse(&[0x0b, 0x30], false).is_err());
    }

    #[test]
    fn code_three_padding_is_skipped() {
        // One frame of 2 bytes and three padding bytes: length byte 3, then 3 zeros.
        let packet = [0x0b, 0x41, 3, 1, 2, 0, 0, 0];
        let parsed = parse(&packet, false).unwrap();
        assert_eq!(parsed.padding, 3);
        assert_eq!(parsed.frames[0].data, &[1, 2]);
        // 255 continues the padding length.
        let mut long = vec![0x0b, 0x41, 255, 0, 1, 2];
        long.extend(std::iter::repeat_n(0, 254));
        let parsed = parse(&long, false).unwrap();
        assert_eq!(parsed.padding, 254);
        assert_eq!(parsed.frames[0].data, &[1, 2]);
        // A padded self-delimited stream keeps its padding after its own frames only.
        let packet = [0x0b, 0xc1, 2, 2, 0xaa, 0xbb, 0, 0];
        let parsed = parse(&packet, true).unwrap();
        assert_eq!(parsed.padding, 2);
        assert_eq!(parsed.frames[0].data, &[0xaa, 0xbb]);
        assert_eq!(parsed.consumed, 8);
    }

    #[test]
    fn self_delimited_lengths_match_appendix_b() {
        // Code 0: length of the single frame.
        let packet = [0x08, 2, 1, 2, 9, 9];
        let parsed = parse(&packet, true).unwrap();
        assert_eq!(parsed.frames[0].data, &[1, 2]);
        assert_eq!(parsed.consumed, 4);
        // Code 1: one length for both frames.
        let packet = [0x09, 1, 1, 2, 9];
        let parsed = parse(&packet, true).unwrap();
        assert_eq!(parsed.frames[0].data, &[1]);
        assert_eq!(parsed.frames[1].data, &[2]);
        assert_eq!(parsed.consumed, 4);
        // Code 2: the extra length is the second frame's; the first keeps its own length.
        let packet = [0x0a, 1, 1, 0xaa, 0xbb, 0xcc];
        let parsed = parse(&packet, true).unwrap();
        assert_eq!(parsed.frames[0].data, &[0xaa]);
        assert_eq!(parsed.frames[1].data, &[0xbb]);
        assert_eq!(parsed.consumed, 5);
    }

    #[test]
    fn two_streams_split_at_the_self_delimited_boundary() {
        let head = OpusHead {
            version: 1,
            channels: 2,
            pre_skip: 0,
            input_sample_rate: 48_000,
            output_gain: 0,
            mapping_family: 1,
            stream_count: 2,
            coupled_count: 0,
            mapping: vec![0, 1],
        };
        // Stream 0: mono, one 2-byte frame with its length. Stream 1: mono, one 3-byte frame.
        let packet = [0x08, 2, 0xaa, 0xbb, 0x08, 0xcc, 0xdd, 0xee];
        let streams = parse_streams(&head, &packet).unwrap();
        assert_eq!(streams.len(), 2);
        assert_eq!(streams[0].frames[0].data, &[0xaa, 0xbb]);
        assert_eq!(streams[1].frames[0].data, &[0xcc, 0xdd, 0xee]);
        check_streams(&head, &streams).unwrap();
    }
}
