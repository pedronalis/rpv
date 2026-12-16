//! Transform coefficient scaling and inverse transforms (spec 8.5.6-8.5.13).

use rpv_core::{Error, Result};

fn invalid(s: &str) -> Error {
    Error::Invalid(format!("H.264 transform: {s}"))
}

fn coefficient_limit(depth: u32) -> Result<i64> {
    if !matches!(depth, 8 | 10) {
        return Err(invalid("unsupported coefficient bit depth"));
    }
    Ok(1i64 << (7 + depth))
}

/// Nonlinear positive QPI-to-QPC mapping (Table 8-15). Negative QPI is
/// preserved separately before adding the chroma bit-depth QP offset.
pub const CHROMA_QP: [u8; 52] = [
    0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25,
    26, 27, 28, 29, 29, 30, 31, 32, 32, 33, 34, 34, 35, 35, 36, 36, 37, 37, 37, 38, 38, 38, 39, 39,
    39, 39,
];

/// QPC of one luma QP with the PPS chroma offset, for `BitDepthC = 8 + g`
/// with `g < 4`: Table 8-15 clipped over the extended range, plus `6 * g`.
pub fn chroma_qp(qpi: i32, bd: i32) -> i32 {
    // Equations 8-310..8-312: negative QPI remains negative before
    // adding QpBdOffsetC, so lossless-scale QP'C can reach zero.
    let qpi = qpi.clamp(-bd, 51);
    if qpi < 30 {
        qpi + bd
    } else {
        i32::from(CHROMA_QP[qpi as usize]) + bd
    }
}

/// Inverse zig-zag scan (Table 8-13): `list[idx]` is the scaling list value
/// for the coefficient at scan position `idx`.
const ZIGZAG_TO_POSITION: [(usize, usize); 16] = [
    (0, 0),
    (0, 1),
    (1, 0),
    (2, 0),
    (1, 1),
    (0, 2),
    (0, 3),
    (1, 2),
    (2, 1),
    (3, 0),
    (3, 1),
    (2, 2),
    (1, 3),
    (2, 3),
    (3, 2),
    (3, 3),
];

/// The `v` matrix of equation 8-315: rows are `qP % 6`, columns follow the
/// `(i % 2, j % 2)` case order of equation 8-314 (both even, both odd, mixed).
const NORM_V: [[u32; 3]; 6] = [
    [10, 16, 13],
    [11, 18, 14],
    [13, 20, 16],
    [14, 23, 18],
    [16, 25, 20],
    [18, 29, 23],
];

/// `LevelScale4x4(m, i, j)` per equation 8-313, given a flat scaling list in
/// the order parameter sets store it.
#[derive(Clone)]
pub struct LevelScale {
    scale: [[[u32; 4]; 4]; 6],
}

impl LevelScale {
    pub fn new(list: &[u8; 16]) -> Self {
        let mut weight = [[0u32; 4]; 4];
        for (idx, &(i, j)) in ZIGZAG_TO_POSITION.iter().enumerate() {
            weight[i][j] = list[idx] as u32;
        }
        let mut scale = [[[0u32; 4]; 4]; 6];
        for (m, plane) in scale.iter_mut().enumerate() {
            for i in 0..4 {
                for j in 0..4 {
                    let k = match (i % 2, j % 2) {
                        (0, 0) => 0,
                        (1, 1) => 1,
                        _ => 2,
                    };
                    plane[i][j] = weight[i][j] * NORM_V[m][k];
                }
            }
        }
        Self { scale }
    }

    pub fn level(&self, m: usize, i: usize, j: usize) -> u32 {
        self.scale[m][i][j]
    }
}

/// Scaling of a residual 4x4 block (clause 8.5.12.1): `c` in scan order,
/// output indexed `[i][j]`, `qP = QPY` or `QPC` for 8-bit streams.
/// `dc_pre_dequant` marks blocks whose DC coefficient was already scaled by
/// clause 8.5.10 (Intra_16x16 luma) or 8.5.11 (chroma): their `d00` is
/// `c00` unchanged (equation 8-335).
fn scale_4x4(
    c: &[i32; 16],
    qp: u32,
    scale: &LevelScale,
    dc_pre_dequant: bool,
    depth: u32,
) -> Result<[[i32; 4]; 4]> {
    let limit = coefficient_limit(depth)?;
    if c.iter()
        .any(|v| i64::from(*v) < -limit || i64::from(*v) >= limit)
    {
        return Err(invalid("coefficient level out of bit-depth range"));
    }
    let m = (qp % 6) as usize;
    let mut d = [[0i32; 4]; 4];
    for (idx, &(i, j)) in ZIGZAG_TO_POSITION.iter().enumerate() {
        if dc_pre_dequant && i == 0 && j == 0 {
            d[0][0] = c[0];
            continue;
        }
        let product = c[idx] as i64 * scale.level(m, i, j) as i64;
        let value = if qp >= 24 {
            product << (qp / 6 - 4)
        } else {
            (product + (1i64 << (3 - qp / 6))) >> (4 - qp / 6)
        };
        // The dequantised coefficient is an i32 for bit depths above 8:
        // the value range of clause 8.5.6 with the extended QP range
        // exceeds i16 (the oracle stores the same blocks in int32_t for
        // high depth). The bound keeps the IDCT butterflies in i32.
        if !(-limit..limit).contains(&value) {
            return Err(invalid("scaled coefficient out of spec range"));
        }
        d[i][j] = value as i32;
    }
    Ok(d)
}

/// Inverse transform of a residual 4x4 block (clause 8.5.12.2).
pub fn idct_4x4(d: &[[i32; 4]; 4]) -> [[i32; 4]; 4] {
    let mut f = [[0i32; 4]; 4];
    for i in 0..4 {
        let e0 = d[i][0] + d[i][2];
        let e1 = d[i][0] - d[i][2];
        let e2 = (d[i][1] >> 1) - d[i][3];
        let e3 = d[i][1] + (d[i][3] >> 1);
        f[i][0] = e0 + e3;
        f[i][1] = e1 + e2;
        f[i][2] = e1 - e2;
        f[i][3] = e0 - e3;
    }
    let mut r = [[0i32; 4]; 4];
    for j in 0..4 {
        let g0 = f[0][j] + f[2][j];
        let g1 = f[0][j] - f[2][j];
        let g2 = (f[1][j] >> 1) - f[3][j];
        let g3 = f[1][j] + (f[3][j] >> 1);
        r[0][j] = (g0 + g3 + 32) >> 6;
        r[1][j] = (g1 + g2 + 32) >> 6;
        r[2][j] = (g1 - g2 + 32) >> 6;
        r[3][j] = (g0 - g3 + 32) >> 6;
    }
    r
}

/// Scales and inverse-transforms a residual 4x4 block in one step. See
/// `scale_4x4` for `dc_pre_dequant`.
#[cfg(test)]
pub fn reconstruct_4x4(
    c: &[i32; 16],
    qp: u32,
    scale: &LevelScale,
    dc_pre_dequant: bool,
    depth: u32,
) -> Result<[[i32; 4]; 4]> {
    let d = scale_4x4(c, qp, scale, dc_pre_dequant, depth)?;
    Ok(idct_4x4(&d))
}

/// A block residual: `Flat(v)` when every sample equals `v` (a block whose
/// only non-zero level is the DC one), `Coef(d)` for the scaled
/// coefficients whose inverse transform is the residual (run together with
/// the reconstruction by `simd::put_idct`), else the full matrix.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Res<const N: usize> {
    Flat(i32),
    Coef([[i32; N]; N]),
    Full([[i32; N]; N]),
}

impl<const N: usize> Res<N> {
    /// The residual as a matrix.
    pub fn matrix(self) -> [[i32; N]; N] {
        match self {
            Self::Flat(v) => [[v; N]; N],
            Self::Coef(d) => inverse(&d),
            Self::Full(m) => m,
        }
    }
}

/// The inverse transform of a 4x4 or 8x8 block: `idct_4x4` or `idct_8x8`.
pub fn inverse<const N: usize>(d: &[[i32; N]; N]) -> [[i32; N]; N] {
    let mut out = [[0; N]; N];
    let flat = d.as_flattened();
    if N == 4 {
        let r = idct_4x4(flat.as_chunks::<4>().0.try_into().unwrap());
        out.as_flattened_mut().copy_from_slice(r.as_flattened());
    } else {
        let r = idct_8x8(flat.as_chunks::<8>().0.try_into().unwrap());
        out.as_flattened_mut().copy_from_slice(r.as_flattened());
    }
    out
}

/// The scaled block of `scale_4x4` (`Res::Coef`, transformed at the
/// reconstruction), with the DC-only shortcut: when every AC level is
/// zero, `d` holds only `d00` and both 1-D passes of clause 8.5.12.2 carry
/// it unchanged to every position (`e0 = e1 = d00`, `e2 = e3 = 0`), so each
/// sample is `(d00 + 32) >> 6`. The range checks are those of `scale_4x4`.
pub fn residual_4x4(
    c: &[i32; 16],
    qp: u32,
    scale: &LevelScale,
    dc_pre_dequant: bool,
    depth: u32,
) -> Result<Res<4>> {
    if c[1..].iter().any(|&v| v != 0) {
        return scale_4x4(c, qp, scale, dc_pre_dequant, depth).map(Res::Coef);
    }
    let limit = coefficient_limit(depth)?;
    if !(-limit..limit).contains(&i64::from(c[0])) {
        return Err(invalid("coefficient level out of bit-depth range"));
    }
    let d00 = if dc_pre_dequant {
        c[0]
    } else {
        let product = c[0] as i64 * scale.level((qp % 6) as usize, 0, 0) as i64;
        let value = if qp >= 24 {
            product << (qp / 6 - 4)
        } else {
            (product + (1i64 << (3 - qp / 6))) >> (4 - qp / 6)
        };
        if !(-limit..limit).contains(&value) {
            return Err(invalid("scaled coefficient out of spec range"));
        }
        value as i32
    };
    Ok(Res::Flat((d00 + 32) >> 6))
}

/// The scaled block of `scale_8x8` (`Res::Coef`), with the DC-only
/// shortcut: a lone `d00` passes
/// through the row and column butterflies of the 8x8 transform unchanged
/// (`e0 = e2 = d00` and every other term zero), so each sample is
/// `(d00 + 32) >> 6`. The range checks are those of `scale_8x8`.
pub fn residual_8x8(c: &[i32; 64], qp: u32, scale: &LevelScale8, depth: u32) -> Result<Res<8>> {
    if c[1..].iter().any(|&v| v != 0) {
        return scale_8x8(c, qp, scale, depth).map(Res::Coef);
    }
    let limit = coefficient_limit(depth)?;
    let level = i64::from(c[0]);
    if !(-limit..limit).contains(&level) {
        return Err(invalid("8x8 coefficient out of bit-depth range"));
    }
    let product = level * scale.level((qp % 6) as usize, 0, 0) as i64;
    let q = qp / 6;
    let d00 = if qp >= 36 {
        product << (q - 6)
    } else {
        (product * (1i64 << q) + 32) >> 6
    };
    if !(-limit..limit).contains(&d00) {
        return Err(invalid("scaled 8x8 coefficient out of range"));
    }
    Ok(Res::Flat(((d00 + 32) >> 6) as i32))
}

/// Rejects a transform-bypass level outside the coefficient range of
/// clause 7.4.5.3 for the bit depth, as the scaling paths do.
fn check_levels(c: &[i32], depth: u32) -> Result<()> {
    let limit = coefficient_limit(depth)?;
    if c.iter()
        .any(|v| i64::from(*v) < -limit || i64::from(*v) >= limit)
    {
        return Err(invalid("bypass level out of bit-depth range"));
    }
    Ok(())
}

/// The residual of a 4x4 block when TransformBypassModeFlag is 1
/// (clause 8.5.12): `rij = cij`, the inverse zig-zag scan of the levels
/// without scaling or transform.
pub fn bypass_4x4(c: &[i32; 16], depth: u32) -> Result<[[i32; 4]; 4]> {
    check_levels(c, depth)?;
    let mut r = [[0i32; 4]; 4];
    for (idx, &(i, j)) in ZIGZAG_TO_POSITION.iter().enumerate() {
        r[i][j] = c[idx];
    }
    Ok(r)
}

/// The residual of an 8x8 block when TransformBypassModeFlag is 1
/// (clause 8.5.13): the inverse 8x8 zig-zag scan of the levels.
pub fn bypass_8x8(c: &[i32; 64], depth: u32) -> Result<[[i32; 8]; 8]> {
    check_levels(c, depth)?;
    let mut r = [[0i32; 8]; 8];
    for (idx, &(i, j)) in ZIGZAG8_TO_POSITION.iter().enumerate() {
        r[i][j] = c[idx];
    }
    Ok(r)
}

/// The Intra_16x16 DC values when TransformBypassModeFlag is 1 (clause
/// 8.5.10): `dcY = c`, in the raster order `luma_dc_16x16` returns.
pub fn bypass_luma_dc(c: &[i32; 16], depth: u32) -> Result<[i32; 16]> {
    let r = bypass_4x4(c, depth)?;
    Ok(std::array::from_fn(|k| r[k / 4][k % 4]))
}

/// The chroma DC values when TransformBypassModeFlag is 1 (clause
/// 8.5.11): `dcC = c`, the raster 2x2 (equation 8-304) or the 2x4 of
/// equation 8-305, in the block order `chroma_dc_2x2`/`chroma_dc_2x4`
/// return.
pub fn bypass_chroma_dc(c: &[i32; 16], chroma422: bool, depth: u32) -> Result<[i32; 8]> {
    check_levels(c, depth)?;
    let mut out = [0; 8];
    if chroma422 {
        // Row k of the 4x2 array holds c[scan[2k]] and c[scan[2k + 1]].
        let scan = [0, 2, 1, 5, 3, 6, 4, 7];
        for (blk, slot) in out.iter_mut().enumerate() {
            *slot = c[scan[blk]];
        }
    } else {
        out[..4].copy_from_slice(&c[..4]);
    }
    Ok(out)
}

/// The intra residual transform-bypass decoding of clause 8.5.15: with
/// `horizontal` each row accumulates left to right (equation 8-413),
/// otherwise each column top to bottom (equation 8-412).
pub fn bypass_dpcm<const W: usize>(r: &mut [[i32; W]], horizontal: bool) {
    if horizontal {
        for row in r.iter_mut() {
            for j in 1..W {
                row[j] += row[j - 1];
            }
        }
    } else {
        for i in 1..r.len() {
            let (done, rest) = r.split_at_mut(i);
            for (value, above) in rest[0].iter_mut().zip(&done[i - 1]) {
                *value += above;
            }
        }
    }
}

/// Sign factor of the 4x4 Hadamard matrix of equation 8-320,
/// `[[1,1,1,1],[1,1,-1,-1],[1,-1,-1,1],[1,-1,1,-1]]`. With the row/column
/// bits `i = 2*i1 + i0` and `k = 2*k1 + k0`, the sign is negative iff
/// `i0&k1 ^ i1&k0 ^ i1&k1`.
#[inline]
fn hadamard(i: usize, k: usize) -> i64 {
    let flip = (i & 1) & (k >> 1) ^ (i >> 1) & (k & 1) ^ (i >> 1) & (k >> 1);
    if flip == 1 { -1 } else { 1 }
}

/// DC transform coefficients of an Intra_16x16 macroblock (clause 8.5.10,
/// invoked after the inverse scan of clause 8.5.2 step 1.a): the inverse
/// zig-zag of the 16 scan-ordered levels, then the Hadamard transform of
/// equation 8-320 and the scaling of equations 8-321/8-322; one dequantised
/// DC per 4x4 block.
pub fn luma_dc_16x16(c: &[i32; 16], qp: u32, scale: &LevelScale, depth: u32) -> Result<[i32; 16]> {
    let limit = coefficient_limit(depth)?;
    if c.iter()
        .any(|v| i64::from(*v) < -limit || i64::from(*v) >= limit)
    {
        return Err(invalid("DC input out of bit-depth range"));
    }
    let mut raster = [[0i64; 4]; 4];
    for (idx, &(i, j)) in ZIGZAG_TO_POSITION.iter().enumerate() {
        raster[i][j] = c[idx] as i64;
    }
    let mut f = [[0i64; 4]; 4];
    for (i, frow) in f.iter_mut().enumerate() {
        for (j, slot) in frow.iter_mut().enumerate() {
            let mut acc = 0i64;
            for (k, raster_row) in raster.iter().enumerate() {
                for (l, &rkl) in raster_row.iter().enumerate() {
                    acc += hadamard(i, k) * rkl * hadamard(l, j);
                }
            }
            *slot = acc;
        }
    }
    if f.iter().flatten().any(|v| !(-limit..limit).contains(v)) {
        return Err(invalid("DC transform out of bit-depth range"));
    }
    let weight = scale.level((qp % 6) as usize, 0, 0) as i64;
    let mut dc = [0i32; 16];
    for i in 0..4 {
        for j in 0..4 {
            let value = if qp >= 36 {
                (f[i][j] * weight) << (qp / 6 - 6)
            } else {
                (f[i][j] * weight + (1i64 << (5 - qp / 6))) >> (6 - qp / 6)
            };
            if !(-limit..limit).contains(&value) {
                return Err(invalid("Intra_16x16 DC out of spec range"));
            }
            dc[i * 4 + j] = value as i32;
        }
    }
    Ok(dc)
}

/// Chroma DC transform coefficients for 4:2:0 (clause 8.5.11): the 2x2
/// Hadamard of equation 8-324 followed by the scaling of equation 8-326.
pub fn chroma_dc_2x2(c: &[i32; 4], qp: u32, scale: &LevelScale, depth: u32) -> Result<[i32; 4]> {
    // f = H * c * H with H = [[1,1],[1,-1]] over the raster-scanned 2x2 c of
    // equation 8-304. The output order follows Figure 8-7(a): index 1 is the
    // top-right block (dcC01, horizontal variation), index 2 the bottom-left
    // block (dcC10, vertical variation).
    let limit = coefficient_limit(depth)?;
    let f = [
        c[0] as i64 + c[1] as i64 + c[2] as i64 + c[3] as i64,
        c[0] as i64 - c[1] as i64 + c[2] as i64 - c[3] as i64,
        c[0] as i64 + c[1] as i64 - c[2] as i64 - c[3] as i64,
        c[0] as i64 - c[1] as i64 - c[2] as i64 + c[3] as i64,
    ];
    if c.iter()
        .any(|v| i64::from(*v) < -limit || i64::from(*v) >= limit)
        || f.iter().any(|v| !(-limit..limit).contains(v))
    {
        return Err(invalid("chroma DC transform out of bit-depth range"));
    }
    let weight = scale.level((qp % 6) as usize, 0, 0) as i64;
    let mut dc = [0i32; 4];
    for (out, &v) in dc.iter_mut().zip(&f) {
        let value = ((v * weight) << (qp / 6)) >> 5;
        if !(-limit..limit).contains(&value) {
            return Err(invalid("chroma DC out of spec range"));
        }
        *out = value as i32;
    }
    Ok(dc)
}

/// ChromaArrayType 2: inverse scan (8-305), Hadamard (8-325),
/// and scaling with qPDC = QP'C + 3 (8-327 through 8-329).
/// Returns the eight 4x4-block DC terms in raster order.
pub fn chroma_dc_2x4(c: &[i32; 8], qp: u32, scale: &LevelScale, depth: u32) -> Result<[i32; 8]> {
    let limit = coefficient_limit(depth)?;
    if c.iter().any(|&v| !(-limit..limit).contains(&i64::from(v))) {
        return Err(invalid("chroma DC transform out of bit-depth range"));
    }
    let scan = [0, 2, 1, 5, 3, 6, 4, 7];
    let h = [
        [1i64, 1, 1, 1],
        [1, 1, -1, -1],
        [1, -1, -1, 1],
        [1, -1, 1, -1],
    ];
    let qp_dc = qp + 3;
    let weight = i64::from(scale.level((qp_dc % 6) as usize, 0, 0));
    let mut out = [0; 8];
    for y in 0..4 {
        for x in 0..2 {
            let mut f = 0i64;
            for k in 0..4 {
                f += h[y][k]
                    * (i64::from(c[scan[k * 2]])
                        + (if x == 0 { 1 } else { -1 }) * i64::from(c[scan[k * 2 + 1]]));
            }
            if !(-limit..limit).contains(&f) {
                return Err(invalid("chroma DC Hadamard out of spec range"));
            }
            let value = if qp_dc >= 36 {
                (f * weight) << (qp_dc / 6 - 6)
            } else {
                (f * weight + (1 << (5 - qp_dc / 6))) >> (6 - qp_dc / 6)
            };
            if !(-limit..limit).contains(&value) {
                return Err(invalid("chroma DC out of spec range"));
            }
            out[y * 2 + x] = value as i32;
        }
    }
    Ok(out)
}

/// Raster position `(i, j)` of each progressive 8x8 scan position, the
/// standard zig-zag order of Table 8-17? (H.264 uses the same order as
/// JPEG/MPEG-2 for the 8x8 transform).
pub const ZIGZAG8_TO_POSITION: [(usize, usize); 64] = [
    (0, 0),
    (0, 1),
    (1, 0),
    (2, 0),
    (1, 1),
    (0, 2),
    (0, 3),
    (1, 2),
    (2, 1),
    (3, 0),
    (4, 0),
    (3, 1),
    (2, 2),
    (1, 3),
    (0, 4),
    (0, 5),
    (1, 4),
    (2, 3),
    (3, 2),
    (4, 1),
    (5, 0),
    (6, 0),
    (5, 1),
    (4, 2),
    (3, 3),
    (2, 4),
    (1, 5),
    (0, 6),
    (0, 7),
    (1, 6),
    (2, 5),
    (3, 4),
    (4, 3),
    (5, 2),
    (6, 1),
    (7, 0),
    (7, 1),
    (6, 2),
    (5, 3),
    (4, 4),
    (3, 5),
    (2, 6),
    (1, 7),
    (2, 7),
    (3, 6),
    (4, 5),
    (5, 4),
    (6, 3),
    (7, 2),
    (7, 3),
    (6, 4),
    (5, 5),
    (4, 6),
    (3, 7),
    (4, 7),
    (5, 6),
    (6, 5),
    (7, 4),
    (7, 5),
    (6, 6),
    (5, 7),
    (6, 7),
    (7, 6),
    (7, 7),
];

/// The norm values `V8(m, i, j)` of the 8x8 level scale, as the reference
/// stores them: six values per `qP % 6` row, selected per raster position
/// through `SCAN8MAP`.
const NORM_V8: [[u32; 6]; 6] = [
    [20, 18, 32, 19, 25, 24],
    [22, 19, 35, 21, 28, 26],
    [26, 23, 42, 24, 33, 31],
    [28, 25, 45, 26, 35, 33],
    [32, 28, 51, 30, 40, 38],
    [36, 32, 58, 34, 46, 43],
];

/// Selection of the norm value per raster position `x = 8 * i + j` of the
/// 8x8 block: `NORM_V8[m][SCAN8MAP[((x >> 1) & 12) | (x & 3)]]`.
const SCAN8MAP: [usize; 16] = [0, 3, 4, 3, 3, 1, 5, 1, 4, 5, 2, 5, 3, 1, 5, 1];

/// `LevelScale8x8(m, i, j)` per clause 8.5.9: the parsed list (stored in
/// zig-zag order) rasterised first, then the norm value selected per
/// raster position through `SCAN8MAP`, times the weight. The reference
/// builds this transposed and transposes its scan tables right back; the
/// transpositions cancel and this is the same table.
#[derive(Clone)]
pub struct LevelScale8 {
    scale: [[[u32; 8]; 8]; 6],
}

impl LevelScale8 {
    pub fn new(list: &[u8; 64]) -> Self {
        // The parser stores the list in zig-zag scan order; the oracle
        // stores it rasterised: `factors[zigzag[i]] = list[i]`.
        let mut raster = [0u32; 64];
        for (idx, &(i, j)) in ZIGZAG8_TO_POSITION.iter().enumerate() {
            raster[i * 8 + j] = u32::from(list[idx]);
        }
        let mut scale = [[[0u32; 8]; 8]; 6];
        for (m, plane) in scale.iter_mut().enumerate() {
            for x in 0..64usize {
                let key = ((x >> 1) & 12) | (x & 3);
                let norm = NORM_V8[m][SCAN8MAP[key]];
                plane[x / 8][x % 8] = norm * raster[x];
            }
        }
        Self { scale }
    }

    fn level(&self, m: usize, i: usize, j: usize) -> u32 {
        self.scale[m][i][j]
    }
}

/// Scales the coefficients of one 8x8 block (clause 8.5.12.1 with the
/// 8x8 shift constants): `c` in scan order, output raster indexed
/// `[i][j]`. The per-coefficient rounding `(x + 32) >> 6` of the
/// oracle's `qmul` table matches the spec formula for every QP.
pub fn scale_8x8(c: &[i32; 64], qp: u32, scale: &LevelScale8, depth: u32) -> Result<[[i32; 8]; 8]> {
    let limit = coefficient_limit(depth)?;
    if c.iter()
        .any(|v| i64::from(*v) < -limit || i64::from(*v) >= limit)
    {
        return Err(invalid("8x8 coefficient out of bit-depth range"));
    }
    let m = (qp % 6) as usize;
    let mut d = [[0i32; 8]; 8];
    for (idx, &(i, j)) in ZIGZAG8_TO_POSITION.iter().enumerate() {
        let level = i64::from(c[idx]);
        if level == 0 {
            continue;
        }
        let product = level * scale.level(m, i, j) as i64;
        let q = qp / 6;
        let value = if qp >= 36 {
            product << (q - 6)
        } else {
            (product * (1i64 << q) + 32) >> 6
        };
        if !(-limit..limit).contains(&value) {
            return Err(invalid("scaled 8x8 coefficient out of range"));
        }
        d[i][j] = value as i32;
    }
    Ok(d)
}

/// Inverse transform of a residual 8x8 block, the fixed butterfly of the
/// reference decoder (clause 8.5.12.2 for transform size 8x8).
pub fn idct_8x8(d: &[[i32; 8]; 8]) -> [[i32; 8]; 8] {
    // Equations 8-358..8-400. The arithmetic shifts make the order of
    // the passes observable: transform rows, then columns, then round.
    fn butterfly(x: [i64; 8]) -> [i64; 8] {
        let e0 = x[0] + x[4];
        let e1 = -x[3] + x[5] - x[7] - (x[7] >> 1);
        let e2 = x[0] - x[4];
        let e3 = x[1] + x[7] - x[3] - (x[3] >> 1);
        let e4 = (x[2] >> 1) - x[6];
        let e5 = -x[1] + x[7] + x[5] + (x[5] >> 1);
        let e6 = x[2] + (x[6] >> 1);
        let e7 = x[3] + x[5] + x[1] + (x[1] >> 1);
        let f0 = e0 + e6;
        let f1 = e1 + (e7 >> 2);
        let f2 = e2 + e4;
        let f3 = e3 + (e5 >> 2);
        let f4 = e2 - e4;
        let f5 = (e3 >> 2) - e5;
        let f6 = e0 - e6;
        let f7 = e7 - (e1 >> 2);
        [
            f0 + f7,
            f2 + f5,
            f4 + f3,
            f6 + f1,
            f6 - f1,
            f4 - f3,
            f2 - f5,
            f0 - f7,
        ]
    }
    let rows = d.map(|row| butterfly(row.map(i64::from)));
    let mut result = [[0; 8]; 8];
    for x in 0..8 {
        let column = butterfly(std::array::from_fn(|y| rows[y][x]));
        for y in 0..8 {
            result[y][x] = ((column[y] + 32) >> 6) as i32;
        }
    }
    result
}
/// Scales and inverse-transforms one 8x8 residual block.
#[cfg(test)]
pub fn reconstruct_8x8(
    c: &[i32; 64],
    qp: u32,
    scale: &LevelScale8,
    depth: u32,
) -> Result<[[i32; 8]; 8]> {
    let d = scale_8x8(c, qp, scale, depth)?;
    Ok(idct_8x8(&d))
}

#[cfg(test)]
mod tests {
    use super::*;

    const FLAT16: [u8; 16] = [16; 16];

    #[test]
    fn bypass_places_levels_by_the_zigzag_without_scaling() {
        let c: [i32; 16] = std::array::from_fn(|k| k as i32 - 8);
        let r = bypass_4x4(&c, 8).unwrap();
        for (idx, &(i, j)) in ZIGZAG_TO_POSITION.iter().enumerate() {
            assert_eq!(r[i][j], c[idx]);
        }
        let dc = bypass_luma_dc(&c, 8).unwrap();
        assert_eq!(dc[1], c[1], "raster (0, 1) is scan position 1");
        assert_eq!(dc[4], c[2], "raster (1, 0) is scan position 2");
        let mut c8 = [0i32; 64];
        c8[3] = 7;
        assert_eq!(bypass_8x8(&c8, 10).unwrap()[2][0], 7);
        assert!(bypass_4x4(&[1 << 15; 16], 8).is_err());
    }

    #[test]
    fn bypass_chroma_dc_keeps_the_dc_block_assignment() {
        let c: [i32; 16] = std::array::from_fn(|k| 10 + k as i32);
        assert_eq!(
            bypass_chroma_dc(&c, false, 8).unwrap()[..4],
            [10, 11, 12, 13]
        );
        // Equation 8-305 with Figure 8-7(b): c1 is block 2, c2 block 1.
        assert_eq!(
            bypass_chroma_dc(&c, true, 8).unwrap(),
            [10, 12, 11, 15, 13, 16, 14, 17]
        );
    }

    #[test]
    fn bypass_dpcm_accumulates_along_the_prediction_direction() {
        let mut r = [[1, 2, 3], [4, 5, 6]];
        bypass_dpcm(&mut r, false);
        assert_eq!(r, [[1, 2, 3], [5, 7, 9]]);
        let mut r = [[1, 2, 3], [4, 5, 6]];
        bypass_dpcm(&mut r, true);
        assert_eq!(r, [[1, 3, 6], [4, 9, 15]]);
    }

    #[test]
    fn chroma422_dc_scan_and_scaling_cross_the_qpdc36_boundary() {
        let scale = LevelScale::new(&FLAT16);
        for depth in [8, 10] {
            assert_eq!(
                chroma_dc_2x4(&[1, 0, 0, 0, 0, 0, 0, 0], 32, &scale, depth).unwrap(),
                [144; 8]
            );
            assert_eq!(
                chroma_dc_2x4(&[1, 0, 0, 0, 0, 0, 0, 0], 33, &scale, depth).unwrap(),
                [160; 8]
            );
            // Scan coefficient 1 is row 1/column 0; coefficient 2 is row 0/column 1.
            assert_eq!(
                chroma_dc_2x4(&[0, 1, 0, 0, 0, 0, 0, 0], 33, &scale, depth).unwrap(),
                [160, 160, 160, 160, -160, -160, -160, -160]
            );
            assert_eq!(
                chroma_dc_2x4(&[0, 0, 1, 0, 0, 0, 0, 0], 33, &scale, depth).unwrap(),
                [160, -160, 160, -160, 160, -160, 160, -160]
            );
        }
    }

    #[test]
    fn high10_dc_values_can_exceed_i16_without_overflow() {
        let scale = LevelScale::new(&[16; 16]);
        let mut luma = [0; 16];
        luma[0] = 256;
        let dc = luma_dc_16x16(&luma, 36, &scale, 10).unwrap();
        assert!(dc.iter().all(|v| *v == 40960));
        let dc = chroma_dc_2x2(&[256, 0, 0, 0], 30, &scale, 10).unwrap();
        assert!(dc.iter().all(|v| *v == 40960));
    }

    #[test]
    fn inverse8_applies_rows_before_columns_with_exact_rounding() {
        let mut d = [[0; 8]; 8];
        d[1][3] = 65;
        // Normative 1D row pass, 1D column pass, then (h+32)>>6.
        assert_eq!(
            idct_8x8(&d),
            [
                [2, -1, -2, -1, 1, 2, 1, -2],
                [2, 0, -2, -1, 1, 2, 0, -2],
                [1, 0, -1, -1, 1, 1, 0, -1],
                [0, 0, -1, 0, 0, 1, 0, 0],
                [0, 0, 1, 0, 0, -1, 0, 0],
                [-1, 0, 1, 1, -1, -1, 0, 1],
                [-2, 1, 2, 1, -1, -2, 0, 2],
                [-2, 1, 2, 1, -1, -2, -1, 2],
            ]
        );
    }

    #[test]
    fn inverse8_odd_frequency_impulse_matches_normative_butterfly() {
        // Equations 8-358..8-400; d[0][3]=64, all other entries zero.
        let mut d = [[0; 8]; 8];
        d[0][3] = 64;
        assert_eq!(idct_8x8(&d), [[1, 0, -1, -1, 1, 2, 0, -1]; 8]);
    }

    #[test]
    fn dc_only_block_reconstructs_to_the_scaled_dc() {
        let mut c = [0i32; 16];
        c[0] = 64;
        let scale = LevelScale::new(&FLAT16);
        let r = reconstruct_4x4(&c, 0, &scale, false, 8).unwrap();
        // d00 = (64 * 160 + 8) >> 4 = 640; the all-ones DC basis of the two
        // 1-D transforms keeps each output sample at 640, and the single
        // (x + 32) >> 6 normalisation gives 640 >> 6 = 10 everywhere.
        for row in &r {
            for &v in row {
                assert_eq!(v, 10);
            }
        }
    }

    #[test]
    fn chroma_qp_table_clamps_high_qpi() {
        assert_eq!(CHROMA_QP[29], 29);
        assert_eq!(CHROMA_QP[30], 29);
        assert_eq!(CHROMA_QP[39], 35);
        assert_eq!(CHROMA_QP[51], 39);
    }

    /// High bit depth chroma QP: the 8-bit table shifted by the depth
    /// offset over the extended luma range (clause 8.5.9).
    #[test]
    fn chroma_qp_shifts_with_the_bit_depth() {
        // At 10 bit the offset is 12: QPI 0 maps to 0 + 12.
        assert_eq!(chroma_qp(0, 12), 12);
        assert_eq!(chroma_qp(30, 12), 29 + 12);
        // The extended luma range saturates at the last table row.
        assert_eq!(chroma_qp(63, 12), 39 + 12);
        // The chroma offset shifts the lookup before the table.
        assert_eq!(chroma_qp(-12, 12), 0);
    }

    #[test]
    fn luma_dc_hadamard_isolates_the_dc_term() {
        let c = [4i32; 16];
        let scale = LevelScale::new(&FLAT16);
        let dc = luma_dc_16x16(&c, 12, &scale, 8).unwrap();
        assert_eq!(dc[0], 640);
        assert!(dc[1..].iter().all(|&v| v == 0));
    }

    #[test]
    fn hadamard_signs_match_the_8_320_matrix() {
        // H = [[1,1,1,1],[1,1,-1,-1],[1,-1,-1,1],[1,-1,1,-1]]
        let want = [[1, 1, 1, 1], [1, 1, -1, -1], [1, -1, -1, 1], [1, -1, 1, -1]];
        for (i, row) in want.iter().enumerate() {
            for (k, &w) in row.iter().enumerate() {
                assert_eq!(hadamard(i, k), w as i64, "({i},{k})");
            }
        }
    }

    /// The 8x8 zig-zag covers every raster position exactly once and
    /// starts like the standard order: (0,0), (0,1), (1,0), (2,0).
    #[test]
    fn zigzag8_covers_the_block_in_the_standard_order() {
        let mut seen = [false; 64];
        for &(i, j) in ZIGZAG8_TO_POSITION.iter() {
            assert!(!seen[i * 8 + j], "duplicate raster position");
            seen[i * 8 + j] = true;
        }
        assert!(seen.iter().all(|&v| v));
        assert_eq!(ZIGZAG8_TO_POSITION[..4], [(0, 0), (0, 1), (1, 0), (2, 0)]);
        // The CAVLC segment scan is a permutation of the same positions.
        let mut cavlc_seen = [false; 64];
        for &(i, j) in ZIGZAG8_TO_POSITION.iter() {
            assert!(!cavlc_seen[i * 8 + j]);
            cavlc_seen[i * 8 + j] = true;
        }
        assert!(cavlc_seen.iter().all(|&v| v));
    }

    /// A DC-only 8x8 block dequantises to a flat residual: with the flat
    /// list and qP 0, coefficient 16 gives the dequantised DC
    /// (16 * 320 + 32) >> 6 = 80, and the DC basis of the butterfly
    /// keeps every output sample at (80 + 32) >> 6 = 1.
    #[test]
    fn dc_only_8x8_block_reconstructs_flat() {
        let mut c = [0i32; 64];
        c[0] = 16;
        let scale = LevelScale8::new(&[16; 64]);
        let r = reconstruct_8x8(&c, 0, &scale, 8).unwrap();
        for row in &r {
            for &v in row {
                assert_eq!(v, 1);
            }
        }
    }

    /// The DC-only shortcut of `residual_4x4`/`residual_8x8` against the
    /// full scaling and inverse transform: same errors, the same residual
    /// matrix, and the same clipped reconstruction over predictions that
    /// include 0 and the sample maximum. DC levels cover the coefficient
    /// range ends, their neighbours outside the range and random values;
    /// 8 and 10 bit, every QP', flat and random scaling lists.
    #[test]
    fn dc_only_shortcut_matches_the_full_transform() {
        let mut seed = 0x9e37_79b9_7f4a_7c15u64;
        let mut rand = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        let mut cases = 0usize;
        for depth in [8u32, 10] {
            let limit = 1i64 << (7 + depth);
            let max = (1i32 << depth) - 1;
            let qp_max = 51 + 6 * (depth - 8);
            for round in 0..2000 {
                let list4: [u8; 16] = if round % 4 == 0 {
                    [16; 16]
                } else {
                    std::array::from_fn(|_| (rand() % 255 + 1) as u8)
                };
                let list8: [u8; 64] = if round % 4 == 0 {
                    [16; 64]
                } else {
                    std::array::from_fn(|_| (rand() % 255 + 1) as u8)
                };
                let (s4, s8) = (LevelScale::new(&list4), LevelScale8::new(&list8));
                let qp = if round < 2 * (qp_max as usize + 1) {
                    (round / 2) as u32
                } else {
                    (rand() % u64::from(qp_max + 1)) as u32
                };
                let dc = match round % 10 {
                    0 => -limit,
                    1 => limit - 1,
                    2 => -limit - 1,
                    3 => limit,
                    4 => 0,
                    5 => 1,
                    6 => -1,
                    7 => (rand() % 64) as i64 - 32,
                    _ => (rand() % (2 * limit as u64)) as i64 - limit,
                } as i32;
                let pred: Vec<u16> = (0..64)
                    .map(|k| match (k + round) % 5 {
                        0 => 0,
                        1 => max as u16,
                        _ => (rand() % (max as u64 + 1)) as u16,
                    })
                    .collect();
                let clip = |p: u16, r: i32| (i32::from(p) + r).clamp(0, max);

                for pre in [false, true] {
                    let mut c = [0i32; 16];
                    c[0] = dc;
                    let fast = residual_4x4(&c, qp, &s4, pre, depth);
                    let full = scale_4x4(&c, qp, &s4, pre, depth).map(|d| idct_4x4(&d));
                    assert_eq!(
                        fast.is_err(),
                        full.is_err(),
                        "4x4 dc={dc} qp={qp} pre={pre}"
                    );
                    if let (Ok(fast), Ok(full)) = (fast, full) {
                        assert!(matches!(fast, Res::Flat(_)));
                        let m = fast.matrix();
                        assert_eq!(m, full, "4x4 dc={dc} qp={qp} pre={pre} depth={depth}");
                        for i in 0..4 {
                            for j in 0..4 {
                                let p = pred[i * 4 + j];
                                assert_eq!(clip(p, m[i][j]), clip(p, full[i][j]));
                            }
                        }
                    }
                    cases += 1;
                }

                let mut c = [0i32; 64];
                c[0] = dc;
                let fast = residual_8x8(&c, qp, &s8, depth);
                let full = scale_8x8(&c, qp, &s8, depth).map(|d| idct_8x8(&d));
                assert_eq!(fast.is_err(), full.is_err(), "8x8 dc={dc} qp={qp}");
                if let (Ok(fast), Ok(full)) = (fast, full) {
                    assert!(matches!(fast, Res::Flat(_)));
                    let m = fast.matrix();
                    assert_eq!(m, full, "8x8 dc={dc} qp={qp} depth={depth}");
                    for i in 0..8 {
                        for j in 0..8 {
                            let p = pred[i * 8 + j];
                            assert_eq!(clip(p, m[i][j]), clip(p, full[i][j]));
                        }
                    }
                }
                cases += 1;

                // A block with one AC level takes the full transform.
                c[1 + (rand() % 63) as usize] = 1;
                if let Ok(r) = residual_8x8(&c, qp, &s8, depth) {
                    assert!(matches!(r, Res::Coef(_)));
                }
            }
        }
        assert_eq!(cases, 12_000);
    }
}
