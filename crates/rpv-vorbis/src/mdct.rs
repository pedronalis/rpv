//! Inverse MDCT for Vorbis block sizes.
//!
//! The transform is evaluated with a zero-padded complex FFT: the `N/2` spectral inputs are
//! embedded in length `2N`, and each of the `N` output samples reads one bin and applies the
//! phase of the inverse MDCT kernel. That keeps the transform `O(N log N)` and easy to verify
//! against the direct formula.

struct Fft {
    len: usize,
    cos: Vec<f32>,
    sin: Vec<f32>,
    reverse: Vec<usize>,
}

impl Fft {
    fn new(len: usize) -> Self {
        let bits = len.trailing_zeros() as usize;
        let mut reverse = vec![0usize; len];
        for (index, slot) in reverse.iter_mut().enumerate() {
            *slot = index.reverse_bits() >> (usize::BITS as usize - bits);
        }
        let mut cos = vec![0.0f32; len / 2];
        let mut sin = vec![0.0f32; len / 2];
        for (index, (cosine, sine)) in cos.iter_mut().zip(sin.iter_mut()).enumerate() {
            let angle = -2.0 * std::f64::consts::PI * index as f64 / len as f64;
            *cosine = angle.cos() as f32;
            *sine = angle.sin() as f32;
        }
        Self {
            len,
            cos,
            sin,
            reverse,
        }
    }

    fn transform(&self, re: &mut [f32], im: &mut [f32]) {
        let len = self.len;
        for index in 0..len {
            let target = self.reverse[index];
            if index < target {
                re.swap(index, target);
                im.swap(index, target);
            }
        }
        let mut size = 2usize;
        while size <= len {
            let half = size / 2;
            let step = len / size;
            for start in (0..len).step_by(size) {
                for offset in 0..half {
                    let twiddle = offset * step;
                    let (cosine, sine) = (self.cos[twiddle], self.sin[twiddle]);
                    let even = start + offset;
                    let odd = even + half;
                    let odd_re = re[odd] * cosine - im[odd] * sine;
                    let odd_im = re[odd] * sine + im[odd] * cosine;
                    let even_re = re[even];
                    let even_im = im[even];
                    re[even] = even_re + odd_re;
                    im[even] = even_im + odd_im;
                    re[odd] = even_re - odd_re;
                    im[odd] = even_im - odd_im;
                }
            }
            size <<= 1;
        }
    }
}

pub struct Transform {
    /// Vorbis block size in samples.
    block: usize,
    fft: Fft,
    bins: Vec<usize>,
    phase_cos: Vec<f32>,
    phase_sin: Vec<f32>,
}

impl Transform {
    pub fn new(block: usize) -> Self {
        let half = block / 2;
        let len = 2 * block;
        let mut bins = Vec::with_capacity(block);
        let mut phase_cos = vec![0.0f32; block];
        let mut phase_sin = vec![0.0f32; block];
        for sample in 0..block {
            let q = 2 * sample + 1 + half;
            bins.push((len - (q % len)) % len);
            let angle = std::f64::consts::PI * q as f64 / (2.0 * block as f64);
            phase_cos[sample] = angle.cos() as f32;
            phase_sin[sample] = angle.sin() as f32;
        }
        Self {
            block,
            fft: Fft::new(len),
            bins,
            phase_cos,
            phase_sin,
        }
    }

    /// Inverse MDCT of one channel: `input` is `N/2` spectral coefficients and `output` is `N`
    /// time-domain samples.
    pub fn imdct(&self, input: &[f32], output: &mut [f32]) {
        let half = self.block / 2;
        let len = 2 * self.block;
        let mut re = vec![0.0f32; len];
        let mut im = vec![0.0f32; len];
        re[..half].copy_from_slice(&input[..half]);
        self.fft.transform(&mut re, &mut im);
        for (sample, slot) in output.iter_mut().enumerate() {
            let bin = self.bins[sample];
            let cosine = self.phase_cos[sample];
            let sine = self.phase_sin[sample];
            *slot = cosine * re[bin] - sine * im[bin];
        }
    }
}

/// Vorbis rising window of `size` samples, where `size` is half a block size.
pub fn window(size: usize) -> Vec<f32> {
    let mut values = Vec::with_capacity(size);
    for index in 0..size {
        let argument = std::f64::consts::PI * (index as f64 + 0.5) / (2.0 * size as f64);
        let value = (std::f64::consts::FRAC_PI_2 * argument.sin().powi(2)).sin();
        values.push(value as f32);
    }
    values
}

#[cfg(test)]
mod tests {
    use super::*;

    fn direct_imdct(input: &[f32], n: usize) -> Vec<f32> {
        (0..n)
            .map(|sample| {
                input
                    .iter()
                    .enumerate()
                    .map(|(k, value)| {
                        let angle = std::f64::consts::PI / (2.0 * n as f64)
                            * (2.0 * sample as f64 + 1.0 + n as f64 / 2.0)
                            * (2.0 * k as f64 + 1.0);
                        *value as f64 * angle.cos()
                    })
                    .sum::<f64>() as f32
            })
            .collect()
    }

    #[test]
    fn imdct_matches_direct_formula() {
        for n in [8usize, 16, 64] {
            let input: Vec<f32> = (0..n / 2)
                .map(|i| ((i as f32 + 1.0) * 0.21).cos())
                .collect();
            let reference = direct_imdct(&input, n);
            let transform = Transform::new(n);
            let mut output = vec![0.0f32; n];
            transform.imdct(&input, &mut output);
            for (index, (ours, expected)) in output.iter().zip(&reference).enumerate() {
                assert!(
                    (ours - expected).abs() < 2e-4,
                    "n={n} sample={index} ours={ours} expected={expected}"
                );
            }
        }
    }
}
