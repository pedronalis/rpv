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

/// A fixed remix matrix from one layout to another.
pub struct Remix {
    from: Layout,
    to: Layout,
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
        Ok(Self { from, to, matrix })
    }

    /// Source layout.
    pub fn from(&self) -> Layout {
        self.from
    }

    /// Destination layout.
    pub fn to(&self) -> Layout {
        self.to
    }

    /// Row-major matrix, `to.channels() * from.channels()` coefficients.
    pub fn matrix(&self) -> &[f32] {
        &self.matrix
    }

    /// Matrix entry, or `None` when either channel index is out of range.
    pub fn coefficient(&self, to_channel: usize, from_channel: usize) -> Option<f32> {
        if to_channel >= self.to.channels() || from_channel >= self.from.channels() {
            return None;
        }
        Some(self.matrix[to_channel * self.from.channels() + from_channel])
    }

    /// Remixes interleaved frames and appends them to `output`; returns the frame count.
    ///
    /// The input length must be a multiple of the source channel count.
    pub fn process(&self, input: &[f32], output: &mut Vec<f32>) -> Result<usize> {
        let from = self.from.channels();
        let to = self.to.channels();
        if !input.len().is_multiple_of(from) {
            return Err(Error::Invalid(format!(
                "remix input has {} samples, not a multiple of {from} channels",
                input.len()
            )));
        }
        let frames = input.len() / from;
        output.reserve(frames * to);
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
        Ok(frames)
    }
}

fn set(matrix: &mut [f32], input_channels: usize, output: usize, input: usize, value: f32) {
    matrix[output * input_channels + input] = value;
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
}
