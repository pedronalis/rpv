//! Elementary-stream frame splitting for the audio codecs carried by MPEG-TS.
//!
//! FFmpeg hands every PES payload to a full parser, so one PES holding several audio frames becomes
//! several packets. This module does the same: it learns each frame size from the codec header,
//! keeps a trailing incomplete frame, and assigns the PES timestamp to the first frame that starts
//! in that PES. A complete frame is only released once the next header is visible, matching the
//! one-frame lookahead of FFmpeg's parser.

use rpv_core::Codec;

/// One split frame: bytes, presentation timestamp, decoding timestamp, duration in 90 kHz ticks.
type Frame = (Vec<u8>, Option<i64>, Option<i64>, Option<i64>);

/// Bytes needed before a frame size can be trusted, and before the next frame is known to start.
fn header_len(kind: Kind) -> usize {
    match kind {
        Kind::Ac3 | Kind::Eac3 => 6,
        Kind::Adts => 7,
        Kind::MpegAudio => 4,
        Kind::Dts => 8,
        Kind::Latm => 3,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Ac3,
    Eac3,
    Adts,
    MpegAudio,
    Dts,
    Latm,
}

impl Kind {
    /// Splitter for a codec, or `None` when FFmpeg would also leave the PES payload whole.
    pub fn for_codec(codec: &Codec, stream_type: u8) -> Option<Self> {
        match codec {
            Codec::Ac3 => Some(Self::Ac3),
            Codec::Eac3 => Some(Self::Eac3),
            // LATM/LOAS has its own framing; ADTS splitting would misparse it.
            Codec::Aac if stream_type == 0x11 => Some(Self::Latm),
            Codec::Aac if stream_type != 0x11 => Some(Self::Adts),
            Codec::Mp3 | Codec::Mp2 => Some(Self::MpegAudio),
            Codec::Other(name) if name == "mp1" || name == "mp2" => Some(Self::MpegAudio),
            Codec::Dts => Some(Self::Dts),
            _ => None,
        }
    }
}

/// Removes the DVB subtitle PES prefix and keeps only complete `0x0f` segments.
///
/// FFmpeg's DVB subtitle parser receives the PES payload introduced by
/// `data_identifier` 0x20 and `subtitle_stream_id` 0x00, drops those two bytes
/// and emits the concatenated segments. A payload without that prefix is passed
/// through unchanged, as the reference parser does.
pub fn dvb_sub(data: &[u8]) -> Vec<u8> {
    if data.len() < 2 || data[0] != 0x20 || data[1] != 0x00 {
        return data.to_vec();
    }
    let mut out = Vec::new();
    let mut at = 2;
    while at + 6 <= data.len() && data[at] == 0x0f {
        let len = usize::from(u16::from_be_bytes([data[at + 4], data[at + 5]]));
        let Some(end) = at.checked_add(6 + len) else {
            break;
        };
        if end > data.len() {
            break;
        }
        out.extend_from_slice(&data[at..end]);
        at = end;
    }
    out
}

pub struct Splitter {
    kind: Kind,
    /// Bytes of the frame being assembled, starting at the first byte of its header.
    buf: Vec<u8>,
    /// Timestamps of the frame currently at `buf[0]`.
    ts: (Option<i64>, Option<i64>),
    /// Timestamps of a PES whose first byte lies at this offset in `buf`.
    incoming: Option<(usize, Option<i64>, Option<i64>)>,
    /// Timestamp of the next frame when the parser only stamped the first one of a PES.
    next_ts: Option<i64>,
    /// Sampling rate learned from the first LATM frame, reused when later frames
    /// set `useSameStreamMux`.
    latm_rate: Option<i64>,
}

impl Splitter {
    pub fn new(kind: Kind) -> Self {
        Self {
            kind,
            buf: Vec::new(),
            ts: (None, None),
            incoming: None,
            next_ts: None,
            latm_rate: None,
        }
    }

    fn duration(&mut self, frame: &[u8]) -> Option<i64> {
        if self.kind == Kind::Latm {
            if let Some(rate) = latm_sample_rate(frame) {
                self.latm_rate = Some(rate);
            }
            // A capture cut before the first full StreamMuxConfig has no rate to read;
            // broadcast LATM is 48 kHz, and every later frame with a config corrects it.
            let rate = self.latm_rate.unwrap_or(48_000);
            return Some(1024 * 90_000 / rate);
        }
        frame_duration(self.kind, frame)
    }

    /// Feed one PES payload; returns every frame that becomes complete.
    pub fn feed(&mut self, data: &[u8], pts: Option<i64>, dts: Option<i64>, out: &mut Vec<Frame>) {
        let at = self.buf.len();
        if at == 0 {
            self.ts = (pts, dts);
        } else {
            self.incoming = Some((at, pts, dts));
        }
        self.buf.extend_from_slice(data);
        self.drain(out);
    }

    /// End of stream: FFmpeg's parsers release the buffered bytes, complete or not.
    pub fn finish(&mut self, out: &mut Vec<Frame>) {
        if !self.buf.is_empty() {
            let data = std::mem::take(&mut self.buf);
            let duration = self.duration(&data);
            let (pts, dts) = match self.ts.0 {
                Some(pts) => (Some(pts), Some(pts)),
                None => (self.next_ts, self.next_ts),
            };
            out.push((data, pts, dts, duration));
        }
        self.ts = (None, None);
        self.incoming = None;
        self.next_ts = None;
    }

    fn drain(&mut self, out: &mut Vec<Frame>) {
        let min_sync = if self.kind == Kind::Latm { 3 } else { 4 };
        loop {
            // Skip junk until a header that parses, keeping a trailing 1-3 byte partial sync
            // header intact across PES boundaries.
            while self.buf.len() >= min_sync && !self.valid_at(0) {
                self.buf.remove(0);
                self.shift_incoming(1);
                self.ts = (None, None);
            }
            let hlen = header_len(self.kind);
            if self.buf.len() < hlen {
                return;
            }
            let Some(size) = frame_size(self.kind, &self.buf) else {
                self.buf.remove(0);
                self.shift_incoming(1);
                self.ts = (None, None);
                continue;
            };
            if size < hlen {
                self.buf.remove(0);
                self.shift_incoming(1);
                self.ts = (None, None);
                continue;
            }
            // AC-3 and DTS parsers need the next header to confirm a frame end. ADTS and MPEG
            // audio know the length up front and release the frame immediately.
            if needs_next_header(self.kind) {
                if self.buf.len() < size + hlen {
                    return;
                }
                if !self.valid_at(size) {
                    self.buf.remove(0);
                    self.shift_incoming(1);
                    self.ts = (None, None);
                    continue;
                }
            } else if self.buf.len() < size {
                return;
            }
            let frame: Vec<u8> = self.buf.drain(..size).collect();
            let duration = self.duration(&frame);
            let (pts, dts) = match self.ts.0 {
                Some(pts) => (Some(pts), Some(pts)),
                None => (self.next_ts, self.next_ts),
            };
            if let (Some(pts), Some(duration)) = (pts, duration)
                && duration > 0
            {
                self.next_ts = Some(pts.saturating_add(duration));
            }
            out.push((frame, pts, dts, duration));
            self.shift_incoming(size);
            self.ts = match self.incoming {
                Some((0, pts, dts)) => {
                    self.incoming = None;
                    (pts, dts)
                }
                _ => (None, None),
            };
        }
    }

    fn shift_incoming(&mut self, n: usize) {
        // A PES that began inside the bytes just consumed holds the start of
        // the next frame, so its timestamp belongs to that frame.
        if let Some((at, pts, dts)) = self.incoming {
            self.incoming = Some((at.saturating_sub(n), pts, dts));
        }
    }

    fn valid_at(&self, at: usize) -> bool {
        sync(self.kind, &self.buf[at..])
    }
}

fn needs_next_header(kind: Kind) -> bool {
    matches!(kind, Kind::Ac3 | Kind::Eac3 | Kind::Dts)
}

fn sync(kind: Kind, b: &[u8]) -> bool {
    let min_sync = if kind == Kind::Latm { 3 } else { 4 };
    if b.len() < min_sync {
        return false;
    }
    match kind {
        Kind::Ac3 | Kind::Eac3 => b[0] == 0x0b && b[1] == 0x77,
        Kind::Adts => b[0] == 0xff && (b[1] & 0xf6) == 0xf0,
        Kind::MpegAudio => b[0] == 0xff && (b[1] & 0xe0) == 0xe0,
        Kind::Dts => dts_sync(&b[..4]),
        Kind::Latm => latm_sync(b),
    }
}

fn dts_sync(b: &[u8]) -> bool {
    matches!(
        b,
        [0x7f, 0xfe, 0x80, 0x01]
            | [0xfe, 0x7f, 0x01, 0x80]
            | [0x1f, 0xff, 0xe8, 0x00]
            | [0xff, 0x1f, 0x00, 0xe8]
    )
}

/// Frame length in bytes starting at `b[0]`.
pub fn frame_size_for(kind: Kind, b: &[u8]) -> Option<usize> {
    frame_size(kind, b)
}

fn frame_size(kind: Kind, b: &[u8]) -> Option<usize> {
    match kind {
        Kind::Ac3 => ac3_size(b),
        Kind::Eac3 => eac3_size(b),
        Kind::Adts => adts_size(b),
        Kind::MpegAudio => mpeg_audio_size(b),
        Kind::Dts => dca_size(b),
        Kind::Latm => latm_size(b),
    }
}

const AC3_BITRATES: [u32; 19] = [
    32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320, 384, 448, 512, 576, 640,
];

fn eac3_size(b: &[u8]) -> Option<usize> {
    if b.len() < 6 || b[0] != 0x0b || b[1] != 0x77 {
        return None;
    }
    // E-AC-3: frmsiz counts 16-bit words.
    let size = ((((b[2] & 7) as usize) << 8) | b[3] as usize).checked_add(1)? * 2;
    (size >= 8).then_some(size)
}

fn ac3_size(b: &[u8]) -> Option<usize> {
    if b.len() < 6 || b[0] != 0x0b || b[1] != 0x77 {
        return None;
    }
    let fscod = (b[4] >> 6) & 3;
    if fscod == 3 {
        return None;
    }
    let code = (b[4] & 0x3f) as usize;
    if code > 37 {
        return None;
    }
    let bitrate = AC3_BITRATES[code >> 1] as u64;
    let sample_rate = [48_000u64, 44_100, 32_000][fscod as usize];
    // AC-3 frame sizes are counted in 16-bit words. At 44.1 kHz odd frame-size codes round up.
    let numerator = bitrate * 1000 * 1536;
    let denominator = sample_rate * 16;
    let mut words = numerator / denominator;
    if code & 1 == 1 && !numerator.is_multiple_of(denominator) {
        words += 1;
    }
    usize::try_from(words * 2).ok()
}

fn adts_size(b: &[u8]) -> Option<usize> {
    if b.len() < 7 || b[0] != 0xff || (b[1] & 0xf6) != 0xf0 {
        return None;
    }
    let size = (((b[3] & 3) as usize) << 11) | ((b[4] as usize) << 3) | ((b[5] >> 5) as usize);
    (size >= 7).then_some(size)
}

const MPA_BITRATES: [[u32; 15]; 5] = [
    [
        0, 32, 64, 96, 128, 160, 192, 224, 256, 288, 320, 352, 384, 416, 448,
    ],
    [
        0, 32, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320, 384,
    ],
    [
        0, 32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320,
    ],
    [
        0, 32, 48, 56, 64, 80, 96, 112, 128, 144, 160, 176, 192, 224, 256,
    ],
    [0, 8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160],
];

fn mpeg_audio_size(b: &[u8]) -> Option<usize> {
    if b.len() < 4 || b[0] != 0xff || (b[1] & 0xe0) != 0xe0 {
        return None;
    }
    let version = (b[1] >> 3) & 3; // 0 = 2.5, 1 = reserved, 2 = 2, 3 = 1
    let layer = (b[1] >> 1) & 3; // 0 = reserved, 1 = III, 2 = II, 3 = I
    let bitrate_index = (b[2] >> 4) as usize;
    let rate_index = ((b[2] >> 2) & 3) as usize;
    let padding = ((b[2] >> 1) & 1) as usize;
    if version == 1 || layer == 0 || bitrate_index == 0 || bitrate_index == 15 || rate_index == 3 {
        return None;
    }
    let table = match (version, layer) {
        (_, 3) if version == 3 => 0, // MPEG-1 layer I
        (_, 2) if version == 3 => 1, // MPEG-1 layer II
        (_, 1) if version == 3 => 2, // MPEG-1 layer III
        (_, 3) => 3,                 // MPEG-2/2.5 layer I
        _ => 4,                      // MPEG-2/2.5 layer II/III
    };
    let bitrate = MPA_BITRATES[table][bitrate_index] as usize * 1000;
    let sample_rate = match version {
        3 => [44_100, 48_000, 32_000][rate_index],
        2 => [22_050, 24_000, 16_000][rate_index],
        _ => [11_025, 12_000, 8_000][rate_index],
    };
    let size = match layer {
        3 => (12 * bitrate / sample_rate + padding) * 4,
        1 if version != 3 => 72 * bitrate / sample_rate + padding,
        _ => 144 * bitrate / sample_rate + padding,
    };
    (size >= 4).then_some(size)
}

fn dca_size(b: &[u8]) -> Option<usize> {
    if b.len() < 8 || !dts_sync(&b[..4]) {
        return None;
    }
    if b[0] == 0x7f && b[1] == 0xfe && b[2] == 0x80 && b[3] == 0x01 {
        // Big-endian 16-bit core stream.
        let size =
            (((b[5] & 0x03) as usize) << 12) | ((b[6] as usize) << 4) | ((b[7] as usize) >> 4);
        return Some(size + 1);
    }
    // Byte-swapped and 14-bit variants are rare in transport streams; the size fields sit in
    // different bits, so leave them whole rather than guess.
    None
}

pub(crate) fn is_latm(b: &[u8]) -> bool {
    latm_sync(b)
}

fn latm_sync(b: &[u8]) -> bool {
    b.len() >= 3
        && ((u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2])) & 0xffe000
            == 0x56e000
}

fn latm_size(b: &[u8]) -> Option<usize> {
    if !latm_sync(b) {
        return None;
    }
    // AudioMuxLengthBytes is the 13 bits after the 11-bit 0x2b7 sync word.
    let body = (usize::from(b[1] & 0x1f) << 8) | usize::from(b[2]);
    Some(body + 3)
}

struct LatmBits<'a> {
    data: &'a [u8],
    at: usize,
}

impl LatmBits<'_> {
    fn read(&mut self, bits: usize) -> Option<u32> {
        let mut value = 0u32;
        for _ in 0..bits {
            let byte = *self.data.get(self.at / 8)?;
            value = (value << 1) | u32::from((byte >> (7 - self.at % 8)) & 1);
            self.at += 1;
        }
        Some(value)
    }
}

/// Reads the sampling rate from a LATM `StreamMuxConfig` when the first frame carries it.
fn latm_sample_rate(b: &[u8]) -> Option<i64> {
    let mut bits = LatmBits {
        data: b.get(3..)?,
        at: 0,
    };
    if bits.read(1)? != 0 {
        return None; // useSameStreamMux: only the first frame carries the config
    }
    if bits.read(1)? != 0 {
        return None; // audioMuxVersion 1 needs an extra config layer
    }
    bits.read(1)?; // allStreamsSameTimeBase
    if bits.read(6)? != 0 {
        return None; // sub-frames need per-frame payload lengths
    }
    let programs = bits.read(4)? as usize;
    let mut rate = None;
    for program in 0..=programs {
        let layers = bits.read(3)? as usize;
        for layer in 0..=layers {
            if program > 0 || layer > 0 {
                let frame_length_type = bits.read(3)?;
                if frame_length_type == 1 {
                    bits.read(1)?;
                }
            }
            let mut object_type = bits.read(5)?;
            if object_type == 31 {
                object_type = 32 + bits.read(6)?;
            }
            let index = bits.read(4)?;
            let parsed_rate = if index == 15 {
                let hz = i64::from(bits.read(24)?);
                (hz > 0).then_some(hz)
            } else {
                const RATES: [i64; 13] = [
                    96_000, 88_200, 64_000, 48_000, 44_100, 32_000, 24_000, 22_050, 16_000, 12_000,
                    11_025, 8_000, 7_350,
                ];
                RATES.get(index as usize).copied()
            };
            bits.read(4)?; // channel configuration
            if object_type == 5 || object_type == 29 {
                return None; // SBR/PS changes the effective rate
            }
            if rate.is_none() {
                rate = parsed_rate;
            }
            if program == 0 && layer == 0 {
                break;
            }
        }
        if rate.is_some() {
            break;
        }
    }
    rate
}

/// Frame duration in 90 kHz ticks, as FFmpeg's parsers report it.
fn frame_duration(kind: Kind, b: &[u8]) -> Option<i64> {
    let (samples, rate) = match kind {
        Kind::Ac3 => {
            if b.len() < 6 {
                return None;
            }
            let fscod = (b[4] >> 6) & 3;
            let rate = [48_000i64, 44_100, 32_000].get(fscod as usize).copied()?;
            (1536, rate)
        }
        Kind::Eac3 => {
            if b.len() < 6 {
                return None;
            }
            let fscod = (b[4] >> 6) & 3;
            let rate = [48_000i64, 44_100, 32_000].get(fscod as usize).copied()?;
            let blocks = [1i64, 2, 3, 6][((b[4] >> 4) & 3) as usize];
            (blocks * 256, rate)
        }
        Kind::Adts => {
            if b.len() < 3 {
                return None;
            }
            let index = ((b[2] >> 2) & 0x0f) as usize;
            const RATES: [i64; 13] = [
                96_000, 88_200, 64_000, 48_000, 44_100, 32_000, 24_000, 22_050, 16_000, 12_000,
                11_025, 8_000, 7_350,
            ];
            (1024, *RATES.get(index)?)
        }
        Kind::Latm => {
            let rate = latm_sample_rate(b)?;
            (1024, rate)
        }
        Kind::MpegAudio => {
            if b.len() < 4 {
                return None;
            }
            let version = (b[1] >> 3) & 3;
            let layer = (b[1] >> 1) & 3;
            let rate_index = ((b[2] >> 2) & 3) as usize;
            let rate = match version {
                3 => [44_100i64, 48_000, 32_000][rate_index],
                2 => [22_050, 24_000, 16_000][rate_index],
                _ => [11_025, 12_000, 8_000][rate_index],
            };
            let samples = match layer {
                3 => 384,
                1 if version != 3 => 576,
                _ => 1152,
            };
            (samples, rate)
        }
        Kind::Dts => {
            if b.len() < 9 {
                return None;
            }
            let blocks = ((((b[4] & 1) as i64) << 6) | ((b[5] & 0xfc) as i64 >> 2)) + 1;
            let code = ((b[8] >> 2) & 0x0f) as usize;
            const RATES: [i64; 16] = [
                0, 8_000, 16_000, 32_000, 0, 0, 11_025, 22_050, 44_100, 0, 0, 12_000, 24_000,
                48_000, 96_000, 192_000,
            ];
            let rate = *RATES.get(code)?;
            if rate == 0 {
                return None;
            }
            (blocks * 32, rate)
        }
    };
    Some(samples * 90_000 / rate)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ac3_frame(size_words: usize) -> Vec<u8> {
        // 48 kHz, 448 kbit/s (frmsizecod 30) gives 1792-byte frames.
        let mut b = vec![0u8; size_words * 2];
        b[0] = 0x0b;
        b[1] = 0x77;
        b[2] = 0;
        b[3] = 0;
        b[4] = 30; // fscod 0, frmsizecod 30
        b
    }

    #[test]
    fn ac3_frames_split_with_one_frame_lookahead() {
        let mut split = Splitter::new(Kind::Ac3);
        let mut out = vec![];
        let frame = ac3_frame(896);
        assert_eq!(ac3_size(&frame), Some(1792));
        // One frame alone is buffered: there is no following header to confirm its end.
        split.feed(&frame, Some(10), Some(10), &mut out);
        assert!(out.is_empty());
        // A second frame confirms the first.
        split.feed(&frame, Some(20), Some(20), &mut out);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].0.len(), 1792);
        assert_eq!(out[0].1, Some(10));
        split.finish(&mut out);
        assert_eq!(out.len(), 2);
        assert_eq!(out[1].1, Some(20));
    }

    #[test]
    fn adts_frame_length_comes_from_the_header() {
        let mut f = vec![0u8; 300];
        f[0] = 0xff;
        f[1] = 0xf1;
        f[3] = 0x80 | ((300usize >> 11) as u8 & 3);
        f[4] = ((300usize >> 3) & 0xff) as u8;
        f[5] = (((300usize & 7) << 5) as u8) | 0x1f;
        assert_eq!(adts_size(&f), Some(300));
    }

    #[test]
    fn mpeg1_layer3_frame_size_matches_the_bitrate() {
        // MPEG-1 layer III, 128 kbit/s, 44.1 kHz, no padding: 417 bytes, 418 with padding.
        let mut f = vec![0u8; 418];
        f[0] = 0xff;
        f[1] = 0xfb;
        f[2] = 0x90;
        assert_eq!(mpeg_audio_size(&f), Some(417));
        f[2] = 0x92;
        assert_eq!(mpeg_audio_size(&f), Some(418));
    }

    #[test]
    fn latm_frame_length_and_rate_come_from_the_config() {
        let mut frame = hex_frame(
            "56e145200011901727f9f108d2a6ec75064409966110accb46222465a081320095115d55bbe2e5ee",
        );
        frame.resize(328, 0);
        assert_eq!(latm_size(&frame), Some(328));
        assert_eq!(frame_duration(Kind::Latm, &frame), Some(1920));
        let mut split = Splitter::new(Kind::Latm);
        let mut out = vec![];
        let mut payload = frame.clone();
        payload.extend_from_slice(&frame);
        split.feed(&payload, Some(90_000), Some(90_000), &mut out);
        assert_eq!(out.len(), 2);
        assert_eq!(out[0].0.len(), 328);
        assert_eq!(out[1].1, Some(91_920));
    }

    fn hex_frame(text: &str) -> Vec<u8> {
        text.as_bytes()
            .chunks(2)
            .map(|pair| u8::from_str_radix(std::str::from_utf8(pair).unwrap(), 16).unwrap())
            .collect()
    }

    #[test]
    fn dts_core_frame_size_from_the_header() {
        let mut f = vec![0u8; 1006];
        f[..8].copy_from_slice(&[0x7f, 0xfe, 0x80, 0x01, 0xfc, 0x3c, 0x3e, 0xd2]);
        assert_eq!(dca_size(&f), Some(1006));
    }
}
