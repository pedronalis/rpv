#![forbid(unsafe_code)]
//! Pure-Rust RFC 8032 Ed25519 signature verification (verify-only, zero external dependencies).
//!
//! Enforces strict canonical checks:
//! - Scalar `S < L` (rejects malleable signatures `S + k*L`).
//! - Encoded coordinates `y < p` and `(x == 0) => (sign == 0)` for both `pubkey` and `R`.
//! - Both `pubkey` and `R` decompress to valid curve points and are not small-order torsion points.
//! - Exact group equation `[S]B == R + [k mod L]A`.

// ---------------------------------------------------------------------------
// FIPS 180-4 SHA-512
// ---------------------------------------------------------------------------

#[rustfmt::skip]
const SHA512_K: [u64; 80] = [
    0x428a2f98d728ae22, 0x7137449123ef65cd, 0xb5c0fbcfec4d3b2f, 0xe9b5dba58189dbbc,
    0x3956c25bf348b538, 0x59f111f1b605d019, 0x923f82a4af194f9b, 0xab1c5ed5da6d8118,
    0xd807aa98a3030242, 0x12835b0145706fbe, 0x243185be4ee4b28c, 0x550c7dc3d5ffb4e2,
    0x72be5d74f27b896f, 0x80deb1fe3b1696b1, 0x9bdc06a725c71235, 0xc19bf174cf692694,
    0xe49b69c19ef14ad2, 0xefbe4786384f25e3, 0x0fc19dc68b8cd5b5, 0x240ca1cc77ac9c65,
    0x2de92c6f592b0275, 0x4a7484aa6ea6e483, 0x5cb0a9dcbd41fbd4, 0x76f988da831153b5,
    0x983e5152ee66dfab, 0xa831c66d2db43210, 0xb00327c898fb213f, 0xbf597fc7beef0ee4,
    0xc6e00bf33da88fc2, 0xd5a79147930aa725, 0x06ca6351e003826f, 0x142929670a0e6e70,
    0x27b70a8546d22ffc, 0x2e1b21385c26c926, 0x4d2c6dfc5ac42aed, 0x53380d139d95b3df,
    0x650a73548baf63de, 0x766a0abb3c77b2a8, 0x81c2c92e47edaee6, 0x92722c851482353b,
    0xa2bfe8a14cf10364, 0xa81a664bbc423001, 0xc24b8b70d0f89791, 0xc76c51a30654be30,
    0xd192e819d6ef5218, 0xd69906245565a910, 0xf40e35855771202a, 0x106aa07032bbd1b8,
    0x19a4c116b8d2d0c8, 0x1e376c085141ab53, 0x2748774cdf8eeb99, 0x34b0bcb5e19b48a8,
    0x391c0cb3c5c95a63, 0x4ed8aa4ae3418acb, 0x5b9cca4f7763e373, 0x682e6ff3d6b2b8a3,
    0x748f82ee5defb2fc, 0x78a5636f43172f60, 0x84c87814a1f0ab72, 0x8cc702081a6439ec,
    0x90befffa23631e28, 0xa4506cebde82bde9, 0xbef9a3f7b2c67915, 0xc67178f2e372532b,
    0xca273eceea26619c, 0xd186b8c721c0c207, 0xeada7dd6cde0eb1e, 0xf57d4f7fee6ed178,
    0x06f067aa72176fba, 0x0a637dc5a2c898a6, 0x113f9804bef90dae, 0x1b710b35131c471b,
    0x28db77f523047d84, 0x32caab7b40c72493, 0x3c9ebe0a15c9bebc, 0x431d67c49c100d4c,
    0x4cc5d4becb3e42b6, 0x597f299cfc657e2a, 0x5fcb6fab3ad6faec, 0x6c44198c4a475817,
];

struct Sha512 {
    h: [u64; 8],
    buf: [u8; 128],
    buf_len: usize,
    total_len: u128,
}

impl Sha512 {
    fn new() -> Self {
        Self {
            h: [
                0x6a09e667f3bcc908,
                0xbb67ae8584caa73b,
                0x3c6ef372fe94f82b,
                0xa54ff53a5f1d36f1,
                0x510e527fade682d1,
                0x9b05688c2b3e6c1f,
                0x1f83d9abfb41bd6b,
                0x5be0cd19137e2179,
            ],
            buf: [0; 128],
            buf_len: 0,
            total_len: 0,
        }
    }

    fn compress(h: &mut [u64; 8], block: &[u8]) {
        let mut w = [0u64; 80];
        for (i, c) in block.as_chunks::<8>().0.iter().enumerate() {
            w[i] = u64::from_be_bytes(*c);
        }
        for i in 16..80 {
            let s0 = w[i - 15].rotate_right(1) ^ w[i - 15].rotate_right(8) ^ (w[i - 15] >> 7);
            let s1 = w[i - 2].rotate_right(19) ^ w[i - 2].rotate_right(61) ^ (w[i - 2] >> 6);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let mut v = *h;
        for i in 0..80 {
            let s1 = v[4].rotate_right(14) ^ v[4].rotate_right(18) ^ v[4].rotate_right(41);
            let ch = (v[4] & v[5]) ^ (!v[4] & v[6]);
            let t1 = v[7]
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(SHA512_K[i])
                .wrapping_add(w[i]);
            let s0 = v[0].rotate_right(28) ^ v[0].rotate_right(34) ^ v[0].rotate_right(39);
            let maj = (v[0] & v[1]) ^ (v[0] & v[2]) ^ (v[1] & v[2]);
            let t2 = s0.wrapping_add(maj);
            v = [
                t1.wrapping_add(t2),
                v[0],
                v[1],
                v[2],
                v[3].wrapping_add(t1),
                v[4],
                v[5],
                v[6],
            ];
        }
        for (a, b) in h.iter_mut().zip(v) {
            *a = a.wrapping_add(b);
        }
    }

    fn update(&mut self, mut data: &[u8]) {
        self.total_len = self.total_len.wrapping_add(data.len() as u128);
        if self.buf_len > 0 {
            let take = (128 - self.buf_len).min(data.len());
            self.buf[self.buf_len..self.buf_len + take].copy_from_slice(&data[..take]);
            self.buf_len += take;
            data = &data[take..];
            if self.buf_len == 128 {
                let block = self.buf;
                Self::compress(&mut self.h, &block);
                self.buf_len = 0;
            }
        }
        while data.len() >= 128 {
            Self::compress(&mut self.h, &data[..128]);
            data = &data[128..];
        }
        if !data.is_empty() {
            self.buf[..data.len()].copy_from_slice(data);
            self.buf_len = data.len();
        }
    }

    fn finish(mut self) -> [u8; 64] {
        let bits = self.total_len.wrapping_mul(8);
        self.update(&[0x80]);
        if self.buf_len > 112 {
            self.buf[self.buf_len..128].fill(0);
            let block = self.buf;
            Self::compress(&mut self.h, &block);
            self.buf_len = 0;
        }
        self.buf[self.buf_len..112].fill(0);
        self.buf[112..128].copy_from_slice(&bits.to_be_bytes());
        let block = self.buf;
        Self::compress(&mut self.h, &block);
        let mut out = [0u8; 64];
        for (i, word) in self.h.iter().enumerate() {
            out[i * 8..(i + 1) * 8].copy_from_slice(&word.to_be_bytes());
        }
        out
    }
}

// ---------------------------------------------------------------------------
// Field arithmetic over GF(2^255 - 19) using 5 x 51-bit limbs
// ---------------------------------------------------------------------------

const MASK51: u64 = (1u64 << 51) - 1;
const MASK51_128: u128 = (1u128 << 51) - 1;

/// Field element modulo `p = 2^255 - 19`, kept with every limb strictly `< 2^51`.
#[derive(Clone, Copy, Debug)]
struct Fe([u64; 5]);

const FE_ZERO: Fe = Fe([0, 0, 0, 0, 0]);
const FE_ONE: Fe = Fe([1, 0, 0, 0, 0]);

/// `d = -121665 / 121666 mod p`.
const FE_D: Fe = Fe([
    0x34dca135978a3,
    0x1a8283b156ebd,
    0x5e7a26001c029,
    0x739c663a03cbb,
    0x52036cee2b6ff,
]);

/// `2 * d mod p`.
const FE_2D: Fe = Fe([
    0x69b9426b2f159,
    0x35050762add7a,
    0x3cf44c0038052,
    0x6738cc7407977,
    0x2406d9dc56dff,
]);

/// `sqrt(-1) = 2^((p - 1) / 4) mod p`.
const FE_SQRT_M1: Fe = Fe([
    0x61b274a0ea0b0,
    0x0d5a5fc8f189d,
    0x7ef5e9cbd0c60,
    0x78595a6804c9e,
    0x2b8324804fc1d,
]);

impl Fe {
    #[inline]
    fn reduce(mut t: [u128; 5]) -> Self {
        for _ in 0..2 {
            let c = t[0] >> 51;
            t[0] &= MASK51_128;
            t[1] += c;
            let c = t[1] >> 51;
            t[1] &= MASK51_128;
            t[2] += c;
            let c = t[2] >> 51;
            t[2] &= MASK51_128;
            t[3] += c;
            let c = t[3] >> 51;
            t[3] &= MASK51_128;
            t[4] += c;
            let c = t[4] >> 51;
            t[4] &= MASK51_128;
            t[0] += c * 19;
        }
        let c = t[0] >> 51;
        t[0] &= MASK51_128;
        t[1] += c;
        Self([
            t[0] as u64,
            t[1] as u64,
            t[2] as u64,
            t[3] as u64,
            t[4] as u64,
        ])
    }

    fn add(self, rhs: Self) -> Self {
        Self::reduce([
            u128::from(self.0[0]) + u128::from(rhs.0[0]),
            u128::from(self.0[1]) + u128::from(rhs.0[1]),
            u128::from(self.0[2]) + u128::from(rhs.0[2]),
            u128::from(self.0[3]) + u128::from(rhs.0[3]),
            u128::from(self.0[4]) + u128::from(rhs.0[4]),
        ])
    }

    fn sub(self, rhs: Self) -> Self {
        const TWO_P0: u128 = 2 * ((1u128 << 51) - 19);
        const TWO_PI: u128 = 2 * ((1u128 << 51) - 1);
        Self::reduce([
            u128::from(self.0[0]) + TWO_P0 - u128::from(rhs.0[0]),
            u128::from(self.0[1]) + TWO_PI - u128::from(rhs.0[1]),
            u128::from(self.0[2]) + TWO_PI - u128::from(rhs.0[2]),
            u128::from(self.0[3]) + TWO_PI - u128::from(rhs.0[3]),
            u128::from(self.0[4]) + TWO_PI - u128::from(rhs.0[4]),
        ])
    }

    fn neg(self) -> Self {
        FE_ZERO.sub(self)
    }

    fn mul(self, rhs: Self) -> Self {
        let a: [u128; 5] = self.0.map(u128::from);
        let b: [u128; 5] = rhs.0.map(u128::from);
        let t0 = a[0] * b[0] + 19 * (a[1] * b[4] + a[2] * b[3] + a[3] * b[2] + a[4] * b[1]);
        let t1 = a[0] * b[1] + a[1] * b[0] + 19 * (a[2] * b[4] + a[3] * b[3] + a[4] * b[2]);
        let t2 = a[0] * b[2] + a[1] * b[1] + a[2] * b[0] + 19 * (a[3] * b[4] + a[4] * b[3]);
        let t3 = a[0] * b[3] + a[1] * b[2] + a[2] * b[1] + a[3] * b[0] + 19 * (a[4] * b[4]);
        let t4 = a[0] * b[4] + a[1] * b[3] + a[2] * b[2] + a[3] * b[1] + a[4] * b[0];
        Self::reduce([t0, t1, t2, t3, t4])
    }

    fn sq(self) -> Self {
        self.mul(self)
    }

    /// Computes `self^exp mod p` where `exp` is a little-endian 256-bit integer.
    fn pow_le(self, exp: &[u8; 32]) -> Self {
        let mut acc = FE_ONE;
        for byte in exp.iter().rev() {
            for bit in (0..8).rev() {
                acc = acc.sq();
                if (byte >> bit) & 1 == 1 {
                    acc = acc.mul(self);
                }
            }
        }
        acc
    }

    /// Canonical 32-byte little-endian representation in `[0, p - 1]`.
    fn to_bytes(self) -> [u8; 32] {
        let mut t = self.0;
        let mut q = (t[0] + 19) >> 51;
        q = (t[1] + q) >> 51;
        q = (t[2] + q) >> 51;
        q = (t[3] + q) >> 51;
        q = (t[4] + q) >> 51;

        t[0] += 19 * q;
        let c = t[0] >> 51;
        t[0] &= MASK51;
        t[1] += c;
        let c = t[1] >> 51;
        t[1] &= MASK51;
        t[2] += c;
        let c = t[2] >> 51;
        t[2] &= MASK51;
        t[3] += c;
        let c = t[3] >> 51;
        t[3] &= MASK51;
        t[4] = (t[4] + c) & MASK51;

        let w0 = t[0] | (t[1] << 51);
        let w1 = (t[1] >> 13) | (t[2] << 38);
        let w2 = (t[2] >> 26) | (t[3] << 25);
        let w3 = (t[3] >> 39) | (t[4] << 12);

        let mut out = [0u8; 32];
        out[0..8].copy_from_slice(&w0.to_le_bytes());
        out[8..16].copy_from_slice(&w1.to_le_bytes());
        out[16..24].copy_from_slice(&w2.to_le_bytes());
        out[24..32].copy_from_slice(&w3.to_le_bytes());
        out
    }

    fn eq_mod_p(self, other: Self) -> bool {
        self.to_bytes() == other.to_bytes()
    }

    /// Parses canonical `y < p` from a 32-byte compressed point (ignoring bit 255, the `x` sign bit).
    fn from_canonical_y(bytes: &[u8; 32]) -> Option<Self> {
        // Reject non-canonical y in [p, 2^255 - 1] where p = [0xed, 0xff, ..., 0xff, 0x7f].
        if (bytes[31] & 0x7f) == 0x7f && bytes[1..31].iter().all(|&b| b == 0xff) && bytes[0] >= 0xed
        {
            return None;
        }
        let mut clean = *bytes;
        clean[31] &= 0x7f;
        let w0 = u64::from_le_bytes(clean[0..8].try_into().ok()?);
        let w1 = u64::from_le_bytes(clean[8..16].try_into().ok()?);
        let w2 = u64::from_le_bytes(clean[16..24].try_into().ok()?);
        let w3 = u64::from_le_bytes(clean[24..32].try_into().ok()?);
        Some(Self([
            w0 & MASK51,
            ((w0 >> 51) | (w1 << 13)) & MASK51,
            ((w1 >> 38) | (w2 << 26)) & MASK51,
            ((w2 >> 25) | (w3 << 39)) & MASK51,
            (w3 >> 12) & MASK51,
        ]))
    }
}

// ---------------------------------------------------------------------------
// Extended twisted Edwards curve Ed25519
// ---------------------------------------------------------------------------

/// Group order `L = 2^252 + 27742317777372353535851937790883648493` (little-endian `u64` limbs).
const L_LIMBS: [u64; 4] = [
    0x5812631a5cf5d3ed,
    0x14def9dea2f79cd6,
    0x0000000000000000,
    0x1000000000000000,
];

/// `(p - 5) / 8 = 2^252 - 3` in little-endian bytes, for square-root computation.
const EXP_P_MINUS_5_OVER_8: [u8; 32] = [
    0xfd, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff,
    0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x0f,
];

#[derive(Clone, Copy, Debug)]
struct Point {
    x: Fe,
    y: Fe,
    z: Fe,
    t: Fe,
}

const IDENTITY: Point = Point {
    x: FE_ZERO,
    y: FE_ONE,
    z: FE_ONE,
    t: FE_ZERO,
};

const BASEPOINT: Point = Point {
    x: Fe([
        0x62d608f25d51a,
        0x412a4b4f6592a,
        0x75b7171a4b31d,
        0x1ff60527118fe,
        0x216936d3cd6e5,
    ]),
    y: Fe([
        0x6666666666658,
        0x4cccccccccccc,
        0x1999999999999,
        0x3333333333333,
        0x6666666666666,
    ]),
    z: FE_ONE,
    t: Fe([
        0x68ab3a5b7dda3,
        0x00eea2a5eadbb,
        0x2af8df483c27e,
        0x332b375274732,
        0x67875f0fd78b7,
    ]),
};

impl Point {
    /// RFC 8032 §5.1.3 point decompression with strict canonical `y < p` and `x == 0 => sign == 0`.
    fn decompress(bytes: &[u8; 32]) -> Option<Self> {
        let y = Fe::from_canonical_y(bytes)?;
        let sign = (bytes[31] >> 7) & 1;

        let y2 = y.sq();
        let u = y2.sub(FE_ONE);
        let v = FE_D.mul(y2).add(FE_ONE);
        let v3 = v.sq().mul(v);
        let v7 = v3.sq().mul(v);

        let mut x = u.mul(v3).mul(u.mul(v7).pow_le(&EXP_P_MINUS_5_OVER_8));
        let vx2 = v.mul(x.sq());
        if !vx2.eq_mod_p(u) {
            if vx2.eq_mod_p(u.neg()) {
                x = x.mul(FE_SQRT_M1);
            } else {
                return None;
            }
        }

        let x_bytes = x.to_bytes();
        if x_bytes == [0u8; 32] && sign == 1 {
            return None;
        }
        if (x_bytes[0] & 1) != sign {
            x = x.neg();
        }

        Some(Self {
            x,
            y,
            z: FE_ONE,
            t: x.mul(y),
        })
    }

    /// Complete unified extended twisted Edwards addition (RFC 8032 §5.1.4).
    fn add(self, rhs: Self) -> Self {
        let a = self.y.sub(self.x).mul(rhs.y.sub(rhs.x));
        let b = self.y.add(self.x).mul(rhs.y.add(rhs.x));
        let c = self.t.mul(FE_2D).mul(rhs.t);
        let d = self.z.add(self.z).mul(rhs.z);
        let e = b.sub(a);
        let f = d.sub(c);
        let g = d.add(c);
        let h = b.add(a);
        Self {
            x: e.mul(f),
            y: g.mul(h),
            t: e.mul(h),
            z: f.mul(g),
        }
    }

    /// Dedicated extended twisted Edwards doubling (RFC 8032 §5.1.4).
    fn double(self) -> Self {
        let a = self.x.sq();
        let b = self.y.sq();
        let c = self.z.sq();
        let c = c.add(c);
        let h = a.add(b);
        let e = h.sub(self.x.add(self.y).sq());
        let g = a.sub(b);
        let f = c.add(g);
        Self {
            x: e.mul(f),
            y: g.mul(h),
            t: e.mul(h),
            z: f.mul(g),
        }
    }

    fn scalar_mul(self, scalar: &[u8; 32]) -> Self {
        let mut acc = IDENTITY;
        for byte in scalar.iter().rev() {
            for bit in (0..8).rev() {
                acc = acc.double();
                if (byte >> bit) & 1 == 1 {
                    acc = acc.add(self);
                }
            }
        }
        acc
    }

    fn eq_projective(self, other: Self) -> bool {
        self.x.mul(other.z).eq_mod_p(other.x.mul(self.z))
            && self.y.mul(other.z).eq_mod_p(other.y.mul(self.z))
    }

    fn is_identity(self) -> bool {
        self.x.eq_mod_p(FE_ZERO) && self.y.eq_mod_p(self.z)
    }

    /// True when the point lies in the 8-torsion subgroup (`8 * P == O`).
    fn is_small_order(self) -> bool {
        self.double().double().double().is_identity()
    }
}

// ---------------------------------------------------------------------------
// Scalar helpers mod L
// ---------------------------------------------------------------------------

fn limbs_ge(a: &[u64; 4], b: &[u64; 4]) -> bool {
    for i in (0..4).rev() {
        if a[i] != b[i] {
            return a[i] > b[i];
        }
    }
    true
}

fn limbs_sub(a: [u64; 4], b: [u64; 4]) -> [u64; 4] {
    let mut out = [0u64; 4];
    let mut borrow = 0u64;
    for i in 0..4 {
        let (d1, b1) = a[i].overflowing_sub(b[i]);
        let (d2, b2) = d1.overflowing_sub(borrow);
        out[i] = d2;
        borrow = u64::from(b1 || b2);
    }
    out
}

fn scalar_is_canonical(s: &[u8; 32]) -> bool {
    let limbs = [
        u64::from_le_bytes([s[0], s[1], s[2], s[3], s[4], s[5], s[6], s[7]]),
        u64::from_le_bytes([s[8], s[9], s[10], s[11], s[12], s[13], s[14], s[15]]),
        u64::from_le_bytes([s[16], s[17], s[18], s[19], s[20], s[21], s[22], s[23]]),
        u64::from_le_bytes([s[24], s[25], s[26], s[27], s[28], s[29], s[30], s[31]]),
    ];
    !limbs_ge(&limbs, &L_LIMBS)
}

/// Reduces a 512-bit little-endian integer modulo `L`.
fn reduce_mod_l(bytes: &[u8; 64]) -> [u8; 32] {
    let mut r = [0u64; 4];
    for bit_idx in (0..512).rev() {
        let bit = u64::from((bytes[bit_idx / 8] >> (bit_idx % 8)) & 1);
        let c0 = r[0] >> 63;
        let c1 = r[1] >> 63;
        let c2 = r[2] >> 63;
        r[0] = (r[0] << 1) | bit;
        r[1] = (r[1] << 1) | c0;
        r[2] = (r[2] << 1) | c1;
        r[3] = (r[3] << 1) | c2;
        if limbs_ge(&r, &L_LIMBS) {
            r = limbs_sub(r, L_LIMBS);
        }
    }
    let mut out = [0u8; 32];
    for (i, limb) in r.iter().enumerate() {
        out[i * 8..(i + 1) * 8].copy_from_slice(&limb.to_le_bytes());
    }
    out
}

/// Verifies an RFC 8032 Ed25519 signature strictly.
///
/// Returns `true` only if `pubkey` and `R` are canonical non-small-order Ed25519 points,
/// `S < L`, and `[S]B == R + [SHA-512(R || pubkey || message) mod L]pubkey`.
pub fn verify(pubkey: &[u8; 32], message: &[u8], signature: &[u8; 64]) -> bool {
    let r_bytes: [u8; 32] = match signature[0..32].try_into() {
        Ok(b) => b,
        Err(_) => return false,
    };
    let s_bytes: [u8; 32] = match signature[32..64].try_into() {
        Ok(b) => b,
        Err(_) => return false,
    };
    if !scalar_is_canonical(&s_bytes) {
        return false;
    }

    let Some(a_point) = Point::decompress(pubkey) else {
        return false;
    };
    if a_point.is_small_order() {
        return false;
    }

    let Some(r_point) = Point::decompress(&r_bytes) else {
        return false;
    };
    if r_point.is_small_order() {
        return false;
    }

    let mut hasher = Sha512::new();
    hasher.update(&r_bytes);
    hasher.update(pubkey);
    hasher.update(message);
    let digest = hasher.finish();
    let k = reduce_mod_l(&digest);

    let lhs = BASEPOINT.scalar_mul(&s_bytes);
    let rhs = r_point.add(a_point.scalar_mul(&k));
    lhs.eq_projective(rhs)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decode_hex(s: &str) -> Vec<u8> {
        let s: String = s.chars().filter(|c| !c.is_whitespace()).collect();
        assert_eq!(s.len() % 2, 0);
        (0..s.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
            .collect()
    }

    fn hex32(s: &str) -> [u8; 32] {
        decode_hex(s).try_into().unwrap()
    }

    fn hex64(s: &str) -> [u8; 64] {
        decode_hex(s).try_into().unwrap()
    }

    #[test]
    fn sha512_matches_fips_vectors() {
        let mut h = Sha512::new();
        h.update(b"abc");
        assert_eq!(
            h.finish(),
            hex64(
                "ddaf35a193617abacc417349ae20413112e6fa4e89a97ea20a9eeee64b55d39a\
                 2192992a274fc1a836ba3c23a3feebbd454d4423643ce80e2a9ac94fa54ca49f"
            )
        );

        let mut h_empty = Sha512::new();
        h_empty.update(b"");
        assert_eq!(
            h_empty.finish(),
            hex64(
                "cf83e1357eefb8bdf1542850d66d8007d620e4050b5715dc83f4a921d36ce9ce\
                 47d0d13c5d85f2b0ff8318d2877eec2f63b931bd47417a81a538327af927da3e"
            )
        );
    }

    #[test]
    fn basepoint_group_identities_hold() {
        assert!(BASEPOINT.double().eq_projective(BASEPOINT.add(BASEPOINT)));
        let mut l_bytes = [0u8; 32];
        for (i, limb) in L_LIMBS.iter().enumerate() {
            l_bytes[i * 8..(i + 1) * 8].copy_from_slice(&limb.to_le_bytes());
        }
        assert!(BASEPOINT.scalar_mul(&l_bytes).is_identity());
    }

    #[test]
    fn rfc8032_section_7_1_vectors_verify() {
        // TEST 1 (empty message)
        let pk1 = hex32("d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a");
        let sig1 = hex64(
            "e5564300c360ac729086e2cc806e828a84877f1eb8e5d974d873e06522490155\
             5fb8821590a33bacc61e39701cf9b46bd25bf5f0595bbe24655141438e7a100b",
        );
        assert!(verify(&pk1, b"", &sig1));

        // TEST 2 (1-byte message 0x72)
        let pk2 = hex32("3d4017c3e843895a92b70aa74d1b7ebc9c982ccf2ec4968cc0cd55f12af4660c");
        let sig2 = hex64(
            "92a009a9f0d4cab8720e820b5f642540a2b27b5416503f8fb3762223ebdb69da\
             085ac1e43e15996e458f3613d0f11d8c387b2eaeb4302aeeb00d291612bb0c00",
        );
        assert!(verify(&pk2, &[0x72], &sig2));

        // TEST 3 (2-byte message 0xaf82)
        let pk3 = hex32("fc51cd8e6218a1a38da47ed00230f0580816ed13ba3303ac5deb911548908025");
        let sig3 = hex64(
            "6291d657deec24024827e69c3abe01a30ce548a284743a445e3680d7db5ac3ac\
             18ff9b538d16f290ae67f760984dc6594a7c15e9716ed28dc027beceea1ec40a",
        );
        assert!(verify(&pk3, &[0xaf, 0x82], &sig3));

        // TEST SHA(abc) (64-byte message)
        let pk4 = hex32("ec172b93ad5e563bf4932c70e1245034c35467ef2efd4d64ebf819683467e2bf");
        let msg4 = decode_hex(
            "ddaf35a193617abacc417349ae20413112e6fa4e89a97ea20a9eeee64b55d39a\
             2192992a274fc1a836ba3c23a3feebbd454d4423643ce80e2a9ac94fa54ca49f",
        );
        let sig4 = hex64(
            "dc2a4459e7369633a52b1bf277839a00201009a3efbf3ecb69bea2186c26b589\
             09351fc9ac90b3ecfdfbc7c66431e0303dca179c138ac17ad9bef1177331a704",
        );
        assert!(verify(&pk4, &msg4, &sig4));
    }

    #[test]
    fn rejects_flipped_bits_malleable_s_non_canonical_y_and_small_order() {
        let pk1 = hex32("d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a");
        let sig1 = hex64(
            "e5564300c360ac729086e2cc806e828a84877f1eb8e5d974d873e06522490155\
             5fb8821590a33bacc61e39701cf9b46bd25bf5f0595bbe24655141438e7a100b",
        );

        // Flipped bit in message, R, S, and pubkey
        assert!(!verify(&pk1, &[0x00], &sig1));
        let mut bad_r = sig1;
        bad_r[0] ^= 0x01;
        assert!(!verify(&pk1, b"", &bad_r));
        let mut bad_s = sig1;
        bad_s[32] ^= 0x01;
        assert!(!verify(&pk1, b"", &bad_s));
        let mut bad_pk = pk1;
        bad_pk[0] ^= 0x01;
        assert!(!verify(&bad_pk, b"", &sig1));

        // Malleable signature: S' = S + L (same point [S']B == [S]B, must be rejected!)
        let mut malleable = sig1;
        let mut s_limbs = [
            u64::from_le_bytes(sig1[32..40].try_into().unwrap()),
            u64::from_le_bytes(sig1[40..48].try_into().unwrap()),
            u64::from_le_bytes(sig1[48..56].try_into().unwrap()),
            u64::from_le_bytes(sig1[56..64].try_into().unwrap()),
        ];
        let mut carry = 0u64;
        for i in 0..4 {
            let (a, c1) = s_limbs[i].overflowing_add(L_LIMBS[i]);
            let (b, c2) = a.overflowing_add(carry);
            s_limbs[i] = b;
            carry = u64::from(c1 || c2);
        }
        assert_eq!(carry, 0);
        for (i, limb) in s_limbs.iter().enumerate() {
            malleable[32 + i * 8..32 + (i + 1) * 8].copy_from_slice(&limb.to_le_bytes());
        }
        assert!(!verify(&pk1, b"", &malleable));

        // Non-canonical y >= p (y = p = 2^255 - 19 and y = p + 1)
        let mut non_canon_p = [0xffu8; 32];
        non_canon_p[0] = 0xed;
        non_canon_p[31] = 0x7f;
        assert!(Point::decompress(&non_canon_p).is_none());
        let mut non_canon_p1 = non_canon_p;
        non_canon_p1[0] = 0xee;
        assert!(Point::decompress(&non_canon_p1).is_none());
        assert!(!verify(&non_canon_p, b"", &sig1));

        // x == 0 with sign bit set (y = 1, sign = 1 -> invalid canonical encoding)
        let mut neg_zero_identity = [0u8; 32];
        neg_zero_identity[0] = 1;
        neg_zero_identity[31] = 0x80;
        assert!(Point::decompress(&neg_zero_identity).is_none());

        // Small-order points: identity (y = 1) and order-2 point (y = p - 1)
        let mut identity_bytes = [0u8; 32];
        identity_bytes[0] = 1;
        let id_pt = Point::decompress(&identity_bytes).unwrap();
        assert!(id_pt.is_small_order());
        let mut zero_sig = [0u8; 64];
        zero_sig[0] = 1; // R = identity, S = 0 -> satisfies [0]B = O + [k]O without small-order check!
        assert!(!verify(&identity_bytes, b"forged", &zero_sig));

        let mut order2 = [0xffu8; 32];
        order2[0] = 0xec; // p - 1
        order2[31] = 0x7f;
        assert!(Point::decompress(&order2).unwrap().is_small_order());
        let mut sig_order2 = [0u8; 64];
        sig_order2[..32].copy_from_slice(&order2);
        assert!(!verify(&order2, b"forged", &sig_order2));
    }

    #[cfg(unix)]
    #[test]
    fn cross_checks_against_openssl_pkeyutl() {
        use std::process::Command;

        if Command::new("openssl").arg("version").output().is_err() {
            return;
        }
        let dir = std::env::temp_dir().join(format!("rpv-ed25519-openssl-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let pem = dir.join("key.pem");
        let msg_path = dir.join("msg.txt");
        let sig_path = dir.join("msg.sig");

        let msg = b"a1b2c3d4  rpv-x86_64.AppImage\ne5f60718  rpv-setup.exe\n";
        std::fs::write(&msg_path, msg).unwrap();

        let gen_out = Command::new("openssl")
            .args(["genpkey", "-algorithm", "ED25519", "-out"])
            .arg(&pem)
            .output()
            .unwrap();
        assert!(gen_out.status.success(), "openssl genpkey failed");

        let pub_der = Command::new("openssl")
            .args(["pkey", "-in"])
            .arg(&pem)
            .args(["-pubout", "-outform", "DER"])
            .output()
            .unwrap();
        assert!(pub_der.status.success());
        assert_eq!(pub_der.stdout.len(), 44);
        let pubkey: [u8; 32] = pub_der.stdout[12..44].try_into().unwrap();

        let sign = Command::new("openssl")
            .args(["pkeyutl", "-sign", "-inkey"])
            .arg(&pem)
            .args(["-rawin", "-in"])
            .arg(&msg_path)
            .args(["-out"])
            .arg(&sig_path)
            .output()
            .unwrap();
        assert!(sign.status.success(), "openssl pkeyutl -sign failed");
        let sig_vec = std::fs::read(&sig_path).unwrap();
        assert_eq!(sig_vec.len(), 64);
        let sig: [u8; 64] = sig_vec.try_into().unwrap();

        assert!(verify(&pubkey, msg, &sig));
        assert!(!verify(&pubkey, b"tampered", &sig));
        let mut bad_sig = sig;
        bad_sig[63] ^= 0x80;
        assert!(!verify(&pubkey, msg, &bad_sig));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
