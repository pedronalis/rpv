//! Motion compensation (spec clauses 8.4.2.2.1 and 8.4.2.2.2): luma
//! interpolation with the 6-tap half-sample filter and quarter-sample
//! averaging, chroma bilinear interpolation at eighth-sample precision,
//! both with per-sample edge replication outside the picture.
//!
//! Each partition first gathers its source window (with the filter halo)
//! in a small scratch tile, by whole tile rows where they lie inside the
//! picture and sample by sample, replicating the edges, where they do not;
//! the filters then run row by row.

pub use crate::simd::{chroma_block, luma_block};

/// Borrowed row or band slice of a reference picture: 8-bit pictures store packed `u8`,
/// while 10-bit pictures store `u16`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SampleSlice<'a> {
    U8(&'a [u8]),
    U16(&'a [u16]),
}

impl<'a> SampleSlice<'a> {
    #[inline(always)]
    pub fn get(&self, idx: usize) -> u16 {
        match self {
            SampleSlice::U8(s) => u16::from(s[idx]),
            SampleSlice::U16(s) => s[idx],
        }
    }

    #[cfg(test)]
    pub fn to_u16_vec(self) -> Vec<u16> {
        match self {
            SampleSlice::U8(s) => s.iter().copied().map(u16::from).collect(),
            SampleSlice::U16(s) => s.to_vec(),
        }
    }
}

/// Where the samples of a reference picture live.
pub enum Planes<'a> {
    /// Contiguous planes (`stride` and `chroma_stride` samples per row).
    #[cfg_attr(not(test), allow(dead_code))]
    Flat {
        luma: &'a [u16],
        cb: &'a [u16],
        cr: &'a [u16],
    },
    /// The published macroblock-row bands of a (possibly still decoding)
    /// picture; the caller waits for the rows it reads beforehand.
    Banded(&'a crate::Decoded),
}

/// A reference picture: the deblocked planes of a decoded picture.
pub struct RefPic<'a> {
    pub planes: Planes<'a>,
    pub stride: usize,
    pub chroma_stride: usize,
    pub width: usize,
    pub height: usize,
    pub chroma_width: usize,
    pub chroma_height: usize,
    /// Bit depth of the reference samples, for the clip to the
    /// representable range of equation 8-238.
    pub depth: u32,
}

/// Largest source window: a 16 sample partition plus the six-tap halo.
pub(crate) const TILE: usize = 21;
/// Row capacity of the scratch tile (window width, rounded up).
pub(crate) const TILE_W: usize = 32;

impl<'a> RefPic<'a> {
    /// The chroma sample that the partition at luma `(x, y)` with luma vector `mv` starts from,
    /// and the bilinear weights of its eighth-sample phase (equations 8-227 to 8-230, 8-270).
    pub(crate) fn chroma_source(&self, x: i32, y: i32, mv: [i32; 2]) -> (i32, i32, [i32; 4]) {
        // 4:2:2 chroma has full vertical resolution: its vertical vector
        // has quarter-sample units of the half height (equation 8-230).
        // Origins are partition corners (non-negative) or even: halving is a shift.
        debug_assert!((x >= 0 || x % 2 == 0) && (y >= 0 || y % 2 == 0));
        let (mv_y, cy) = if self.chroma_height == self.height {
            (mv[1] * 2, y)
        } else {
            (mv[1], y >> 1)
        };
        let (fx, fy) = (mv[0] & 7, mv_y & 7);
        let weights = [(8 - fx) * (8 - fy), fx * (8 - fy), (8 - fx) * fy, fx * fy];
        ((x >> 1) + (mv[0] >> 3), cy + (mv_y >> 3), weights)
    }

    pub(crate) fn sample_max(&self) -> i32 {
        (1i32 << self.depth) - 1
    }

    /// Whether this reference stores 8-bit packed `u8` planes.
    #[inline(always)]
    pub(crate) fn is_u8(&self) -> bool {
        matches!(self.planes, Planes::Banded(d) if d.is_u8())
    }

    /// Row `y` of plane `p` (0 luma, 1 Cb, 2 Cr), starting at column 0.
    #[inline]
    pub fn row(&self, p: usize, y: usize) -> SampleSlice<'a> {
        match self.planes {
            Planes::Flat { luma, cb, cr } => {
                let (data, stride) = match p {
                    0 => (luma, self.stride),
                    1 => (cb, self.chroma_stride),
                    _ => (cr, self.chroma_stride),
                };
                SampleSlice::U16(&data[y * stride..])
            }
            Planes::Banded(decoded) => decoded.row(p, y),
        }
    }

    /// Waits until the rows a luma (or 4:4:4 chroma) partition of height
    /// `h` at row `y` with vertical vector `mv_y` reads are final.
    #[inline]
    pub fn wait_luma(&self, y: i32, mv_y: i32, h: usize) -> rpv_core::Result<()> {
        let Planes::Banded(decoded) = self.planes else {
            return Ok(());
        };
        // The six-tap filter reads three rows below the partition.
        let last = (y + (mv_y >> 2) + h as i32 + 3).clamp(0, self.height as i32 - 1) as usize;
        decoded.wait_rows(last / 16 + 1)
    }

    /// Waits until the rows a chroma partition of height `h` (in chroma
    /// rows) at luma row `y` with luma vertical vector `mv_y` reads are
    /// final; mirrors the geometry of `chroma_block`.
    #[inline]
    pub fn wait_chroma(&self, y: i32, mv_y: i32, h: usize) -> rpv_core::Result<()> {
        let Planes::Banded(decoded) = self.planes else {
            return Ok(());
        };
        let full_height = self.chroma_height == self.height;
        let (mv, cy) = if full_height {
            (mv_y * 2, y)
        } else {
            (mv_y, y >> 1)
        };
        // Bilinear interpolation reads one row below the partition.
        let last = (cy + (mv >> 3) + h as i32).clamp(0, self.chroma_height as i32 - 1) as usize;
        decoded.wait_rows((last >> decoded.chroma_mb_shift()) + 1)
    }

    /// Points `out[..n]` at rows `ys..ys + n` of plane `p`, clamped to its `height` rows (equations
    /// 8-240 and 8-229), each `len` samples from column `xs`, which the caller has checked lie
    /// inside the plane. A banded picture is resolved once per band, not once per row.
    #[inline(always)]
    pub(crate) fn rows_u16(
        &self,
        p: usize,
        height: usize,
        (xs, len): (usize, usize),
        ys: i32,
        n: usize,
        out: &mut [&'a [u16]; TILE],
    ) {
        let (flat, shift, stride, decoded) = match self.planes {
            Planes::Flat { luma, cb, cr } => {
                let (data, stride) = match p {
                    0 => (luma, self.stride),
                    1 => (cb, self.chroma_stride),
                    _ => (cr, self.chroma_stride),
                };
                (data, usize::BITS - 1, stride, None)
            }
            Planes::Banded(decoded) => {
                let (shift, stride) = decoded.band_geometry(p);
                (&[][..], shift, stride, Some(decoded))
            }
        };
        fill_plane_rows(
            decoded,
            flat,
            p,
            height,
            shift,
            stride,
            (xs, len),
            ys,
            n,
            out,
            |d, pl, band| match d.band_plane(pl, band) {
                SampleSlice::U16(s) => s,
                SampleSlice::U8(_) => unreachable!("rows_u16 called on u8 picture"),
            },
        );
    }

    #[inline(always)]
    pub(crate) fn rows_u8(
        &self,
        p: usize,
        height: usize,
        (xs, len): (usize, usize),
        ys: i32,
        n: usize,
        out: &mut [&'a [u8]; TILE],
    ) {
        let Planes::Banded(decoded) = self.planes else {
            unreachable!("rows_u8 called on non-banded picture");
        };
        let (shift, stride) = decoded.band_geometry(p);
        fill_plane_rows(
            Some(decoded),
            &[],
            p,
            height,
            shift,
            stride,
            (xs, len),
            ys,
            n,
            out,
            |d, pl, band| match d.band_plane(pl, band) {
                SampleSlice::U8(s) => s,
                SampleSlice::U16(_) => unreachable!("rows_u8 called on u16 picture"),
            },
        );
    }

    /// The `th` rows of `tw` samples of plane `p` whose top-left sample
    /// is `(x, y)`, with samples outside the `width`x`height` plane edge
    /// replicated (equations 8-239, 8-240, 8-228 and 8-229).
    #[allow(clippy::too_many_arguments)]
    #[inline(always)]
    pub(crate) fn window(
        &self,
        p: usize,
        (width, height): (usize, usize),
        x: i32,
        y: i32,
        tw: usize,
        th: usize,
        scratch: &mut [[u16; TILE_W]; TILE],
    ) {
        let inside = x >= 0 && x as usize + tw <= width;
        if inside {
            if self.is_u8() {
                let mut rows: [&[u8]; TILE] = [&[]; TILE];
                self.rows_u8(p, height, (x as usize, tw), y, th, &mut rows);
                for (dst, src) in scratch.iter_mut().zip(&rows[..th]) {
                    for (d, &s) in dst[..tw].iter_mut().zip(*src) {
                        *d = u16::from(s);
                    }
                }
            } else {
                let mut rows: [&[u16]; TILE] = [&[]; TILE];
                self.rows_u16(p, height, (x as usize, tw), y, th, &mut rows);
                for (dst, src) in scratch.iter_mut().zip(&rows[..th]) {
                    dst[..tw].copy_from_slice(src);
                }
            }
            return;
        }
        self.window_clamped(p, (width, height), x, y, tw, th, scratch);
    }

    /// Asks the processor to start loading the `w`x`h` samples of plane `p` (of `width`x`height`)
    /// from `(x, y)`, clamped to the plane, without waiting: rows of bands not yet published are
    /// skipped. Only a hint; nothing is read.
    #[allow(clippy::too_many_arguments)]
    #[inline]
    pub(crate) fn prefetch(
        &self,
        p: usize,
        (width, height): (usize, usize),
        x: i32,
        y: i32,
        w: usize,
        h: usize,
    ) {
        let Planes::Banded(decoded) = self.planes else {
            return;
        };
        let (shift, stride) = decoded.band_geometry(p);
        let mask = (1usize << shift) - 1;
        let x0 = x.clamp(0, width as i32 - 1) as usize;
        let x1 = (x + w as i32 - 1).clamp(0, width as i32 - 1) as usize;
        let (y0, y1) = (
            y.clamp(0, height as i32 - 1) as usize,
            (y + h as i32 - 1).clamp(0, height as i32 - 1) as usize,
        );
        let mut y = y0;
        while y <= y1 {
            let band = y >> shift;
            let Some(data) = decoded.band_plane_if_published(p, band) else {
                return;
            };
            let end = (((band + 1) << shift) - 1).min(y1);
            let mut at = (y & mask) * stride;
            match data {
                SampleSlice::U8(data) => {
                    for _ in y..=end {
                        crate::simd::prefetch(&data[at + x0..=at + x1]);
                        at += stride;
                    }
                }
                SampleSlice::U16(data) => {
                    for _ in y..=end {
                        crate::simd::prefetch(&data[at + x0..=at + x1]);
                        at += stride;
                    }
                }
            }
            y = end + 1;
        }
    }

    /// [`Self::window`] sample by sample, clamping every coordinate.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn window_clamped(
        &self,
        p: usize,
        (width, height): (usize, usize),
        x: i32,
        y: i32,
        tw: usize,
        th: usize,
        scratch: &mut [[u16; TILE_W]; TILE],
    ) {
        let clamp_y = |i: usize| (y + i as i32).clamp(0, height as i32 - 1) as usize;
        for (i, dst) in scratch.iter_mut().enumerate().take(th) {
            match self.row(p, clamp_y(i)) {
                SampleSlice::U8(src) => {
                    for (t, d) in dst.iter_mut().enumerate().take(tw) {
                        *d = u16::from(src[(x + t as i32).clamp(0, width as i32 - 1) as usize]);
                    }
                }
                SampleSlice::U16(src) => {
                    for (t, d) in dst.iter_mut().enumerate().take(tw) {
                        *d = src[(x + t as i32).clamp(0, width as i32 - 1) as usize];
                    }
                }
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
#[inline(always)]
fn fill_plane_rows<'a, T>(
    decoded: Option<&'a crate::Decoded>,
    flat: &'a [T],
    p: usize,
    height: usize,
    shift: u32,
    stride: usize,
    (xs, len): (usize, usize),
    ys: i32,
    n: usize,
    out: &mut [&'a [T]; TILE],
    get_band: impl Fn(&'a crate::Decoded, usize, usize) -> &'a [T],
) {
    let last = height as i32 - 1;
    let out = &mut out[..n];
    let mask = (1usize << shift) - 1;
    let mut i = 0;
    while i < n {
        let yi = ys + i as i32;
        let y = yi.clamp(0, last) as usize;
        let band = y >> shift;
        let data = match decoded {
            Some(decoded) => get_band(decoded, p, band),
            None => flat,
        };
        let end = if yi != y as i32 {
            i + 1
        } else {
            let band_end = ((band + 1) << shift).min(height);
            n.min(i + (band_end - y))
        };
        let mut at = (y & mask) * stride + xs;
        for r in &mut out[i..end] {
            *r = &data[at..at + len];
            at += stride;
        }
        i = end;
    }
}

/// Clip1 of the spec: clamp to the representable sample range.
fn clip1(max: i32, v: i32) -> i32 {
    v.clamp(0, max)
}

/// The 6-tap filter with tap values (1, -5, 20, 20, -5, 1).
#[inline(always)]
fn tap6(a: i32, b: i32, c: i32, d: i32, e: i32, f: i32) -> i32 {
    a - 5 * b + 20 * c + 20 * d - 5 * e + f
}

/// One predicted luma sample at full-sample position `(x, y)` and
/// fractional offset `(fx, fy)` in quarter samples (clause 8.4.2.2.1,
/// Table 8-12); samples outside the picture are edge replicated
/// (equations 8-239 and 8-240). The per-sample reference definition.
fn pred_luma(pic: &RefPic, x: i32, y: i32, fx: i32, fy: i32) -> i32 {
    let at = |cx: i32, cy: i32| -> i32 {
        let (cx, cy) = (
            cx.clamp(0, pic.width as i32 - 1),
            cy.clamp(0, pic.height as i32 - 1),
        );
        i32::from(pic.row(0, cy as usize).get(cx as usize))
    };
    match (fx, fy) {
        (0, 0) => at(x, y),
        (0, _) => {
            // Vertical half sample `h` between rows y and y+1.
            let h1 = tap6(
                at(x, y - 2),
                at(x, y - 1),
                at(x, y),
                at(x, y + 1),
                at(x, y + 2),
                at(x, y + 3),
            );
            let h = ((h1 + 16) >> 5).clamp(0, pic.sample_max());
            clip1(
                pic.sample_max(),
                match fy {
                    1 => (at(x, y) + h + 1) >> 1,
                    2 => h,
                    _ => (at(x, y + 1) + h + 1) >> 1,
                },
            )
        }
        (_, 0) => {
            // Horizontal half sample `b` between columns x and x+1.
            let b1 = tap6(
                at(x - 2, y),
                at(x - 1, y),
                at(x, y),
                at(x + 1, y),
                at(x + 2, y),
                at(x + 3, y),
            );
            let b = ((b1 + 16) >> 5).clamp(0, pic.sample_max());
            clip1(
                pic.sample_max(),
                match fx {
                    1 => (at(x, y) + b + 1) >> 1,
                    2 => b,
                    _ => (at(x + 1, y) + b + 1) >> 1,
                },
            )
        }
        (_, _) => {
            // Diagonal positions need the half samples b, h, m, s and j.
            let half_row = |r: i32| {
                tap6(
                    at(x - 2, y + r),
                    at(x - 1, y + r),
                    at(x, y + r),
                    at(x + 1, y + r),
                    at(x + 2, y + r),
                    at(x + 3, y + r),
                )
            };
            let b = ((half_row(0) + 16) >> 5).clamp(0, pic.sample_max());
            let s = ((half_row(1) + 16) >> 5).clamp(0, pic.sample_max());
            let half_col = |c: i32| {
                tap6(
                    at(c, y - 2),
                    at(c, y - 1),
                    at(c, y),
                    at(c, y + 1),
                    at(c, y + 2),
                    at(c, y + 3),
                )
            };
            let h = ((half_col(x) + 16) >> 5).clamp(0, pic.sample_max());
            let m = ((half_col(x + 1) + 16) >> 5).clamp(0, pic.sample_max());
            let j1 = half_row(-2) - 5 * half_row(-1) + 20 * half_row(0) + 20 * half_row(1)
                - 5 * half_row(2)
                + half_row(3);
            let j = ((j1 + 512) >> 10).clamp(0, pic.sample_max());
            clip1(
                pic.sample_max(),
                match (fx, fy) {
                    (1, 1) => (b + h + 1) >> 1,
                    (1, 2) => (h + j + 1) >> 1,
                    (1, 3) => (h + s + 1) >> 1,
                    (2, 1) => (b + j + 1) >> 1,
                    (2, 2) => j,
                    (2, 3) => (j + s + 1) >> 1,
                    (3, 1) => (b + m + 1) >> 1,
                    (3, 2) => (j + m + 1) >> 1,
                    _ => (m + s + 1) >> 1,
                },
            )
        }
    }
}

/// Predicts one luma partition of `w`x`h` samples at full-sample origin
/// `(x, y)` of the current picture with motion vector `mv` in quarter
/// samples (clause 8.4.2.2, equations 8-223 to 8-226). `out` is row major
/// with `w` samples per row. `plane` selects luma, or Cb/Cr of 4:4:4
/// frames, which use the luma interpolation and geometry.
#[allow(clippy::too_many_arguments)]
pub(crate) fn luma_block_impl(
    pic: &RefPic,
    plane: usize,
    x: i32,
    y: i32,
    mv: [i32; 2],
    w: usize,
    h: usize,
    out: &mut [u16],
) {
    luma_gathered(pic, plane, x, y, mv, (w, h), out, false)
}

/// [`luma_block_impl`] with every source sample gathered by the clamping path (tests).
#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub(crate) fn luma_block_clamped(
    pic: &RefPic,
    plane: usize,
    x: i32,
    y: i32,
    mv: [i32; 2],
    w: usize,
    h: usize,
    out: &mut [u16],
) {
    luma_gathered(pic, plane, x, y, mv, (w, h), out, true)
}

#[allow(clippy::too_many_arguments)]
#[inline(always)]
fn luma_gathered(
    pic: &RefPic,
    plane: usize,
    x: i32,
    y: i32,
    mv: [i32; 2],
    (w, h): (usize, usize),
    out: &mut [u16],
    clamped: bool,
) {
    let (x0, y0) = (x + (mv[0] >> 2), y + (mv[1] >> 2));
    let (fx, fy) = (mv[0] & 3, mv[1] & 3);
    if w > 16 || h > 16 || !w.is_power_of_two() {
        debug_assert_eq!(plane, 0, "the sample-by-sample path reads luma");
        for dy in 0..h {
            for dx in 0..w {
                out[dy * w + dx] = pred_luma(pic, x0 + dx as i32, y0 + dy as i32, fx, fy) as u16;
            }
        }
        return;
    }
    let (left, top) = (if fx == 0 { 0 } else { 2 }, if fy == 0 { 0 } else { 2 });
    let (tw, th) = (
        w + if fx == 0 { 0 } else { 5 },
        h + if fy == 0 { 0 } else { 5 },
    );
    let mut scratch = [[0u16; TILE_W]; TILE];
    let (xs, ys) = (x0 - left, y0 - top);
    if clamped {
        pic.window_clamped(plane, (pic.width, pic.height), xs, ys, tw, th, &mut scratch);
    } else {
        pic.window(plane, (pic.width, pic.height), xs, ys, tw, th, &mut scratch);
    }
    let max = pic.sample_max();
    // Literal widths let the row loops specialise and vectorise.
    match w {
        16 => luma_filter::<16>(&scratch, h, fx, fy, max, out),
        8 => luma_filter::<8>(&scratch, h, fx, fy, max, out),
        4 => luma_filter::<4>(&scratch, h, fx, fy, max, out),
        2 => luma_filter::<2>(&scratch, h, fx, fy, max, out),
        _ => luma_filter::<1>(&scratch, h, fx, fy, max, out),
    }
}

#[inline(always)]
fn clip_shift(max: i32, round: i32, shift: u32, v: i32) -> u16 {
    ((v + round) >> shift).clamp(0, max) as u16
}

/// Raw horizontal six-tap of one window row.
#[inline(always)]
fn hrow<const W: usize>(r: &[u16; TILE_W]) -> [i32; W] {
    let mut o = [0i32; W];
    for dx in 0..W {
        o[dx] = tap6(
            r[dx].into(),
            r[dx + 1].into(),
            r[dx + 2].into(),
            r[dx + 3].into(),
            r[dx + 4].into(),
            r[dx + 5].into(),
        );
    }
    o
}

/// Raw vertical six-tap of the window columns from `c0`, over the six rows from `top`.
#[inline(always)]
fn vrow<const W: usize>(t: &[[u16; TILE_W]; TILE], top: usize, c0: usize) -> [i32; W] {
    let rows: &[[u16; TILE_W]; 6] = t[top..top + 6].try_into().unwrap();
    let mut o = [0i32; W];
    for (dx, slot) in o.iter_mut().enumerate() {
        let c = dx + c0;
        *slot = tap6(
            rows[0][c].into(),
            rows[1][c].into(),
            rows[2][c].into(),
            rows[3][c].into(),
            rows[4][c].into(),
            rows[5][c].into(),
        );
    }
    o
}

#[inline(always)]
fn halves<const W: usize>(raw: [i32; W], max: i32) -> [u16; W] {
    raw.map(|v| clip_shift(max, 16, 5, v))
}

#[inline(always)]
fn average<const W: usize>(d: &mut [u16; W], a: &[u16; W], b: &[u16; W]) {
    for dx in 0..W {
        d[dx] = (a[dx] + b[dx] + 1) >> 1;
    }
}

#[inline(always)]
fn at<const W: usize>(r: &[u16; TILE_W], c: usize) -> &[u16; W] {
    r[c..c + W].try_into().unwrap()
}

/// The interpolation of Table 8-12 over a gathered window, which starts two samples left of / above
/// the partition in the filtered directions.
fn luma_filter<const W: usize>(
    t: &[[u16; TILE_W]; TILE],
    h: usize,
    fx: i32,
    fy: i32,
    max: i32,
    out: &mut [u16],
) {
    let out = out[..W * h].as_chunks_mut::<W>().0.iter_mut();
    let (qx, qy) = (2 + usize::from(fx == 3), 2 + usize::from(fy == 3));
    match (fx, fy) {
        (0, 0) => {
            for (dy, d) in out.enumerate() {
                *d = *at::<W>(&t[dy], 0);
            }
        }
        (2, 0) => {
            for (dy, d) in out.enumerate() {
                *d = halves(hrow::<W>(&t[dy]), max);
            }
        }
        (_, 0) => {
            for (dy, d) in out.enumerate() {
                average(d, &halves(hrow::<W>(&t[dy]), max), at(&t[dy], qx));
            }
        }
        (0, 2) => {
            for (dy, d) in out.enumerate() {
                *d = halves(vrow::<W>(t, dy, 0), max);
            }
        }
        (0, _) => {
            for (dy, d) in out.enumerate() {
                average(d, &halves(vrow::<W>(t, dy, 0), max), at(&t[dy + qy], 0));
            }
        }
        (1 | 3, 1 | 3) => {
            for (dy, d) in out.enumerate() {
                let b = halves(hrow::<W>(&t[dy + qy]), max);
                let v = halves(vrow::<W>(t, dy, qx), max);
                average(d, &b, &v);
            }
        }
        _ => {
            let mut half = [[0i32; W]; TILE];
            for (ty, hr) in half.iter_mut().enumerate().take(h + 5) {
                *hr = hrow::<W>(&t[ty]);
            }
            for (dy, d) in out.enumerate() {
                let hr: &[[i32; W]; 6] = half[dy..dy + 6].try_into().unwrap();
                let mut j = [0u16; W];
                for dx in 0..W {
                    let raw = tap6(
                        hr[0][dx], hr[1][dx], hr[2][dx], hr[3][dx], hr[4][dx], hr[5][dx],
                    );
                    j[dx] = clip_shift(max, 512, 10, raw);
                }
                if fx == 2 && fy == 2 {
                    *d = j;
                } else if fx == 2 {
                    average(d, &halves(half[dy + qy], max), &j);
                } else {
                    average(d, &halves(vrow::<W>(t, dy, qx), max), &j);
                }
            }
        }
    }
}

/// Predicts one chroma partition of `w`x`h` samples for component `comp`
/// (0 = Cb, 1 = Cr); `(x, y)` is the luma origin of the partition and `mv`
/// the luma motion vector in quarter samples. The chroma motion vector is
/// numerically equal to the luma one for 4:2:0 frames (equation 8-221),
/// with eighth-sample precision (equations 8-227 to 8-230, 8-270).
#[allow(clippy::too_many_arguments)]
pub(crate) fn chroma_block_impl(
    pic: &RefPic,
    comp: usize,
    x: i32,
    y: i32,
    mv: [i32; 2],
    w: usize,
    h: usize,
    out: &mut [u16],
) {
    chroma_gathered(pic, comp, x, y, mv, (w, h), out, false)
}

/// [`chroma_block_impl`] with every source sample gathered by the clamping path (tests).
#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub(crate) fn chroma_block_clamped(
    pic: &RefPic,
    comp: usize,
    x: i32,
    y: i32,
    mv: [i32; 2],
    w: usize,
    h: usize,
    out: &mut [u16],
) {
    chroma_gathered(pic, comp, x, y, mv, (w, h), out, true)
}

#[allow(clippy::too_many_arguments)]
#[inline(always)]
fn chroma_gathered(
    pic: &RefPic,
    comp: usize,
    x: i32,
    y: i32,
    mv: [i32; 2],
    (w, h): (usize, usize),
    out: &mut [u16],
    clamped: bool,
) {
    let (cw, ch) = (pic.chroma_width, pic.chroma_height);
    let sub_y = if ch == pic.height { 1 } else { 2 };
    let (x0, y0, weights) = pic.chroma_source(x, y, mv);
    if w > 8 || h > 16 || !w.is_power_of_two() {
        // Never reached by partitions; kept for arbitrary callers.
        for dy in 0..h {
            for dx in 0..w {
                let mut one = [0u16; 1];
                chroma_block(
                    pic,
                    comp,
                    x + 2 * dx as i32,
                    y + sub_y * dy as i32,
                    mv,
                    1,
                    1,
                    &mut one,
                );
                out[dy * w + dx] = one[0];
            }
        }
        return;
    }
    let mut scratch = [[0u16; TILE_W]; TILE];
    if clamped {
        pic.window_clamped(1 + comp, (cw, ch), x0, y0, w + 1, h + 1, &mut scratch);
    } else {
        pic.window(1 + comp, (cw, ch), x0, y0, w + 1, h + 1, &mut scratch);
    }
    match w {
        8 => chroma_filter::<8>(&scratch, h, weights, out),
        4 => chroma_filter::<4>(&scratch, h, weights, out),
        2 => chroma_filter::<2>(&scratch, h, weights, out),
        _ => chroma_filter::<1>(&scratch, h, weights, out),
    }
}

#[inline(always)]
fn chroma_filter<const W: usize>(
    t: &[[u16; TILE_W]; TILE],
    h: usize,
    [wa, wb, wc, wd]: [i32; 4],
    out: &mut [u16],
) {
    // The weights sum to 64 and samples have at most 10 bits: 64 * 1023 + 32 fits sixteen.
    let [wa, wb, wc, wd] = [wa as u16, wb as u16, wc as u16, wd as u16];
    for (dy, dst) in out[..W * h].as_chunks_mut::<W>().0.iter_mut().enumerate() {
        let (a, b): (&[u16; W], &[u16; W]) = (at(&t[dy], 0), at(&t[dy], 1));
        let (c, d): (&[u16; W], &[u16; W]) = (at(&t[dy + 1], 0), at(&t[dy + 1], 1));
        for dx in 0..W {
            dst[dx] = (wa * a[dx] + wb * b[dx] + wc * c[dx] + wd * d[dx] + 32) >> 6;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A 12x4 ramp luma plane with stride 16.
    #[test]
    fn cached_filter_matches_scalar_for_all_phases_depths_and_edges() {
        let (w, h) = (29usize, 27usize);
        // Random samples, then only 0 and the maximum: the extremes of the filter sums.
        for (depth, extremes) in [(8, false), (10, false), (8, true), (10, true)] {
            let max = (1u32 << depth) - 1;
            let data: Vec<_> = (0..w * h)
                .map(|i| {
                    let r = (i as u32)
                        .wrapping_mul(747796405u32)
                        .wrapping_add(2891336453);
                    (if extremes {
                        (r >> 7 & 1) * max
                    } else {
                        r & max
                    }) as u16
                })
                .collect();
            let pic = RefPic {
                planes: Planes::Flat {
                    luma: &data,
                    cb: &data,
                    cr: &data,
                },
                stride: w,
                chroma_stride: w / 2,
                width: w,
                height: h,
                chroma_width: w / 2,
                chroma_height: h / 2,
                depth,
            };
            for (bw, bh) in [(4, 4), (8, 4), (4, 8), (8, 8), (16, 8), (8, 16), (16, 16)] {
                for (x, y) in [
                    (-8, -9),
                    (-1, 5),
                    (5, -1),
                    (0, 0),
                    (7, 8),
                    (25, 25),
                    (35, 35),
                ] {
                    for fx in 0..4 {
                        for fy in 0..4 {
                            let mut got = [0u16; 256];
                            luma_block(&pic, 0, x, y, [fx - 8, fy + 4], bw, bh, &mut got);
                            for dy in 0..bh {
                                for dx in 0..bw {
                                    assert_eq!(
                                        got[dy * bw + dx],
                                        pred_luma(
                                            &pic,
                                            x - 2 + dx as i32,
                                            y + 1 + dy as i32,
                                            fx,
                                            fy
                                        ) as u16,
                                        "depth={depth} phase={fx}/{fy} origin={x}/{y} block={bw}/{bh} pixel={dx}/{dy}"
                                    );
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    #[test]
    #[ignore = "CPU-only scalar versus cached motion-filter benchmark"]
    fn benchmark_cached_luma_filter() {
        use std::{hint::black_box, time::Instant};
        let w = 1920;
        let h = 1080;
        let data: Vec<_> = (0..w * h)
            .map(|i| ((i as u32).wrapping_mul(747796405).wrapping_add(2891336453) & 1023) as u16)
            .collect();
        let pic = RefPic {
            planes: Planes::Flat {
                luma: &data,
                cb: &data,
                cr: &data,
            },
            stride: w,
            chroma_stride: w / 2,
            width: w,
            height: h,
            chroma_width: w / 2,
            chroma_height: h / 2,
            depth: 10,
        };
        let mut totals = [0u64; 2];
        for fast in [false, true] {
            let start = Instant::now();
            let mut output = [0u16; 256];
            for i in 0..40_000 {
                let x = (i * 37 % (w + 16)) as i32 - 8;
                let y = (i * 53 % (h + 16)) as i32 - 8;
                let fx = (i % 4) as i32;
                let fy = ((i / 4) % 4) as i32;
                if fast {
                    luma_block(black_box(&pic), 0, x, y, [fx, fy], 16, 16, &mut output)
                } else {
                    for dy in 0..16 {
                        for dx in 0..16 {
                            output[dy * 16 + dx] =
                                pred_luma(black_box(&pic), x + dx as i32, y + dy as i32, fx, fy)
                                    as u16;
                        }
                    }
                }
                totals[usize::from(fast)] +=
                    black_box(output.iter().map(|v| u64::from(*v)).sum::<u64>());
            }
            println!(
                "MC benchmark cached={fast} blocks=40000 elapsed_s={:.6}",
                start.elapsed().as_secs_f64()
            );
        }
        assert_eq!(totals[0], totals[1]);
    }

    fn ramp_buf() -> Vec<u16> {
        let (w, h, stride) = (12usize, 4usize, 16usize);
        let mut buf = vec![0u16; stride * h];
        for y in 0..h {
            for x in 0..w {
                buf[y * stride + x] = (x * 17 + y * 3) as u16;
            }
        }
        buf
    }

    fn refpic(buf: &[u16], w: usize, h: usize) -> RefPic<'_> {
        RefPic {
            planes: Planes::Flat {
                luma: buf,
                cb: buf,
                cr: buf,
            },
            stride: 16,
            chroma_stride: 8,
            width: w,
            height: h,
            chroma_width: w / 2,
            chroma_height: h / 2,
            depth: 8,
        }
    }

    #[test]
    fn integer_vectors_copy_the_reference_samples() {
        let buf = ramp_buf();
        let pic = refpic(&buf, 12, 4);
        let mut out = [0u16; 8];
        // Two samples right, one down from (2, 1).
        luma_block(&pic, 0, 2, 1, [8, 4], 4, 2, &mut out);
        assert_eq!(
            out[..4],
            [
                4 * 17 + 2 * 3,
                5 * 17 + 2 * 3,
                6 * 17 + 2 * 3,
                7 * 17 + 2 * 3
            ]
        );
        assert_eq!(
            out[4..],
            [
                4 * 17 + 3 * 3,
                5 * 17 + 3 * 3,
                6 * 17 + 3 * 3,
                7 * 17 + 3 * 3
            ]
        );
    }

    #[test]
    fn half_sample_filter_matches_the_spec_equation() {
        // A delta at G makes the taps readable: G is 32, the rest 0.
        // b = (20*32 + 16) >> 5 = 20, so the quarter sample a is
        // (G + b + 1) >> 1 = 26.
        let (w, h, stride) = (9usize, 9usize, 16usize);
        let mut buf = vec![0u16; stride * h];
        buf[4 * stride + 4] = 32;
        let pic = refpic(&buf, w, h);
        let mut out = [0u16; 1];
        // The quarter sample a = (G + b + 1) >> 1 = 26.
        luma_block(&pic, 0, 4, 4, [1, 0], 1, 1, &mut out);
        assert_eq!(out[0], 26);
        // The half sample itself is b = 20.
        luma_block(&pic, 0, 4, 4, [2, 0], 1, 1, &mut out);
        assert_eq!(out[0], 20);
        // The vertical half sample h = 20; the quarter sample below it,
        // n = (M + h + 1) >> 1 with M = 0, is 10.
        luma_block(&pic, 0, 4, 4, [0, 2], 1, 1, &mut out);
        assert_eq!(out[0], 20);
        luma_block(&pic, 0, 4, 4, [0, 3], 1, 1, &mut out);
        assert_eq!(out[0], 10);
    }

    #[test]
    fn j_samples_filter_the_half_samples() {
        // With G = 32 only, the diagonal half sample j is the 6-tap filter
        // of the raw horizontal half samples: only row y contributes
        // b1(y) = 20*32 = 640, so j = clip((20*640 + 512) >> 10) = 13.
        let (w, h, stride) = (9usize, 9usize, 16usize);
        let mut buf = vec![0u16; stride * h];
        buf[4 * stride + 4] = 32;
        let pic = refpic(&buf, w, h);
        let mut out = [0u16; 1];
        luma_block(&pic, 0, 4, 4, [2, 2], 1, 1, &mut out);
        assert_eq!(out[0], 13);
    }

    #[test]
    fn samples_outside_the_picture_are_edge_replicated() {
        let buf = ramp_buf();
        let pic = refpic(&buf, 12, 4);
        let mut out = [0u16; 4];
        // Motion vector far outside; every fetched sample clamps to the
        // top-left corner sample 0, so the prediction is 0.
        luma_block(&pic, 0, 2, 2, [-4096, -4096], 2, 2, &mut out);
        assert!(out.iter().all(|&v| v == 0));
        // Clamping to the right edge: the last column sample 11*17 = 187.
        luma_block(&pic, 0, 0, 0, [12 * 4, 0], 1, 1, &mut out);
        assert_eq!(out[0], 11 * 17);
    }

    #[test]
    fn chroma422_vertical_quarters_use_full_height_and_replicate_bottom_edge() {
        let mut buf = vec![0u16; 16 * 8];
        for y in 0..8 {
            for x in 0..4 {
                buf[y * 8 + x] = (y * 32 + x) as u16;
            }
        }
        let mut pic = refpic(&buf, 8, 8);
        pic.chroma_height = 8;
        let mut out = [0u16; 1];
        for (mv, expected) in [(-4, 66), (-1, 90), (0, 98), (1, 106), (4, 130)] {
            chroma_block(&pic, 0, 4, 3, [0, mv], 1, 1, &mut out);
            assert_eq!(out[0], expected, "vertical MV {mv}");
        }
        chroma_block(&pic, 0, 4, 7, [0, 4], 1, 1, &mut out);
        assert_eq!(out[0], 226);
        chroma_block(&pic, 0, 4, 7, [0, -1], 1, 1, &mut out);
        assert_eq!(out[0], 218);
    }

    #[test]
    fn chroma_block_matches_the_scalar_equation_for_all_phases_depths_and_edges() {
        let (w, h) = (58usize, 54usize);
        // Random samples, then only 0 and the maximum: the extremes of the weighted sums.
        for (depth, extremes) in [(8, false), (10, false), (8, true), (10, true)] {
            for full_height in [false, true] {
                let (cw, ch) = (w / 2, if full_height { h } else { h / 2 });
                let max = (1u32 << depth) - 1;
                let plane = |seed: u32| -> Vec<u16> {
                    (0..(cw * ch) as u32)
                        .map(|i| {
                            let r = i.wrapping_mul(747796405).wrapping_add(seed);
                            (if extremes {
                                (r >> 7 & 1) * max
                            } else {
                                (r >> 16) & max
                            }) as u16
                        })
                        .collect()
                };
                let (cb, cr) = (plane(2891336453), plane(12345));
                let pic = RefPic {
                    planes: Planes::Flat {
                        luma: &cb,
                        cb: &cb,
                        cr: &cr,
                    },
                    stride: w,
                    chroma_stride: cw,
                    width: w,
                    height: h,
                    chroma_width: cw,
                    chroma_height: ch,
                    depth,
                };
                let sample = |comp: usize, x: i32, y: i32| {
                    let x = x.clamp(0, cw as i32 - 1) as usize;
                    i32::from([&cb, &cr][comp][y.clamp(0, ch as i32 - 1) as usize * cw + x])
                };
                for (bw, bh) in [
                    (8, 8),
                    (8, 4),
                    (4, 8),
                    (4, 4),
                    (4, 2),
                    (2, 4),
                    (2, 2),
                    (8, 16),
                ] {
                    for (x, y) in [
                        (-16, -18),
                        (-2, 10),
                        (10, -2),
                        (0, 0),
                        (14, 16),
                        (50, 50),
                        (70, 70),
                    ] {
                        for phase in 0..64 {
                            let (comp, mv) = ((phase % 2) as usize, [phase % 8 - 8, phase / 8 + 8]);
                            let mut got = [0u16; 128];
                            chroma_block(&pic, comp, x, y, mv, bw, bh, &mut got);
                            let (my, oy) = if full_height {
                                (2 * mv[1], y)
                            } else {
                                (mv[1], y / 2)
                            };
                            let (fx, fy) = (mv[0] & 7, my & 7);
                            for dy in 0..bh {
                                for dx in 0..bw {
                                    let sx = x / 2 + (mv[0] >> 3) + dx as i32;
                                    let sy = oy + (my >> 3) + dy as i32;
                                    let want = ((8 - fx) * (8 - fy) * sample(comp, sx, sy)
                                        + fx * (8 - fy) * sample(comp, sx + 1, sy)
                                        + (8 - fx) * fy * sample(comp, sx, sy + 1)
                                        + fx * fy * sample(comp, sx + 1, sy + 1)
                                        + 32)
                                        >> 6;
                                    assert_eq!(
                                        i32::from(got[dy * bw + dx]),
                                        want,
                                        "depth={depth} full={full_height} mv={mv:?} origin={x}/{y} block={bw}/{bh} pixel={dx}/{dy}"
                                    );
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn chroma_interpolation_is_bilinear_at_eighths() {
        let (w, h, stride) = (8usize, 8usize, 16usize);
        let mut buf = vec![0u16; stride * h / 2];
        // Chroma plane: 64 at (2,2), neighbours zero.
        buf[2 * (stride / 2) + 2] = 64;
        let pic = refpic(&buf, w, h);
        let mut out = [0u16; 1];
        // fx=fy=4: (4*4*64 + 32) >> 6 = 16.
        chroma_block(&pic, 0, 4, 4, [4, 4], 1, 1, &mut out);
        assert_eq!(out[0], 16);
        // fx=0, fy=0 copies the integer sample.
        chroma_block(&pic, 0, 4, 4, [0, 0], 1, 1, &mut out);
        assert_eq!(out[0], 64);
        // fx=7, fy=0 leans towards the right neighbour: (1*8*64 + 32) >> 6 = 8.
        chroma_block(&pic, 0, 4, 4, [7, 0], 1, 1, &mut out);
        assert_eq!(out[0], 8);
    }
}
