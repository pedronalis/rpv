//! Anime or film: a cheap look at a keyframe's luma that tells drawn animation from live action.
//!
//! Two measures, both on the luma shrunk to about 540 rows (the box average also takes the
//! grain and most of the compression noise out):
//! - `line`: the share of samples that are a thin line, one that differs by at least
//!   [`LINE_STEP`] from a flat background on both sides at two to four samples away. Inked
//!   outlines make plenty of them; photographed edges are blurred by optics and sit on texture.
//! - `mid`: the share of samples whose local gradient is a small but real one (2 to 24 levels).
//!   Texture and film grain live there; drawn colour areas are flat or jump straight to an edge.
//!
//! A frame looks drawn when it has lines and little texture. A file is anime when at least two
//! thirds of its measurable frames do, film when it has little line art and a lot of texture,
//! and unknown otherwise: the network trained on anime damages live action, so doubt means
//! no network. Calibration: `docs/solutions/restauro2-anime-ou-filme.md`.

/// What the content of a file is, as far as the scan could tell.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Content {
    Anime,
    Film,
    #[default]
    Unknown,
}

/// The measures of one keyframe.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Frame {
    /// Share of thin-line samples (both directions).
    pub line: f64,
    /// Share of samples with a gradient between 2 and 24 levels, among the lit ones.
    pub mid: f64,
}

/// A line must stand this many levels (eight-bit luma) off the flat area around it.
pub const LINE_STEP: f64 = 20.0;
/// Samples darker than this (or next to one) are letterbox or night, not content.
const LIT: f64 = 24.0;
/// A frame with fewer lit samples than this says nothing.
const MIN_LIT: usize = 4000;
/// A frame looks drawn: at least this much line art ...
pub const FRAME_LINE_MIN: f64 = 2e-4;
/// ... and at most this much texture.
pub const FRAME_MID_MAX: f64 = 0.35;
/// A file is film: at most this much line art in the median frame ...
pub const FILM_LINE_MAX: f64 = 1.5e-4;
/// ... and at least this much texture in the median frame.
pub const FILM_MID_MIN: f64 = 0.42;
/// Frames that must be measurable for a verdict.
pub const MIN_FRAMES: usize = 2;
/// Anime, the verdict that turns a network on, needs one more: a 2160p file gives the scan only
/// two keyframes, and two drawn-looking frames are within reach of live action.
pub const ANIME_MIN_FRAMES: usize = 3;

fn round_div(a: usize, b: usize) -> usize {
    (2 * a + b) / (2 * b)
}

/// The luma shrunk by a whole factor to about 540 rows; `scale` brings it to eight-bit codes.
fn shrink(luma: &[f64], width: usize, height: usize, scale: f64) -> (Vec<f32>, usize, usize) {
    let f = 2 * round_div(height, 1080).max(1);
    let (w, h) = (width / f, height / f);
    let norm = (scale * (f * f) as f64) as f32;
    let mut out = vec![0f32; w * h];
    for y in 0..h {
        let dst = &mut out[y * w..(y + 1) * w];
        for dy in 0..f {
            let row = &luma[(y * f + dy) * width..][..w * f];
            for (x, d) in dst.iter_mut().enumerate() {
                *d += row[x * f..(x + 1) * f].iter().sum::<f64>() as f32;
            }
        }
        for d in dst.iter_mut() {
            *d /= norm;
        }
    }
    (out, w, h)
}

/// Samples whose 3x3 neighbourhood is all lit.
fn lit_mask(a: &[f32], w: usize, h: usize) -> Vec<bool> {
    let lit = LIT as f32;
    let mut cols = vec![true; w * h];
    for y in 0..h {
        for x in 0..w {
            let mut ok = true;
            for dy in y.saturating_sub(1)..(y + 2).min(h) {
                ok &= a[dy * w + x] >= lit;
            }
            cols[y * w + x] = ok;
        }
    }
    let mut mask = vec![false; w * h];
    for y in 0..h {
        for x in 0..w {
            mask[y * w + x] = (x.saturating_sub(1)..(x + 2).min(w)).all(|i| cols[y * w + i]);
        }
    }
    mask
}

/// Thin-line samples and examined samples along rows of `a` (`w` wide, `h` rows, `step` apart
/// in memory between samples of a row, `stride` between rows).
fn line_counts(a: &[f32], n: usize, lines: usize, step: usize, stride: usize) -> (usize, usize) {
    let (mut found, mut total) = (0, 0);
    let t = LINE_STEP as f32;
    if n < 13 {
        return (0, 0);
    }
    for l in 0..lines {
        let at = |i: usize| a[l * stride + i * step];
        for i in 6..n - 6 {
            total += 1;
            let c = at(i);
            let (lo, hi) = [2, 3, 4]
                .map(|d| at(i - d))
                .iter()
                .fold((f32::MAX, f32::MIN), |(lo, hi), &v| (lo.min(v), hi.max(v)));
            let (rlo, rhi) = [2, 3, 4]
                .map(|d| at(i + d))
                .iter()
                .fold((f32::MAX, f32::MIN), |(lo, hi), &v| (lo.min(v), hi.max(v)));
            if hi - lo > 4.0 || rhi - rlo > 4.0 || lo < LIT as f32 {
                continue;
            }
            let lm = [2, 3, 4].map(|d| at(i - d)).iter().sum::<f32>() / 3.0;
            let rm = [2, 3, 4].map(|d| at(i + d)).iter().sum::<f32>() / 3.0;
            if (lm - rm).abs() > 8.0 {
                continue;
            }
            if c < lm.min(rm) - t || c > lm.max(rm) + t {
                found += 1;
            }
        }
    }
    (found, total)
}

/// Measures one keyframe. `luma` is row-major, `scale` divides it to eight-bit codes. `None`
/// when the frame is too small or has too few lit samples to judge.
pub fn measure(luma: &[f64], width: usize, height: usize, scale: f64) -> Option<Frame> {
    if width < 64 || height < 64 || width > 8192 || height > 8192 || luma.len() != width * height {
        return None;
    }
    let (a, w, h) = shrink(luma, width, height, scale);
    if w < 16 || h < 16 {
        return None;
    }
    let mask = lit_mask(&a, w, h);
    let (mut lit, mut mid) = (0usize, 0usize);
    for y in 0..h - 1 {
        for x in 0..w - 1 {
            if !mask[y * w + x] {
                continue;
            }
            lit += 1;
            let c = a[y * w + x];
            let g = (a[y * w + x + 1] - c)
                .abs()
                .max((a[(y + 1) * w + x] - c).abs());
            if g > 2.0 && g < 24.0 {
                mid += 1;
            }
        }
    }
    if lit < MIN_LIT {
        return None;
    }
    let (f1, t1) = line_counts(&a, w, h, 1, w);
    let (f2, t2) = line_counts(&a, h, w, w, 1);
    Some(Frame {
        line: (f1 + f2) as f64 / (t1 + t2).max(1) as f64,
        mid: mid as f64 / lit as f64,
    })
}

/// Whether one frame looks drawn.
pub fn looks_drawn(f: &Frame) -> bool {
    f.line >= FRAME_LINE_MIN && f.mid <= FRAME_MID_MAX
}

fn median(mut v: Vec<f64>) -> f64 {
    v.sort_by(f64::total_cmp);
    let n = v.len();
    (v[(n - 1) / 2] + v[n / 2]) / 2.0
}

/// The verdict of a file from its measurable keyframes.
pub fn classify(frames: &[Frame]) -> Content {
    let n = frames.len();
    if n < MIN_FRAMES {
        return Content::Unknown;
    }
    let drawn = frames.iter().filter(|f| looks_drawn(f)).count();
    if n >= ANIME_MIN_FRAMES && drawn * 3 >= n * 2 {
        return Content::Anime;
    }
    let line = median(frames.iter().map(|f| f.line).collect());
    let mid = median(frames.iter().map(|f| f.mid).collect());
    if drawn == 0 && line <= FILM_LINE_MAX && mid >= FILM_MID_MIN {
        return Content::Film;
    }
    Content::Unknown
}

#[cfg(test)]
#[path = "content_tests.rs"]
mod tests;
