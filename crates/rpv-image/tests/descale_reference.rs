use rpv_image::descale::{
    self, Descaled, Kernel, Native, choose, decide, descale, descale_exact, enlarge, errors,
    keep_source, native_width, sample,
};

/// Deterministic generator (xorshift64*), uniform in [0, 1).
struct Rng(u64);
impl Rng {
    fn next(&mut self) -> f64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        (self.0.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 11) as f64 / (1u64 << 53) as f64
    }
}

/// Anime-like picture in 10-bit codes, geometry in normalised coordinates so
/// the same scene renders at any size: smooth background, flat ellipses with
/// anti-aliased edges and dark strokes about `stroke` pixels wide; edges
/// ramp over `soft` pixels.
fn art(w: usize, h: usize, seed: u64, stroke: f64, soft: f64) -> Vec<f64> {
    let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
    let ellipses: Vec<[f64; 5]> = (0..10)
        .map(|_| {
            [
                rng.next(),
                rng.next(),
                0.05 + 0.25 * rng.next(),
                0.03 + 0.2 * rng.next(),
                250.0 + 600.0 * rng.next(),
            ]
        })
        .collect();
    let lines: Vec<[f64; 4]> = (0..16)
        .map(|_| [rng.next(), rng.next(), rng.next(), rng.next()])
        .collect();
    let mut out = vec![0.0; w * h];
    for y in 0..h {
        for x in 0..w {
            let u = (x as f64 + 0.5) / w as f64;
            let v = (y as f64 + 0.5) / h as f64;
            let mut c = 380.0 + 160.0 * u + 120.0 * v;
            for e in &ellipses {
                // Signed distance in pixels, approximated through the radial gradient.
                let (dx, dy) = ((u - e[0]) / e[2], (v - e[1]) / e[3]);
                let r = (dx * dx + dy * dy).sqrt();
                // |∇r| per pixel, so (r − 1)/|∇r| is the distance in pixels.
                let grad = ((dx / (e[2] * w as f64)).powi(2) + (dy / (e[3] * h as f64)).powi(2))
                    .sqrt()
                    / r.max(1e-9);
                let cover = (0.5 - (r - 1.0) / grad.max(1e-12) / soft).clamp(0.0, 1.0);
                c += (e[4] - c) * cover;
            }
            for l in &lines {
                let (px, py) = (u * w as f64, v * h as f64);
                let (ax, ay, bx, by) = (
                    l[0] * w as f64,
                    l[1] * h as f64,
                    l[2] * w as f64,
                    l[3] * h as f64,
                );
                let (vx, vy) = (bx - ax, by - ay);
                let t = (((px - ax) * vx + (py - ay) * vy) / (vx * vx + vy * vy).max(1e-9))
                    .clamp(0.0, 1.0);
                let d = ((px - ax - t * vx).powi(2) + (py - ay - t * vy).powi(2)).sqrt();
                let cover = ((stroke / 2.0 - d) / soft + 0.5).clamp(0.0, 1.0);
                c += (90.0 - c) * cover;
            }
            out[y * w + x] = c;
        }
    }
    out
}

const W: u32 = 128;
const H: u32 = 1080;

/// The scene drawn at `native` height (and its width) and enlarged to 1080.
fn upscaled(native: u32, kernel: Kernel, seed: u64) -> Vec<f64> {
    let (nw, span) = native_width(W, H, native);
    let d = Descaled {
        plane: art(nw as usize, native as usize, seed, 2.0, 1.0),
        width: nw,
        height: native,
        span,
    };
    enlarge(&d, W, H, kernel).unwrap()
}

fn quantize(p: &mut [f64]) {
    p.iter_mut().for_each(|v| *v = v.round().clamp(0.0, 1023.0));
}

fn detect_range(frames: &[Vec<f64>], heights: std::ops::RangeInclusive<u32>) -> descale::Detection {
    let samples: Vec<_> = frames
        .iter()
        .map(|f| sample(f, W, H, 10, 8).unwrap())
        .collect();
    decide(&errors(&choose(samples, descale::FRAMES), heights).unwrap())
}

#[test]
fn matrix_follows_the_prototype_convention() {
    // getnative_borda.py matrix(720, 1080, bilinear), row 0: x = -1/6, j0 = -1,
    // taps {-1, 0} -> weights {1/6, 5/6}, reflected to {1, 0}.
    let a = descale::matrix(720, 1080, Kernel::Bilinear).unwrap();
    assert_eq!(&a.index[..2], &[1, 0]);
    assert!((a.weight[0] - 1.0 / 6.0).abs() < 1e-12 && (a.weight[1] - 5.0 / 6.0).abs() < 1e-12);
    // Last row: x = 719.1666, taps {719, 720} -> 720 reflects to 2h-2-720 = 718.
    let last = 1079 * 2;
    assert_eq!(&a.index[last..last + 2], &[719, 718]);
    let b = descale::matrix(900, 1080, Kernel::Bicubic).unwrap();
    assert_eq!(b.taps, 4);
    for r in 0..1080 {
        let s: f64 = b.weight[r * 4..r * 4 + 4].iter().sum();
        assert!((s - 1.0).abs() < 1e-12);
    }
}

#[test]
fn synthetic_upscales_find_height_and_kernel() {
    for native in [720u32, 878, 900] {
        for kernel in Kernel::ALL {
            let frames: Vec<Vec<f64>> = (0..3)
                .map(|s| {
                    let mut f = upscaled(native, kernel, 11 + s);
                    quantize(&mut f);
                    f
                })
                .collect();
            let d = detect_range(&frames, native - 60..=native + 60);
            eprintln!("{native} {}: {:?}", kernel.name(), d.best);
            assert_eq!(
                d.native,
                Some(Native {
                    height: native,
                    kernel
                }),
                "{:?}",
                d.best
            );
        }
    }
}

#[test]
fn compressed_native_1080_gives_nothing() {
    let mut rng = Rng(7);
    let frames: Vec<Vec<f64>> = (0..4)
        .map(|s| {
            let mut f = art(W as usize, H as usize, 31 + s, 3.0, 1.0);
            // Blocking and mosquito noise: a DC offset per 8×8 block and
            // noise near edges, the look of a mid-bitrate encode.
            let offsets: Vec<f64> = (0..(W as usize / 8) * (H as usize / 8))
                .map(|_| 6.0 * (rng.next() - 0.5))
                .collect();
            let src = f.clone();
            for y in 0..H as usize {
                for x in 0..W as usize {
                    let edge = if y > 0 {
                        (src[y * W as usize + x] - src[(y - 1) * W as usize + x]).abs()
                    } else {
                        0.0
                    };
                    f[y * W as usize + x] += offsets[(y / 8) * (W as usize / 8) + x / 8]
                        + (rng.next() - 0.5) * (2.0 + 0.04 * edge);
                }
            }
            quantize(&mut f);
            f
        })
        .collect();
    let d = detect_range(&frames, descale::HEIGHTS);
    eprintln!("native 1080: {:?}", d.best);
    assert_eq!(d.native, None, "{:?}", d.best);
}

#[test]
fn film_peaking_at_945_gives_nothing() {
    let mut rng = Rng(99);
    let frames: Vec<Vec<f64>> = (0..4)
        .map(|s| {
            let mut f = upscaled(945, Kernel::Bicubic, 51 + s);
            // Grain added after the enlargement, softened over two pixels.
            let n: Vec<f64> = (0..f.len()).map(|_| rng.next() - 0.5).collect();
            for i in 0..f.len() {
                let j = if i + 1 < n.len() { i + 1 } else { i };
                let k = if i >= W as usize { i - W as usize } else { i };
                f[i] += FILM_GRAIN * (n[i] + 0.5 * n[j] + 0.5 * n[k]);
            }
            quantize(&mut f);
            f
        })
        .collect();
    let d = detect_range(&frames, 885..=1000);
    eprintln!("film 945: {:?}", d.best);
    assert_eq!(d.best.height, 945, "{:?}", d.best);
    assert!(d.best.drop > 1.2, "{:?}", d.best);
    assert_eq!(d.native, None, "{:?}", d.best);
}
const FILM_GRAIN: f64 = 14.0;

#[test]
fn truncated_inverse_matches_exact_solve() {
    // inverso.py measured real upscaled frames: the input is what the
    // player descales, a picture enlarged from its native size.
    let (w, h) = (256u32, 1080u32);
    let mut fails = Vec::new();
    for native in [720u32, 878, 900] {
        for kernel in Kernel::ALL {
            let n = Native {
                height: native,
                kernel,
            };
            let (nw, span) = native_width(w, h, native);
            let small = Descaled {
                plane: art(nw as usize, native as usize, 5, 2.0, 2.0),
                width: nw,
                height: native,
                span,
            };
            let mut input = enlarge(&small, w, h, kernel).unwrap();
            quantize(&mut input);
            // One pass (what inverso.py measured): the vertical axis.
            let a = descale::matrix(native as usize, h as usize, kernel).unwrap();
            let one = descale::inverse(&a, descale::INVERSE_HALF_TAPS)
                .unwrap()
                .apply(&input, w as usize);
            let one_exact = descale::solve(&a, &input, w as usize).unwrap();
            let pass = (40..native as usize - 40)
                .flat_map(|y| (0..w as usize).map(move |x| y * w as usize + x))
                .map(|i| (one[i] - one_exact[i]).abs())
                .fold(0.0, f64::max);
            let fast = descale(&input, w, h, 10, n).unwrap();
            let exact = descale_exact(&input, w, h, 10, n).unwrap();
            assert_eq!((fast.width, fast.height), (exact.width, exact.height));
            let (nw, nh) = (fast.width as usize, fast.height as usize);
            let mut worst: f64 = 0.0;
            let mut edge: f64 = 0.0;
            for y in 0..nh {
                for x in 0..nw {
                    let d = (fast.plane[y * nw + x] - exact.plane[y * nw + x]).abs();
                    if (40..nh - 40).contains(&y) && (40..nw - 40).contains(&x) {
                        worst = worst.max(d);
                    } else {
                        edge = edge.max(d);
                    }
                }
            }
            eprintln!(
                "{native} {}: one pass {pass:.4}; two passes interior {worst:.4} border {edge:.4} (10-bit codes)",
                kernel.name()
            );
            // inverso.py measured 0.061 for one pass (one axis). Both passes
            // together stay within it at 878 and 900 (the heights found in the
            // library); at 720 the two axes' errors add (ratio 2/3, slowest
            // decay of the inverse): measured 0.0412 / 0.0824 bilinear and
            // 0.0650 / 0.1281 bicubic (one / two passes) on this line art.
            let (one_bound, two_bound) = match (native, kernel) {
                (720, Kernel::Bilinear) => (0.061, 0.083),
                (720, Kernel::Bicubic) => (0.066, 0.129),
                _ => (0.061, 0.061),
            };
            fails.extend(
                (pass > one_bound).then(|| format!("{native} {} one pass {pass}", kernel.name())),
            );
            fails.extend(
                (worst > two_bound)
                    .then(|| format!("{native} {} two passes {worst}", kernel.name())),
            );
        }
    }
    assert!(fails.is_empty(), "{fails:?}");
}

#[test]
fn credits_drawn_at_1080_stay_and_flat_areas_stay() {
    let native = Native {
        height: 900,
        kernel: Kernel::Bilinear,
    };
    let mut f = upscaled(900, Kernel::Bilinear, 3);
    // Thin 1080-native "credit" text block: alternating 1-px bright rows.
    for y in 500..540 {
        for x in 20..100 {
            if y % 2 == 0 {
                f[y * W as usize + x] = 940.0;
            }
        }
    }
    quantize(&mut f);
    let keep = keep_source(&f, W, H, 10, native).unwrap();
    let credit = descale::credit_mask(&f, W, H, 10, native).unwrap();
    let inside = (505..535).flat_map(|y| (25..95).map(move |x| y * W as usize + x));
    assert!(inside.clone().all(|i| keep[i] == 1.0 && credit[i] == 1.0));
    // Away from the credits, the re-enlarged descale matches: mask nearly empty.
    let away: Vec<usize> = (100..400)
        .flat_map(|y| (0..W as usize).map(move |x| y * W as usize + x))
        .collect();
    let marked = away.iter().filter(|&&i| credit[i] > 0.0).count() as f64 / away.len() as f64;
    assert!(marked < 0.01, "credits mask on clean upscale: {marked}");
    assert!(keep.iter().all(|v| (0.0..=1.0).contains(v)));
    // Some line art is handed to the descaled path.
    assert!(away.iter().any(|&i| keep[i] < 0.5));
}
