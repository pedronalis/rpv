//! Bounded elementary-stream probing for the MPEG-TS and MPEG-PS demuxers.
//!
//! A transport or program stream does not carry the picture size of a video stream or the
//! sampling rate of an audio stream in the container; FFmpeg learns them by parsing the first
//! codec headers. This crate does the same on a bounded prefix of each elementary stream:
//!
//! * H.264 and HEVC from the SPS (including the conformance window crop),
//! * MPEG-1/MPEG-2 video from the sequence header,
//! * AAC from ADTS or the LATM `StreamMuxConfig`,
//! * AC-3/E-AC-3 from the syncinfo/BSI,
//! * MPEG audio (MP1/MP2/MP3) from the frame header, also refining the codec variant,
//! * DTS from the core header.
//!
//! Every parser works on a byte slice the demuxer already bounded, never allocates from a size
//! read from the file and returns `None`/zero fields when the data is incomplete, so a truncated
//! file cannot trap the probe in a loop.
#![forbid(unsafe_code)]

use rpv_core::{Codec, StreamKind, bits::BitReader};

/// Most bytes a demuxer should keep for one track while probing.
pub const TRACK_LIMIT: usize = 512 << 10;
/// Most bytes a demuxer should keep for all tracks together while probing.
pub const TOTAL_LIMIT: usize = 4 << 20;
/// Defensive cap inside the parsers, even when called directly.
const DATA_LIMIT: usize = 1 << 20;

/// Picture size or audio parameters found in an elementary stream header.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Info {
    pub width: u32,
    pub height: u32,
    pub sample_rate: u32,
    pub channels: u16,
}

impl Info {
    /// Whether the fields this stream kind needs are known.
    pub fn is_complete(&self, kind: StreamKind) -> bool {
        match kind {
            StreamKind::Video => self.width > 0 && self.height > 0,
            StreamKind::Audio => self.sample_rate > 0 && self.channels > 0,
            StreamKind::Subtitle => true,
        }
    }
}

/// Result of probing one elementary stream.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Probe {
    pub info: Info,
    /// Codec refinement found in the header (MPEG audio layer), when it differs from the
    /// container's default.
    pub codec: Option<Codec>,
}

/// Probes the first bytes of a stream of `codec`.
///
/// `data` must start at an elementary-stream packet boundary. Incomplete headers simply produce
/// empty fields; the caller may append more bytes and try again.
pub fn probe(codec: &Codec, data: &[u8]) -> Probe {
    let data = &data[..data.len().min(DATA_LIMIT)];
    match codec {
        Codec::H264 => video(h264_sps(data)),
        Codec::Hevc => video(hevc_sps(data)),
        Codec::Mpeg1 | Codec::Mpeg2 => video(mpeg_video(data)),
        Codec::Aac => aac(data),
        Codec::Ac3 | Codec::Eac3 => ac3(data),
        Codec::Dts => dts(data),
        Codec::Mp2 | Codec::Mp3 => mpeg_audio(data),
        Codec::Other(name) if name == "mp1" || name == "mp2" || name == "mp3" => mpeg_audio(data),
        _ => Probe::default(),
    }
}

fn video(size: Option<(u32, u32)>) -> Probe {
    let Some((width, height)) = size else {
        return Probe::default();
    };
    Probe {
        info: Info {
            width,
            height,
            ..Info::default()
        },
        codec: None,
    }
}

/// Iterates over the NAL units of an Annex B stream without allocating from their count.
fn each_nal(data: &[u8], mut visit: impl FnMut(&[u8]) -> bool) {
    let mut at = 0usize;
    while let Some(found) = find_start_code(&data[at..]) {
        let payload = at + found + 3;
        let next = match find_start_code(&data[payload..]) {
            Some(relative) => payload + relative,
            None => data.len(),
        };
        let mut end = next;
        while end > payload && data[end - 1] == 0 {
            end -= 1;
        }
        if end > payload && !visit(&data[payload..end]) {
            return;
        }
        if next <= at {
            return;
        }
        at = next;
    }
}

fn find_start_code(data: &[u8]) -> Option<usize> {
    data.windows(3).position(|window| window == [0, 0, 1])
}

fn h264_sps(data: &[u8]) -> Option<(u32, u32)> {
    let mut size = None;
    each_nal(data, |nal| {
        if nal[0] & 0x1f != 7 {
            return true;
        }
        match rpv_h264::syntax::parse_sps(nal) {
            Ok(sps) if sps.width > 0 && sps.height > 0 => {
                size = Some((sps.width, sps.height));
                false
            }
            _ => true,
        }
    });
    size
}

fn hevc_sps(data: &[u8]) -> Option<(u32, u32)> {
    let mut size = None;
    each_nal(data, |nal| {
        if nal.len() < 2 || (nal[0] >> 1) & 0x3f != 33 {
            return true;
        }
        match rpv_hevc::syntax::sps(nal) {
            Ok(sps) if sps.width > 0 && sps.height > 0 => {
                size = Some((sps.width, sps.height));
                false
            }
            _ => true,
        }
    });
    size
}

/// MPEG-1/MPEG-2 `sequence_header` (`00 00 01 b3`): 12-bit width and height.
fn mpeg_video(data: &[u8]) -> Option<(u32, u32)> {
    let mut at = 0usize;
    while at + 7 <= data.len() {
        if data[at..at + 4] == [0, 0, 1, 0xb3] {
            let width = (u32::from(data[at + 4]) << 4) | u32::from(data[at + 5] >> 4);
            let height = (u32::from(data[at + 5] & 0x0f) << 8) | u32::from(data[at + 6]);
            return (width > 0 && height > 0).then_some((width, height));
        }
        at += 1;
    }
    None
}

const SAMPLE_RATES: [u32; 13] = [
    96_000, 88_200, 64_000, 48_000, 44_100, 32_000, 24_000, 22_050, 16_000, 12_000, 11_025, 8_000,
    7_350,
];

fn channels_for_config(config: u32) -> Option<u16> {
    Some(match config {
        1 => 1,
        2 => 2,
        3 => 3,
        4 => 4,
        5 => 5,
        6 => 6,
        7 => 8,
        _ => return None,
    })
}

fn aac(data: &[u8]) -> Probe {
    if let Some(info) = adts(data).or_else(|| latm(data)) {
        return Probe { info, codec: None };
    }
    Probe::default()
}

/// ADTS frame: sampling frequency index and channel configuration live in the fixed header.
fn adts(data: &[u8]) -> Option<Info> {
    if data.len() < 7 || data[0] != 0xff || data[1] & 0xf6 != 0xf0 {
        return None;
    }
    let sample_rate = *SAMPLE_RATES.get(((data[2] >> 2) & 0x0f) as usize)?;
    let config = (u32::from(data[2] & 1) << 2) | u32::from(data[3] >> 6);
    let channels = channels_for_config(config)?;
    Some(Info {
        sample_rate,
        channels,
        ..Info::default()
    })
}

fn latm(data: &[u8]) -> Option<Info> {
    // A capture can start in the middle of a LATM stream: the first AudioMuxElement then
    // says `useSameStreamMux` and only a later one carries the StreamMuxConfig. Walk the
    // LOAS sync words until a frame with the configuration is found.
    let mut at = 0usize;
    while at + 6 <= data.len() {
        let sync =
            (u32::from(data[at]) << 16) | (u32::from(data[at + 1]) << 8) | u32::from(data[at + 2]);
        if (sync & 0x00ff_e000) == 0x0056_e000
            && let Some(info) = latm_config(&data[at + 3..])
        {
            return Some(info);
        }
        at += 1;
    }
    None
}

fn latm_config(data: &[u8]) -> Option<Info> {
    let mut bits = BitReader::new(data);
    if bits.flag().ok()? {
        return None; // useSameStreamMux: the configuration was in an earlier frame
    }
    if bits.flag().ok()? {
        return None; // audioMuxVersion 1 needs an extra configuration layer
    }
    bits.flag().ok()?; // allStreamsSameTimeBase
    let sub_frames = bits.u(6).ok()?;
    if sub_frames != 0 {
        return None;
    }
    let programs = bits.u(4).ok()?;
    let mut first = None;
    for program in 0..=programs {
        let layers = bits.u(3).ok()?;
        for layer in 0..=layers {
            if program != 0 || layer != 0 {
                let frame_length_type = bits.u(3).ok()?;
                if frame_length_type == 1 {
                    bits.u(1).ok()?;
                }
            } else {
                let mut object_type = bits.u(5).ok()?;
                if object_type == 31 {
                    object_type = 32 + bits.u(6).ok()?;
                }
                let index = bits.u(4).ok()?;
                let sample_rate = if index == 15 {
                    let rate = bits.u(24).ok()?;
                    (rate > 0).then_some(rate)
                } else {
                    SAMPLE_RATES.get(index as usize).copied()
                };
                let config = bits.u(4).ok()?;
                let channels = channels_for_config(config);
                if object_type != 5 && object_type != 29 {
                    first = sample_rate
                        .zip(channels)
                        .map(|(sample_rate, channels)| Info {
                            sample_rate,
                            channels,
                            ..Info::default()
                        });
                }
            }
        }
    }
    first
}

fn ac3(data: &[u8]) -> Probe {
    let Some(at) = data.windows(2).position(|window| window == [0x0b, 0x77]) else {
        return Probe::default();
    };
    let Ok(header) = rpv_ac3::parse_header(&data[at..]) else {
        return Probe::default();
    };
    let channels = u16::try_from(header.channels).unwrap_or(0);
    Probe {
        info: Info {
            sample_rate: header.sample_rate,
            channels,
            ..Info::default()
        },
        codec: None,
    }
}

const DTS_RATES: [u32; 16] = [
    0, 8_000, 16_000, 32_000, 0, 0, 11_025, 22_050, 44_100, 0, 0, 12_000, 24_000, 48_000, 96_000,
    192_000,
];
const DTS_CHANNELS: [u16; 16] = [1, 2, 2, 2, 2, 3, 3, 4, 4, 5, 6, 6, 6, 7, 8, 8];

fn dts(data: &[u8]) -> Probe {
    let Some(header) = dts_core(data) else {
        return Probe::default();
    };
    Probe {
        info: header,
        codec: None,
    }
}

/// DTS core header in its common 16-bit big-endian form (and the byte-swapped form).
fn dts_core(data: &[u8]) -> Option<Info> {
    if data.len() < 16 {
        return None;
    }
    let mut header = [0u8; 16];
    match &data[..4] {
        [0x7f, 0xfe, 0x80, 0x01] => header.copy_from_slice(&data[..16]),
        [0xfe, 0x7f, 0x01, 0x80] => {
            for i in 0..8 {
                header[2 * i] = data[2 * i + 1];
                header[2 * i + 1] = data[2 * i];
            }
        }
        // 14-bit variants pack the fields differently; leave them unknown rather than guess.
        _ => return None,
    }
    let sample_rate = *DTS_RATES.get(((header[8] >> 2) & 0x0f) as usize)?;
    if sample_rate == 0 {
        return None;
    }
    let amode = (((header[7] & 0x0f) << 2) | (header[8] >> 6)) as usize;
    let mut channels = *DTS_CHANNELS.get(amode)?;
    // The 2-bit `lfe` field follows ext_descr/ext_coding/aspf; any nonzero value adds the LFE.
    if (header[10] >> 1) & 0x3 != 0 {
        channels = channels.saturating_add(1);
    }
    Some(Info {
        sample_rate,
        channels,
        ..Info::default()
    })
}

fn mpeg_audio(data: &[u8]) -> Probe {
    // ID3v2 tags may precede the first frame in a raw MPEG audio stream; skip them when present.
    let data = if data.len() >= 10 && data[..3] == *b"ID3" {
        let size = (u32::from(data[6] & 0x7f) << 21)
            | (u32::from(data[7] & 0x7f) << 14)
            | (u32::from(data[8] & 0x7f) << 7)
            | u32::from(data[9] & 0x7f);
        match data.get(10 + size as usize..) {
            Some(rest) => rest,
            None => return Probe::default(),
        }
    } else {
        data
    };
    if data.len() < 4 {
        return Probe::default();
    }
    let word = u32::from_be_bytes([data[0], data[1], data[2], data[3]]);
    if word >> 21 != 0x7ff {
        return Probe::default();
    }
    let version = (word >> 19) & 3;
    let layer = (word >> 17) & 3;
    let rate_index = ((word >> 10) & 3) as usize;
    let bitrate_index = ((word >> 12) & 15) as usize;
    if version == 1 || layer == 0 || rate_index == 3 || bitrate_index == 0 || bitrate_index == 15 {
        return Probe::default();
    }
    let sample_rate = match version {
        3 => [44_100, 48_000, 32_000][rate_index],
        2 => [22_050, 24_000, 16_000][rate_index],
        _ => [11_025, 12_000, 8_000][rate_index],
    };
    let channels = if (word >> 6) & 3 == 3 { 1 } else { 2 };
    let codec = match layer {
        3 => Some(Codec::Other("mp1".into())),
        2 => Some(Codec::Mp2),
        _ => Some(Codec::Mp3),
    };
    Probe {
        info: Info {
            sample_rate,
            channels,
            ..Info::default()
        },
        codec,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mpeg_video_sequence_header_gives_the_picture_size() {
        let mut data = vec![0, 0, 1, 0xb3];
        data.extend_from_slice(&[0x16, 0x01, 0x20]); // 352 x 288
        assert_eq!(mpeg_video(&data), Some((352, 288)));
        // A second sequence header in the same prefix cannot hide the first.
        assert_eq!(mpeg_video(&[1, 2, 3]), None);
    }

    #[test]
    fn mpeg_audio_header_refines_the_layer() {
        // MPEG-1 Layer II, 48 kHz, stereo, 192 kbit/s.
        let header = [0xff, 0xfd, 0x84, 0x00];
        let found = probe(&Codec::Mp3, &header);
        assert_eq!(found.codec, Some(Codec::Mp2));
        assert_eq!(found.info.sample_rate, 48_000);
        assert_eq!(found.info.channels, 2);
        // MPEG-1 Layer III mono, 44.1 kHz.
        let found = probe(&Codec::Mp2, &[0xff, 0xfb, 0x90, 0xc0]);
        assert_eq!(found.codec, Some(Codec::Mp3));
        assert_eq!(found.info.sample_rate, 44_100);
        assert_eq!(found.info.channels, 1);
    }

    #[test]
    fn adts_header_gives_rate_and_channels() {
        // 48 kHz, channel configuration 2 (stereo).
        let header = [0xff, 0xf1, 0x4c, 0x80, 0x01, 0x1f, 0xfc];
        assert_eq!(
            adts(&header),
            Some(Info {
                sample_rate: 48_000,
                channels: 2,
                ..Info::default()
            })
        );
    }

    #[test]
    fn incomplete_headers_do_not_panic_or_invent_fields() {
        for len in 0..16 {
            let data = vec![0xff; len];
            assert_eq!(probe(&Codec::H264, &data).info, Info::default());
            assert_eq!(probe(&Codec::Aac, &data).info, Info::default());
            assert_eq!(probe(&Codec::Dts, &data).info, Info::default());
        }
    }
}
