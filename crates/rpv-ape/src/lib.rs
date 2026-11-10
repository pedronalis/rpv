//! Monkey's Audio (APE) decoder for file versions 3.99 and later, and a minimal `.ape`
//! demuxer.
//!
//! A packet is one APE frame in the layout of FFmpeg's `ape` demuxer, which [`ApeDemuxer`]
//! reproduces: the block count and a byte offset (both little endian), then the frame
//! data, stored as little endian 32 bit words that the decoder reads big endian. The stream
//! extradata is FFmpeg's six bytes (file version, compression level, format flags); the
//! sample size comes from the container. Each frame starts with a CRC and optional frame
//! flags, then a range coded residual stream with adaptive Rice-like parameters, undone by
//! one to three sign-sign LMS ("NN") filters per compression level, an adaptive 64 bit
//! predictor and, for stereo, mid/side decorrelation.
//!
//! Output is bit identical to FFmpeg's `ape` decoder, including its 4608 block decoding
//! steps and its two-pass choice between 32 and 64 bit prediction for 24 bit stereo, which
//! carries over from one frame to the next. [`Decoder::decode_packet`] returns right aligned
//! samples and rejects frames whose CRC does not match; [`Decoder::decode_packet_lenient`]
//! keeps FFmpeg's behaviour of emitting the steps decoded before an error and only noting a
//! CRC mismatch. Versions before 3.99, 32 bit samples and more than two channels are
//! [`Error::Unsupported`].

#![forbid(unsafe_code)]

pub mod demux;

pub use demux::ApeDemuxer;

use rpv_core::{AudioDecoder, AudioFrame, Codec, Error, Packet, Rational, Result, StreamInfo};
use std::collections::VecDeque;

/// FFmpeg decodes this many blocks per call; the 24 bit prediction choice is made per step.
const STEP: usize = 4608;
/// The largest frame Monkey's Audio writes (insane compression).
pub const MAX_FRAME_BLOCKS: u32 = 73728 * 16;
pub const MIN_VERSION: u16 = 3990;

const HISTORY_SIZE: usize = 512;
const PREDICTOR_SIZE: usize = 50;
const Y_DELAY_A: usize = 18 + 8 * 4;
const Y_DELAY_B: usize = 18 + 8 * 3;
const X_DELAY_A: usize = 18 + 8 * 2;
const X_DELAY_B: usize = 18 + 8;
const Y_ADAPT_A: usize = 18;
const X_ADAPT_A: usize = 14;
const Y_ADAPT_B: usize = 10;
const X_ADAPT_B: usize = 5;

const STEREO_SILENCE: u32 = 3;
const PSEUDO_STEREO: u32 = 4;

/// NN filter orders and fraction bits per compression level (fast to insane).
const FILTERS: [&[(usize, u32)]; 5] = [
    &[],
    &[(16, 11)],
    &[(64, 11)],
    &[(32, 10), (256, 13)],
    &[(16, 11), (256, 13), (1280, 15)],
];

/// Cumulative frequencies of the first 21 overflow symbols (version 3.98 and later).
const COUNTS: [u32; 22] = [
    0, 19578, 36160, 48417, 56323, 60899, 63265, 64435, 64971, 65232, 65351, 65416, 65447, 65466,
    65476, 65482, 65485, 65488, 65490, 65491, 65492, 65493,
];

fn invalid(message: &str) -> Error {
    Error::Invalid(format!("Monkey's Audio: {message}"))
}

/// Inverse sign: -1 for positive, 1 for negative, 0 for zero, of the low 32 bits.
fn apesign(value: i64) -> i64 {
    let value = value as i32;
    i64::from(value < 0) - i64::from(value > 0)
}

static CRC_TABLE: [u32; 256] = {
    let mut table = [0u32; 256];
    let mut i = 0;
    while i < 256 {
        let mut crc = i as u32;
        let mut bit = 0;
        while bit < 8 {
            crc = (crc >> 1) ^ (0xedb8_8320 & 0u32.wrapping_sub(crc & 1));
            bit += 1;
        }
        table[i] = crc;
        i += 1;
    }
    table
};

fn crc_update(mut crc: u32, bytes: &[u8]) -> u32 {
    for &byte in bytes {
        crc = CRC_TABLE[((crc ^ u32::from(byte)) & 0xff) as usize] ^ (crc >> 8);
    }
    crc
}

/// The stream parameters carried in FFmpeg's six byte extradata.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Header {
    pub version: u16,
    pub compression: u16,
    pub flags: u16,
}

impl Header {
    pub fn parse(extradata: &[u8]) -> Result<Self> {
        if extradata.len() != 6 {
            return Err(invalid("extradata is not six bytes"));
        }
        let le16 = |at: usize| u16::from_le_bytes([extradata[at], extradata[at + 1]]);
        Ok(Self {
            version: le16(0),
            compression: le16(2),
            flags: le16(4),
        })
    }

    pub fn to_extradata(self) -> Vec<u8> {
        [self.version, self.compression, self.flags]
            .iter()
            .flat_map(|v| v.to_le_bytes())
            .collect()
    }
}

/// Range decoder over the byte-swapped frame.
struct Range<'a> {
    data: &'a [u8],
    at: usize,
    low: u32,
    range: u32,
    help: u32,
    buffer: u32,
    error: bool,
}

impl Range<'_> {
    fn start(&mut self) {
        self.buffer = u32::from(self.data.get(self.at).copied().unwrap_or(0));
        self.at += 1;
        self.low = self.buffer >> 1;
        self.range = 1 << 7;
    }

    fn normalize(&mut self) {
        while self.range <= 1 << 23 {
            if self.range == 0 {
                self.error = true;
                self.range = 1 << 24;
                return;
            }
            self.buffer <<= 8;
            match self.data.get(self.at) {
                Some(&byte) => {
                    self.buffer += u32::from(byte);
                    self.at += 1;
                }
                None => self.error = true,
            }
            self.low = (self.low << 8) | ((self.buffer >> 1) & 0xff);
            self.range <<= 8;
        }
    }

    fn culfreq(&mut self, total: u32) -> u32 {
        self.normalize();
        self.help = self.range / total;
        self.low / self.help
    }

    fn culshift(&mut self, shift: u32) -> u32 {
        self.normalize();
        self.help = self.range >> shift;
        self.low / self.help
    }

    fn update(&mut self, size: u32, start: u32) {
        self.low = self.low.wrapping_sub(self.help.wrapping_mul(start));
        self.range = self.help.wrapping_mul(size);
    }

    fn bits(&mut self, count: u32) -> u32 {
        let symbol = self.culshift(count);
        self.update(1, symbol);
        symbol
    }

    fn symbol(&mut self) -> u32 {
        let cf = self.culshift(16);
        if cf > 65492 {
            self.update(1, cf);
            if cf > 65535 {
                self.error = true;
            }
            return cf.wrapping_sub(65535 - 63);
        }
        let symbol = COUNTS[1..]
            .iter()
            .position(|&count| count > cf)
            .unwrap_or(20);
        self.update(COUNTS[symbol + 1] - COUNTS[symbol], COUNTS[symbol]);
        symbol as u32
    }
}

#[derive(Clone, Copy)]
struct Rice {
    k: u32,
    ksum: u32,
}

impl Rice {
    fn new() -> Self {
        Self {
            k: 10,
            ksum: (1 << 10) * 16,
        }
    }

    fn update(&mut self, x: u32) {
        let limit = if self.k != 0 { 1u32 << (self.k + 4) } else { 0 };
        self.ksum = self
            .ksum
            .wrapping_add(x.wrapping_add(1) / 2)
            .wrapping_sub(self.ksum.wrapping_add(16) >> 5);
        if self.ksum < limit {
            self.k -= 1;
        } else if self.ksum >= 1 << (self.k + 5) && self.k < 24 {
            self.k += 1;
        }
    }
}

fn decode_value(rc: &mut Range, rice: &mut Rice) -> i32 {
    let pivot = (rice.ksum >> 5).max(1);
    let mut overflow = rc.symbol();
    if overflow == 63 {
        overflow = rc.bits(16) << 16;
        overflow |= rc.bits(16);
    }
    let base = if pivot < 0x10000 {
        let base = rc.culfreq(pivot);
        rc.update(1, base);
        base
    } else {
        let mut high = pivot;
        let mut shift = 0;
        while high & !0xffff != 0 {
            high >>= 1;
            shift += 1;
        }
        let high = rc.culfreq(high + 1);
        rc.update(1, high);
        let low = rc.culfreq(1 << shift);
        rc.update(1, low);
        (high << shift).wrapping_add(low)
    };
    let x = base.wrapping_add(overflow.wrapping_mul(pivot));
    rice.update(x);
    ((x >> 1) ^ (x & 1).wrapping_sub(1)).wrapping_add(1) as i32
}

/// Sign-sign LMS filter over 16 bit history, sharing one buffer for the clipped outputs
/// and the adaptation steps the way the reference lays them out.
#[derive(Clone)]
struct NnFilter {
    order: usize,
    shift: u32,
    coeffs: Vec<i16>,
    history: Vec<i16>,
    pos: usize,
    avg: u32,
}

impl NnFilter {
    fn new(order: usize, shift: u32) -> Self {
        Self {
            order,
            shift,
            coeffs: vec![0; order],
            history: vec![0; order * 2 + HISTORY_SIZE],
            pos: 0,
            avg: 0,
        }
    }

    fn apply(&mut self, data: &mut [i32]) {
        let order = self.order;
        for sample in data {
            let input = *sample;
            let mul = apesign(i64::from(input)) as i16;
            let delay = self.pos + order;
            let adapt = self.pos;
            let mut sum = 0u32;
            for j in 0..order {
                sum = sum.wrapping_add(
                    (i32::from(self.coeffs[j]) * i32::from(self.history[delay + j])) as u32,
                );
                self.coeffs[j] =
                    self.coeffs[j].wrapping_add(mul.wrapping_mul(self.history[adapt + j]));
            }
            let res = ((i64::from(sum as i32) + (1i64 << (self.shift - 1))) >> self.shift) as i32;
            let res = res.wrapping_add(input);
            *sample = res;
            // The next output goes after the window, the next step after the steps window.
            let out = self.pos + 2 * order;
            let step = self.pos + order;
            self.history[out] = res.clamp(i16::MIN.into(), i16::MAX.into()) as i16;
            let magnitude = res.unsigned_abs();
            self.history[step] = if magnitude != 0 {
                let avg = u64::from(self.avg);
                let scale = u32::from(u64::from(magnitude) > avg * 3)
                    + u32::from(magnitude > self.avg.wrapping_add(self.avg / 3));
                (apesign(i64::from(res)) as i16).wrapping_mul(8 << scale)
            } else {
                0
            };
            self.avg = self
                .avg
                .wrapping_add((magnitude.wrapping_sub(self.avg) as i32 / 16) as u32);
            self.history[step - 1] >>= 1;
            self.history[step - 2] >>= 1;
            self.history[step - 8] >>= 1;
            self.pos += 1;
            if self.pos == HISTORY_SIZE {
                self.history
                    .copy_within(HISTORY_SIZE..HISTORY_SIZE + 2 * order, 0);
                self.pos = 0;
            }
        }
    }
}

/// The 64 bit predictor state of FFmpeg's version 3.95+ path.
#[derive(Clone)]
struct Predictor {
    history: [i64; HISTORY_SIZE + PREDICTOR_SIZE],
    pos: usize,
    last_a: [i64; 2],
    filter_a: [i64; 2],
    filter_b: [i64; 2],
    coeffs_a: [[u64; 4]; 2],
    coeffs_b: [[u64; 5]; 2],
}

impl Predictor {
    fn new() -> Self {
        let initial = [360i64, 317, -109, 98].map(|c| c as u64);
        Self {
            history: [0; HISTORY_SIZE + PREDICTOR_SIZE],
            pos: 0,
            last_a: [0; 2],
            filter_a: [0; 2],
            filter_b: [0; 2],
            coeffs_a: [initial; 2],
            coeffs_b: [[0; 5]; 2],
        }
    }

    fn advance(&mut self) {
        self.pos += 1;
        if self.pos == HISTORY_SIZE {
            self.history
                .copy_within(HISTORY_SIZE..HISTORY_SIZE + PREDICTOR_SIZE, 0);
            self.pos = 0;
        }
    }

    fn dot(&self, at: usize, coeffs: &[u64]) -> u64 {
        coeffs.iter().enumerate().fold(0u64, |sum, (k, &c)| {
            sum.wrapping_add((self.history[at - k] as u64).wrapping_mul(c))
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn update_filter(
        &mut self,
        decoded: i32,
        filter: usize,
        delay_a: usize,
        delay_b: usize,
        adapt_a: usize,
        adapt_b: usize,
        wide: bool,
    ) -> i32 {
        let b = self.pos;
        let h = &mut self.history;
        h[b + delay_a] = self.last_a[filter];
        h[b + adapt_a] = apesign(h[b + delay_a]);
        h[b + delay_a - 1] = h[b + delay_a].wrapping_sub(h[b + delay_a - 1]);
        h[b + adapt_a - 1] = apesign(h[b + delay_a - 1]);
        let prediction_a = self.dot(b + delay_a, &self.coeffs_a[filter]) as i64;

        let h = &mut self.history;
        h[b + delay_b] = self.filter_a[filter ^ 1]
            .wrapping_sub(((self.filter_b[filter] as u64).wrapping_mul(31) as i64) >> 5);
        h[b + adapt_b] = apesign(h[b + delay_b]);
        h[b + delay_b - 1] = h[b + delay_b].wrapping_sub(h[b + delay_b - 1]);
        h[b + adapt_b - 1] = apesign(h[b + delay_b - 1]);
        self.filter_b[filter] = self.filter_a[filter ^ 1];
        let prediction_b = self.dot(b + delay_b, &self.coeffs_b[filter]) as i64;

        self.last_a[filter] = if wide {
            i64::from(decoded).wrapping_add(
                ((prediction_a as u64).wrapping_add((prediction_b >> 1) as u64) as i64) >> 10,
            )
        } else {
            let a = i64::from(prediction_a as i32);
            let b = i64::from(prediction_b as i32);
            let sum = ((a + (b >> 1)) as i32) >> 10;
            i64::from(decoded.wrapping_add(sum))
        };
        self.filter_a[filter] = self.last_a[filter]
            .wrapping_add(((self.filter_a[filter] as u64).wrapping_mul(31) as i64) >> 5);

        let sign = apesign(i64::from(decoded));
        for k in 0..4 {
            let step = self.history[b + adapt_a - k].wrapping_mul(sign);
            self.coeffs_a[filter][k] = self.coeffs_a[filter][k].wrapping_add(step as u64);
        }
        for k in 0..5 {
            let step = self.history[b + adapt_b - k].wrapping_mul(sign);
            self.coeffs_b[filter][k] = self.coeffs_b[filter][k].wrapping_add(step as u64);
        }
        self.filter_a[filter] as i32
    }

    fn mono(&mut self, data: &mut [i32]) {
        let mut current = self.last_a[0] as i32;
        for sample in data {
            let a = *sample;
            let b = self.pos;
            self.history[b + Y_DELAY_A] = i64::from(current);
            self.history[b + Y_DELAY_A - 1] =
                self.history[b + Y_DELAY_A].wrapping_sub(self.history[b + Y_DELAY_A - 1]);
            let prediction = self.dot(b + Y_DELAY_A, &self.coeffs_a[0]) as i32;
            current = (a as u64).wrapping_add(i64::from(prediction >> 10) as u64) as i32;
            self.history[b + Y_ADAPT_A] = apesign(self.history[b + Y_DELAY_A]);
            self.history[b + Y_ADAPT_A - 1] = apesign(self.history[b + Y_DELAY_A - 1]);
            let sign = apesign(i64::from(a));
            for k in 0..4 {
                let step = self.history[b + Y_ADAPT_A - k].wrapping_mul(sign);
                self.coeffs_a[0][k] = self.coeffs_a[0][k].wrapping_add(step as u64);
            }
            self.advance();
            self.filter_a[0] = (i64::from(current) as u64)
                .wrapping_add((self.filter_a[0].wrapping_mul(31) >> 5) as u64)
                as i64;
            *sample = self.filter_a[0] as i32;
        }
        self.last_a[0] = i64::from(current);
    }
}

/// Decoding state of the frame in progress.
struct Frame<'a> {
    range: Range<'a>,
    rice_x: Rice,
    rice_y: Rice,
    crc: u32,
    crc_state: u32,
    flags: u32,
    predictor: Predictor,
    filters: Vec<[NnFilter; 2]>,
}

/// Streaming Monkey's Audio decoder; one [`AudioFrame`] per packet (APE frame).
pub struct Decoder {
    header: Header,
    bits: u32,
    channels: usize,
    sample_rate: u32,
    level: usize,
    /// FFmpeg's 24 bit stereo prediction choice: -1 undecided, 0 32 bit, 1 64 bit.
    interim_mode: i32,
    time_base: Rational,
    next_pts: Option<i64>,
    pending: VecDeque<AudioFrame>,
}

impl Decoder {
    /// Builds a decoder from FFmpeg's six byte extradata and the container's sample size.
    pub fn new(stream: &StreamInfo, bits_per_sample: u32) -> Result<Self> {
        if stream.codec != Codec::Other("ape".into()) {
            return Err(Error::Unsupported(format!(
                "codec {:?} is not Monkey's Audio",
                stream.codec
            )));
        }
        if stream.time_base.num <= 0 || stream.time_base.den <= 0 {
            return Err(invalid("invalid time base"));
        }
        let header = Header::parse(&stream.extradata)?;
        let channels = usize::from(stream.channels);
        if channels == 0 || stream.sample_rate == 0 {
            return Err(invalid("no channels or sample rate"));
        }
        if channels > 2 {
            return Err(Error::Unsupported(format!(
                "{channels} channel Monkey's Audio"
            )));
        }
        if !matches!(bits_per_sample, 8 | 16 | 24) {
            return Err(Error::Unsupported(format!(
                "{bits_per_sample} bit Monkey's Audio"
            )));
        }
        let compression = header.compression;
        if compression == 0 || compression % 1000 != 0 || compression > 5000 {
            return Err(invalid("unknown compression level"));
        }
        if header.version < MIN_VERSION {
            return Err(Error::Unsupported(format!(
                "Monkey's Audio file version {}",
                header.version
            )));
        }
        Ok(Self {
            header,
            bits: bits_per_sample,
            channels,
            sample_rate: stream.sample_rate,
            level: usize::from(compression / 1000 - 1),
            interim_mode: if bits_per_sample == 24 { -1 } else { 0 },
            time_base: stream.time_base,
            next_pts: None,
            pending: VecDeque::new(),
        })
    }

    pub fn header(&self) -> Header {
        self.header
    }

    pub fn channels(&self) -> usize {
        self.channels
    }

    pub fn bits_per_sample(&self) -> u32 {
        self.bits
    }

    /// Decodes one frame into interleaved, right aligned samples; any error or a CRC
    /// mismatch makes the whole frame [`Error::Invalid`].
    pub fn decode_packet(&mut self, data: &[u8]) -> Result<Vec<i32>> {
        let mut out = Vec::new();
        if !self.decode(data, &mut out)? {
            return Err(invalid("frame CRC mismatch"));
        }
        Ok(out)
    }

    /// FFmpeg's view of one frame: the decoding steps completed before an error, and that
    /// error. A CRC mismatch is not an error here, as FFmpeg only logs it.
    pub fn decode_packet_lenient(&mut self, data: &[u8]) -> (Vec<i32>, Result<()>) {
        let mut out = Vec::new();
        let result = self.decode(data, &mut out).map(|_| ());
        (out, result)
    }

    /// Appends each completed step to `out`; returns whether the frame CRC matched.
    fn decode(&mut self, data: &[u8], out: &mut Vec<i32>) -> Result<bool> {
        if data.len() < 8 {
            return Err(invalid("packet is too small"));
        }
        let size = data.len() & !3;
        let blocks = u32::from_le_bytes(data[..4].try_into().unwrap());
        let offset = u32::from_le_bytes(data[4..8].try_into().unwrap()) as usize;
        let swapped: Vec<u8> = data[8..size]
            .as_chunks::<4>()
            .0
            .iter()
            .flat_map(|&[a, b, c, d]| [d, c, b, a])
            .collect();
        if offset > 3 || swapped.len() < offset {
            return Err(invalid("incorrect frame offset"));
        }
        if blocks == 0 || blocks > MAX_FRAME_BLOCKS {
            return Err(invalid("invalid block count"));
        }
        let mut at = offset;
        let be32 = |at: usize| u32::from_be_bytes(swapped[at..at + 4].try_into().unwrap());
        if swapped.len() - at < 6 {
            return Err(invalid("frame header truncated"));
        }
        let mut crc = be32(at);
        at += 4;
        let mut flags = 0;
        if crc & 0x8000_0000 != 0 {
            crc &= !0x8000_0000;
            if swapped.len() - at < 6 {
                return Err(invalid("frame header truncated"));
            }
            flags = be32(at);
            at += 4;
        }
        // The first byte of the range coded data is not used.
        at += 1;
        let mut frame = Frame {
            range: Range {
                data: &swapped,
                at,
                low: 0,
                range: 0,
                help: 0,
                buffer: 0,
                error: false,
            },
            rice_x: Rice::new(),
            rice_y: Rice::new(),
            crc,
            crc_state: u32::MAX,
            flags,
            predictor: Predictor::new(),
            filters: FILTERS[self.level]
                .iter()
                .map(|&(order, shift)| [NnFilter::new(order, shift), NnFilter::new(order, shift)])
                .collect(),
        };
        frame.range.start();

        let mut left = blocks as usize;
        while left > 0 {
            let count = left.min(STEP);
            let mut d0 = vec![0i32; count];
            let mut d1 = vec![0i32; count];
            if self.channels == 1 || frame.flags & PSEUDO_STEREO != 0 {
                if frame.flags & STEREO_SILENCE == 0 {
                    for value in &mut d0 {
                        *value = decode_value(&mut frame.range, &mut frame.rice_y);
                    }
                    if frame.range.error {
                        return Err(invalid("frame data ends early"));
                    }
                    for filter in &mut frame.filters {
                        filter[0].apply(&mut d0);
                    }
                    frame.predictor.mono(&mut d0);
                    if self.channels == 2 {
                        d1.copy_from_slice(&d0);
                    }
                }
            } else if frame.flags & STEREO_SILENCE != STEREO_SILENCE {
                for (y, x) in d0.iter_mut().zip(&mut d1) {
                    *y = decode_value(&mut frame.range, &mut frame.rice_y);
                    *x = decode_value(&mut frame.range, &mut frame.rice_x);
                }
                if frame.range.error {
                    return Err(invalid("frame data ends early"));
                }
                self.predict_stereo(&mut frame, &mut d0, &mut d1);
                for (y, x) in d0.iter_mut().zip(&mut d1) {
                    let left = x.wrapping_sub(*y / 2);
                    let right = left.wrapping_add(*y);
                    *y = left;
                    *x = right;
                }
            }
            self.emit(&mut frame, &d0, &d1, out);
            left -= count;
        }
        Ok((!frame.crc_state >> 1) == frame.crc)
    }

    fn predict_stereo(&mut self, frame: &mut Frame, d0: &mut Vec<i32>, d1: &mut Vec<i32>) {
        for filter in &mut frame.filters {
            filter[0].apply(d0);
            filter[1].apply(d1);
        }
        let two_passes = self.interim_mode == -1;
        let mut interim = two_passes.then(|| (frame.predictor.clone(), d0.clone(), d1.clone()));
        for pass in 0..1 + usize::from(two_passes) {
            let wide = self.interim_mode > 0 || pass == 1;
            let (p, x0, x1) = match (pass, &mut interim) {
                (1, Some((p, x0, x1))) => (p, x0, x1),
                _ => (&mut frame.predictor, &mut *d0, &mut *d1),
            };
            p.pos = 0;
            for i in 0..x0.len() {
                let a0 =
                    p.update_filter(x0[i], 0, Y_DELAY_A, Y_DELAY_B, Y_ADAPT_A, Y_ADAPT_B, wide);
                let a1 =
                    p.update_filter(x1[i], 1, X_DELAY_A, X_DELAY_B, X_ADAPT_A, X_ADAPT_B, wide);
                x0[i] = a0;
                x1[i] = a1;
                if two_passes {
                    let left = a1.wrapping_sub(a0 / 2);
                    let right = left.wrapping_add(a0);
                    let nabs = |v: i32| if v > 0 { -v } else { v };
                    if nabs(left).min(nabs(right)) < -(1 << 23) {
                        self.interim_mode = i32::from(!wide);
                        break;
                    }
                }
                p.advance();
            }
        }
        if self.interim_mode > 0
            && let Some((mut p, x0, x1)) = interim
        {
            *d0 = x0;
            *d1 = x1;
            p.pos = 0;
            frame.predictor = p;
        }
    }

    /// Converts one step to right aligned output and folds it into the frame CRC.
    fn emit(&self, frame: &mut Frame, d0: &[i32], d1: &[i32], out: &mut Vec<i32>) {
        let mut crc = frame.crc_state;
        for i in 0..d0.len() {
            for channel in [d0, d1].iter().take(self.channels) {
                let value = channel[i];
                let sample = match self.bits {
                    8 => {
                        let byte = (value as u32).wrapping_add(0x80) as u8;
                        crc = crc_update(crc, &[byte]);
                        i32::from(byte) - 128
                    }
                    16 => {
                        let sample = value as i16;
                        crc = crc_update(crc, &sample.to_le_bytes());
                        i32::from(sample)
                    }
                    _ => {
                        crc = crc_update(crc, &value.to_le_bytes()[..3]);
                        (value << 8) >> 8
                    }
                };
                out.push(sample);
            }
        }
        frame.crc_state = crc;
    }

    fn duration(&self, frames: usize) -> i64 {
        let numerator = frames as i128 * i128::from(self.time_base.den);
        let denominator = i128::from(self.sample_rate) * i128::from(self.time_base.num);
        (numerator / denominator) as i64
    }
}

impl AudioDecoder for Decoder {
    fn send(&mut self, packet: &Packet) -> Result<()> {
        let samples = self.decode_packet(&packet.data)?;
        let pts = packet.pts.or(self.next_pts).unwrap_or(0);
        self.next_pts = Some(pts.saturating_add(self.duration(samples.len() / self.channels)));
        let scale = (1u32 << (self.bits - 1)) as f32;
        self.pending.push_back(AudioFrame {
            pts,
            sample_rate: self.sample_rate,
            channels: self.channels as u16,
            samples: samples.iter().map(|&s| s as f32 / scale).collect(),
        });
        Ok(())
    }

    fn receive(&mut self) -> Result<Option<AudioFrame>> {
        Ok(self.pending.pop_front())
    }

    fn flush(&mut self) {
        self.pending.clear();
        self.next_pts = None;
    }
}
