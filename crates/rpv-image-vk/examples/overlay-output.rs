//! Execute the player's actual overlay RGB functions against the approved CPU color model.
use rpv_image::{ColorSpec, OutputTransfer, Range, Target, color::Transform};
use rpv_image_vk::{Context, Engine, Job, Permit};
fn run() -> Result<(), Box<dyn std::error::Error>> {
    let ctx = Context::new(Permit::from_env()?)?;
    let mut equal = 0;
    let mut different = 0;
    let mut max_relative = 0.0f64;
    let mut max_absolute = 0.0f64;
    let mut inputs = vec![
        [0.0; 3],
        [1.0; 3],
        [0.04045; 3],
        [0.04046; 3],
        [1.0, 0.0, 0.0],
        [0.0, 1.0, 0.0],
        [0.0, 0.0, 1.0],
    ];
    for n in 0..4096u32 {
        inputs.push([
            n as f32 / 4095.0,
            ((n * 37) % 4096) as f32 / 4095.0,
            ((n * 277) % 4096) as f32 / 4095.0,
        ]);
    }
    let job = Job::blend(
        &vec![[0.0; 3]; inputs.len()],
        &inputs
            .iter()
            .map(|v| [v[0], v[1], v[2], 1.0])
            .collect::<Vec<_>>(),
    )?;
    for (name, source, uniform, marker) in [
        (
            "osd",
            include_str!("../../rpv/src/osd.wgsl"),
            "screen",
            "struct Screen",
        ),
        (
            "subtitle",
            include_str!("../../rpv/src/subtitle.wgsl"),
            "p",
            "struct Params",
        ),
    ] {
        for linear in [false, true] {
            for primaries in [1, 9] {
                let source = source
                    .split_once(marker)
                    .ok_or("overlay extraction boundary")?
                    .0;
                let prefix = source
                    .replace(
                        "const LINEAR:bool=false;",
                        &format!("const LINEAR:bool={linear};"),
                    )
                    .replace(&format!("{uniform}.primaries"), &format!("{primaries}u"));
                let shader = format!(
                    "{prefix}\n@group(0) @binding(0) var<storage,read> params:array<u32>;\n@group(0) @binding(1) var<storage,read> source:array<f32>;\n@group(0) @binding(2) var<storage,read_write> result:array<f32>;\n@compute @workgroup_size(64) fn main(@builtin(global_invocation_id) gid:vec3<u32>) {{let i=gid.x;if i>=params[1] {{return;}}let b=i/3u*7u+3u;let rgb=overlay_rgb(vec3(source[b],source[b+1u],source[b+2u]));result[i]=rgb[i%3u];}}"
                );
                let module = naga::front::wgsl::parse_str(&shader)?;
                let info = naga::valid::Validator::new(
                    naga::valid::ValidationFlags::all(),
                    naga::valid::Capabilities::all(),
                )
                .validate(&module)?;
                let words = naga::back::spv::write_vec(
                    &module,
                    &info,
                    &Default::default(),
                    Some(&naga::back::spv::PipelineOptions {
                        shader_stage: naga::ShaderStage::Compute,
                        entry_point: "main".into(),
                    }),
                )?;
                let bytes: Vec<_> = words.iter().flat_map(|v| v.to_le_bytes()).collect();
                let mut engine = Engine::with_shader_for_proof(ctx.clone(), &bytes)?;
                let actual = engine.run(&job)?;
                let target = Target {
                    primaries,
                    transfer: OutputTransfer::H273(16),
                    peak_nits: 600.0,
                    black_nits: 0.0,
                    bit_depth: 10,
                };
                let transform = Transform::new(
                    ColorSpec {
                        primaries: 1,
                        transfer: 13,
                        matrix: 1,
                        range: Range::Full,
                        chroma_location: None,
                        bit_depth: 8,
                    },
                    target,
                )?;
                for (input, output) in inputs.iter().zip(actual.as_chunks::<3>().0) {
                    // Overlay bitmaps are IEC sRGB, not the continuous H.273 video curve.
                    let reference = if linear {
                        let linear = input.map(|v| {
                            let v = f64::from(v);
                            203.0
                                * if v <= 0.04045 {
                                    v / 12.92
                                } else {
                                    ((v + 0.055) / 1.055).powf(2.4)
                                }
                        });
                        transform
                            .gamut_matrix()
                            .map(|row| row.iter().zip(linear).map(|(m, v)| m * v).sum())
                    } else {
                        input.map(f64::from)
                    };
                    for (&a, r) in output.iter().zip(reference) {
                        let error = (f64::from(a) - r).abs();
                        max_absolute = max_absolute.max(error);
                        if r.abs() > 0.01 {
                            max_relative = max_relative.max(error / r.abs());
                        }
                        let valid = a.is_finite()
                            && if r.abs() > 0.01 {
                                error <= r.abs() * 1e-4
                            } else {
                                error <= 1e-6
                            };
                        if valid {
                            equal += 1;
                        } else {
                            if different < 12 {
                                eprintln!(
                                    "different name={name} linear={linear} primaries={primaries} rgb={input:?} actual={a} reference={r} absolute={error}"
                                );
                            }
                            different += 1;
                        }
                    }
                }
                println!("{name} linear={linear} primaries={primaries} completed");
            }
        }
    }
    ctx.check()?;
    let report = serde_json::json!({"schema":1,"proof":"player-overlay-rgb","equal":equal,"different":different,"maximum_absolute":max_absolute,"maximum_relative":max_relative,"variants":8,"physical_hdr":false});
    use std::io::Write;
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(std::env::args_os().nth(1).ok_or("report required")?)?
        .write_all(serde_json::to_string_pretty(&report)?.as_bytes())?;
    println!("overlay: equal={equal} different={different}");
    if different != 0 {
        return Err("overlay RGB differs".into());
    }
    Ok(())
}
fn main() {
    if let Err(e) = run() {
        eprintln!("overlay proof failed: {e}");
        std::process::exit(1);
    }
}
