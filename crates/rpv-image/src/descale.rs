//! Undo a studio upscale ("descale") on the luma plane: per-file detection of
//! the native height, the exact and the truncated (real-time) inverse, the
//! re-enlargement, and the plane that says where the source must stay.
//!
//! Planes follow `restore::clean`: one plane of `f64` in native 8/10-bit code
//! units, row-major, `width × height`. Only the luma plane is descaled; chroma
//! is never touched here.
//!
//! The upscale model is `matrix()` of the research prototype
//! (`target/imagem-pesquisa/getnative_borda.py`), ported verbatim: output row
//! `i` samples the native picture at `x = (i + 0.5)·h/H − 0.5`, taps
//! `floor(x) − s + 1 ..= floor(x) + s`, weights normalised to sum 1 *before*
//! the edge reflection `j → |j|`, `j ≥ h → 2h − 2 − j`; duplicate indices add.
use crate::{Error, Result};
use std::ops::RangeInclusive;

/// Rows excluded from every error measure at the top and the bottom.
pub const BORDER: usize = 12;
/// Keep one column in this many for detection.
pub const COLUMN_STEP: usize = 16;
/// Frames kept for detection (the ones with the most line art).
pub const FRAMES: usize = 40;
/// Native heights searched by `detect`.
pub const HEIGHTS: RangeInclusive<u32> = 540..=1000;
/// Half width of the truncated inverse: 12 taps each side, 24 in all.
pub const INVERSE_HALF_TAPS: usize = 12;
/// Source height the detection floors were measured at.
pub const SOURCE_HEIGHT: u32 = 1080;
/// A frame drops at `h` when its drop is at least this.
pub const FRAME_DROP: f64 = 1.5;
/// The file's drop must exceed the height floor by this factor. The plan's
/// starting value was 1.35 with 13 random frames and a 25% share; with 40
/// keyframes chosen by line art and a 12.5% share (`needed`) the harmonic dip
/// of film at 945 rises to 1.49 while the weakest positive sits at 1.77
/// (acceptance set, 17/11): refitted to 1.65.
pub const EXCESS: f64 = 1.65;
/// Credits threshold of vs-jetpack's `based_diff_mask`, applied to the
/// difference amplified ×16 (`x mask_max / 2 4 pow * thr < 0 1 ?`): in plain
/// units the difference must reach `0.216 / 16 = 0.0135` of the nominal range.
pub const CREDIT_THRESHOLD: f64 = 0.216;
/// Dilation radius of the credits mask, in source pixels (ellipse).
pub const CREDIT_EXPAND: usize = 4;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Kernel {
    Bilinear,
    /// Bicubic with b = 0, c = 0.5 (Catmull-Rom).
    Bicubic,
}
impl Kernel {
    pub const ALL: [Kernel; 2] = [Kernel::Bilinear, Kernel::Bicubic];
    pub fn name(self) -> &'static str {
        match self {
            Kernel::Bilinear => "bilinear",
            Kernel::Bicubic => "bicubic",
        }
    }
    pub fn parse(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|k| k.name() == name)
    }
    fn support(self) -> usize {
        match self {
            Kernel::Bilinear => 1,
            Kernel::Bicubic => 2,
        }
    }
    fn weight(self, x: f64) -> f64 {
        let x = x.abs();
        match self {
            Kernel::Bilinear => (1.0 - x).max(0.0),
            Kernel::Bicubic => {
                let (b, c) = (0.0, 0.5);
                if x < 1.0 {
                    ((12.0 - 9.0 * b - 6.0 * c) * x * x * x
                        + (-18.0 + 12.0 * b + 6.0 * c) * x * x
                        + (6.0 - 2.0 * b))
                        / 6.0
                } else if x < 2.0 {
                    ((-b - 6.0 * c) * x * x * x
                        + (6.0 * b + 30.0 * c) * x * x
                        + (-12.0 * b - 48.0 * c) * x
                        + (8.0 * b + 24.0 * c))
                        / 6.0
                } else {
                    0.0
                }
            }
        }
    }
}

/// A native size and the kernel the studio enlarged it with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Native {
    pub height: u32,
    pub kernel: Kernel,
}

/// Sparse upscale operator `A` (`target × native`), fixed `taps` per row.
#[derive(Clone, Debug)]
pub struct Matrix {
    pub native: usize,
    pub target: usize,
    /// Extent of the native picture actually enlarged (`native` unless the
    /// native size is fractional; then it is centred in `native`).
    pub span: f64,
    pub kernel: Kernel,
    pub taps: usize,
    pub index: Vec<usize>,
    pub weight: Vec<f64>,
}

/// `matrix(h, H, kernel)` of the prototype, verbatim.
pub fn matrix(native: usize, target: usize, kernel: Kernel) -> Result<Matrix> {
    matrix_span(native, target, native as f64, kernel)
}

/// `matrix()` generalised to a fractional native extent `span ≤ native`,
/// centred: `x = (i + 0.5)·span/target + (native − span)/2 − 0.5`.
/// With `span == native` this is exactly `matrix()`.
pub fn matrix_span(native: usize, target: usize, span: f64, kernel: Kernel) -> Result<Matrix> {
    if native < 4 || target < 4 || native > 8192 || target > 8192 {
        return Err(Error::Invalid("descale size"));
    }
    if !(span.is_finite() && span > native as f64 - 2.0 && span <= native as f64) {
        return Err(Error::Invalid("descale span"));
    }
    let s = kernel.support();
    let taps = 2 * s;
    let offset = (native as f64 - span) / 2.0;
    let h = native as i64;
    let mut index = Vec::with_capacity(target * taps);
    let mut weight = Vec::with_capacity(target * taps);
    for i in 0..target {
        let x = (i as f64 + 0.5) * span / target as f64 + offset - 0.5;
        let j0 = x.floor() as i64;
        let start = weight.len();
        let mut sum = 0.0;
        for t in 0..taps as i64 {
            let j = j0 - s as i64 + 1 + t;
            let w = kernel.weight(x - j as f64);
            sum += w;
            weight.push(w);
            let mut j = j.abs();
            if j >= h {
                j = 2 * h - 2 - j;
            }
            index.push(j.clamp(0, h - 1) as usize);
        }
        for w in &mut weight[start..] {
            *w /= sum;
        }
    }
    Ok(Matrix {
        native,
        target,
        span,
        kernel,
        taps,
        index,
        weight,
    })
}

impl Matrix {
    fn row(&self, r: usize) -> impl Iterator<Item = (usize, f64)> + '_ {
        let a = r * self.taps;
        self.index[a..a + self.taps]
            .iter()
            .copied()
            .zip(self.weight[a..a + self.taps].iter().copied())
    }
    /// `A·X` for `X` of `native × cols` (row-major); returns `target × cols`.
    pub fn apply(&self, x: &[f64], cols: usize) -> Vec<f64> {
        let mut out = vec![0.0; self.target * cols];
        for (r, dst) in out.chunks_exact_mut(cols).enumerate() {
            for (j, w) in self.row(r) {
                axpy(dst, w, &x[j * cols..(j + 1) * cols]);
            }
        }
        out
    }
    /// `Aᵀ·Y` for `Y` of `target × cols`; returns `native × cols`.
    fn apply_transposed(&self, y: &[f64], cols: usize, out: &mut [f64]) {
        out.fill(0.0);
        for r in 0..self.target {
            let src = &y[r * cols..(r + 1) * cols];
            for (j, w) in self.row(r) {
                axpy(&mut out[j * cols..(j + 1) * cols], w, src);
            }
        }
    }
}

#[inline]
fn axpy(dst: &mut [f64], w: f64, src: &[f64]) {
    for (d, s) in dst.iter_mut().zip(src) {
        *d += w * s;
    }
}

/// Banded Cholesky factor of `AᵀA + eps·I`; `l[i·(bw+1) + k] = L(i, i−k)`.
struct Normal {
    n: usize,
    bw: usize,
    l: Vec<f64>,
    inv: Vec<f64>,
}
impl Normal {
    #[allow(clippy::neg_cmp_op_on_partial_ord)] // a NaN pivot must fail too
    fn new(a: &Matrix, eps: f64) -> Result<Self> {
        let n = a.native;
        let mut bw = 0;
        for r in 0..a.target {
            for (p, _) in a.row(r) {
                for (q, _) in a.row(r) {
                    bw = bw.max(p.abs_diff(q));
                }
            }
        }
        let w = bw + 1;
        let mut m = vec![0.0; n * w];
        for r in 0..a.target {
            for (p, wp) in a.row(r) {
                for (q, wq) in a.row(r) {
                    if p >= q {
                        m[p * w + (p - q)] += wp * wq;
                    }
                }
            }
        }
        for i in 0..n {
            m[i * w] += eps;
        }
        let mut l = vec![0.0; n * w];
        for i in 0..n {
            for j in i.saturating_sub(bw)..=i {
                let mut s = m[i * w + (i - j)];
                for p in i.saturating_sub(bw).max(j.saturating_sub(bw))..j {
                    s -= l[i * w + (i - p)] * l[j * w + (j - p)];
                }
                if i == j {
                    if !(s > 0.0) {
                        return Err(Error::Invalid("descale normal matrix"));
                    }
                    l[i * w] = s.sqrt();
                } else {
                    l[i * w + (i - j)] = s / l[j * w];
                }
            }
        }
        let inv = (0..n).map(|i| 1.0 / l[i * w]).collect();
        Ok(Self { n, bw, l, inv })
    }
    /// Solves `(AᵀA + eps·I)·X = B` in place; `B` is `n × cols` row-major.
    fn solve(&self, b: &mut [f64], cols: usize) {
        let w = self.bw + 1;
        for i in 0..self.n {
            let (done, rest) = b.split_at_mut(i * cols);
            let row = &mut rest[..cols];
            for p in i.saturating_sub(self.bw)..i {
                axpy(
                    row,
                    -self.l[i * w + (i - p)],
                    &done[p * cols..(p + 1) * cols],
                );
            }
            let s = self.inv[i];
            row.iter_mut().for_each(|v| *v *= s);
        }
        for i in (0..self.n).rev() {
            let (head, tail) = b.split_at_mut((i + 1) * cols);
            let row = &mut head[i * cols..];
            for q in i + 1..(i + 1 + self.bw).min(self.n) {
                let o = (q - i - 1) * cols;
                axpy(row, -self.l[q * w + (q - i)], &tail[o..o + cols]);
            }
            let s = self.inv[i];
            row.iter_mut().for_each(|v| *v *= s);
        }
    }
}

/// Exact vertical descale of `y` (`target × cols`) with eps `1e-9` (detection).
fn exact_columns(a: &Matrix, normal: &Normal, y: &[f64], cols: usize) -> Vec<f64> {
    let mut x = vec![0.0; a.native * cols];
    a.apply_transposed(y, cols, &mut x);
    normal.solve(&mut x, cols);
    x
}

/// Exact descale along one axis: `solve(AᵀA + 1e-12·I, AᵀY)` for `Y` of
/// `target × cols` (row-major); returns `native × cols`.
pub fn solve(a: &Matrix, y: &[f64], cols: usize) -> Result<Vec<f64>> {
    if y.len() != a.target * cols {
        return Err(Error::Invalid("descale solve size"));
    }
    Ok(exact_columns(a, &Normal::new(a, 1e-12)?, y, cols))
}

/// Truncated inverse: row `i` of `(AᵀA + 1e-12·I)⁻¹Aᵀ` kept on the `2·half`
/// source rows around its centre and renormalised to sum 1 (`inverso.py`).
#[derive(Clone, Debug)]
pub struct Inverse {
    pub native: usize,
    pub target: usize,
    pub taps: usize,
    pub start: Vec<usize>,
    /// `native × taps`; taps past the picture edge are zero.
    pub weight: Vec<f64>,
}
pub fn inverse(a: &Matrix, half: usize) -> Result<Inverse> {
    if half == 0 || 2 * half > a.target {
        return Err(Error::Invalid("descale taps"));
    }
    let normal = Normal::new(a, 1e-12)?;
    let (h, t) = (a.native, a.target);
    // Aᵀ as a dense native × target block, then solved in place.
    let mut m = vec![0.0; h * t];
    for r in 0..t {
        for (j, w) in a.row(r) {
            m[j * t + r] += w;
        }
    }
    normal.solve(&mut m, t);
    let taps = 2 * half;
    let offset = (a.native as f64 - a.span) / 2.0;
    let mut start = Vec::with_capacity(h);
    let mut weight = vec![0.0; h * taps];
    for i in 0..h {
        let c = ((i as f64 + 0.5 - offset) * t as f64 / a.span - 0.5).floor() as i64;
        let lo = (c - half as i64 + 1).clamp(0, (t - taps) as i64) as usize;
        let lo_true = (c - half as i64 + 1).max(0) as usize;
        let hi_true = ((c + half as i64 + 1).max(0) as usize).min(t);
        let row = &mut weight[i * taps..(i + 1) * taps];
        let mut sum = 0.0;
        for r in lo_true..hi_true {
            if r >= lo && r < lo + taps {
                row[r - lo] = m[i * t + r];
                sum += m[i * t + r];
            }
        }
        if sum.abs() < 1e-12 {
            return Err(Error::Invalid("descale inverse row"));
        }
        row.iter_mut().for_each(|v| *v /= sum);
        start.push(lo);
    }
    Ok(Inverse {
        native: h,
        target: t,
        taps,
        start,
        weight,
    })
}
impl Inverse {
    /// `M·Y` for `Y` of `target × cols`; returns `native × cols`.
    pub fn apply(&self, y: &[f64], cols: usize) -> Vec<f64> {
        let mut out = vec![0.0; self.native * cols];
        for (i, dst) in out.chunks_exact_mut(cols).enumerate() {
            let s = self.start[i];
            for (k, &w) in self.weight[i * self.taps..(i + 1) * self.taps]
                .iter()
                .enumerate()
            {
                if w != 0.0 {
                    axpy(dst, w, &y[(s + k) * cols..(s + k + 1) * cols]);
                }
            }
        }
        out
    }
}

/// Native width for a native height: `(integer width, span)`. The span is
/// `width·native/height`; when it is fractional the integer width is the next
/// even number and the span is centred in it.
pub fn native_width(width: u32, height: u32, native_height: u32) -> (u32, f64) {
    let span = f64::from(width) * f64::from(native_height) / f64::from(height);
    if (span - span.round()).abs() < 1e-9 {
        (span.round() as u32, span.round())
    } else {
        let w = span.ceil() as u32;
        (w + (w & 1), span)
    }
}

/// A descaled luma plane (`width × height`, native code units, unclamped).
#[derive(Clone, Debug)]
pub struct Descaled {
    pub plane: Vec<f64>,
    pub width: u32,
    pub height: u32,
    /// Horizontal native extent (fractional when `width·h/H` is not whole).
    pub span: f64,
}

fn check_plane(input: &[f64], width: u32, height: u32, depth: u8) -> Result<(usize, usize)> {
    if width == 0
        || height == 0
        || width > 8192
        || height > 8192
        || (width as usize) * (height as usize) != input.len()
    {
        return Err(Error::Invalid("descale plane"));
    }
    if depth != 8 && depth != 10 {
        return Err(Error::Unsupported {
            field: "depth",
            code: depth.into(),
        });
    }
    if input.iter().any(|v| !v.is_finite()) {
        return Err(Error::Invalid("descale sample"));
    }
    Ok((width as usize, height as usize))
}

fn check_native(width: u32, height: u32, native: Native) -> Result<()> {
    if native.height < 16 || native.height >= height || width < 16 {
        return Err(Error::Invalid("descale native height"));
    }
    Ok(())
}

fn transpose(src: &[f64], rows: usize, cols: usize) -> Vec<f64> {
    let mut out = vec![0.0; src.len()];
    for r in 0..rows {
        for c in 0..cols {
            out[c * rows + r] = src[r * cols + c];
        }
    }
    out
}

/// Descale with an operator per axis: vertical pass, then horizontal.
fn descale_with(
    input: &[f64],
    width: u32,
    height: u32,
    depth: u8,
    native: Native,
    vertical: impl Fn(&Matrix, &[f64], usize) -> Result<Vec<f64>>,
) -> Result<Descaled> {
    let (w, h) = check_plane(input, width, height, depth)?;
    check_native(width, height, native)?;
    let nh = native.height as usize;
    let (nw, span) = native_width(width, height, native.height);
    let av = matrix(nh, h, native.kernel)?;
    let tall = vertical(&av, input, w)?; // nh × w
    let ah = matrix_span(nw as usize, w, span, native.kernel)?;
    let t = transpose(&tall, nh, w); // w × nh
    let wide = vertical(&ah, &t, nh)?; // nw × nh
    Ok(Descaled {
        plane: transpose(&wide, nw as usize, nh),
        width: nw,
        height: native.height,
        span,
    })
}

/// Real-time descale: truncated inverse (±12 taps) in two separable passes.
pub fn descale(
    input: &[f64],
    width: u32,
    height: u32,
    depth: u8,
    native: Native,
) -> Result<Descaled> {
    descale_with(input, width, height, depth, native, |a, y, cols| {
        Ok(inverse(a, INVERSE_HALF_TAPS)?.apply(y, cols))
    })
}

/// Reference descale: the exact least-squares solve per axis (eps 1e-12).
pub fn descale_exact(
    input: &[f64],
    width: u32,
    height: u32,
    depth: u8,
    native: Native,
) -> Result<Descaled> {
    descale_with(input, width, height, depth, native, solve)
}

/// Re-enlarges a descaled plane to `width × height` with the same kernel and
/// the same `matrix()` model (vertical pass, then horizontal).
pub fn enlarge(d: &Descaled, width: u32, height: u32, kernel: Kernel) -> Result<Vec<f64>> {
    let (nw, nh) = (d.width as usize, d.height as usize);
    if d.plane.len() != nw * nh || width as usize <= nw || height as usize <= nh {
        return Err(Error::Invalid("descale enlarge"));
    }
    let (w, h) = (width as usize, height as usize);
    let tall = matrix(nh, h, kernel)?.apply(&d.plane, nw); // h × nw
    let t = transpose(&tall, h, nw); // nw × h
    let wide = matrix_span(nw, w, d.span, kernel)?.apply(&t, h); // w × h
    Ok(transpose(&wide, w, h))
}

/// Nominal luma range of one code unit plane (limited range, as zimg floats).
fn nominal(depth: u8) -> f64 {
    219.0 * f64::from(1u32 << (depth - 8))
}

/// RemoveGrain mode 2: clamp to the 2nd smallest and 2nd largest neighbour.
fn remove_grain_2(src: &[f64], w: usize, h: usize) -> Vec<f64> {
    let mut out = src.to_vec();
    for y in 1..h.saturating_sub(1) {
        for x in 1..w - 1 {
            let mut n = [0.0; 8];
            let mut k = 0;
            for dy in [-1i64, 0, 1] {
                for dx in [-1i64, 0, 1] {
                    if dx != 0 || dy != 0 {
                        n[k] = src[(y as i64 + dy) as usize * w + (x as i64 + dx) as usize];
                        k += 1;
                    }
                }
            }
            n.sort_by(f64::total_cmp);
            out[y * w + x] = src[y * w + x].clamp(n[1], n[6]);
        }
    }
    out
}

/// Binary dilation by a disc of `radius` (separable max is not a disc, so
/// each row keeps the half-width of the disc at that offset).
fn dilate(mask: &[f64], w: usize, h: usize, radius: usize) -> Vec<f64> {
    let r = radius as i64;
    let mut out = vec![0.0; mask.len()];
    for y in 0..h as i64 {
        for x in 0..w as i64 {
            if mask[y as usize * w + x as usize] < 0.5 {
                continue;
            }
            for dy in -r..=r {
                let yy = y + dy;
                if yy < 0 || yy >= h as i64 {
                    continue;
                }
                let half = ((r * r - dy * dy) as f64).sqrt().floor() as i64;
                for xx in (x - half).max(0)..=(x + half).min(w as i64 - 1) {
                    out[yy as usize * w + xx as usize] = 1.0;
                }
            }
        }
    }
    out
}

/// Kirsch compass magnitude (max of the 8 responses, input normalised to the
/// nominal range, clamped to 0..1), then 3×3 maximum and minimum (closing):
/// vs-jetpack's `default_line_mask`, computed at source resolution.
pub fn line_mask(input: &[f64], width: u32, height: u32, depth: u8) -> Result<Vec<f64>> {
    let (w, h) = check_plane(input, width, height, depth)?;
    const K: [[f64; 9]; 8] = [
        [5., 5., 5., -3., 0., -3., -3., -3., -3.],
        [5., 5., -3., 5., 0., -3., -3., -3., -3.],
        [5., -3., -3., 5., 0., -3., 5., -3., -3.],
        [-3., -3., -3., 5., 0., -3., 5., 5., -3.],
        [-3., -3., -3., -3., 0., -3., 5., 5., 5.],
        [-3., -3., -3., -3., 0., 5., -3., 5., 5.],
        [-3., -3., 5., -3., 0., 5., -3., -3., 5.],
        [-3., 5., 5., -3., 0., 5., -3., -3., -3.],
    ];
    let scale = 1.0 / nominal(depth);
    let at = |x: i64, y: i64| {
        let x = x.clamp(0, w as i64 - 1) as usize;
        let y = y.clamp(0, h as i64 - 1) as usize;
        input[y * w + x] * scale
    };
    let mut m = vec![0.0; w * h];
    for y in 0..h as i64 {
        for x in 0..w as i64 {
            let mut p = [0.0; 9];
            for (k, v) in p.iter_mut().enumerate() {
                *v = at(x + k as i64 % 3 - 1, y + k as i64 / 3 - 1);
            }
            let best = K
                .iter()
                .map(|k| k.iter().zip(&p).map(|(a, b)| a * b).sum::<f64>())
                .fold(0.0f64, f64::max);
            m[y as usize * w + x as usize] = best.clamp(0.0, 1.0);
        }
    }
    let window = |src: &[f64], max: bool| {
        let mut out = vec![0.0; w * h];
        for y in 0..h as i64 {
            for x in 0..w as i64 {
                let mut v = if max { 0.0 } else { 1.0 };
                for dy in -1..=1 {
                    for dx in -1..=1 {
                        let s = src[(y + dy).clamp(0, h as i64 - 1) as usize * w
                            + (x + dx).clamp(0, w as i64 - 1) as usize];
                        v = if max { f64::max(v, s) } else { f64::min(v, s) };
                    }
                }
                out[y as usize * w + x as usize] = v;
            }
        }
        out
    };
    Ok(window(&window(&m, true), false))
}

/// Credits mask at source resolution: 1 where the re-enlarged descale misses
/// the source by more than compression noise (vs-jetpack `based_diff_mask`:
/// difference normalised to the nominal range, RemoveGrain mode 2 twice,
/// `16·diff ≥ 0.216`, ellipse expand 4).
pub fn credit_mask(
    input: &[f64],
    width: u32,
    height: u32,
    depth: u8,
    native: Native,
) -> Result<Vec<f64>> {
    let (w, h) = check_plane(input, width, height, depth)?;
    let d = descale(input, width, height, depth, native)?;
    let back = enlarge(&d, width, height, native.kernel)?;
    let scale = 1.0 / nominal(depth);
    let diff: Vec<f64> = input
        .iter()
        .zip(&back)
        .map(|(a, b)| (a - b).abs() * scale)
        .collect();
    let diff = remove_grain_2(&remove_grain_2(&diff, w, h), w, h);
    let mask: Vec<f64> = diff
        .iter()
        .map(|&v| {
            if v * 16.0 < CREDIT_THRESHOLD {
                0.0
            } else {
                1.0
            }
        })
        .collect();
    Ok(dilate(&mask, w, h, CREDIT_EXPAND))
}

/// Weight plane at source resolution, 0..1: 1 where the source must stay.
/// `keep = 1 − max(0, line − credit)` (vs-jetpack's merge): the descaled path
/// only replaces line art outside the credits mask.
pub fn keep_source(
    input: &[f64],
    width: u32,
    height: u32,
    depth: u8,
    native: Native,
) -> Result<Vec<f64>> {
    let line = line_mask(input, width, height, depth)?;
    let credit = credit_mask(input, width, height, depth, native)?;
    Ok(line
        .iter()
        .zip(&credit)
        .map(|(l, c)| 1.0 - (l.min(1.0) - c.clamp(0.0, 1.0)).max(0.0))
        .collect())
}

// ---------------------------------------------------------------- detection

/// One frame's luma reduced for detection: every `step`-th column, values
/// normalised to the nominal range, with its vertical-edge mask.
#[derive(Clone, Debug)]
pub struct Sample {
    rows: usize,
    cols: usize,
    values: Vec<f64>,
    /// Indices (`row·cols + col`) of the frame's top 15% vertical gradients
    /// inside the border.
    edges: Vec<u32>,
    count: f64,
    /// Share of sampled pixels inside the border whose vertical step is at
    /// least `LINE_STEP` of the nominal range: the frame's amount of line art.
    pub line_art: f64,
}
/// Vertical step that counts as line art for `Sample::line_art`.
pub const LINE_STEP: f64 = 0.05;

pub fn sample(input: &[f64], width: u32, height: u32, depth: u8, step: usize) -> Result<Sample> {
    let (w, h) = check_plane(input, width, height, depth)?;
    if step == 0 || h <= 2 * BORDER + 2 {
        return Err(Error::Invalid("descale sample size"));
    }
    let scale = 1.0 / nominal(depth);
    let cols = w.div_ceil(step);
    let mut values = Vec::with_capacity(h * cols);
    for r in 0..h {
        values.extend((0..w).step_by(step).map(|c| input[r * w + c] * scale));
    }
    // numpy `G = |diff(Y, prepend=Y[:1])|[B:-B]`, threshold `percentile(G, 85)`.
    let grad = |r: usize, c: usize| (values[r * cols + c] - values[(r - 1) * cols + c]).abs();
    let mut g: Vec<f64> = (BORDER..h - BORDER)
        .flat_map(|r| (0..cols).map(move |c| (r, c)))
        .map(|(r, c)| grad(r, c))
        .collect();
    let n = g.len();
    let line = g.iter().filter(|&&v| v >= LINE_STEP).count() as f64 / n as f64;
    g.sort_by(f64::total_cmp);
    let pos = 0.85 * (n - 1) as f64;
    let (lo, frac) = (pos.floor() as usize, pos - pos.floor());
    let thr = g[lo] + (g[(lo + 1).min(n - 1)] - g[lo]) * frac;
    let mut edges = Vec::new();
    for r in BORDER..h - BORDER {
        for c in 0..cols {
            if grad(r, c) > thr {
                edges.push((r * cols + c) as u32);
            }
        }
    }
    let count = edges.len() as f64;
    if edges.is_empty() {
        return Err(Error::Invalid("descale flat frame"));
    }
    Ok(Sample {
        rows: h,
        cols,
        values,
        edges,
        count,
        line_art: line,
    })
}

/// Keeps the `n` samples with the most line art (stable on ties).
pub fn choose(mut samples: Vec<Sample>, n: usize) -> Vec<Sample> {
    samples.sort_by(|a, b| b.line_art.total_cmp(&a.line_art));
    samples.truncate(n);
    samples
}

/// Mean edge error per kernel, height and frame: `e[(k·heights + h)·frames + f]`.
#[derive(Clone, Debug)]
pub struct Errors {
    pub kernels: Vec<Kernel>,
    pub heights: Vec<u32>,
    pub frames: usize,
    pub source_height: u32,
    pub e: Vec<f64>,
}
impl Errors {
    pub fn at(&self, k: usize, h: usize, f: usize) -> f64 {
        self.e[(k * self.heights.len() + h) * self.frames + f]
    }
}

/// Getnative error `mean |A·X − Y|` over each frame's edge mask, with
/// `X = solve(AᵀA + 1e-9·I, AᵀY)`, for every kernel and height in `heights`.
pub fn errors(samples: &[Sample], heights: RangeInclusive<u32>) -> Result<Errors> {
    let Some(first) = samples.first() else {
        return Err(Error::Invalid("descale no frames"));
    };
    let rows = first.rows;
    if samples.iter().any(|s| s.rows != rows) {
        return Err(Error::Invalid("descale frame heights differ"));
    }
    let hs: Vec<u32> = heights
        .filter(|&h| (h as usize) < rows && h >= 16)
        .collect();
    if hs.is_empty() {
        return Err(Error::Invalid("descale heights"));
    }
    let nf = samples.len();
    let kernels = Kernel::ALL.to_vec();
    let mut e = vec![0.0; kernels.len() * hs.len() * nf];
    // Frames in small groups so a group stays in cache across all heights.
    const GROUP: usize = 4;
    let mut x = Vec::new();
    for g0 in (0..nf).step_by(GROUP) {
        let group = &samples[g0..(g0 + GROUP).min(nf)];
        for (ki, &kernel) in kernels.iter().enumerate() {
            for (hi, &h) in hs.iter().enumerate() {
                let a = matrix(h as usize, rows, kernel)?;
                let normal = Normal::new(&a, 1e-9)?;
                for (gi, s) in group.iter().enumerate() {
                    let cols = s.cols;
                    x.resize(a.native * cols, 0.0);
                    a.apply_transposed(&s.values, cols, &mut x);
                    normal.solve(&mut x, cols);
                    // Reconstruct only the edge pixels the error is taken on.
                    let mut sum = 0.0;
                    for &i in &s.edges {
                        let (r, c) = (i as usize / cols, i as usize % cols);
                        let rec: f64 = a.row(r).map(|(j, w)| w * x[j * cols + c]).sum();
                        sum += (rec - s.values[i as usize]).abs();
                    }
                    e[(ki * hs.len() + hi) * nf + g0 + gi] = sum / s.count;
                }
            }
        }
    }
    Ok(Errors {
        kernels,
        heights: hs,
        frames: nf,
        source_height: rows as u32,
        e,
    })
}

/// Library p90 of the drop at heights of simple grid ratios (1080 sources).
pub fn floor(height: u32) -> f64 {
    match height {
        945 => 1.21,
        720 | 810 => 1.20,
        900 => 1.12,
        990 => 1.11,
        _ => 1.03,
    }
}

/// Measures of the best candidate, whether or not it passed.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Measure {
    pub height: u32,
    pub kernel: Kernel,
    /// The `need`-th largest per-frame drop at `height`.
    pub drop: f64,
    /// `drop / floor(height)`.
    pub excess: f64,
    /// Frames whose drop at `height` is at least `FRAME_DROP`.
    pub passing: usize,
    pub frames: usize,
}
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Detection {
    /// `Some` only when the rule passes; the answer when in doubt is `None`.
    pub native: Option<Native>,
    pub best: Measure,
}

/// Frames that must drop: `max(3, ⌈12.5%⌉)` (5 of 40). A native picture dips
/// strongly in the frames with sharp line art; the harmonic dip of
/// non-upscaled film is weak but widespread, so the rule weighs strength in a
/// few frames over prevalence.
pub fn needed(frames: usize) -> usize {
    3.max(frames.div_ceil(8))
}

/// Per-frame drop at height index `hi` for kernel `ki`: median of the errors
/// 4..8 heights away on both sides over the error at the height.
pub fn frame_drops(e: &Errors, ki: usize, hi: usize) -> Option<Vec<f64>> {
    if hi < 8 || hi + 8 >= e.heights.len() {
        return None;
    }
    Some(
        (0..e.frames)
            .map(|f| {
                let mut nb: Vec<f64> = (hi - 8..=hi - 4)
                    .chain(hi + 4..=hi + 8)
                    .map(|j| e.at(ki, j, f))
                    .collect();
                nb.sort_by(f64::total_cmp);
                let median = (nb[4] + nb[5]) / 2.0;
                let err = e.at(ki, hi, f);
                if err > 0.0 {
                    median / err
                } else {
                    f64::INFINITY
                }
            })
            .collect(),
    )
}

/// The rule: at the height and kernel of largest excess, the `needed`-th
/// largest frame drop must reach `FRAME_DROP` and `EXCESS × floor(height)`.
/// The reported kernel is the one with the lower median error at that height
/// over the frames that drop (kernels tie on compressed sources).
pub fn decide(e: &Errors) -> Detection {
    let need = needed(e.frames).min(e.frames);
    let mut best: Option<(f64, Measure, usize, Vec<f64>)> = None;
    for ki in 0..e.kernels.len() {
        for hi in 0..e.heights.len() {
            let Some(mut d) = frame_drops(e, ki, hi) else {
                continue;
            };
            let h = e.heights[hi];
            let raw = d.clone();
            d.sort_by(|a, b| b.total_cmp(a));
            let drop = d[need - 1];
            let excess = drop / floor(h);
            if best.as_ref().is_none_or(|b| excess > b.0) {
                let m = Measure {
                    height: h,
                    kernel: e.kernels[ki],
                    drop,
                    excess,
                    passing: raw.iter().filter(|&&v| v >= FRAME_DROP).count(),
                    frames: e.frames,
                };
                best = Some((excess, m, hi, raw));
            }
        }
    }
    let (_, mut m, hi, raw) = best.expect("at least one height with neighbours");
    let pass = m.drop >= FRAME_DROP && m.excess >= EXCESS && e.source_height == SOURCE_HEIGHT;
    let dropping: Vec<usize> = (0..e.frames).filter(|&f| raw[f] >= FRAME_DROP).collect();
    if !dropping.is_empty() {
        let median_err = |ki: usize| {
            let mut v: Vec<f64> = dropping.iter().map(|&f| e.at(ki, hi, f)).collect();
            v.sort_by(f64::total_cmp);
            v[v.len() / 2]
        };
        let ki = (0..e.kernels.len())
            .min_by(|&a, &b| median_err(a).total_cmp(&median_err(b)))
            .unwrap_or(0);
        m.kernel = e.kernels[ki];
    }
    Detection {
        native: pass.then_some(Native {
            height: m.height,
            kernel: m.kernel,
        }),
        best: m,
    }
}

/// `decide(errors(samples, HEIGHTS))`.
pub fn detect(samples: &[Sample]) -> Result<Detection> {
    Ok(decide(&errors(samples, HEIGHTS)?))
}
