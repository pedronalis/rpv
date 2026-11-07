//! The `OpusHead` identification header (RFC 7845, Section 5.1).
//!
//! The header is the same in Ogg (`OpusHead` packet) and in Matroska (`A_OPUS` CodecPrivate),
//! so a single parser serves both containers. It carries exactly the values a decoder needs
//! before the first audio packet: the pre-skip, the output gain, and the channel mapping.

use rpv_core::{Error, Result};

/// Opus always decodes at 48 kHz internally; other rates only affect the player's output.
pub const SAMPLE_RATE: u32 = 48_000;

pub const MAGIC: &[u8; 8] = b"OpusHead";

/// Decoded channels are addressed by this special index to mean pure silence.
pub const SILENCE: u8 = 255;

/// FFmpeg's channel-layout offsets for Vorbis order, for 1 to 8 channels.
///
/// A row maps a position in FFmpeg's native layout (the order its `AVChannelLayout` names
/// channels in) to the position in Vorbis order. Channel mapping family 1 declares its output
/// channels in Vorbis order, so a decoder that wants FFmpeg's output order has to permute them
/// through this table. Family 255 has no defined order and family 0 is already
/// left/right-ordered, so neither is permuted.
pub const VORBIS_ORDER: [[usize; 8]; 8] = [
    [0, 0, 0, 0, 0, 0, 0, 0],
    [0, 1, 0, 0, 0, 0, 0, 0],
    [0, 2, 1, 0, 0, 0, 0, 0],
    [0, 1, 2, 3, 0, 0, 0, 0],
    [0, 2, 1, 3, 4, 0, 0, 0],
    [0, 2, 1, 5, 3, 4, 0, 0],
    [0, 2, 1, 6, 5, 3, 4, 0],
    [0, 2, 1, 7, 5, 6, 3, 4],
];

impl OpusHead {
    /// Output channel `position` in FFmpeg's layout order, expressed as a decoded-channel
    /// index of this header's mapping.
    pub fn output_index(&self, position: usize) -> Option<u8> {
        let index = if self.mapping_family == 1 {
            let row = VORBIS_ORDER.get(usize::from(self.channels) - 1)?;
            *self.mapping.get(row[position])?
        } else {
            *self.mapping.get(position)?
        };
        Some(index)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OpusHead {
    /// Major version in the high nibble; only 0 is defined.
    pub version: u8,
    pub channels: u16,
    /// Samples at 48 kHz to discard from the start of the decoded stream.
    pub pre_skip: u32,
    /// Original input rate, informational only.
    pub input_sample_rate: u32,
    /// Q7.8 dB gain to apply after decoding.
    pub output_gain: i16,
    pub mapping_family: u8,
    pub stream_count: u8,
    pub coupled_count: u8,
    /// One entry per output channel: a decoded-channel index, or [`SILENCE`].
    pub mapping: Vec<u8>,
}

impl OpusHead {
    pub fn parse(data: &[u8]) -> Result<Self> {
        if data.len() < 19 {
            return Err(Error::Invalid("OpusHead is shorter than 19 bytes".into()));
        }
        if &data[..8] != MAGIC {
            return Err(Error::Invalid("missing OpusHead magic".into()));
        }
        let version = data[8];
        if version & 0xf0 != 0 {
            return Err(Error::Unsupported(format!(
                "OpusHead version {version} is not compatible"
            )));
        }
        let channels = data[9];
        if channels == 0 {
            return Err(Error::Invalid("OpusHead declares zero channels".into()));
        }
        let pre_skip = u32::from(u16::from_le_bytes([data[10], data[11]]));
        let input_sample_rate = u32::from_le_bytes([data[12], data[13], data[14], data[15]]);
        let output_gain = i16::from_le_bytes([data[16], data[17]]);
        let family = data[18];
        let (stream_count, coupled_count, mapping) = match family {
            0 => {
                if channels > 2 {
                    return Err(Error::Invalid(
                        "channel mapping family 0 allows one or two channels".into(),
                    ));
                }
                (1, channels - 1, (0..channels).collect())
            }
            1 | 255 => {
                let table = data
                    .get(19..)
                    .filter(|rest| rest.len() >= 2 + usize::from(channels))
                    .ok_or_else(|| {
                        Error::Invalid("OpusHead is missing its channel mapping table".into())
                    })?;
                let streams = table[0];
                let coupled = table[1];
                if streams == 0 {
                    return Err(Error::Invalid(
                        "channel mapping table declares zero streams".into(),
                    ));
                }
                if coupled > streams {
                    return Err(Error::Invalid("more coupled streams than streams".into()));
                }
                if u16::from(streams) + u16::from(coupled) > 255 {
                    return Err(Error::Invalid(
                        "channel mapping table declares too many decoded channels".into(),
                    ));
                }
                let decoded = u16::from(streams) + u16::from(coupled);
                let mapping = table[2..2 + usize::from(channels)].to_vec();
                for &index in &mapping {
                    if index != SILENCE && u16::from(index) >= decoded {
                        return Err(Error::Invalid(
                            "channel mapping references a decoded channel that does not exist"
                                .into(),
                        ));
                    }
                }
                if family == 1 && channels > 8 {
                    return Err(Error::Invalid(
                        "channel mapping family 1 allows at most eight channels".into(),
                    ));
                }
                (streams, coupled, mapping)
            }
            other => {
                return Err(Error::Unsupported(format!(
                    "unknown Opus channel mapping family {other}"
                )));
            }
        };
        Ok(Self {
            version,
            channels: u16::from(channels),
            pre_skip,
            input_sample_rate,
            output_gain,
            mapping_family: family,
            stream_count,
            coupled_count,
            mapping,
        })
    }

    /// Linear factor for the Q7.8 dB output gain.
    pub fn gain(&self) -> f32 {
        10f64.powf(f64::from(self.output_gain) / (20.0 * 256.0)) as f32
    }

    /// Channels carried by one Opus stream of the multistream layout.
    pub fn stream_channels(&self, stream: u8) -> u8 {
        if stream < self.coupled_count { 2 } else { 1 }
    }

    /// Total decoded channels, `M + N` in the RFC's notation.
    pub fn decoded_channels(&self) -> usize {
        usize::from(self.stream_count) + usize::from(self.coupled_count)
    }

    /// Maps a decoded-channel index to `(stream, channel inside the stream)`.
    pub fn decoded_source(&self, index: u8) -> Result<(u8, u8)> {
        if index == SILENCE {
            return Err(Error::Invalid("silence has no source stream".into()));
        }
        let coupled = 2 * self.coupled_count;
        if index < coupled {
            Ok((index / 2, index & 1))
        } else if u16::from(index) < self.decoded_channels() as u16 {
            Ok((index - self.coupled_count, 0))
        } else {
            Err(Error::Invalid("decoded channel index out of range".into()))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn header(version: u8, channels: u8, pre_skip: u16, gain: i16, family: u8) -> Vec<u8> {
        let mut data = MAGIC.to_vec();
        data.extend_from_slice(&[
            version,
            channels,
            pre_skip as u8,
            (pre_skip >> 8) as u8,
            48,
            0,
            0,
            0,
            gain as u8,
            (gain >> 8) as u8,
            family,
        ]);
        data
    }

    #[test]
    fn family_zero_is_identity() {
        let mut data = header(1, 2, 312, 0, 0);
        assert_eq!(OpusHead::parse(&data).unwrap().mapping, vec![0, 1]);
        data[9] = 1;
        let head = OpusHead::parse(&data).unwrap();
        assert_eq!(head.mapping, vec![0]);
        assert_eq!(head.stream_count, 1);
        assert_eq!(head.coupled_count, 0);
        assert_eq!(head.stream_channels(0), 1);
        assert_eq!(head.decoded_source(0).unwrap(), (0, 0));
        data[9] = 3;
        assert!(OpusHead::parse(&data).is_err());
    }

    #[test]
    fn family_one_keeps_the_mapping_table() {
        let mut data = header(1, 6, 312, 0, 1);
        data.extend_from_slice(&[4, 2, 0, 4, 1, 2, 3, 5]);
        let head = OpusHead::parse(&data).unwrap();
        assert_eq!(head.mapping, vec![0, 4, 1, 2, 3, 5]);
        assert_eq!(head.decoded_channels(), 6);
        assert_eq!(head.stream_channels(0), 2);
        assert_eq!(head.stream_channels(2), 1);
        assert_eq!(head.decoded_source(0).unwrap(), (0, 0));
        assert_eq!(head.decoded_source(1).unwrap(), (0, 1));
        assert_eq!(head.decoded_source(4).unwrap(), (2, 0));
        assert_eq!(head.decoded_source(5).unwrap(), (3, 0));
    }

    #[test]
    fn family_255_allows_silence_and_repeated_channels() {
        let mut data = header(1, 3, 0, 0, 255);
        data.extend_from_slice(&[1, 1, 0, 1, 255]);
        let head = OpusHead::parse(&data).unwrap();
        assert_eq!(head.mapping, vec![0, 1, 255]);
        assert_eq!(head.decoded_channels(), 2);
    }

    #[test]
    fn bad_tables_and_channels_are_rejected() {
        let mut data = header(1, 2, 0, 0, 1);
        data.extend_from_slice(&[1, 1, 0, 1]);
        data[21] = 9;
        assert!(OpusHead::parse(&data).is_err());
        let mut data = header(1, 2, 0, 0, 1);
        data.extend_from_slice(&[2, 3, 0, 1]);
        assert!(OpusHead::parse(&data).is_err());
        let data = header(0x20, 2, 0, 0, 0);
        assert!(OpusHead::parse(&data).is_err());
        let data = header(1, 2, 0, 0, 7);
        assert!(OpusHead::parse(&data).is_err());
    }

    #[test]
    fn gain_is_q7_8_decibels() {
        let data = header(1, 2, 0, 256, 0);
        let gain = OpusHead::parse(&data).unwrap().gain();
        assert!((gain - 10f32.powf(1.0 / 20.0)).abs() < 1e-6);
        let data = header(1, 2, 0, 0, 0);
        assert_eq!(OpusHead::parse(&data).unwrap().gain(), 1.0);
    }
}
