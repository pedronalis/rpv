pub fn md5(data: &[u8]) -> String {
    // Delegated to a tiny local implementation kept in the example helper.
    let mut msg = data.to_vec();
    let bits = (data.len() as u64) * 8;
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bits.to_le_bytes());
    let mut h: [u32; 4] = [0x67452301, 0xefcdab89, 0x98badcfe, 0x10325476];
    const S: [u32; 64] = [
        7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 5, 9, 14, 20, 5, 9, 14, 20, 5,
        9, 14, 20, 5, 9, 14, 20, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 6, 10,
        15, 21, 6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21,
    ];
    let k: Vec<u32> = (0..64)
        .map(|i| ((i as f64 + 1.0).sin().abs() * 4294967296.0) as u32)
        .collect();
    for c in msg.chunks(64) {
        let mut m = [0u32; 16];
        for (i, v) in m.iter_mut().enumerate() {
            *v = u32::from_le_bytes(c[i * 4..i * 4 + 4].try_into().unwrap());
        }
        let (mut a, mut b, mut cc, mut d) = (h[0], h[1], h[2], h[3]);
        for i in 0..64 {
            let (f, g) = match i / 16 {
                0 => ((b & cc) | (!b & d), i),
                1 => ((d & b) | (!d & cc), (5 * i + 1) % 16),
                2 => (b ^ cc ^ d, (3 * i + 5) % 16),
                _ => (cc ^ (b | !d), (7 * i) % 16),
            };
            let t = f.wrapping_add(a).wrapping_add(k[i]).wrapping_add(m[g]);
            a = d;
            d = cc;
            cc = b;
            b = b.wrapping_add(t.rotate_left(S[i]));
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(cc);
        h[3] = h[3].wrapping_add(d);
    }
    let mut out = [0u8; 16];
    for (i, v) in h.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&v.to_le_bytes());
    }
    out.iter().map(|b| format!("{b:02x}")).collect()
}

pub fn pack(f: &rpv_core::VideoFrame) -> Vec<u8> {
    use rpv_core::PixelFormat;
    let (sx, sy, bytes) = match f.format {
        PixelFormat::Yuv420p => (2, 2, 1),
        PixelFormat::Yuv420p10 => (2, 2, 2),
        PixelFormat::Yuv420p12 => (2, 2, 2),
        PixelFormat::Yuv422p => (2, 1, 1),
        PixelFormat::Yuv422p10 => (2, 1, 2),
        PixelFormat::Yuv422p12 => (2, 1, 2),
        PixelFormat::Yuv440p => (1, 2, 1),
        PixelFormat::Yuv440p10 => (1, 2, 2),
        PixelFormat::Yuv440p12 => (1, 2, 2),
        PixelFormat::Yuv444p => (1, 1, 1),
        PixelFormat::Yuv444p10 => (1, 1, 2),
        PixelFormat::Yuv444p12 => (1, 1, 2),
        _ => panic!("unexpected VP9 output format {:?}", f.format),
    };
    let (w, h) = (f.width as usize, f.height as usize);
    let mut out = Vec::new();
    for (i, p) in f.planes.iter().enumerate() {
        let (pw, ph) = if i == 0 {
            (w, h)
        } else {
            (w.div_ceil(sx), h.div_ceil(sy))
        };
        for row in 0..ph {
            let start = row * p.stride;
            out.extend_from_slice(&p.data[start..start + pw * bytes]);
        }
    }
    out
}
