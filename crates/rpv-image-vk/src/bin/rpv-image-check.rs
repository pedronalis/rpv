mod checks;
use rpv_image::{
    ChromaLocation, ColorSpec, Filter, Range, Target,
    filter::{self, Axis},
};
use rpv_image_vk::{Context, Engine, Job, Permit, Plane, Result};
#[derive(Default)]
struct Check {
    equal: usize,
    different: usize,
    max_abs: f64,
    max_relative: f64,
    max_lsb: f64,
    families: std::collections::BTreeMap<&'static str, usize>,
}
impl Check {
    fn compare(&mut self, name: &'static str, actual: &[f32], expected: &[f64]) {
        assert_eq!(actual.len(), expected.len());
        *self.families.entry(name).or_default() += actual.len();
        for (idx, (&a, &e)) in actual.iter().zip(expected).enumerate() {
            let error = (f64::from(a) - e).abs();
            self.max_abs = self.max_abs.max(error);
            let limit = if e.abs() <= 0.01 {
                1e-6
            } else {
                self.max_relative = self.max_relative.max(error / e.abs());
                1e-4 * e.abs()
            };
            if !a.is_finite() || !e.is_finite() || error > limit {
                self.different += 1;
                if self.different <= 12 && !name.starts_with("fp16-") {
                    eprintln!("{name}[{idx}] GPU={a} CPU={e} abs={error} limit={limit}");
                }
            } else {
                self.equal += 1;
            }
        }
    }
    fn compare_words(&mut self, name: &'static str, actual: &[u32], expected: &[u32]) {
        assert_eq!(actual.len(), expected.len());
        *self.families.entry(name).or_default() += actual.len();
        for (idx, (&a, &e)) in actual.iter().zip(expected).enumerate() {
            if a == e {
                self.equal += 1;
            } else {
                self.different += 1;
                if self.different <= 12 {
                    eprintln!("{name}[{idx}] GPU={a} CPU={e}");
                }
            }
        }
    }
    fn compare_lsb(&mut self, name: &'static str, actual: &[f32], expected: &[f64]) {
        assert_eq!(actual.len(), expected.len());
        *self.families.entry(name).or_default() += actual.len();
        for (idx, (&a, &e)) in actual.iter().zip(expected).enumerate() {
            let error = (f64::from(a) - e).abs();
            self.max_lsb = self.max_lsb.max(error);
            if a.is_finite() && e.is_finite() && error <= 1.0 && a.fract() == 0.0 {
                self.equal += 1;
            } else {
                self.different += 1;
                if self.different <= 12 {
                    eprintln!("{name}[{idx}] GPU={a} CPU={e} LSB={error}");
                }
            }
        }
    }
}
fn coverage_ok(check: &Check, stage: &str) -> bool {
    if stage == "tone-noise" {
        return check.families
            == std::collections::BTreeMap::from([
                ("color-decode", 2280),
                ("color-encode", 2211),
                ("tone", 5190),
                ("pq-roundtrip", 3867),
                ("pcg", 384),
                ("noise-lsb", 384),
                ("frame-stability", 8040),
                ("quantized-statistics", 393216),
                ("dither-bias", 2),
                ("quantized", 8040),
                ("deband", 17196),
                ("histogram", 6144),
                ("peak-state", 24),
                ("linear-overlay", 771),
                ("rgba32-storage", 16640),
            ]);
    }
    check.families
        == std::collections::BTreeMap::from([
            ("scale", 3408),
            ("odd-chroma2D", 12740),
            ("planar/NV12/P010", 210),
            ("range/matrix", 6030),
        ])
}
fn scale(engine: &mut Engine, check: &mut Check) -> Result<()> {
    for filter in [Filter::Bilinear, Filter::CatmullRom, Filter::Lanczos3] {
        for (source, target) in [
            (1, 1),
            (1, 17),
            (2, 7),
            (7, 3),
            (17, 1),
            (17, 31),
            (33, 65),
            (65, 17),
        ] {
            let weights = filter::weights(filter, source, target, 0.25).unwrap();
            for pattern in 0..4 {
                let input: Vec<f32> = (0..source)
                    .map(|i| match pattern {
                        0 => 0.375,
                        1 => i as f32 / source as f32,
                        2 => f32::from(i == source / 2),
                        _ => {
                            if i % 2 == 0 {
                                0.0
                            } else {
                                1.0
                            }
                        }
                    })
                    .collect();
                let double: Vec<f64> = input.iter().map(|&v| v.into()).collect();
                for antiring in [0.0, 1.0] {
                    let expected: Vec<_> = (0..target as usize)
                        .map(|i| weights.sample(i, &double, antiring).unwrap())
                        .collect();
                    check.compare(
                        "scale",
                        &engine.run(&Job::filter(
                            &weights,
                            &input,
                            source,
                            1,
                            Axis::Horizontal,
                            antiring as f32,
                        )?)?,
                        &expected,
                    );
                }
            }
        }
    }
    // Reconstruct the complete 4:2:0 lattice; odd crop must not change the step.
    for location in [
        ChromaLocation::Center,
        ChromaLocation::Left,
        ChromaLocation::TopLeft,
        ChromaLocation::Bottom,
    ] {
        let w =
            filter::chroma_weights(Filter::CatmullRom, 65, 1, location, Axis::Horizontal).unwrap();
        let h =
            filter::chroma_weights(Filter::CatmullRom, 49, 1, location, Axis::Vertical).unwrap();
        let input: Vec<f32> = (0..33 * 25)
            .map(|i| ((i * 17 % 251) as f32) / 255.0)
            .collect();
        let tmp = engine.run(&Job::filter(&w, &input, 33, 25, Axis::Horizontal, 1.0)?)?;
        let actual = engine.run(&Job::filter(&h, &tmp, 65, 25, Axis::Vertical, 1.0)?)?;
        let mut horizontal = Vec::new();
        for row in input.chunks(33) {
            let row: Vec<f64> = row.iter().map(|&v| v.into()).collect();
            for x in 0..65 {
                horizontal.push(w.sample(x, &row, 1.0).unwrap());
            }
        }
        let mut expected = vec![0.0; 65 * 49];
        for x in 0..65 {
            let col: Vec<f64> = (0..25).map(|y| horizontal[y * 65 + x]).collect();
            for y in 0..49 {
                expected[y * 65 + x] = h.sample(y, &col, 1.0).unwrap();
            }
        }
        check.compare("odd-chroma2D", &actual, &expected);
    }
    for bytes_per_component in [1u8, 2] {
        for interleaved in [false, true] {
            for shift in [0u8, 6] {
                if bytes_per_component == 1 && shift != 0 {
                    continue;
                }
                let step = bytes_per_component as usize * if interleaved { 2 } else { 1 };
                let offset = 1 + if interleaved {
                    bytes_per_component as usize
                } else {
                    0
                };
                let stride = 7 * step + 3;
                let mut bytes = vec![0u8; offset + stride * 5];
                let mut expected = Vec::new();
                for y in 0..5 {
                    for x in 0..7 {
                        let value = ((x + 7 * y) * 19) as u16
                            % if shift == 6 {
                                1024
                            } else if bytes_per_component == 1 {
                                256
                            } else {
                                4096
                            };
                        let packed = value << shift;
                        let i = offset + y * stride + x * step;
                        bytes[i] = packed as u8;
                        if bytes_per_component == 2 {
                            bytes[i + 1] = (packed >> 8) as u8;
                        }
                        expected.push(f64::from(value));
                    }
                }
                let plane = Plane {
                    width: 7,
                    height: 5,
                    offset,
                    row_stride: stride,
                    pixel_stride: step,
                    component_bytes: bytes_per_component,
                    bit_shift: shift,
                };
                check.compare(
                    "planar/NV12/P010",
                    &engine.run(&Job::unpack(&bytes, plane)?)?,
                    &expected,
                );
            }
        }
    }
    for matrix in [0, 1, 5, 6, 7, 9] {
        for depth in [8, 10, 12] {
            for range in [Range::Full, Range::Limited] {
                let spec = ColorSpec {
                    matrix,
                    primaries: 1,
                    transfer: 1,
                    range,
                    bit_depth: depth,
                    chroma_location: None,
                };
                let transform = rpv_image::color::Transform::new(spec, Target::sdr(203.0)).unwrap();
                let max = ((1u32 << depth) - 1) as f32;
                let codes: Vec<[f32; 3]> = (0..67)
                    .map(|i| {
                        [
                            max * i as f32 / 66.0,
                            max * ((i * 7) % 67) as f32 / 66.0,
                            max * ((i * 19) % 67) as f32 / 66.0,
                        ]
                    })
                    .collect();
                let expected: Vec<f64> = codes
                    .iter()
                    .flat_map(|c| transform.ycbcr_to_rgb(c.map(f64::from)))
                    .collect();
                check.compare(
                    "range/matrix",
                    &engine.run(&Job::ycbcr(&codes, spec)?)?,
                    &expected,
                );
            }
        }
    }
    Ok(())
}
fn run() -> Result<()> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    if args.len() != 3
        || !matches!(args[0].as_str(), "croma-scale" | "tone-noise")
        || args[1] != "--output"
    {
        return Err(rpv_image_vk::Error::Invalid(
            "expected {croma-scale|tone-noise} --output PATH",
        ));
    }
    let ctx = Context::new(Permit::from_env()?)?;
    let mut engine = Engine::new(ctx.clone())?;
    let mut check = Check::default();
    let precision = if args[0] == "croma-scale" {
        scale(&mut engine, &mut check)?;
        serde_json::Value::Null
    } else {
        checks::tone_noise(&mut engine, &mut check)?
    };
    ctx.check()?;
    let report = serde_json::json!({"stage":args[0],"precision":precision,"max_quantization_lsb":check.max_lsb,"families":check.families,"equal":check.equal,"different":check.different,"max_absolute":check.max_abs,"max_relative_above_0_01":check.max_relative,"absolute_gate_at_or_below_0_01":1e-6,"relative_gate":1e-4,"capabilities":ctx.capabilities()?,"production_integrated":false});
    use std::io::Write;
    let mut file = std::fs::File::options()
        .write(true)
        .create_new(true)
        .open(&args[2])?;
    writeln!(file, "{}", serde_json::to_string_pretty(&report)?)?;
    println!(
        "{}: equal={} different={} max_abs={} max_rel={}",
        args[0], check.equal, check.different, check.max_abs, check.max_relative
    );
    if !coverage_ok(&check, &args[0])
        || check.different != 0
        || (args[0] == "tone-noise" && precision["noise"]["dither_bias_ok"] != true)
    {
        return Err(rpv_image_vk::Error::Invalid(
            "GPU/CPU numerical gate failed",
        ));
    }
    Ok(())
}
fn main() {
    if let Err(e) = run() {
        eprintln!("{e}");
        std::process::exit(if matches!(e, rpv_image_vk::Error::Guard(_)) {
            75
        } else {
            1
        });
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn missing_family_cannot_pass_even_with_ten_thousand_equal() {
        let mut c = Check {
            equal: 22388,
            ..Default::default()
        };
        c.families = std::collections::BTreeMap::from([
            ("scale", 3408),
            ("odd-chroma2D", 12740),
            ("planar/NV12/P010", 210),
            ("range/matrix", 6030),
        ]);
        assert!(coverage_ok(&c, "croma-scale"));
        c.families.remove("range/matrix");
        c.equal -= 6030;
        assert!(c.equal > 10_000);
        assert!(!coverage_ok(&c, "croma-scale"));
    }
    #[test]
    fn nonfinite_reference_or_result_cannot_pass() {
        for v in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            let mut c = Check::default();
            c.compare("invalid CPU", &[0.0], &[v]);
            assert_eq!(c.different, 1);
            assert_eq!(c.equal, 0);
            let mut c = Check::default();
            c.compare("invalid GPU", &[v as f32], &[0.0]);
            assert_eq!(c.different, 1);
            assert_eq!(c.equal, 0);
        }
    }
}
