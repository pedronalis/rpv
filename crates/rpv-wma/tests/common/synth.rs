//! A WMA v1/v2 bitstream writer for tests. It emits random but valid syntax: variable block
//! lengths, LSP or VLC exponents, noise-coded high bands, mid/side stereo, escapes, and frames
//! packed into superframes with or without the bit reservoir. FFmpeg's encoder writes none of
//! the LSP, variable block or reservoir syntax, so these streams are what exercises them.
//!
//! Frame content is generated independently of the packing: a frame that is the first to
//! start in its superframe carries explicit previous/current block length codes, and the
//! writer always makes them equal to the lengths the decoder would derive. The same frames
//! therefore decode to the same samples under any `block_align`, including packings where a
//! frame spans several superframes.

#![allow(dead_code, clippy::needless_range_loop)]

use rpv_core::{AudioCoding, Codec, Rational, StreamInfo, StreamKind};
use rpv_wma::Layout;
use rpv_wma::tables::{COEF_TABLES, HGAIN_HUFFTAB, SCALE_BITS, SCALE_CODES};

pub struct Rng(u64);

impl Rng {
    pub fn new(seed: u64) -> Self {
        Self(seed | 1)
    }
    pub fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    pub fn below(&mut self, n: u64) -> u64 {
        self.next() % n.max(1)
    }
    fn chance(&mut self, percent: u64) -> bool {
        self.below(100) < percent
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Config {
    pub name: &'static str,
    pub version: u32,
    pub sample_rate: u32,
    pub channels: u16,
    pub bit_rate: u64,
    pub flags: u16,
    pub frames: usize,
    /// Average frames per superframe with the bit reservoir.
    pub frames_per_superframe: f64,
    pub seed: u64,
    /// Codes some blocks with a total gain above 127 (the 7-bit escape).
    pub gain_escapes: bool,
}

/// The synthetic fixtures committed under `tests/data` as `synth-<name>.wav`.
pub const CONFIGS: &[Config] = &[
    // LSP exponents, reservoir, five block sizes, noise coding, mid/side.
    Config {
        name: "v2-lsp-var-res-44k-stereo",
        version: 2,
        sample_rate: 44100,
        channels: 2,
        bit_rate: 32000,
        flags: 0x1e,
        frames: 40,
        frames_per_superframe: 2.3,
        seed: 0x5752_4d41_0001,
        gain_escapes: false,
    },
    // VLC exponents, reservoir, three block sizes, noise coding.
    Config {
        name: "v2-vlc-var-res-22k-mono",
        version: 2,
        sample_rate: 22050,
        channels: 1,
        bit_rate: 20000,
        flags: 0x0f,
        frames: 50,
        frames_per_superframe: 2.7,
        seed: 0x5752_4d41_0002,
        gain_escapes: false,
    },
    // High rate: no noise coding, coefficient table 2, five block sizes.
    Config {
        name: "v2-vlc-var-res-48k-stereo",
        version: 2,
        sample_rate: 48000,
        channels: 2,
        bit_rate: 128000,
        flags: 0x0f,
        frames: 30,
        frames_per_superframe: 1.6,
        seed: 0x5752_4d41_0003,
        gain_escapes: false,
    },
    // Variable blocks without the reservoir, LSP, 16 kHz class.
    Config {
        name: "v2-lsp-var-16k-mono",
        version: 2,
        sample_rate: 16000,
        channels: 1,
        bit_rate: 16000,
        flags: 0x14,
        frames: 50,
        frames_per_superframe: 1.0,
        seed: 0x5752_4d41_0004,
        gain_escapes: false,
    },
    // Flags 0xd: the variable block length bit is ignored by the reference.
    Config {
        name: "v2-flags0d-32k-stereo",
        version: 2,
        sample_rate: 32000,
        channels: 2,
        bit_rate: 40000,
        flags: 0x0d,
        frames: 30,
        frames_per_superframe: 1.0,
        seed: 0x5752_4d41_0005,
        gain_escapes: false,
    },
    // Version 1, LSP, stereo with per-channel byte alignment, variable blocks.
    Config {
        name: "v1-lsp-var-44k-stereo",
        version: 1,
        sample_rate: 44100,
        channels: 2,
        bit_rate: 32000,
        flags: 0x1c,
        frames: 30,
        frames_per_superframe: 1.0,
        seed: 0x5752_4d41_0006,
        gain_escapes: false,
    },
    // Version 1, LSP, mono with the reservoir.
    Config {
        name: "v1-lsp-res-16k-mono",
        version: 1,
        sample_rate: 16000,
        channels: 1,
        bit_rate: 16000,
        flags: 0x02,
        frames: 60,
        frames_per_superframe: 2.5,
        seed: 0x5752_4d41_0007,
        gain_escapes: false,
    },
    // Total gain escapes (127 followed by the remainder), VLC exponents, noise coding.
    Config {
        name: "v2-gain-escape-22k-mono",
        version: 2,
        sample_rate: 22050,
        channels: 1,
        bit_rate: 24000,
        flags: 0x0f,
        frames: 40,
        frames_per_superframe: 2.0,
        seed: 0x5752_4d41_0008,
        gain_escapes: true,
    },
];

impl Config {
    pub fn codec_tag(&self) -> u16 {
        if self.version == 1 { 0x160 } else { 0x161 }
    }

    pub fn extradata(&self) -> Vec<u8> {
        let flags = self.flags.to_le_bytes();
        if self.version == 1 {
            vec![0, 0, flags[0], flags[1]]
        } else {
            vec![0, 0, 0, 0, flags[0], flags[1], 0, 0, 0, 0]
        }
    }

    pub fn info(&self) -> StreamInfo {
        StreamInfo {
            index: 0,
            kind: StreamKind::Audio,
            codec: Codec::Other(if self.version == 1 { "wmav1" } else { "wmav2" }.into()),
            time_base: Rational {
                num: 1,
                den: i64::from(self.sample_rate),
            },
            language: None,
            title: None,
            default: false,
            forced: false,
            extradata: self.extradata(),
            width: 0,
            height: 0,
            sample_rate: self.sample_rate,
            channels: self.channels,
        }
    }

    pub fn layout(&self) -> Layout {
        // The layout does not depend on the block alignment.
        let coding = AudioCoding {
            block_align: 1,
            bit_rate: self.bit_rate,
            ..AudioCoding::default()
        };
        rpv_wma::layout(&self.info(), coding).unwrap()
    }

    /// Nominal coded bits per frame at the configured bit rate.
    pub fn frame_bits(&self) -> f64 {
        let layout = self.layout();
        self.bit_rate as f64 * f64::from(1u32 << layout.frame_len_bits)
            / f64::from(self.sample_rate)
    }

    pub fn reservoir_block_align(&self) -> usize {
        (self.frame_bits() * self.frames_per_superframe / 8.0).ceil() as usize
    }
}

#[derive(Default)]
struct BitVec(Vec<bool>);

impl BitVec {
    fn put(&mut self, value: u32, count: u32) {
        for at in (0..count).rev() {
            self.0.push((value >> at) & 1 == 1);
        }
    }
    fn bit(&mut self, value: bool) {
        self.0.push(value);
    }
    fn align(&mut self) {
        while !self.0.len().is_multiple_of(8) {
            self.0.push(false);
        }
    }
}

fn log2(value: u32) -> u32 {
    31 - (value | 1).leading_zeros()
}

fn total_gain_to_bits(total_gain: u32) -> u32 {
    match total_gain {
        ..15 => 13,
        15..32 => 12,
        32..40 => 11,
        40..45 => 10,
        _ => 9,
    }
}

/// What a generated stream exercises, to prove the fixtures cover each syntax element.
#[derive(Clone, Debug, Default)]
pub struct Stats {
    /// Blocks per size index (0 = a whole frame).
    pub block_sizes: [usize; 5],
    pub ms_blocks: usize,
    pub uncoded_channels: usize,
    pub noise_bands: usize,
    pub reused_exponents: usize,
    pub escapes: usize,
    /// Blocks whose total gain needed the 127 escape.
    pub gain_escapes: usize,
    /// Frames carrying explicit previous/current block length codes.
    pub explicit_frames: usize,
    /// Frames that continue into a later superframe (reservoir only).
    pub crossing_frames: usize,
    /// Superframes that only continue a frame (no frame ends in them).
    pub continuation_superframes: usize,
    pub max_frames_per_superframe: usize,
}

/// A packed stream.
pub struct Packed {
    pub block_align: usize,
    pub superframes: Vec<Vec<u8>>,
    pub stats: Stats,
}

/// Writer state carried from frame to frame, mirroring what the decoder tracks.
#[derive(Clone)]
struct State {
    cur_bits: u32,
    next_bits: u32,
    initialized: [bool; 2],
    rng: Rng,
    stats: Stats,
    gain_escapes: bool,
}

impl Clone for Rng {
    fn clone(&self) -> Self {
        Self(self.0)
    }
}

/// Writes one frame. `explicit` adds the previous/current block length codes the decoder
/// reads on its first block after a reset.
fn frame(l: &Layout, state: &mut State, explicit: bool, density: f64) -> Vec<bool> {
    let rng = &mut state.rng;
    let mut w = BitVec::default();
    let frame_len = 1usize << l.frame_len_bits;
    let channels = l.channels;
    let n = log2(l.nb_block_sizes as u32 - 1) + 1;
    let hgain = hgain_codes();
    let mut pos = 0;
    let mut first = true;
    while pos < frame_len {
        let cur = if l.use_variable_block_len {
            let prev = state.cur_bits;
            let cur = state.next_bits;
            if first && explicit {
                w.put(l.frame_len_bits - prev, n);
                w.put(l.frame_len_bits - cur, n);
            }
            let rem = frame_len - pos - (1 << cur);
            let choices: Vec<u32> = (0..l.nb_block_sizes as u32)
                .filter(|&v| rem == 0 || (frame_len >> v) <= rem)
                .collect();
            let v = choices[rng.below(choices.len() as u64) as usize];
            w.put(v, n);
            state.cur_bits = cur;
            state.next_bits = l.frame_len_bits - v;
            cur
        } else {
            l.frame_len_bits
        };
        first = false;
        let bsize = (l.frame_len_bits - cur) as usize;
        let block_len = 1usize << cur;
        state.stats.block_sizes[bsize] += 1;
        let ms = channels == 2 && rng.chance(60);
        state.stats.ms_blocks += usize::from(ms);
        if channels == 2 {
            w.bit(ms);
        }
        let mut coded = [false; 2];
        for c in coded.iter_mut().take(channels) {
            *c = rng.chance(92);
            w.bit(*c);
            state.stats.uncoded_channels += usize::from(!*c);
        }
        if coded.iter().any(|&c| c) {
            // Version 1 scales by sqrt(block/2) more; keep both near full scale.
            // An escaped gain is ~70 dB louder, so those blocks carry an empty spectrum and
            // no noise bands: they check the escape parse and the blocks that follow it.
            let escaped = state.gain_escapes && rng.chance(15);
            let gain = if escaped {
                state.stats.gain_escapes += 1;
                let rest = rng.below(6) as u32;
                w.put(127, 7);
                w.put(rest, 7);
                127 + rest
            } else {
                let gain = if l.version == 1 { 35 } else { 60 } + rng.below(35) as u32;
                w.put(gain, 7);
                gain
            };
            let total_gain = gain + 1;
            let coef_nb_bits = total_gain_to_bits(total_gain);
            let base = l.coefs_end[bsize] - l.coefs_start;
            let mut nb_coefs = [base; 2];
            let high = &l.exponent_high_bands[bsize];
            if l.use_noise_coding {
                let mut flags = [[false; 16]; 2];
                for ch in 0..channels {
                    if coded[ch] {
                        for (i, &width) in high.iter().enumerate() {
                            flags[ch][i] = !escaped && rng.chance(45);
                            w.bit(flags[ch][i]);
                            state.stats.noise_bands += usize::from(flags[ch][i]);
                            if flags[ch][i] {
                                nb_coefs[ch] -= width;
                            }
                        }
                    }
                }
                for ch in 0..channels {
                    if coded[ch] {
                        let mut started = false;
                        for i in 0..high.len() {
                            if flags[ch][i] {
                                if started {
                                    let delta = rng.below(9) as i32 - 4;
                                    let (code, len) = hgain[(delta + 18) as usize];
                                    w.put(code, len);
                                } else {
                                    w.put(10 + rng.below(30) as u32, 7);
                                    started = true;
                                }
                            }
                        }
                    }
                }
            }
            let reuse_possible = (0..channels).all(|ch| !coded[ch] || state.initialized[ch]);
            let new_exponents = cur == l.frame_len_bits || !reuse_possible || rng.chance(60);
            if cur != l.frame_len_bits {
                w.bit(new_exponents);
                state.stats.reused_exponents += usize::from(!new_exponents);
            }
            if new_exponents {
                for ch in 0..channels {
                    if coded[ch] {
                        exponents(l, &mut w, rng, bsize, block_len);
                        state.initialized[ch] = true;
                    }
                }
            }
            for ch in 0..channels {
                if coded[ch] {
                    let table = l.coef_table * 2 + usize::from(ch == 1 && ms);
                    state.stats.escapes += spectrum(
                        l,
                        &mut w,
                        rng,
                        table,
                        nb_coefs[ch],
                        coef_nb_bits,
                        if escaped {
                            0.0
                        } else {
                            density * block_len as f64
                        },
                    );
                }
                if l.version == 1 && channels >= 2 {
                    w.align();
                }
            }
        }
        pos += block_len;
    }
    w.0
}

fn hgain_codes() -> [(u32, u32); 37] {
    let mut out = [(0, 0); 37];
    let mut code = 0u64;
    for &(symbol, len) in &HGAIN_HUFFTAB {
        out[usize::from(symbol)] = ((code >> (32 - len)) as u32, u32::from(len));
        code += 1 << (32 - len);
    }
    out
}

fn exponents(l: &Layout, w: &mut BitVec, rng: &mut Rng, bsize: usize, block_len: usize) {
    if !l.use_exp_vlc {
        for i in 0..10 {
            let width = if i == 0 || i >= 8 { 3 } else { 4 };
            w.put(rng.below(1 << width) as u32, width);
        }
        return;
    }
    let bands = &l.exponent_bands[bsize];
    let mut band = 0;
    let mut q = 0;
    let width = |band: &mut usize| {
        let value = usize::from(bands[*band]);
        *band += 1;
        if value == 0 { 4 } else { value }
    };
    let mut last = if l.version == 1 {
        let first = rng.below(32) as i32;
        w.put(first as u32, 5);
        q += width(&mut band);
        first + 10
    } else {
        36
    };
    while q < block_len {
        let delta = (rng.below(11) as i32 - 5).clamp(-last, 70 - last);
        let symbol = (delta + 60) as usize;
        w.put(SCALE_CODES[symbol], u32::from(SCALE_BITS[symbol]));
        last += delta;
        q += width(&mut band);
    }
}

fn spectrum(
    l: &Layout,
    w: &mut BitVec,
    rng: &mut Rng,
    table: usize,
    nb_coefs: usize,
    coef_nb_bits: u32,
    target: f64,
) -> usize {
    let mut escapes = 0;
    let table = &COEF_TABLES[table];
    let mut first_symbol = Vec::new();
    let mut i = 2;
    for &count in table.levels {
        first_symbol.push(i);
        i += usize::from(count);
    }
    let symbols = rng.below(target.max(1.0) as u64 + 1);
    let mut offset = 0usize;
    for _ in 0..symbols {
        if offset >= nb_coefs {
            break;
        }
        let positive = rng.chance(50);
        if rng.chance(3) {
            let level = 1 + rng.below(40) as u32;
            let run = rng.below(4) as usize;
            if offset + run >= nb_coefs {
                break;
            }
            w.put(table.codes[0], u32::from(table.bits[0]));
            w.put(level, coef_nb_bits);
            w.put(run as u32, l.frame_len_bits);
            w.bit(positive);
            offset += run + 1;
            escapes += 1;
            continue;
        }
        // Mostly small levels and short runs.
        let level = (rng.below(4) as usize).min(table.levels.len() - 1);
        let count = usize::from(table.levels[level]);
        let run = rng.below(count.min(12) as u64) as usize;
        if offset + run >= nb_coefs {
            break;
        }
        let symbol = first_symbol[level] + run;
        w.put(table.codes[symbol], u32::from(table.bits[symbol]));
        w.bit(positive);
        offset += run + 1;
    }
    if offset < nb_coefs {
        w.put(table.codes[1], u32::from(table.bits[1]));
    }
    escapes
}

/// Generates the configuration's frames for a given packing and returns its superframes.
/// `block_align` decides the packing; `None` uses the configuration's own, where no frame
/// spans a whole superframe. Returns `None` for an alignment the frames cannot be packed at.
pub fn superframes(config: &Config, block_align: Option<usize>) -> Option<Packed> {
    let l = config.layout();
    let mut state = State {
        cur_bits: l.frame_len_bits,
        next_bits: l.frame_len_bits,
        initialized: [false; 2],
        rng: Rng::new(config.seed),
        stats: Stats::default(),
        gain_escapes: config.gain_escapes,
    };
    let nominal = config.frame_bits();
    let density = nominal / f64::from(1u32 << l.frame_len_bits) / (5.0 * l.channels as f64);
    if !l.use_bit_reservoir {
        let frames: Vec<Vec<bool>> = (0..config.frames)
            .map(|index| frame(&l, &mut state, index == 0, density))
            .collect();
        let largest = frames
            .iter()
            .map(|bits| bits.len().div_ceil(8))
            .max()
            .unwrap();
        let block_align = block_align.unwrap_or(largest);
        if largest > block_align {
            return None;
        }
        let superframes = frames
            .iter()
            .map(|bits| pack_bits(bits, block_align))
            .collect();
        let mut stats = state.stats;
        stats.explicit_frames = 1;
        stats.max_frames_per_superframe = 1;
        return Some(Packed {
            block_align,
            superframes,
            stats,
        });
    }
    let own_packing = block_align.is_none();
    let block_align = block_align.unwrap_or_else(|| config.reservoir_block_align());
    let field = l.byte_offset_bits + 3;
    let normal = block_align * 8 - 8 - field as usize;
    let spanning = block_align * 8 - 8;
    // The frame stream with each frame's end, built frame by frame.
    let mut stream: Vec<bool> = Vec::new();
    let mut ends: Vec<usize> = Vec::new();
    let mut starts_sf: Vec<usize> = Vec::new();
    for index in 0..config.frames {
        let start = stream.len();
        let sf = layout_superframes(&ends, start, normal, spanning, false)?
            .iter()
            .position(|&(s, e, _)| s <= start && start < e)
            .unwrap();
        let explicit = index == 0 || starts_sf[index - 1] != sf;
        state.stats.explicit_frames += usize::from(explicit);
        let bits = frame(&l, &mut state, explicit, density);
        if own_packing {
            assert!(
                bits.len() < normal,
                "{}: frame of {} bits",
                config.name,
                bits.len()
            );
        }
        stream.extend(bits);
        ends.push(stream.len());
        starts_sf.push(sf);
    }
    let total = stream.len();
    let layout = layout_superframes(&ends, total, normal, spanning, true)?;
    let mut stats = state.stats;
    let superframe_of = |at: usize| layout.iter().position(|&(s, e, _)| s < at && at <= e);
    let mut begin = 0;
    for &end in &ends {
        stats.crossing_frames += usize::from(superframe_of(begin + 1) != superframe_of(end));
        begin = end;
    }
    let mut out = Vec::new();
    for (k, &(start, end, is_normal)) in layout.iter().enumerate() {
        let mut w = BitVec::default();
        w.put((k & 15) as u32, 4);
        let ending = ends.iter().filter(|&&e| e > start && e <= end).count();
        stats.max_frames_per_superframe = stats.max_frames_per_superframe.max(ending);
        stats.continuation_superframes += usize::from(!is_normal);
        if is_normal {
            let previous_empty = k == 0 || ends.contains(&start);
            let count = ending + usize::from(previous_empty);
            assert!(
                count <= 15,
                "{}: {count} frames in a superframe",
                config.name
            );
            w.put(count as u32, 4);
            let continued = if previous_empty {
                0
            } else {
                ends.iter().find(|&&e| e > start).unwrap() - start
            };
            if continued >= 1 << field {
                return None;
            }
            w.put(continued as u32, field);
        } else {
            // The decoder subtracts one when nothing was saved before this superframe.
            w.put(u32::from(k == 0 || ends.contains(&start)), 4);
        }
        for at in start..end {
            w.bit(stream.get(at).copied().unwrap_or(false));
        }
        assert_eq!(w.0.len(), block_align * 8);
        out.push(pack_bits(&w.0, block_align));
    }
    Some(Packed {
        block_align,
        superframes: out,
        stats,
    })
}

/// Superframe payload ranges `(start, end, normal)` covering the stream up to `until`
/// (`inclusive`: a stream ending exactly on a boundary needs no further superframe). A normal
/// superframe carries the bit offset field and ends at least one frame; one that no frame ends
/// in is a continuation superframe without the field, and no frame may end inside its larger
/// payload either. `None` when the frames cannot be packed at this alignment.
fn layout_superframes(
    ends: &[usize],
    until: usize,
    normal: usize,
    spanning: usize,
    inclusive: bool,
) -> Option<Vec<(usize, usize, bool)>> {
    let mut out = Vec::new();
    let mut start = 0;
    loop {
        let ends_in = |from: usize, to: usize| ends.iter().any(|&e| e > from && e <= to);
        let is_normal = ends_in(start, start + normal);
        if !is_normal && ends_in(start + normal, start + spanning) {
            return None;
        }
        let end = start + if is_normal { normal } else { spanning };
        out.push((start, end, is_normal));
        if until < end || (inclusive && until == end) {
            return Some(out);
        }
        start = end;
    }
}

fn pack_bits(bits: &[bool], bytes: usize) -> Vec<u8> {
    let mut out = vec![0u8; bytes];
    for (at, &bit) in bits.iter().enumerate() {
        if bit {
            out[at / 8] |= 0x80 >> (at % 8);
        }
    }
    out
}

/// A RIFF/WAVE file holding the superframes, as FFmpeg's WAV demuxer reads WMA.
pub fn wav(config: &Config, block_align: usize, superframes: &[Vec<u8>]) -> Vec<u8> {
    let extradata = config.extradata();
    let mut fmt = Vec::new();
    fmt.extend(config.codec_tag().to_le_bytes());
    fmt.extend(config.channels.to_le_bytes());
    fmt.extend(config.sample_rate.to_le_bytes());
    fmt.extend(((config.bit_rate / 8) as u32).to_le_bytes());
    fmt.extend((block_align as u16).to_le_bytes());
    fmt.extend(16u16.to_le_bytes());
    fmt.extend((extradata.len() as u16).to_le_bytes());
    fmt.extend(&extradata);
    let data: Vec<u8> = superframes.concat();
    let mut out = Vec::new();
    out.extend(b"RIFF");
    out.extend(((4 + 8 + fmt.len() + 8 + data.len()) as u32).to_le_bytes());
    out.extend(b"WAVEfmt ");
    out.extend((fmt.len() as u32).to_le_bytes());
    out.extend(&fmt);
    out.extend(b"data");
    out.extend((data.len() as u32).to_le_bytes());
    out.extend(&data);
    out
}

/// Parses a file written by [`wav`]: stream info, coding and the superframes.
pub fn read_wav(bytes: &[u8]) -> (StreamInfo, AudioCoding, Vec<Vec<u8>>) {
    assert_eq!(&bytes[..4], b"RIFF");
    let u16le = |at: usize| u16::from_le_bytes([bytes[at], bytes[at + 1]]);
    let u32le = |at: usize| u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap());
    let mut at = 12;
    let (mut info, mut coding, mut packets) = (None, None, Vec::new());
    while at + 8 <= bytes.len() {
        let size = u32le(at + 4) as usize;
        let body = &bytes[at + 8..at + 8 + size];
        match &bytes[at..at + 4] {
            b"fmt " => {
                let tag = u16le(at + 8);
                let extra = usize::from(u16le(at + 8 + 16));
                info = Some(StreamInfo {
                    index: 0,
                    kind: StreamKind::Audio,
                    codec: Codec::Other(if tag == 0x160 { "wmav1" } else { "wmav2" }.into()),
                    time_base: Rational {
                        num: 1,
                        den: i64::from(u32le(at + 12)),
                    },
                    language: None,
                    title: None,
                    default: false,
                    forced: false,
                    extradata: body[18..18 + extra].to_vec(),
                    width: 0,
                    height: 0,
                    sample_rate: u32le(at + 12),
                    channels: u16le(at + 10),
                });
                coding = Some(AudioCoding {
                    block_align: u32::from(u16le(at + 20)),
                    bit_rate: u64::from(u32le(at + 16)) * 8,
                    ..AudioCoding::default()
                });
            }
            b"data" => {
                let align = coding.unwrap().block_align as usize;
                packets = body.chunks(align).map(<[u8]>::to_vec).collect();
            }
            _ => {}
        }
        at += 8 + size + (size & 1);
    }
    (info.unwrap(), coding.unwrap(), packets)
}
