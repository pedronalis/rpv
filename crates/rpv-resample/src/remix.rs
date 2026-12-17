//! Channel layouts and the fixed downmix/upmix matrix.
//!
//! The coefficients are the ones FFmpeg's `libswresample` uses before its integer-output
//! normalization: front left and right at unity, center and surrounds at `1/sqrt(2)`, LFE
//! dropped. The float path in FFmpeg applies exactly this matrix, so `f32` output matches. 7.1
//! adds side left/right with the same `1/sqrt(2)` weight. Upmixing from stereo copies the left
//! and right channels and leaves the other channels silent.

use rpv_core::{Error, Result};

const SQRT_HALF: f32 = std::f32::consts::FRAC_1_SQRT_2;

/// A channel layout understood by [`Remix`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Layout {
    /// One channel.
    Mono,
    /// Front left and front right.
    Stereo,
    /// FL, FR, FC, LFE, BL, BR.
    Surround51,
    /// FL, FR, FC, LFE, BL, BR, SL, SR.
    Surround71,
}

impl Layout {
    /// Number of channels in the layout.
    pub fn channels(self) -> usize {
        match self {
            Self::Mono => 1,
            Self::Stereo => 2,
            Self::Surround51 => 6,
            Self::Surround71 => 8,
        }
    }

    /// Short layout name, as used in errors and reports.
    pub fn name(self) -> &'static str {
        match self {
            Self::Mono => "mono",
            Self::Stereo => "stereo",
            Self::Surround51 => "5.1",
            Self::Surround71 => "7.1",
        }
    }
}

/// Bitmask covering the 18 standard `WAVE_FORMAT_EXTENSIBLE` speaker positions
/// (FL..SR plus Top Center and Top Front/Back height channels `0x00800..=0x20000`).
pub const MAX_CHANNEL_MASK: u64 = 0x3_ffff;

/// Default `WAVE_FORMAT_EXTENSIBLE` speaker mask for a bare channel count.
pub fn default_channel_mask(channels: u16) -> u64 {
    match channels {
        1 => 0x00004, // FC (mono)
        2 => 0x00003, // FL | FR
        3 => 0x00007, // FL | FR | FC
        4 => 0x00033, // FL | FR | BL | BR
        5 => 0x00037, // FL | FR | FC | BL | BR
        6 => 0x0003f, // 5.1
        7 => 0x0070f, // 6.1
        8 => 0x0063f, // 7.1
        n if n > 0 && n <= 18 => (1u64 << n) - 1,
        _ => 0x00003,
    }
}

/// ITU-R BS.775 + height-channel stereo downmix weights for one `WAVE_FORMAT_EXTENSIBLE` bit.
fn stereo_weights(bit: u32) -> (f32, f32) {
    match bit {
        0 | 6 => (1.0, 0.0),         // FL, FLC
        1 | 7 => (0.0, 1.0),         // FR, FRC
        2 => (SQRT_HALF, SQRT_HALF), // FC
        3 => (0.0, 0.0),             // LFE (dropped in stereo/mono)
        4 | 9 => (SQRT_HALF, 0.0),   // BL, SL
        5 | 10 => (0.0, SQRT_HALF),  // BR, SR
        8 => (0.5, 0.5),             // BC
        11 => (0.5, 0.5),            // TC
        12 => (SQRT_HALF, 0.0),      // TFL
        13 => (0.5, 0.5),            // TFC
        14 => (0.0, SQRT_HALF),      // TFR
        15 => (0.5, 0.0),            // TBL
        16 => (0.5, 0.5),            // TBC
        17 => (0.0, 0.5),            // TBR
        _ => (0.0, 0.0),
    }
}

/// A fixed remix matrix from one layout or speaker mask to an output layout/channel count.
pub struct Remix {
    from: Layout,
    to: Layout,
    in_channels: usize,
    out_channels: usize,
    matrix: Vec<f32>,
}

impl Remix {
    /// Builds the matrix for `from -> to`.
    ///
    /// Supported pairs are identity, mono <-> stereo, 5.1/7.1 -> stereo and stereo -> 5.1/7.1.
    pub fn new(from: Layout, to: Layout) -> Result<Self> {
        let input = from.channels();
        let output = to.channels();
        let mut matrix = vec![0.0f32; output * input];
        if from == to {
            for channel in 0..input {
                matrix[channel * input + channel] = 1.0;
            }
        } else {
            match (from, to) {
                (Layout::Mono, Layout::Stereo) => {
                    matrix[0] = 1.0;
                    matrix[1] = 1.0;
                }
                (Layout::Stereo, Layout::Mono) => {
                    matrix[0] = 0.5;
                    matrix[1] = 0.5;
                }
                (Layout::Surround51, Layout::Stereo) => {
                    set(&mut matrix, input, 0, 0, 1.0);
                    set(&mut matrix, input, 0, 2, SQRT_HALF);
                    set(&mut matrix, input, 0, 4, SQRT_HALF);
                    set(&mut matrix, input, 1, 1, 1.0);
                    set(&mut matrix, input, 1, 2, SQRT_HALF);
                    set(&mut matrix, input, 1, 5, SQRT_HALF);
                }
                (Layout::Surround71, Layout::Stereo) => {
                    set(&mut matrix, input, 0, 0, 1.0);
                    set(&mut matrix, input, 0, 2, SQRT_HALF);
                    set(&mut matrix, input, 0, 4, SQRT_HALF);
                    set(&mut matrix, input, 0, 6, SQRT_HALF);
                    set(&mut matrix, input, 1, 1, 1.0);
                    set(&mut matrix, input, 1, 2, SQRT_HALF);
                    set(&mut matrix, input, 1, 5, SQRT_HALF);
                    set(&mut matrix, input, 1, 7, SQRT_HALF);
                }
                (Layout::Stereo, Layout::Surround51) | (Layout::Stereo, Layout::Surround71) => {
                    matrix[0] = 1.0;
                    matrix[input + 1] = 1.0;
                }
                (from, to) => {
                    return Err(Error::Unsupported(format!(
                        "no remix from {} to {}",
                        from.name(),
                        to.name()
                    )));
                }
            }
        }
        Ok(Self {
            from,
            to,
            in_channels: input,
            out_channels: output,
            matrix,
        })
    }

    /// Builds a remix matrix from an 18-channel `WAVE_FORMAT_EXTENSIBLE` speaker mask to
    /// `out_channels` (1 = mono, 2 = stereo, 6 = 5.1, 8 = 7.1, or any positive channel count).
    ///
    /// - 5.1 (`0x3f`/`0x60f`) on 6 ch and 7.1 (`0x63f`) on 8 ch pass through 1:1.
    /// - Height channels (`0x00800..=0x20000`) fold cleanly instead of failing.
    /// - With `normalize == true`, rows whose absolute weight sum exceeds `1.0` are scaled by a
    ///   uniform factor so full-scale input never clips (`peak <= 1.0`), and mono uses unified
    ///   `FRAC_1_SQRT_2` (-3 dB) into front L/R.
    pub fn from_mask(in_mask: u64, out_channels: usize, normalize: bool) -> Result<Self> {
        if in_mask == 0 || in_mask & !MAX_CHANNEL_MASK != 0 || out_channels == 0 {
            return Err(Error::Unsupported(format!(
                "unsupported audio speaker mask 0x{in_mask:x} -> {out_channels} ch"
            )));
        }
        let bits: Vec<u32> = (0..18).filter(|b| in_mask & (1u64 << b) != 0).collect();
        let in_channels = bits.len();
        let mut matrix = vec![0.0f32; out_channels * in_channels];

        if out_channels == 1 {
            if in_channels == 1 {
                matrix[0] = 1.0;
            } else {
                for (col, &bit) in bits.iter().enumerate() {
                    let (l, r) = stereo_weights(bit);
                    matrix[col] = 0.5 * (l + r);
                }
            }
        } else if out_channels == 2 {
            if in_channels == 1 && normalize {
                set(&mut matrix, in_channels, 0, 0, SQRT_HALF);
                set(&mut matrix, in_channels, 1, 0, SQRT_HALF);
            } else {
                for (col, &bit) in bits.iter().enumerate() {
                    let (l, r) = stereo_weights(bit);
                    set(&mut matrix, in_channels, 0, col, l);
                    set(&mut matrix, in_channels, 1, col, r);
                }
            }
        } else {
            // Multichannel output (standard speaker order: FL, FR, FC, LFE, BL, BR, SL, SR).
            if in_channels == 1 {
                let g = if normalize { SQRT_HALF } else { 1.0 };
                set(&mut matrix, in_channels, 0, 0, g);
                set(&mut matrix, in_channels, 1, 0, g);
            } else {
                let has_side_slots = out_channels >= 8;
                let has_back_slots = out_channels >= 6;
                let has_lfe_slot = out_channels >= 4;
                let has_center_slot = out_channels >= 3;
                for (col, &bit) in bits.iter().enumerate() {
                    match bit {
                        0 => add(&mut matrix, in_channels, 0, col, 1.0),
                        1 => add(&mut matrix, in_channels, 1, col, 1.0),
                        2 if has_center_slot => add(&mut matrix, in_channels, 2, col, 1.0),
                        3 if has_lfe_slot => add(&mut matrix, in_channels, 3, col, 1.0),
                        3 => {}
                        4 if has_back_slots => add(&mut matrix, in_channels, 4, col, 1.0),
                        5 if has_back_slots => add(&mut matrix, in_channels, 5, col, 1.0),
                        9 if has_side_slots => add(&mut matrix, in_channels, 6, col, 1.0),
                        10 if has_side_slots => add(&mut matrix, in_channels, 7, col, 1.0),
                        9 if has_back_slots => {
                            let w = if in_mask & (1 << 4) != 0 {
                                SQRT_HALF
                            } else {
                                1.0
                            };
                            add(&mut matrix, in_channels, 4, col, w);
                        }
                        10 if has_back_slots => {
                            let w = if in_mask & (1 << 5) != 0 {
                                SQRT_HALF
                            } else {
                                1.0
                            };
                            add(&mut matrix, in_channels, 5, col, w);
                        }
                        other => {
                            let (l, r) = stereo_weights(other);
                            add(&mut matrix, in_channels, 0, col, l);
                            add(&mut matrix, in_channels, 1, col, r);
                        }
                    }
                }
            }
        }

        if normalize {
            let mut max_sum = 0.0f32;
            for row in 0..out_channels {
                let sum: f32 = matrix[row * in_channels..(row + 1) * in_channels]
                    .iter()
                    .map(|v| v.abs())
                    .sum();
                if sum > max_sum {
                    max_sum = sum;
                }
            }
            if max_sum > 1.0 {
                let inv = 1.0 / max_sum;
                for v in &mut matrix {
                    *v *= inv;
                }
            }
        }

        let approx = |n: usize| match n {
            1 => Layout::Mono,
            2 => Layout::Stereo,
            6 => Layout::Surround51,
            8 => Layout::Surround71,
            _ => Layout::Stereo,
        };
        Ok(Self {
            from: approx(in_channels),
            to: approx(out_channels),
            in_channels,
            out_channels,
            matrix,
        })
    }

    /// Source layout.
    pub fn from(&self) -> Layout {
        self.from
    }

    /// Destination layout.
    pub fn to(&self) -> Layout {
        self.to
    }

    /// Source channel count.
    pub fn in_channels(&self) -> usize {
        self.in_channels
    }

    /// Destination channel count.
    pub fn out_channels(&self) -> usize {
        self.out_channels
    }

    /// Row-major matrix, `out_channels * in_channels` coefficients.
    pub fn matrix(&self) -> &[f32] {
        &self.matrix
    }

    /// Matrix entry, or `None` when either channel index is out of range.
    pub fn coefficient(&self, to_channel: usize, from_channel: usize) -> Option<f32> {
        if to_channel >= self.out_channels || from_channel >= self.in_channels {
            return None;
        }
        Some(self.matrix[to_channel * self.in_channels + from_channel])
    }

    /// Remixes interleaved frames and appends them to `output`; returns the frame count.
    ///
    /// The input length must be a multiple of the source channel count.
    pub fn process(&self, input: &[f32], output: &mut Vec<f32>) -> Result<usize> {
        let from = self.in_channels;
        let to = self.out_channels;
        if !input.len().is_multiple_of(from) {
            return Err(Error::Invalid(format!(
                "remix input has {} samples, not a multiple of {from} channels",
                input.len()
            )));
        }
        let frames = input.len() / from;
        output.reserve(frames * to);
        if from == to && self.is_identity() {
            output.extend_from_slice(input);
            return Ok(frames);
        }
        match (from, to) {
            (1, 2) => {
                let (c0, c1) = (self.matrix[0], self.matrix[1]);
                for &sample in input {
                    output.push(sample * c0);
                    output.push(sample * c1);
                }
            }
            (2, 1) => {
                let (c0, c1) = (self.matrix[0], self.matrix[1]);
                for &[l, r] in input.as_chunks::<2>().0 {
                    output.push(l * c0 + r * c1);
                }
            }
            (6, 2) => {
                let ml = &self.matrix[0..6];
                let mr = &self.matrix[6..12];
                for f in input.as_chunks::<6>().0 {
                    let l = f[0] * ml[0]
                        + f[1] * ml[1]
                        + f[2] * ml[2]
                        + f[3] * ml[3]
                        + f[4] * ml[4]
                        + f[5] * ml[5];
                    let r = f[0] * mr[0]
                        + f[1] * mr[1]
                        + f[2] * mr[2]
                        + f[3] * mr[3]
                        + f[4] * mr[4]
                        + f[5] * mr[5];
                    output.push(l);
                    output.push(r);
                }
            }
            (8, 2) => {
                let ml = &self.matrix[0..8];
                let mr = &self.matrix[8..16];
                for f in input.as_chunks::<8>().0 {
                    let l = f[0] * ml[0]
                        + f[1] * ml[1]
                        + f[2] * ml[2]
                        + f[3] * ml[3]
                        + f[4] * ml[4]
                        + f[5] * ml[5]
                        + f[6] * ml[6]
                        + f[7] * ml[7];
                    let r = f[0] * mr[0]
                        + f[1] * mr[1]
                        + f[2] * mr[2]
                        + f[3] * mr[3]
                        + f[4] * mr[4]
                        + f[5] * mr[5]
                        + f[6] * mr[6]
                        + f[7] * mr[7];
                    output.push(l);
                    output.push(r);
                }
            }
            (_, 2) => {
                let ml = &self.matrix[0..from];
                let mr = &self.matrix[from..2 * from];
                for frame in input.chunks_exact(from) {
                    let mut l = 0.0f32;
                    let mut r = 0.0f32;
                    for ((&s, &cl), &cr) in frame.iter().zip(ml).zip(mr) {
                        l += s * cl;
                        r += s * cr;
                    }
                    output.push(l);
                    output.push(r);
                }
            }
            _ => {
                for frame in input.chunks_exact(from) {
                    for row in 0..to {
                        let coefficients = &self.matrix[row * from..row * from + from];
                        let mut sum = 0.0f32;
                        for (sample, coefficient) in frame.iter().zip(coefficients.iter()) {
                            sum += sample * coefficient;
                        }
                        output.push(sum);
                    }
                }
            }
        }
        Ok(frames)
    }

    fn is_identity(&self) -> bool {
        if self.in_channels != self.out_channels {
            return false;
        }
        let n = self.in_channels;
        for row in 0..n {
            for col in 0..n {
                let expected = if row == col { 1.0 } else { 0.0 };
                if self.matrix[row * n + col] != expected {
                    return false;
                }
            }
        }
        true
    }
}

fn set(matrix: &mut [f32], input_channels: usize, output: usize, input: usize, value: f32) {
    matrix[output * input_channels + input] = value;
}

fn add(matrix: &mut [f32], input_channels: usize, output: usize, input: usize, value: f32) {
    matrix[output * input_channels + input] += value;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(remix: &Remix, input: &[f32]) -> Vec<f32> {
        let mut output = Vec::new();
        assert_eq!(remix.process(input, &mut output).unwrap(), 1);
        output
    }

    #[test]
    fn five_one_uses_the_ffmpeg_itu_coefficients() {
        let remix = Remix::new(Layout::Surround51, Layout::Stereo).unwrap();
        assert_eq!(remix.coefficient(0, 0), Some(1.0));
        assert_eq!(remix.coefficient(1, 1), Some(1.0));
        assert_eq!(remix.coefficient(0, 2), Some(SQRT_HALF));
        assert_eq!(remix.coefficient(0, 4), Some(SQRT_HALF));
        assert_eq!(remix.coefficient(1, 5), Some(SQRT_HALF));
        assert_eq!(remix.coefficient(0, 3), Some(0.0));
        let output = frame(&remix, &[1.0, 0.0, 0.5, 0.3, 0.2, 0.1]);
        assert!((output[0] - 1.494_974_7).abs() < 1e-6, "{output:?}");
        assert!((output[1] - 0.424_264_07).abs() < 1e-6, "{output:?}");
    }

    #[test]
    fn seven_one_adds_the_side_channels_and_drops_lfe() {
        let remix = Remix::new(Layout::Surround71, Layout::Stereo).unwrap();
        let output = frame(&remix, &[1.0, 0.0, 0.5, 0.3, 0.2, 0.1, 0.4, 0.05]);
        assert!((output[0] - 1.777_817_5).abs() < 1e-6, "{output:?}");
        assert!((output[1] - 0.459_619_4).abs() < 1e-6, "{output:?}");
        let lfe = frame(&remix, &[0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0]);
        assert_eq!(lfe, [0.0, 0.0]);
    }

    #[test]
    fn stereo_upmix_is_a_copy_in_the_front_pair() {
        let remix = Remix::new(Layout::Stereo, Layout::Surround51).unwrap();
        assert_eq!(frame(&remix, &[1.0, 0.5]), [1.0, 0.5, 0.0, 0.0, 0.0, 0.0]);
        let remix = Remix::new(Layout::Stereo, Layout::Surround71).unwrap();
        assert_eq!(
            frame(&remix, &[1.0, 0.5]),
            [1.0, 0.5, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0]
        );
    }

    #[test]
    fn mono_and_identity_paths() {
        let mono = Remix::new(Layout::Mono, Layout::Stereo).unwrap();
        assert_eq!(frame(&mono, &[0.5]), [0.5, 0.5]);
        let down = Remix::new(Layout::Stereo, Layout::Mono).unwrap();
        assert_eq!(frame(&down, &[1.0, 0.5]), [0.75]);
        let identity = Remix::new(Layout::Surround51, Layout::Surround51).unwrap();
        assert_eq!(
            frame(&identity, &[1.0, 2.0, 3.0, 4.0, 5.0, 6.0]),
            [1.0, 2.0, 3.0, 4.0, 5.0, 6.0]
        );
    }

    #[test]
    fn unsupported_pairs_are_rejected() {
        assert!(Remix::new(Layout::Surround51, Layout::Surround71).is_err());
        assert!(Remix::new(Layout::Surround71, Layout::Surround51).is_err());
    }

    #[test]
    fn from_mask_passthrough_51_and_71_is_identity() {
        for (mask, ch) in [(0x3f_u64, 6), (0x60f_u64, 6), (0x63f_u64, 8)] {
            let r = Remix::from_mask(mask, ch, true).unwrap();
            let input: Vec<f32> = (1..=ch).map(|i| i as f32 * 0.1).collect();
            let output = frame(&r, &input);
            assert_eq!(output, input, "mask 0x{mask:x} -> {ch}ch");
        }
    }

    #[test]
    fn from_mask_normalized_downmix_never_clips_including_height_channels() {
        // 5.1, 7.1, and 7.1.4 (0x63f | TFL 0x1000 | TFR 0x4000 | TBL 0x8000 | TBR 0x20000).
        for mask in [0x3f_u64, 0x63f, 0x2d63f] {
            let n = mask.count_ones() as usize;
            let r = Remix::from_mask(mask, 2, true).unwrap();
            let full_scale = vec![1.0f32; n];
            let out = frame(&r, &full_scale);
            assert!(
                out[0] <= 1.0 + 1e-6 && out[1] <= 1.0 + 1e-6,
                "mask 0x{mask:x} clipped: {out:?}"
            );
            assert!(
                out[0] > 0.9 && out[1] > 0.9,
                "mask 0x{mask:x} too quiet: {out:?}"
            );
        }
    }

    #[test]
    fn from_mask_mono_is_unified_at_minus_3db() {
        let r = Remix::from_mask(0x4, 2, true).unwrap();
        let out = frame(&r, &[1.0]);
        assert!((out[0] - SQRT_HALF).abs() < 1e-6);
        assert!((out[1] - SQRT_HALF).abs() < 1e-6);
        let r_fl = Remix::from_mask(0x1, 2, true).unwrap();
        let out_fl = frame(&r_fl, &[1.0]);
        assert!((out_fl[0] - SQRT_HALF).abs() < 1e-6);
        assert!((out_fl[1] - SQRT_HALF).abs() < 1e-6);
    }
}
