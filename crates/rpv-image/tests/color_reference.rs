use rpv_image::{
    color::{Reference, Transform},
    *,
};
fn spec(transfer: u16) -> ColorSpec {
    ColorSpec {
        matrix: 1,
        primaries: 1,
        transfer,
        range: Range::Limited,
        chroma_location: None,
        bit_depth: 10,
    }
}
fn close(a: f64, b: f64, t: f64) {
    assert!(
        a.is_finite() && (a - b).abs() <= t,
        "actual={a} expected={b} tolerance={t}"
    );
}
#[test]
fn absolute_pq_and_sdr_anchors() {
    let pq = Transform::new(spec(16), Target::sdr(203.0)).unwrap();
    close(pq.decode_rgb([1.0; 3])[0], 10000.0, 1e-7);
    close(pq.decode_rgb([0.508078421517399; 3])[0], 100.0, 1e-8);
    let sdr = Transform::with_reference(
        spec(8),
        Target::sdr(203.0),
        Reference {
            sdr_white_nits: 100.0,
            ..Reference::default()
        },
    )
    .unwrap();
    close(sdr.decode_rgb([1.0; 3])[0], 100.0, 1e-9);
}
#[test]
fn unknown_codes_and_nonfinite_parameters_are_rejected_without_inference() {
    for field in 0..3 {
        for code in [2, 3, 255, 65535] {
            let mut s = spec(16);
            match field {
                0 => s.matrix = code,
                1 => s.primaries = code,
                _ => s.transfer = code,
            };
            assert!(Transform::new(s, Target::sdr(203.0)).is_err());
            assert_eq!(s.bit_depth, 10);
        }
    }
    for n in [f64::NAN, f64::INFINITY, -1.0, 0.0, 10001.0] {
        assert!(Transform::new(spec(16), Target::sdr(n)).is_err());
    }
}
#[test]
fn decimal_normative_vectors_minimum_888_different_zero() {
    let mut count = 0;
    for line in include_str!("fixtures/color.csv").lines().skip(1) {
        let p: Vec<_> = line.split(',').collect();
        let code = p[1].parse::<u16>().unwrap();
        let aux = p[2].parse::<u16>().unwrap();
        let v: Vec<f64> = p[3..].iter().map(|s| s.parse().unwrap()).collect();
        let input = [v[0], v[1], v[2]];
        let actual = match p[0] {
            "transfer" => Transform::new(spec(code), Target::sdr(203.0))
                .unwrap()
                .decode_rgb(input),
            "sycc" => {
                let mut s = spec(13);
                s.matrix = 5;
                Transform::new(s, Target::sdr(203.0))
                    .unwrap()
                    .decode_rgb(input)
            }
            "hlg" => {
                let mut s = spec(18);
                s.primaries = 9;
                let mut t = Target::sdr(1000.0);
                t.primaries = 9;
                Transform::new(s, t).unwrap().decode_rgb(input)
            }
            "gamut" => {
                let mut s = spec(8);
                s.primaries = code;
                let mut t = Target::sdr(203.0);
                t.primaries = aux;
                Transform::new(s, t).unwrap().decode_rgb(input)
            }
            "yuv" => {
                let mut s = spec(8);
                s.matrix = code;
                s.bit_depth = (aux % 100) as u8;
                s.range = if aux >= 100 {
                    Range::Full
                } else {
                    Range::Limited
                };
                Transform::new(s, Target::sdr(203.0))
                    .unwrap()
                    .ycbcr_to_rgb(input)
            }
            _ => panic!("unknown vector"),
        };
        for i in 0..3 {
            close(actual[i], v[i + 3], 1e-8_f64.max(v[i + 3].abs() * 2e-11));
        }
        count += 1;
    }
    assert!(count >= 888);
    eprintln!("color: equal={count}, different=0");
}
#[test]
fn roundtrip_and_output_black_are_explicit() {
    for transfer in [1, 4, 5, 6, 8, 13, 14, 15, 16, 18] {
        let mut t = Target::sdr(if transfer == 16 {
            10000.0
        } else if transfer == 18 {
            1000.0
        } else {
            203.0
        });
        t.transfer = OutputTransfer::H273(transfer);
        let tr = Transform::new(spec(transfer), t).unwrap();
        for input in [[0.1, 0.3, 0.8], [0.7, 0.4, 0.2], [0.5; 3]] {
            let output = tr.encode_rgb(tr.decode_rgb(input));
            for i in 0..3 {
                close(output[i], input[i], 1e-7);
            }
        }
    }
    let mut t = Target::sdr(203.0);
    t.black_nits = 0.1;
    let tr = Transform::new(spec(8), t).unwrap();
    close(tr.encode_rgb([0.1; 3])[0], 0.0, 1e-9);
    close(tr.encode_rgb([203.0; 3])[0], 1.0, 1e-9);
    assert_eq!(tr.decode_rgb([f64::NAN; 3]), [0.0; 3]);
    assert_eq!(tr.encode_rgb([f64::INFINITY; 3]), [0.0; 3]);
}
// BT.709/601/2020 signals are display-referred: decoding with the inverse camera
// OETF and re-encoding with BT.1886 lifted shadows (grey 108 -> 128, dark red
// 43 -> 69 on the phase 7 bars). mpv/libplacebo and FFmpeg keep SDR unchanged.
#[test]
fn sdr_signal_decodes_with_bt1886_and_reaches_the_sdr_target_unchanged() {
    for transfer in [1, 6, 14, 15] {
        let tr = Transform::new(spec(transfer), Target::sdr(203.0)).unwrap();
        for code in [0.0, 1.0, 16.0, 43.0, 65.0, 108.0, 131.0, 198.0, 255.0] {
            let v = code / 255.0;
            let linear = tr.decode_rgb([v; 3]);
            close(linear[0], 203.0 * f64::powf(v, 2.4), 1e-9);
            let output = tr.encode_rgb(linear);
            close(output[0] * 255.0, code, 1e-9);
        }
        // Limited-range Y'CbCr grey and dark red from the bars clip, end to end.
        let mut s = spec(transfer);
        s.bit_depth = 8;
        let tr = Transform::new(s, Target::sdr(203.0)).unwrap();
        for (rgb, codes) in [
            (
                [108.0, 108.0, 108.0],
                [16.0 + 219.0 * 108.0 / 255.0, 128.0, 128.0],
            ),
            ([43.0, 0.0, 0.0], ycbcr([43.0, 0.0, 0.0])),
        ] {
            let signal = tr.ycbcr_to_rgb(codes);
            let output = tr.encode_rgb(tr.decode_rgb(signal));
            for i in 0..3 {
                close(output[i] * 255.0, rgb[i], 1e-4);
            }
        }
    }
}
fn ycbcr(rgb: [f64; 3]) -> [f64; 3] {
    let [r, g, b] = rgb.map(|v| v / 255.0);
    let y = 0.2126 * r + 0.7152 * g + 0.0722 * b;
    [
        16.0 + 219.0 * y,
        128.0 + 224.0 * (b - y) / 1.8556,
        128.0 + 224.0 * (r - y) / 1.5748,
    ]
}
#[test]
fn metadata_absence_zero_and_provenance_remain_distinct() {
    use rpv_image::color::{ContentLight, FrameMetadata, Origin, Tagged};
    let a = FrameMetadata {
        presence: Default::default(),
        color: Tagged {
            value: spec(16),
            origin: Origin::Bitstream,
        },
        mastering: None,
        light: None,
    };
    let mut b = a;
    b.light = Some(Tagged {
        value: ContentLight {
            max_cll: Some(0),
            max_fall: Some(0),
        },
        origin: Origin::Container,
    });
    assert_ne!(a, b);
    assert_eq!(ChromaLocation::Center.offset([1, 1]).unwrap(), [0.5, 0.5]);
    assert_eq!(
        ChromaLocation::BottomLeft.offset([1, 0]).unwrap(),
        [0.0, 0.0]
    );
    assert_eq!(ChromaLocation::Top.offset([0, 0]).unwrap(), [0.0, 0.0]);
}
#[test]
fn hlg_target_rejects_unimplemented_black_and_extended_gamma() {
    for peak in [1.0, 100.0, 203.0, 4000.0] {
        let mut t = Target::sdr(peak);
        t.transfer = OutputTransfer::H273(18);
        assert!(Transform::new(spec(18), t).is_err());
    }
    for peak in [400.0, 1000.0, 2000.0] {
        let mut t = Target::sdr(peak);
        t.transfer = OutputTransfer::H273(18);
        assert!(Transform::new(spec(18), t).is_ok());
        t.black_nits = 0.01;
        assert!(Transform::new(spec(18), t).is_err());
    }
}
#[test]
fn sdr_super_whites_keep_their_hue_like_libplacebo() {
    // The impulse clip: BT.2020 Y'CbCr white with Cb/Cr at +-128 codes decodes
    // to R'G'B' beyond 1. libplacebo clamps only at zero before the EOTF, so
    // the converted BT.709 colour stays blue-dominant (sky blue on screen);
    // clamping at 1 first turned it cyan.
    let mut s = spec(1);
    s.matrix = 9;
    s.primaries = 9;
    let tr = Transform::new(s, Target::sdr(203.0)).unwrap();
    let rgb = tr.ycbcr_to_rgb([940.0, 768.0, 256.0]);
    assert!(rgb[1] > 1.0 && rgb[2] > 1.0, "{rgb:?}");
    let linear = tr.decode_rgb(rgb);
    assert!(linear[2] > 1.5 * linear[1], "{linear:?}");
    let s709 = Transform::new(spec(1), Target::sdr(203.0)).unwrap();
    close(s709.decode_rgb([1.2; 3])[0], 203.0 * 1.2f64.powf(2.4), 1e-9);
    close(s709.decode_rgb([-0.1; 3])[0], 0.0, 0.0);
}
#[test]
fn hdr_super_whites_extend_the_curves_like_libplacebo() {
    // The PQ ramp's brightest cyan decodes to B' = 1.27: clamping it at 1
    // made the end pure cyan, while mpv keeps it blue-leaning.
    let pq = Transform::new(spec(16), Target::sdr(203.0)).unwrap();
    let top = pq.decode_rgb([0.79, 1.06, 1.27]);
    assert!(top[2] > 10000.0 && top[1] > 0.0, "{top:?}");
    close(
        rpv_image::color::pq_decode_signal(1.0),
        rpv_image::color::pq_decode(1.0),
        1e-9,
    );
    assert!(rpv_image::color::pq_decode_signal(3.0).is_finite());
    for nits in [12000.0, 65128.0, 110199.0] {
        let s = rpv_image::color::pq_encode_signal(nits);
        assert!(s > 1.0);
        close(rpv_image::color::pq_decode_signal(s), nits, 1e-6 * nits);
    }
    let hlg = Transform::new(spec(18), Target::sdr(203.0)).unwrap();
    assert!(hlg.decode_rgb([1.1; 3])[0] > hlg.decode_rgb([1.0; 3])[0]);
}
// SMPTE 240M (H.273 matrix 7: Kr 0.212, Kb 0.087; transfer 7 decoded as code 1).
#[test]
fn smpte_240m_matrix_and_transfer_are_supported() {
    // The Kurozuka description: matrix 7, transfer 7, BT.709 primaries, full range, 8 bits.
    let kurozuka = ColorSpec {
        matrix: 7,
        primaries: 1,
        transfer: 7,
        range: Range::Full,
        chroma_location: None,
        bit_depth: 8,
    };
    let tr = Transform::new(kurozuka, Target::sdr(203.0)).unwrap();
    // Pure red: Y = 0.212, Cr = (1 - 0.212) / 1.576 = 0.5, Cb = -0.212 / 1.826.
    let red = tr.ycbcr_to_rgb([0.212 * 255.0, 128.0 - 255.0 * 0.212 / 1.826, 128.0 + 127.5]);
    for (actual, expected) in red.into_iter().zip([1.0, 0.0, 0.0]) {
        close(actual, expected, 1e-12);
    }
    let encode = |[r, g, b]: [f64; 3]| {
        let y = 0.212 * r + 0.701 * g + 0.087 * b;
        [
            64.0 + 876.0 * y,
            512.0 + 896.0 * (b - y) / 1.826,
            512.0 + 896.0 * (r - y) / 1.576,
        ]
    };
    let mut limited = kurozuka;
    limited.range = Range::Limited;
    limited.bit_depth = 10;
    let tr = Transform::new(limited, Target::sdr(203.0)).unwrap();
    for rgb in [[0.1, 0.3, 0.8], [0.7, 0.4, 0.2], [0.5; 3], [0.0, 1.0, 0.0]] {
        let back = tr.ycbcr_to_rgb(encode(rgb));
        for i in 0..3 {
            close(back[i], rgb[i], 1e-12);
        }
    }
    let bt709 = Transform::new(spec(1), Target::sdr(203.0)).unwrap();
    let smpte = Transform::new(spec(7), Target::sdr(203.0)).unwrap();
    let mut out709 = Target::sdr(203.0);
    out709.transfer = OutputTransfer::H273(1);
    let mut out240 = out709;
    out240.transfer = OutputTransfer::H273(7);
    let enc709 = Transform::new(spec(1), out709).unwrap();
    let enc240 = Transform::new(spec(7), out240).unwrap();
    for v in [-0.1, 0.0, 0.02, 0.18, 0.5, 1.0, 1.2] {
        assert_eq!(smpte.decode_rgb([v; 3]), bt709.decode_rgb([v; 3]));
        assert_eq!(
            enc240.encode_rgb([v * 203.0; 3]),
            enc709.encode_rgb([v * 203.0; 3])
        );
    }
}
#[test]
fn extended_h273_primaries_adapt_white_to_d65_and_new_matrices_roundtrip() {
    // Primaries 4, 7, 8, 11, 22 keep neutral white fixed on a D65 BT.709 target.
    for primaries in [4, 7, 8, 11, 22] {
        let mut s = spec(8);
        s.primaries = primaries;
        let tr = Transform::new(s, Target::sdr(203.0)).unwrap();
        let white = tr.decode_rgb([1.0; 3]);
        for c in white {
            close(c, 203.0, 1e-9);
        }
        // Identity when source == target primaries.
        let mut same = Target::sdr(203.0);
        same.primaries = primaries;
        let id = Transform::new(s, same).unwrap();
        let probe = id.decode_rgb([0.2, 0.5, 0.8]);
        for (a, b) in probe.into_iter().zip([40.6, 101.5, 162.4]) {
            close(a, b, 1e-9);
        }
    }
    // SMPTE 240M primaries (7) match SMPTE 170M (6).
    let mut s6 = spec(8);
    s6.primaries = 6;
    let mut s7 = spec(8);
    s7.primaries = 7;
    assert_eq!(
        Transform::new(s6, Target::sdr(203.0))
            .unwrap()
            .gamut_matrix(),
        Transform::new(s7, Target::sdr(203.0))
            .unwrap()
            .gamut_matrix()
    );
    // Matrix 4 (FCC: Kr = 0.30, Kb = 0.11).
    let mut fcc = spec(1);
    fcc.matrix = 4;
    fcc.bit_depth = 10;
    let tr_fcc = Transform::new(fcc, Target::sdr(203.0)).unwrap();
    for rgb in [
        [1.0, 0.0, 0.0],
        [0.0, 1.0, 0.0],
        [0.0, 0.0, 1.0],
        [0.2, 0.6, 0.8],
    ] {
        let y = 0.30 * rgb[0] + 0.59 * rgb[1] + 0.11 * rgb[2];
        let codes = [
            64.0 + 876.0 * y,
            512.0 + 896.0 * (rgb[2] - y) / 1.78,
            512.0 + 896.0 * (rgb[0] - y) / 1.40,
        ];
        let back = tr_fcc.ycbcr_to_rgb(codes);
        for i in 0..3 {
            close(back[i], rgb[i], 1e-12);
        }
    }
    // Matrix 8 (YCgCo) full and limited range.
    for (range, depth) in [(Range::Limited, 10), (Range::Full, 8)] {
        let mut ycgco = spec(1);
        ycgco.matrix = 8;
        ycgco.range = range;
        ycgco.bit_depth = depth;
        let tr = Transform::new(ycgco, Target::sdr(203.0)).unwrap();
        let shift = (1u32 << (depth - 8)) as f64;
        let max = ((1u32 << depth) - 1) as f64;
        for rgb in [
            [1.0, 0.0, 0.0],
            [0.0, 1.0, 0.0],
            [0.0, 0.0, 1.0],
            [0.25, 0.75, 0.5],
        ] {
            let y = 0.25 * rgb[0] + 0.5 * rgb[1] + 0.25 * rgb[2];
            let cg = -0.25 * rgb[0] + 0.5 * rgb[1] - 0.25 * rgb[2];
            let co = 0.5 * rgb[0] - 0.5 * rgb[2];
            let codes = if range == Range::Full {
                [y * max, 128.0 * shift + cg * max, 128.0 * shift + co * max]
            } else {
                [
                    16.0 * shift + 219.0 * shift * y,
                    128.0 * shift + 224.0 * shift * cg,
                    128.0 * shift + 224.0 * shift * co,
                ]
            };
            let back = tr.ycbcr_to_rgb(codes);
            for i in 0..3 {
                close(back[i], rgb[i], 1e-12);
            }
        }
    }
    // Matrix 10 (BT.2020 Constant Luminance).
    let mut cl = spec(14);
    cl.matrix = 10;
    cl.primaries = 9;
    cl.bit_depth = 10;
    let tr_cl = Transform::new(cl, Target::sdr(203.0)).unwrap();
    let oetf = |e: f64| {
        const A: f64 = 1.09929682680944;
        const B: f64 = 0.018053968510807;
        if e < B {
            4.5 * e
        } else {
            A * e.powf(0.45) - (A - 1.0)
        }
    };
    for lin in [
        [1.0, 0.0, 0.0],
        [0.0, 1.0, 0.0],
        [0.0, 0.0, 1.0],
        [0.2, 0.5, 0.8],
        [0.01, 0.005, 0.015],
    ] {
        let [rp, gp, bp] = lin.map(oetf);
        let yc = oetf(0.2627 * lin[0] + 0.6780 * lin[1] + 0.0593 * lin[2]);
        let cb = if bp - yc <= 0.0 {
            (bp - yc) / 1.9404
        } else {
            (bp - yc) / 1.5816
        };
        let cr = if rp - yc <= 0.0 {
            (rp - yc) / 1.7184
        } else {
            (rp - yc) / 0.9936
        };
        let back = tr_cl.ycbcr_to_rgb([64.0 + 876.0 * yc, 512.0 + 896.0 * cb, 512.0 + 896.0 * cr]);
        for (a, b) in back.into_iter().zip([rp, gp, bp]) {
            close(a, b, 1e-11);
        }
    }
}
