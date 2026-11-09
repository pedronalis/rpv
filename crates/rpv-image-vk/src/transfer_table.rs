//! Static high/low Hermite coefficients for the approved PQ reference.
use rpv_image::color::pq_decode;
pub(crate) const INTERVALS: usize = 8192;
pub(crate) const BYTES: usize = 2 * INTERVALS * 8 * 4;
fn slope(v: f64) -> f64 {
    if v <= 0.0 {
        return 0.0;
    }
    let m2 = 32.0 / 2523.0;
    let m1 = 16384.0 / 2610.0;
    let q = v.powf(m2);
    let numerator = (q - 3424.0 / 4096.0).max(0.0);
    if numerator == 0.0 {
        return 0.0;
    }
    let denominator = 2413.0 / 128.0 - 2392.0 / 128.0 * q;
    10000.0
        * m1
        * (numerator / denominator).powf(m1 - 1.0)
        * (2413.0 / 128.0 - 2392.0 / 128.0 * 3424.0 / 4096.0)
        * m2
        * q
        / v
        / (denominator * denominator)
}
pub(crate) fn pq_table() -> &'static [u32] {
    static TABLE: std::sync::OnceLock<Vec<u32>> = std::sync::OnceLock::new();
    TABLE.get_or_init(build_table)
}
fn build_table() -> Vec<u32> {
    let mut words = Vec::with_capacity(BYTES / 4);
    // A second, dense dark region removes the analytic/transcendental fallback.
    for range in [1.0, 0.01] {
        let step = range / INTERVALS as f64;
        for i in 0..INTERVALS {
            let x = i as f64 * step;
            let a = pq_decode(x);
            let b = pq_decode(x + step);
            let da = slope(x) * step;
            let db = slope(x + step) * step;
            for coefficient in [
                a,
                da,
                3.0 * (b - a) - 2.0 * da - db,
                2.0 * (a - b) + da + db,
            ] {
                let hi = coefficient as f32;
                words.extend([
                    hi.to_bits(),
                    ((coefficient - f64::from(hi)) as f32).to_bits(),
                ]);
            }
        }
    }
    words
}
fn power_index(code: u16) -> Option<usize> {
    match code {
        1 | 6 | 14 | 15 => Some(0),
        4 => Some(1),
        5 => Some(2),
        13 => Some(3),
        _ => None,
    }
}
pub(crate) fn power_table(code: u16) -> Option<&'static [u32]> {
    static TABLES: [std::sync::OnceLock<Vec<u32>>; 4] = [const { std::sync::OnceLock::new() }; 4];
    let index = power_index(code)?;
    Some(TABLES[index].get_or_init(|| {
        let power = [1.0 / 0.45, 2.2, 2.8, 2.4][index];
        let step = 1.0 / INTERVALS as f64;
        let mut words = Vec::with_capacity(INTERVALS * 8);
        for i in 0..INTERVALS {
            let x = i as f64 * step;
            let a = x.powf(power);
            let b = (x + step).powf(power);
            let da = power * x.powf(power - 1.0) * step;
            let db = power * (x + step).powf(power - 1.0) * step;
            for coefficient in [
                a,
                da,
                3.0 * (b - a) - 2.0 * da - db,
                2.0 * (a - b) + da + db,
            ] {
                let hi = coefficient as f32;
                words.extend([
                    hi.to_bits(),
                    ((coefficient - f64::from(hi)) as f32).to_bits(),
                ]);
            }
        }
        words
    }))
}
pub(crate) fn power_bytes(code: u16) -> usize {
    if power_index(code).is_some() {
        INTERVALS * 8 * 4
    } else {
        0
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    fn samples() -> Vec<(usize, f64, f64)> {
        let mut values = vec![];
        for (region, range) in [1.0, 0.01].into_iter().enumerate() {
            for i in 0..INTERVALS {
                for fraction in [0.0, 0.125, 0.375, 0.625, 0.875, 1.0] {
                    let v = (i as f64 + fraction) * range / INTERVALS as f64;
                    if region == 0 && v < 0.01 {
                        continue;
                    }
                    values.push((region * INTERVALS + i, fraction, v));
                }
            }
        }
        values
    }
    #[test]
    fn source_power_tables_retain_compensated_interpolation_precision() {
        for (code, power) in [(1, 1.0 / 0.45), (4, 2.2), (5, 2.8), (13, 2.4)] {
            let words = power_table(code).unwrap();
            assert_eq!(words.len() * 4, power_bytes(code));
            for i in 0..INTERVALS {
                for t in [0.0, 0.125, 0.375, 0.625, 0.875, 1.0] {
                    let hi: [f32; 4] =
                        std::array::from_fn(|k| f32::from_bits(words[8 * i + 2 * k]));
                    let lo: [f32; 4] =
                        std::array::from_fn(|k| f32::from_bits(words[8 * i + 2 * k + 1]));
                    let tail = lo[1] + t as f32 * (hi[2] + t as f32 * hi[3]);
                    let actual = f64::from(hi[0])
                        + f64::from(lo[0])
                        + t * (f64::from(hi[1]) + f64::from(tail));
                    let x = (i as f64 + t) / INTERVALS as f64;
                    let expected = x.powf(power);
                    assert!(
                        (actual - expected).abs() <= 1e-10,
                        "code{code} x{x}: {actual} vs {expected}"
                    );
                }
            }
        }
        for code in [6, 14, 15] {
            assert_eq!(power_table(code), power_table(1));
        }
        for code in [0, 2, 8, 16, 18, u16::MAX] {
            assert_eq!(power_table(code), None);
            assert_eq!(power_bytes(code), 0);
        }
    }
    #[test]
    fn curvature_tail_needs_only_one_float_while_the_slope_keeps_two() {
        let words = pq_table();
        for (i, fraction, v) in samples() {
            let hi: [f32; 4] = std::array::from_fn(|k| f32::from_bits(words[8 * i + 2 * k]));
            let lo: [f32; 4] = std::array::from_fn(|k| f32::from_bits(words[8 * i + 2 * k + 1]));
            let t = fraction as f32;
            let tail = lo[1] + t * (hi[2] + t * hi[3]);
            let actual = f64::from(hi[0])
                + f64::from(lo[0])
                + fraction * (f64::from(hi[1]) + f64::from(tail));
            let expected = pq_decode(v);
            let error = (actual - expected).abs() / expected.abs().max(1.0);
            assert!(error <= 1e-10, "PQ tail v={v}, error={error}");
        }
    }
    #[test]
    fn final_scalar_lookup_is_bounded_with_or_without_contraction() {
        let words = pq_table();
        for range in [1.0, 0.01] {
            for i in 0..=262144u32 {
                let v = (range * f64::from(i) / 262144.0) as f32;
                let dark = v < 0.01;
                let x = v * (INTERVALS as f32 * if dark { 100.0 } else { 1.0 });
                let index = (x.floor() as usize).min(INTERVALS - 1);
                let t = x - index as f32;
                let c: [f32; 4] = std::array::from_fn(|k| {
                    f32::from_bits(words[8 * (index + if dark { INTERVALS } else { 0 }) + 2 * k])
                });
                let plain = c[0] + t * (c[1] + t * (c[2] + t * c[3]));
                let fused = t.mul_add(t.mul_add(t.mul_add(c[3], c[2]), c[1]), c[0]);
                let expected = pq_decode(f64::from(v));
                for actual in [plain, fused] {
                    let error = (f64::from(actual) - expected).abs();
                    let limit = if expected.abs() > 0.01 {
                        expected.abs() * 1e-6
                    } else {
                        1e-8
                    };
                    assert!(
                        error <= limit,
                        "final scalar PQ v={v}: {actual} vs {expected}, error={error}"
                    );
                }
            }
        }
    }
    #[test]
    fn hermite_table_keeps_precision_through_the_hdr_range() {
        let words = pq_table();
        assert_eq!(words.len() * 4, BYTES);
        let mut maximum = 0.0f64;
        for (i, fraction, v) in samples() {
            let c: [f64; 4] = std::array::from_fn(|k| {
                f64::from(f32::from_bits(words[8 * i + 2 * k]))
                    + f64::from(f32::from_bits(words[8 * i + 2 * k + 1]))
            });
            let actual = c[0] + fraction * (c[1] + fraction * (c[2] + fraction * c[3]));
            let expected = pq_decode(v);
            let error = (actual - expected).abs() / expected.abs().max(1.0);
            maximum = maximum.max(error);
            assert!(
                error <= 1e-10,
                "PQ lookup v={v}: {actual} vs{expected}, error{error}"
            );
        }
        assert!(maximum > 0.0);
    }
}
