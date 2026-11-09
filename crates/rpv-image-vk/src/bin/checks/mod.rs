use super::*;
use rpv_image::{
    OutputTransfer, ToneMap,
    color::{Reference, Transform, pq_encode},
    noise::{self, Deband},
    tone::{Curve, PeakConfig, PeakState},
};
use std::collections::BTreeMap;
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
fn color(engine: &mut Engine, c: &mut Check) -> Result<()> {
    let mut groups = BTreeMap::<(String, u16, u16), (Transform, Vec<[f32; 3]>)>::new();
    for line in include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../rpv-image/tests/fixtures/color.csv"
    ))
    .lines()
    .skip(1)
    {
        let p: Vec<_> = line.split(',').collect();
        if p[0] == "yuv" {
            continue;
        }
        let code: u16 = p[1].parse().unwrap();
        let aux: u16 = p[2].parse().unwrap();
        let xyz: Vec<f32> = p[3..6].iter().map(|s| s.parse().unwrap()).collect();
        let transform = match p[0] {
            "transfer" => Transform::new(spec(code), Target::sdr(203.0)).unwrap(),
            "sycc" => Transform::new(
                ColorSpec {
                    matrix: 5,
                    ..spec(13)
                },
                Target::sdr(203.0),
            )
            .unwrap(),
            "hlg" => Transform::new(
                ColorSpec {
                    primaries: 9,
                    ..spec(18)
                },
                Target {
                    primaries: 9,
                    ..Target::sdr(1000.0)
                },
            )
            .unwrap(),
            "gamut" => Transform::new(
                ColorSpec {
                    primaries: code,
                    ..spec(8)
                },
                Target {
                    primaries: aux,
                    ..Target::sdr(203.0)
                },
            )
            .unwrap(),
            _ => panic!("unknown reference family"),
        };
        groups
            .entry((p[0].to_string(), code, aux))
            .or_insert((transform, vec![]))
            .1
            .push([xyz[0], xyz[1], xyz[2]]);
    }
    for (_, (transform, input)) in groups {
        let expected: Vec<_> = input
            .iter()
            .flat_map(|v| transform.decode_rgb(v.map(f64::from)))
            .collect();
        c.compare(
            "color-decode",
            &engine.run(&Job::color(&input, &transform, false)?)?,
            &expected,
        );
    }
    for transfer in [
        OutputTransfer::Bt1886,
        OutputTransfer::H273(1),
        OutputTransfer::H273(4),
        OutputTransfer::H273(5),
        OutputTransfer::H273(6),
        OutputTransfer::H273(8),
        OutputTransfer::H273(13),
        OutputTransfer::H273(14),
        OutputTransfer::H273(15),
        OutputTransfer::H273(16),
        OutputTransfer::H273(18),
    ] {
        let peak = match transfer {
            OutputTransfer::H273(16) => 10000.0,
            OutputTransfer::H273(18) => 1000.0,
            _ => 203.0,
        };
        let transform = Transform::with_reference(
            spec(8),
            Target {
                transfer,
                black_nits: if transfer == OutputTransfer::Bt1886 {
                    0.005
                } else {
                    0.0
                },
                ..Target::sdr(peak)
            },
            Reference::default(),
        )
        .unwrap();
        let input: Vec<[f32; 3]> = (0..67)
            .map(|i| {
                [
                    (i as f32 / 66.0) * peak as f32,
                    ((i * 17 % 67) as f32 / 66.0) * peak as f32,
                    ((i * 29 % 67) as f32 / 66.0) * peak as f32,
                ]
            })
            .collect();
        let expected: Vec<_> = input
            .iter()
            .flat_map(|v| transform.encode_rgb(v.map(f64::from)))
            .collect();
        c.compare(
            "color-encode",
            &engine.run(&Job::color(&input, &transform, true)?)?,
            &expected,
        );
    }
    Ok(())
}
fn tone(engine: &mut Engine, c: &mut Check) -> Result<()> {
    let mut nits: Vec<f32> = (0..1025).map(|i| i as f32 * 10000.0 / 1024.0).collect();
    nits.extend((0..256).map(|i| 10.0f32.powf(-4.0 + i as f32 * 8.0 / 255.0)));
    nits.extend([828.125, 100.0, 0.001, 0.01, 0.1, 203.0, 1000.0, 4000.0]);
    let expected: Vec<f64> = nits
        .iter()
        .flat_map(|&v| {
            [
                pq_encode(f64::from(v)),
                f64::from(v),
                rpv_image::color::pq_decode(f64::from(pq_encode(f64::from(v)) as f32)),
            ]
        })
        .collect();
    c.compare(
        "pq-roundtrip",
        &engine.run(&Job::pq_probe(&nits)?)?,
        &expected,
    );
    let mut groups = BTreeMap::<(String, String, String, String), (Curve, Vec<f32>)>::new();
    for line in include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../rpv-image/tests/fixtures/tone.csv"
    ))
    .lines()
    .skip(1)
    {
        let p: Vec<_> = line.split(',').collect();
        let mut target = Target::sdr(p[2].parse().unwrap());
        target.black_nits = p[3].parse().unwrap();
        let curve = Curve::new(
            if p[0] == "bt2390" {
                ToneMap::Bt2390
            } else {
                ToneMap::Spline
            },
            p[1].parse().unwrap(),
            target,
        )
        .unwrap();
        groups
            .entry((p[0].into(), p[1].into(), p[2].into(), p[3].into()))
            .or_insert((curve, vec![]))
            .1
            .push(p[4].parse().unwrap());
    }
    for (_, (curve, input)) in groups {
        let expected: Vec<_> = input
            .iter()
            .map(|&n| curve.map_nits(f64::from(n)))
            .collect();
        c.compare("tone", &engine.run(&Job::tone(&input, &curve)?)?, &expected);
    }
    Ok(())
}
fn noise(engine: &mut Engine, c: &mut Check) -> Result<serde_json::Value> {
    let mut points = Vec::new();
    let mut expected = Vec::new();
    for line in include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../rpv-image/tests/fixtures/dither.csv"
    ))
    .lines()
    .skip(1)
    {
        let p: Vec<_> = line.split(',').collect();
        let x = p[0].parse().unwrap();
        let y = p[1].parse().unwrap();
        let frame = p[2].parse().unwrap();
        points.push((x, y, frame));
        let value = noise::dither(x, y, frame, 8);
        expected.push((((value * 255.0 + 0.5) * 4294967296.0) - 0.5).round() as u32);
    }
    c.compare_words(
        "pcg",
        &engine.run_words(&Job::random_hash(&points)?)?,
        &expected,
    );
    let values: Vec<_> = points
        .iter()
        .map(|&(x, y, id)| noise::dither(x, y, id, 8) * 255.0)
        .collect();
    c.compare(
        "noise-lsb",
        &engine.run(&Job::dither_lsb(&points)?)?,
        &values,
    );
    let rgb: Vec<[f32; 3]> = (0..67 * 5)
        .map(|i| {
            [
                (i % 67) as f32 / 66.0,
                ((i * 7) % 67) as f32 / 66.0,
                ((i * 17) % 67) as f32 / 66.0,
            ]
        })
        .collect();
    for depth in [8, 10] {
        for dither in [false, true] {
            for id in [123u64, 0x12345678abcdef01] {
                let expected: Vec<f64> = rgb
                    .iter()
                    .enumerate()
                    .flat_map(|(i, p)| {
                        p.map(|v| {
                            if dither {
                                f64::from(
                                    noise::quantize(
                                        f64::from(v),
                                        i as u32 % 67,
                                        i as u32 / 67,
                                        id,
                                        depth,
                                    )
                                    .unwrap(),
                                )
                            } else {
                                (f64::from(v).clamp(0.0, 1.0) * ((1u32 << depth) - 1) as f64 + 0.5)
                                    .floor()
                            }
                        })
                    })
                    .collect();
                let job = Job::quantize(&rgb, 67, 5, id, depth, dither)?;
                let actual = engine.run(&job)?;
                c.compare_lsb("quantized", &actual, &expected);
                c.compare_words(
                    "frame-stability",
                    &engine.run_words(&job)?,
                    &actual.iter().map(|v| v.to_bits()).collect::<Vec<u32>>(),
                );
            }
        }
    }
    let mut statistics = Vec::new();
    for (depth, code) in [(8, 124.25), (10, 512.25)] {
        let levels = ((1u32 << depth) - 1) as f64;
        let value = (code / levels) as f32;
        let rgb = vec![[value; 3]; 65536];
        let expected: Vec<f64> = (0..65536)
            .flat_map(|i| {
                [f64::from(
                    noise::quantize(
                        f64::from(value),
                        i % 256,
                        i / 256,
                        0x12345678abcdef01,
                        depth,
                    )
                    .unwrap(),
                ); 3]
            })
            .collect();
        let actual = engine.run(&Job::quantize(
            &rgb,
            256,
            256,
            0x12345678abcdef01,
            depth,
            true,
        )?)?;
        c.compare_lsb("quantized-statistics", &actual, &expected);
        let mean = actual.iter().map(|&v| f64::from(v)).sum::<f64>() / actual.len() as f64;
        let reference = expected.iter().sum::<f64>() / expected.len() as f64;
        c.compare("dither-bias", &[mean as f32], &[reference]);
        statistics.push(serde_json::json!({"depth":depth,"pixels":65536,"bias_lsb":mean-f64::from(value)*levels,"max_bias_lsb":0.01}));
    }
    let mut cases = BTreeMap::<u32, (u32, u32, Vec<[f32; 3]>)>::new();
    for line in include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../rpv-image/tests/fixtures/deband.csv"
    ))
    .lines()
    .skip(1)
    {
        let p: Vec<_> = line.split(',').collect();
        let values: Vec<f32> = p[4..7].iter().map(|s| s.parse().unwrap()).collect();
        cases
            .entry(p[0].parse().unwrap())
            .or_insert((p[1].parse().unwrap(), p[2].parse().unwrap(), vec![]))
            .2
            .push([values[0], values[1], values[2]]);
    }
    for (_, (w, h, input)) in cases {
        for params in [
            Deband {
                enabled: true,
                ..Default::default()
            },
            Deband {
                enabled: true,
                radius: 2,
                ..Default::default()
            },
            Deband {
                enabled: true,
                radius: 16,
                ..Default::default()
            },
            Deband::default(),
        ] {
            let double: Vec<_> = input.iter().map(|v| v.map(f64::from)).collect();
            let expected: Vec<_> = noise::deband(&double, w, h, params)
                .unwrap()
                .into_iter()
                .flatten()
                .collect();
            c.compare(
                "deband",
                &engine.run(&Job::deband(&input, w, h, params)?)?,
                &expected,
            );
        }
    }
    Ok(
        serde_json::json!({"dither_bias_ok":statistics.iter().all(|v|v["bias_lsb"].as_f64().is_some_and(|b|b.is_finite()&&b.abs()<=0.01)),"dither_statistics":statistics}),
    )
}
fn peak(engine: &mut Engine, c: &mut Check) -> Result<()> {
    let mut gpu = PeakState::new(PeakConfig {
        bins: 256,
        ..Default::default()
    })
    .unwrap();
    let mut cpu = gpu.clone();
    for (index, pts) in [
        0,
        100_000_000,
        100_000_000,
        200_000_000,
        50_000_000,
        500_000_000,
        600_000_000,
        700_000_000,
    ]
    .into_iter()
    .enumerate()
    {
        let input: Vec<f32> = (0..513)
            .map(|i| ((i * 37 % 513) as f32 + 0.125) * if index < 4 { 7.25 } else { 0.25 })
            .collect();
        let mut expected = vec![0u32; 256];
        for &v in &input {
            expected[((pq_encode(f64::from(v)) * 256.0).floor() as usize).min(255)] += 1;
        }
        let actual = engine.run_words(&Job::histogram(&input, 256)?)?;
        c.compare_words("histogram", &actual, &expected);
        let reference = cpu.update(&expected, pts, index == 5).unwrap();
        let result = gpu
            .update(&actual, pts, index == 5)
            .map(|p| [p.nits as f32, p.measured_nits as f32, f32::from(p.reset)])
            .unwrap_or([f32::NAN; 3]);
        c.compare(
            "peak-state",
            &result,
            &[
                reference.nits,
                reference.measured_nits,
                f64::from(reference.reset),
            ],
        );
    }
    let mut input = vec![0.0f32, 10000.0];
    for bin in 1..4096 {
        let v = rpv_image::color::pq_decode(f64::from(bin) / 4096.0) as f32;
        input.extend([v.next_down(), v, v.next_up()]);
    }
    let mut expected = vec![0u32; 4096];
    for &v in &input {
        expected[((pq_encode(f64::from(v)) * 4096.0).floor() as usize).min(4095)] += 1;
    }
    c.compare_words(
        "histogram",
        &engine.run_words(&Job::histogram(&input, 4096)?)?,
        &expected,
    );
    Ok(())
}
pub(super) fn tone_noise(engine: &mut Engine, c: &mut Check) -> Result<serde_json::Value> {
    color(engine, c)?;
    tone(engine, c)?;
    let statistics = noise(engine, c)?;
    peak(engine, c)?;
    let base: Vec<[f32; 3]> = (0..257)
        .map(|i| [i as f32 * 15.0, i as f32 * 2.0, 1000.0 - i as f32])
        .collect();
    let overlay: Vec<[f32; 4]> = (0..257)
        .map(|i| [203.0, 100.0, 50.0, (i % 17) as f32 / 16.0])
        .collect();
    let expected: Vec<f64> = base
        .iter()
        .zip(&overlay)
        .flat_map(|(b, o)| {
            [0, 1, 2].map(|k| {
                f64::from(b[k]) * (1.0 - f64::from(o[3])) + f64::from(o[k]) * f64::from(o[3])
            })
        })
        .collect();
    c.compare(
        "linear-overlay",
        &engine.run(&Job::blend(&base, &overlay)?)?,
        &expected,
    );
    let pixels: Vec<[f32; 4]> = (0..65 * 64)
        .map(|i| {
            [
                i as f32 * 10000.0 / (65.0 * 64.0 - 1.0),
                (i % 257) as f32 / 256.0,
                -(i as f32) * 100.0 / (65.0 * 64.0 - 1.0),
                1.0,
            ]
        })
        .collect();
    let read32 = engine.image_roundtrip(rpv_image_vk::Precision::Fp32, &pixels, 65, 64)?;
    c.compare_words(
        "rgba32-storage",
        &read32.iter().map(|v| v.to_bits()).collect::<Vec<_>>(),
        &pixels
            .iter()
            .flatten()
            .map(|v| v.to_bits())
            .collect::<Vec<_>>(),
    );
    let rgba32_bit_exact = read32
        .iter()
        .map(|v| v.to_bits())
        .eq(pixels.iter().flatten().map(|v| v.to_bits()));
    let read16 = engine.image_roundtrip(rpv_image_vk::Precision::Fp16, &pixels, 65, 64)?;
    let mut half_image = Check::default();
    half_image.compare(
        "fp16-image",
        &read16,
        &pixels
            .iter()
            .flatten()
            .map(|&v| f64::from(v))
            .collect::<Vec<_>>(),
    );
    // Necessary FP16 precision condition. Failure rejects16F even before image use.
    let input: Vec<f32> = (0..4097).map(|i| i as f32 * 10000.0 / 4096.0).collect();
    let actual = engine.run(&Job::half_precision(&input)?)?;
    let mut half = Check::default();
    half.compare(
        "fp16-rounding",
        &actual,
        &input.iter().map(|&v| v.into()).collect::<Vec<f64>>(),
    );
    Ok(
        serde_json::json!({"noise":statistics,"fp16_rounding_equal":half.equal,"fp16_rounding_different":half.different,"fp16_max_relative":half.max_relative,"fp16_eligible":half.different==0&&half_image.different==0,"rgba16_storage_equal":half_image.equal,"rgba16_storage_different":half_image.different,"rgba16_storage_max_relative":half_image.max_relative,"rgba32_storage_bit_exact":rgba32_bit_exact,"selected_intermediate":if rgba32_bit_exact{"RGBA32F"}else{"unproven"},"basis":"GPU QuantizeToF16 and actual RGBA16F/RGBA32F storage writes with image-to-buffer readback; production allocation and cache remain integration work"}),
    )
}
