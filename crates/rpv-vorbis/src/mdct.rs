//! Vorbis overlap window. The inverse MDCT itself lives in `rpv-dsp`; this module only keeps
//! the codec-specific window shape.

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

    #[test]
    fn window_rises_from_near_zero_to_one() {
        let values = window(64);
        assert!(values[0] < 1e-3);
        assert!(values[63] > 0.999);
        assert!(values.windows(2).all(|pair| pair[1] >= pair[0]));
    }
}
