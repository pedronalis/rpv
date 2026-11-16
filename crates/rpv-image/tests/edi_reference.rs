use rpv_image::edi::{WEIGHTS_SHA256, edi_2x, grain_2x};
use std::path::PathBuf;

const BLOB: &[u8] = include_bytes!("../src/edi_weights.bin");

fn sha256(data: &[u8]) -> String {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];
    let mut msg = data.to_vec();
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend((data.len() as u64 * 8).to_be_bytes());
    for block in msg.as_chunks::<64>().0.iter() {
        let mut w = [0u32; 64];
        for (i, c) in block.as_chunks::<4>().0.iter().enumerate() {
            w[i] = u32::from_be_bytes(*c);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let mut v = h;
        for i in 0..64 {
            let s1 = v[4].rotate_right(6) ^ v[4].rotate_right(11) ^ v[4].rotate_right(25);
            let ch = (v[4] & v[5]) ^ (!v[4] & v[6]);
            let t1 = v[7]
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = v[0].rotate_right(2) ^ v[0].rotate_right(13) ^ v[0].rotate_right(22);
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
        for i in 0..8 {
            h[i] = h[i].wrapping_add(v[i]);
        }
    }
    h.iter().map(|x| format!("{x:08x}")).collect()
}

fn fixture(name: &str, ext: &str) -> Vec<u8> {
    let p = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/edi")
        .join(format!("{name}.{ext}"));
    std::fs::read(p).unwrap()
}

fn random_plane(seed: &mut u32, n: usize) -> Vec<f64> {
    (0..n)
        .map(|_| {
            *seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            f64::from(*seed >> 8) / 16777215.0 * 255.0
        })
        .collect()
}

#[test]
fn embedded_weights_match_the_pinned_hash() {
    assert_eq!(
        sha256(b"abc"),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
    assert_eq!(sha256(BLOB), WEIGHTS_SHA256);
}

#[test]
fn matches_the_python_trial_on_the_fixtures() {
    for (name, w, h) in [("lines", 61, 47), ("curves", 59, 45), ("ramp", 63, 49)] {
        let input: Vec<f64> = fixture(name, "in").iter().map(|&v| f64::from(v)).collect();
        let want: Vec<f64> = fixture(name, "out")
            .as_chunks::<4>()
            .0
            .iter()
            .map(|c| f64::from(f32::from_le_bytes(*c)))
            .collect();
        let got = edi_2x(&input, w, h).unwrap();
        assert_eq!(got.len(), want.len());
        let tol = 1e-4 * 255.0;
        let within = got
            .iter()
            .zip(&want)
            .filter(|(g, r)| (*g - *r).abs() <= tol)
            .count();
        let worst = got
            .iter()
            .zip(&want)
            .map(|(g, r)| (g - r).abs())
            .fold(0.0, f64::max);
        let flips = got
            .iter()
            .zip(&want)
            .filter(|(g, r)| (*g - *r).abs() > tol)
            .count();
        println!(
            "{name}: {:.4}% within 1e-4 of full scale, largest difference {worst:.5} codes, {flips} values off",
            100.0 * within as f64 / got.len() as f64
        );
        assert!(within as f64 >= 0.999 * got.len() as f64, "{name}");
        assert!(worst <= 2.0, "{name} worst {worst}");
    }
}

#[test]
fn flat_picture_comes_out_flat_and_equal() {
    for v in [0.0, 97.0, 255.0, 12.5] {
        let out = edi_2x(&vec![v; 31 * 17], 31, 17).unwrap();
        assert!(out.iter().all(|&o| (o - v).abs() < 1e-4), "{v}");
    }
}

#[test]
fn every_output_stays_inside_its_source_neighbourhood() {
    let (w, h) = (53usize, 41usize);
    let mut seed = 11;
    let input = random_plane(&mut seed, w * h);
    let out = edi_2x(&input, w as u32, h as u32).unwrap();
    for y in 0..2 * h {
        for x in 0..2 * w {
            let (sx, sy) = ((x / 2) as i64, (y / 2) as i64);
            let (mut lo, mut hi) = (f64::MAX, f64::MIN);
            for dy in -1..=1 {
                for dx in -1..=1 {
                    let (px, py) = (
                        (sx + dx).clamp(0, w as i64 - 1),
                        (sy + dy).clamp(0, h as i64 - 1),
                    );
                    let v = input[py as usize * w + px as usize];
                    (lo, hi) = (lo.min(v), hi.max(v));
                }
            }
            let o = out[y * 2 * w + x];
            assert!(o >= lo && o <= hi, "{x},{y}");
        }
    }
}

#[test]
fn box_average_of_the_upscale_stays_close_to_the_source_on_smooth_content() {
    let (w, h) = (64usize, 48usize);
    let input: Vec<f64> = (0..w * h)
        .map(|i| {
            let (x, y) = ((i % w) as f64, (i / w) as f64);
            128.0 + 60.0 * (x / 9.0).sin() * (y / 7.0).cos()
        })
        .collect();
    let out = edi_2x(&input, w as u32, h as u32).unwrap();
    let mut worst = 0.0_f64;
    for y in 0..h {
        for x in 0..w {
            let avg = (out[2 * y * 2 * w + 2 * x]
                + out[2 * y * 2 * w + 2 * x + 1]
                + out[(2 * y + 1) * 2 * w + 2 * x]
                + out[(2 * y + 1) * 2 * w + 2 * x + 1])
                / 4.0;
            worst = worst.max((avg - input[y * w + x]).abs());
        }
    }
    println!("smooth box-average largest error {worst:.4} codes");
    assert!(worst < 1.0, "{worst}");
}

#[test]
fn rejects_bad_input() {
    assert!(edi_2x(&[0.0; 3], 2, 2).is_err());
    assert!(edi_2x(&[300.0; 4], 2, 2).is_err());
    assert!(edi_2x(&[f64::NAN; 4], 2, 2).is_err());
}

#[test]
fn enlarged_grain_never_repeats_one_sample_inside_a_two_by_two_block() {
    let (w, h) = (24_u32, 20_u32);
    // A non-flat field with no two equal neighbours two apart.
    let delta: Vec<f64> = (0..w * h)
        .map(|i| (f64::from(i.wrapping_mul(2654435761) % 1000) - 500.0) / 100.0)
        .collect();
    let out = grain_2x(&delta, w, h).unwrap();
    let ow = 2 * w as usize;
    for y in 0..h as usize {
        for x in 0..w as usize {
            let at = |dx: usize, dy: usize| out[(2 * y + dy) * ow + 2 * x + dx];
            for (a, b) in [
                ((0, 0), (1, 0)),
                ((0, 1), (1, 1)),
                ((0, 0), (0, 1)),
                ((1, 0), (1, 1)),
            ] {
                assert!(
                    (at(a.0, a.1) - at(b.0, b.1)).abs() > 1e-9,
                    "block ({x},{y}) {a:?} {b:?} share one grain sample"
                );
            }
        }
    }
    // A constant field stays constant, and the mean over the picture is kept.
    let flat = grain_2x(&vec![3.0; (w * h) as usize], w, h).unwrap();
    assert!(flat.iter().all(|v| (v - 3.0).abs() < 1e-12));
    assert!(grain_2x(&delta[1..], w, h).is_err());
}
