//! The network inside the pipeline: the 1x stage against the engine run alone on the same
//! converted input, the chroma conversion against the lab, held frames, and the recorded cost.
use super::*;
use rpv_image_vk::production::NeuralNet;
use std::{cell::Cell, path::PathBuf, rc::Rc, time::Instant};

const VECTORS: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../target/phase9/vectors");

/// The explicitly requested GPU proof requires its network.
fn model(net: &str) -> rpv_nn::Model {
    let dir = std::env::var_os("RPV_NN_VECTORS").map_or(PathBuf::from(VECTORS), PathBuf::from);
    let path = dir.join(net).join("model.rpvnn");
    let bytes = std::fs::read(&path).unwrap_or_else(|e| {
        panic!(
            "required GPU fixture {}: {e}. Set RPV_NN_VECTORS",
            path.display()
        )
    });
    let index = dir.join("index.json");
    let expected = if index.exists() {
        let data: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&index).unwrap()).unwrap();
        data["vectors"]
            .as_array()
            .unwrap()
            .iter()
            .find(|v| v["name"] == net)
            .and_then(|v| v["model_sha256"].as_str())
            .expect("model digest in vector index")
            .to_owned()
    } else {
        let name = match net {
            "net_C_64x48" => "rpv-restore1x-anime-v1.rpvnn",
            "net_A_64x48" => "rpv-restore2x-anime-v2.rpvnn",
            _ => panic!("no listed model for {net}"),
        };
        include_str!("../../../rpv-nn/models.sha256")
            .lines()
            .find_map(|line| {
                let (digest, file) = line.split_once(char::is_whitespace)?;
                (file.trim() == name).then(|| digest.to_owned())
            })
            .expect("listed production model digest")
    };
    let hash = rpv_nn::sha256(&bytes);
    let actual: String = hash.iter().map(|b| format!("{b:02x}")).collect();
    assert_eq!(actual, expected, "unexpected model {}", path.display());
    eprintln!("network {} sha256={actual}", path.display());
    rpv_nn::Model::parse(&bytes, &hash).unwrap()
}
/// The lab's picture for the network (`lab/nn/degrade.py`): luma and chroma codes divided by the
/// maximum; chroma enlarged bilinearly, left siting, cropped to the luma size.
fn lab_input(planes: &[Vec<f64>; 3], [w, h]: [usize; 2], depth: u8) -> Vec<f32> {
    let max = ((1_u32 << depth) - 1) as f32;
    let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
    let mut out = vec![0_f32; 3 * w * h];
    for (o, &v) in out.iter_mut().zip(&planes[0]) {
        *o = v as f32 / max;
    }
    for c in 1..3 {
        let chroma: Vec<f32> = planes[c].iter().map(|&v| v as f32).collect();
        let mut wide = vec![0_f32; ch * cw * 2];
        for r in 0..ch {
            for j in 0..cw {
                let (a, b) = (chroma[r * cw + j], chroma[r * cw + (j + 1).min(cw - 1)]);
                wide[r * 2 * cw + 2 * j] = a;
                wide[r * 2 * cw + 2 * j + 1] = (a + b) / 2.0;
            }
        }
        for y in 0..h {
            let i = y / 2;
            let other = if y % 2 == 0 {
                i.saturating_sub(1)
            } else {
                (i + 1).min(ch - 1)
            };
            for x in 0..w {
                let v = 0.75 * wide[i * 2 * cw + x] + 0.25 * wide[other * 2 * cw + x];
                out[c * w * h + y * w + x] = v / max;
            }
        }
    }
    out
}
/// The network's picture back on the source's chroma grid: the co-sited column, the mean of the
/// two rows the sample sits between.
fn grid_back(out: &[f32], [w, h]: [usize; 2]) -> [Vec<f32>; 3] {
    let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
    let luma = out[..w * h].iter().map(|v| v.clamp(0.0, 1.0)).collect();
    let chroma = |c: usize| {
        let at = |y: usize, x: usize| out[c * w * h + y.min(h - 1) * w + x];
        (0..ch * cw)
            .map(|k| {
                let (i, j) = (k / cw, k % cw);
                (0.5 * (at(2 * i, 2 * j) + at(2 * i + 1, 2 * j))).clamp(0.0, 1.0)
            })
            .collect()
    };
    [luma, chroma(1), chroma(2)]
}
fn unpack(words: &[u32], [w, h]: [usize; 2]) -> [Vec<f32>; 3] {
    let row = w.div_ceil(2);
    let unit = |v: u32| v as f32 / 65535.0;
    let luma = (0..w * h)
        .map(|k| unit((words[k / w * row + k % w / 2] >> (16 * (k % w % 2))) & 0xffff))
        .collect();
    let base = row * h;
    let chroma = |hi: u32| {
        (0..row * h.div_ceil(2))
            .map(|k| unit((words[base + k] >> (16 * hi)) & 0xffff))
            .collect()
    };
    [luma, chroma(0), chroma(1)]
}
fn psnr(a: &[f32], b: &[f32]) -> f64 {
    assert_eq!(a.len(), b.len());
    let mse = a
        .iter()
        .zip(b)
        .map(|(x, y)| f64::from(x - y).powi(2))
        .sum::<f64>()
        / a.len() as f64;
    if mse == 0.0 {
        200.0
    } else {
        -10.0 * mse.log10()
    }
}
struct Counting {
    plan: rpv_nn::Plan,
    runs: Rc<Cell<usize>>,
}
impl NeuralNet for Counting {
    fn input(&self) -> (vk::Buffer, u64) {
        self.plan.input()
    }
    fn output(&self) -> (vk::Buffer, u64) {
        self.plan.output()
    }
    fn output_size(&self) -> [u32; 3] {
        self.plan.output_size()
    }
    fn steps(&self) -> usize {
        self.plan.steps()
    }
    unsafe fn record(
        &mut self,
        cb: vk::CommandBuffer,
        steps: std::ops::Range<usize>,
    ) -> rpv_image_vk::Result<()> {
        if steps.start == 0 {
            self.runs.set(self.runs.get() + 1);
        }
        unsafe { NeuralNet::record(&mut self.plan, cb, steps) }
    }
}
fn queue(ctx: &Device) -> vk::Queue {
    unsafe { ctx.device.get_device_queue(ctx.family, 0) }
}
fn neural_settings(extent: [u32; 2], depth: u8) -> Settings {
    let mut s = settings(extent, depth, false);
    s.neural = true;
    s
}
fn precision(ctx: &Device, m: &rpv_nn::Model) -> rpv_nn::Precision {
    if ctx.int8 && m.has_int8() {
        rpv_nn::Precision::Int8
    } else {
        rpv_nn::Precision::Fp32
    }
}
struct Stage {
    pipeline: Pipeline,
    runs: Rc<Cell<usize>>,
    compact: Buffer,
    /// The network's output buffer and its channels, height, width.
    net_output: (vk::Buffer, u64),
    net_size: [u32; 3],
}
fn stage(
    ctx: &Arc<Device>,
    m: &rpv_nn::Model,
    s: Settings,
    bytes: &[u8],
    p: rpv_nn::Precision,
) -> Stage {
    let mut pipeline = Pipeline::new(
        ctx.clone(),
        Plan::new(s.clone(), bytes.len() as u64).unwrap(),
        bytes.len() as u64,
    )
    .unwrap();
    let runs = Rc::new(Cell::new(0));
    let plan = rpv_nn::Plan::new(ctx.clone(), m, s.source.extent, p, rpv_nn::NN_BUDGET).unwrap();
    let (net_output, net_size) = (plan.output(), plan.output_size());
    pipeline
        .attach_neural(Box::new(Counting {
            plan,
            runs: runs.clone(),
        }))
        .unwrap();
    let compact = Buffer::new(ctx.clone(), pipeline.restored_buffer().map_or(4, |b| b.1));
    unsafe { pipeline.prepare(Input::Cpu(bytes), 1).unwrap() };
    Stage {
        pipeline,
        runs,
        compact,
        net_output,
        net_size,
    }
}
impl Stage {
    /// Records one frame of the pipeline, copies the restore planes out and commits the network.
    fn draw(&mut self, ctx: &Device) -> Vec<u32> {
        let (p, compact) = (&mut self.pipeline, &self.compact);
        submit(ctx, |cb| unsafe {
            p.record_video(cb).unwrap();
            ctx.device.cmd_copy_buffer(
                cb,
                p.restored_buffer().unwrap().0,
                compact.handle,
                &[vk::BufferCopy::default().size(compact.size)],
            );
            ctx.device.cmd_pipeline_barrier2(
                cb,
                &vk::DependencyInfo::default().memory_barriers(&[vk::MemoryBarrier2::default()
                    .src_stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS)
                    .src_access_mask(vk::AccessFlags2::MEMORY_WRITE)
                    .dst_stage_mask(vk::PipelineStageFlags2::HOST)
                    .dst_access_mask(vk::AccessFlags2::HOST_READ)]),
            );
        });
        p.neural_committed();
        compact
            .bytes()
            .as_chunks::<4>()
            .0
            .iter()
            .map(|v| u32::from_le_bytes(*v))
            .collect()
    }
    fn next_frame(&mut self, id: u64) {
        unsafe {
            self.pipeline
                .prepare_frame(Input::Retained, id, None, 0.0, false)
                .unwrap()
        };
    }
}

/// One frame through the whole pipeline to the encoded picture, committed like the player does.
fn picture(ctx: &Arc<Device>, p: &mut Pipeline, canvas: [u32; 2]) -> Vec<u8> {
    picture_after(ctx, p, canvas, None)
}
/// As `picture`; with an id, the finished network output is adopted for that frame first.
fn picture_after(
    ctx: &Arc<Device>,
    p: &mut Pipeline,
    canvas: [u32; 2],
    adopt: Option<u64>,
) -> Vec<u8> {
    let output = Buffer::new(ctx.clone(), u64::from(canvas[0] * canvas[1]) * 4);
    submit(ctx, |cb| unsafe {
        if let Some(id) = adopt {
            p.sliced_adopt(cb, id).unwrap();
        }
        p.record_video(cb).unwrap();
        p.record_encode(cb).unwrap();
        ctx.device.cmd_copy_image_to_buffer(
            cb,
            p.encoded().0,
            vk::ImageLayout::GENERAL,
            output.handle,
            &[vk::BufferImageCopy::default()
                .image_subresource(
                    vk::ImageSubresourceLayers::default()
                        .aspect_mask(vk::ImageAspectFlags::COLOR)
                        .layer_count(1),
                )
                .image_extent(vk::Extent3D {
                    width: canvas[0],
                    height: canvas[1],
                    depth: 1,
                })],
        );
        ctx.device.cmd_pipeline_barrier2(
            cb,
            &vk::DependencyInfo::default().memory_barriers(&[vk::MemoryBarrier2::default()
                .src_stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS)
                .src_access_mask(vk::AccessFlags2::MEMORY_WRITE)
                .dst_stage_mask(vk::PipelineStageFlags2::HOST)
                .dst_access_mask(vk::AccessFlags2::HOST_READ)]),
        );
    });
    p.neural_committed();
    output.bytes()
}

/// The lab's own numbers: `upsample_chroma` of a 3x3 chroma plane, cropped to 5x5.
#[test]
fn chroma_enlargement_equals_the_labs_upsample_chroma() {
    const LAB: [f32; 25] = [
        16.0, 28.0, 40.0, 65.0, 90.0, 62.0, 48.125, 34.25, 82.75, 131.25, 154.0, 88.375, 22.75,
        118.25, 213.75, 150.0, 97.375, 44.75, 126.0, 207.25, 50.0, 75.125, 100.25, 106.0, 111.75,
    ];
    let cb = vec![16.0, 40.0, 90.0, 200.0, 17.0, 255.0, 0.0, 128.0, 64.0];
    let planes = [vec![0.0; 25], cb, vec![0.0; 9]];
    let got = lab_input(&planes, [5, 5], 8);
    for (k, lab) in LAB.iter().enumerate() {
        assert!((got[25 + k] * 255.0 - lab).abs() < 1e-3, "sample {k}");
    }
}

#[test]
#[ignore = "GPU proof; run only through placa.sh run"]
fn neural_1x_stage_equals_the_engine_alone_on_the_lab_converted_input() {
    let Some(ctx) = guarded_device(
        "neural::neural_1x_stage_equals_the_engine_alone_on_the_lab_converted_input",
    ) else {
        return;
    };
    let m = model("net_C_64x48");
    let mut worst = f64::MAX;
    for depth in [8, 10] {
        for extent in [[64_u32, 48], [65, 47], [33, 31]] {
            let (planes, bytes) = fixture(extent, depth);
            let size = extent.map(|n| n as usize);
            let mut alone = rpv_nn::Plan::new(
                ctx.clone(),
                &m,
                extent,
                rpv_nn::Precision::Fp32,
                rpv_nn::NN_BUDGET,
            )
            .unwrap();
            let want = alone
                .run_once(
                    queue(&ctx),
                    ctx.family,
                    &lab_input(&planes, size, depth),
                    false,
                )
                .unwrap();
            let want = grid_back(&want, size);
            let mut st = stage(
                &ctx,
                &m,
                neural_settings(extent, depth),
                &bytes,
                rpv_nn::Precision::Fp32,
            );
            let got = unpack(&st.draw(&ctx), size);
            for (plane, (g, w)) in got.iter().zip(&want).enumerate() {
                let db = psnr(g, w);
                worst = worst.min(db);
                assert!(
                    db >= 60.0,
                    "{depth}-bit {extent:?} plane {plane}: {db:.1} dB"
                );
            }
            assert_eq!(st.runs.get(), 1);
        }
    }
    println!(
        "neural 1x stage: worst plane {worst:.1} dB against the engine alone; 8/10-bit, even and odd sizes"
    );
    assert_eq!(ctx.errors.load(Ordering::SeqCst), 0);
}

#[test]
#[ignore = "GPU proof; run only through the offscreen guard"]
fn anime_1x_keeps_source_chroma_and_limits_luma_changes() {
    let Some(ctx) = guarded_device("neural::anime_1x_keeps_source_chroma_and_limits_luma_changes")
    else {
        return;
    };
    let m = model("net_C_64x48");
    for depth in [8, 10] {
        let extent = [65, 47];
        let size = extent.map(|n| n as usize);
        let (planes, bytes) = fixture(extent, depth);
        let mut plain = stage(
            &ctx,
            &m,
            neural_settings(extent, depth),
            &bytes,
            rpv_nn::Precision::Fp32,
        );
        let full = unpack(&plain.draw(&ctx), size);
        let mut anime_settings = neural_settings(extent, depth);
        anime_settings.denoise = true;
        let mut anime = stage(&ctx, &m, anime_settings, &bytes, rpv_nn::Precision::Fp32);
        anime.pipeline.preserve_anime_source_detail();
        anime.next_frame(1);
        let got = unpack(&anime.draw(&ctx), size);
        let max = ((1_u32 << depth) - 1) as f32;
        let out_anime = picture(&ctx, &mut anime.pipeline, extent);
        let mut classic = Pipeline::new(
            ctx.clone(),
            Plan::new(settings(extent, depth, false), bytes.len() as u64).unwrap(),
            bytes.len() as u64,
        )
        .unwrap();
        unsafe { classic.prepare(Input::Cpu(&bytes), 1).unwrap() };
        let out_classic = picture(&ctx, &mut classic, extent);
        for (px, (a, c)) in out_anime
            .as_chunks::<4>()
            .0
            .iter()
            .zip(out_classic.as_chunks::<4>().0.iter())
            .enumerate()
        {
            let drb =
                (i32::from(a[0]) - i32::from(a[2])).abs_diff(i32::from(c[0]) - i32::from(c[2]));
            let drg =
                (i32::from(a[0]) - i32::from(a[1])).abs_diff(i32::from(c[0]) - i32::from(c[1]));
            let dbg =
                (i32::from(a[2]) - i32::from(a[1])).abs_diff(i32::from(c[2]) - i32::from(c[1]));
            assert!(
                drb <= 2 && drg <= 2 && dbg <= 2,
                "{depth}-bit pixel {px}: anime {a:?} vs classic {c:?} altered source chroma"
            );
        }
        let code = f32::from(1u16 << (depth - 8));
        let mut network_bias = 0.0;
        let mut anime_bias = 0.0;
        for ((&value, &source), &network) in got[0].iter().zip(&planes[0]).zip(&full[0]) {
            let change = value * max - source as f32;
            // The fixture has shallow vertical bands. With no compression metadata
            // there is no AA contribution or high-compression luma allowance.
            assert!(change.abs() <= 4.0 * code + 0.017, "{depth}-bit luma");
            network_bias += network * max - source as f32;
            anime_bias += change;
        }
        assert!(
            anime_bias.abs() < 0.25 * network_bias.abs(),
            "{depth}-bit luma shift: {anime_bias} vs {network_bias}"
        );
    }
    assert_eq!(ctx.errors.load(Ordering::SeqCst), 0);
}

#[test]
#[ignore = "GPU proof; run only through the offscreen guard"]
fn anime_1x_softens_diagonal_steps_and_leaves_straight_edges_intact() {
    let Some(ctx) =
        guarded_device("neural::anime_1x_softens_diagonal_steps_and_leaves_straight_edges_intact")
    else {
        return;
    };
    let m = model("net_C_64x48");
    let extent = [33, 31];
    let [w, h] = extent.map(|n| n as usize);
    let (_, mut bytes) = fixture(extent, 8);
    for [dx, dy] in [[1, 0], [1, 1], [2, 1], [1, -2]] {
        for (index, luma) in bytes[..w * h].iter_mut().enumerate() {
            let x = (index % w) as i32 - 16;
            let y = (index / w) as i32 - 15;
            *luma = if x * dx + y * dy >= 0 { 200 } else { 40 };
        }
        let mut st = stage(
            &ctx,
            &m,
            neural_settings(extent, 8),
            &bytes,
            rpv_nn::Precision::Fp32,
        );
        st.pipeline.preserve_anime_source_detail();
        st.next_frame(1);
        let got = unpack(&st.draw(&ctx), [w, h]);
        let mut input_error = 0.0;
        let mut result_error = 0.0;
        for y in 4..h - 4 {
            for x in 4..w - 4 {
                let index = y * w + x;
                let distance = (x as i32 - 16) * dx + (y as i32 - 15) * dy;
                // Integrate coverage from the continuous edge using a 16x16 grid.
                let bright = (0..16)
                    .flat_map(|row| (0..16).map(move |col| (row, col)))
                    .filter(|&(row, col)| {
                        32 * distance + dx * (2 * col + 1 - 16) + dy * (2 * row + 1 - 16) >= -16
                    })
                    .count() as f32;
                let reference = 40.0 + 160.0 * bright / 256.0;
                let input = bytes[index] as f32;
                let result = got[0][index] * 255.0;
                assert!((35.99..=204.01).contains(&result), "ringing: {result}");
                if reference == input {
                    assert!((result - input).abs() < 4.02, "blurred plateau");
                } else {
                    input_error += (input - reference).abs();
                    result_error += (result - reference).abs();
                }
            }
        }
        if dy != 0 {
            assert!(
                result_error < 0.60 * input_error,
                "slope [{dx}, {dy}]: {result_error} vs raw {input_error}"
            );
        }
    }
    // An isolated bright corner can look like a diagonal in its central 3x3.
    bytes[..w * h].fill(40);
    let corner = 15 * w + 16;
    for i in [corner + 1, corner + w, corner + w + 1] {
        bytes[i] = 200;
    }
    let mut st = stage(
        &ctx,
        &m,
        neural_settings(extent, 8),
        &bytes,
        rpv_nn::Precision::Fp32,
    );
    st.pipeline.preserve_anime_source_detail();
    st.next_frame(1);
    let got = unpack(&st.draw(&ctx), [w, h])[0][corner] * 255.0;
    assert!(
        (got - 40.0).abs() < 4.02,
        "halo across isolated corner: {got}"
    );

    // A one-code fluctuation in a distant sample must not switch AA on at full strength.
    bytes[corner + 2 * w] = 200;
    let mut previous: Option<f32> = None;
    for (i, value) in [119, 120, 121].into_iter().enumerate() {
        bytes[corner + 2] = value;
        unsafe {
            st.pipeline
                .prepare_frame(Input::Cpu(&bytes), i as u64 + 2, None, 0.0, false)
                .unwrap()
        };
        let got = unpack(&st.draw(&ctx), [w, h])[0][corner] * 255.0;
        if let Some(before) = previous {
            assert!((got - before).abs() < 2.0, "AA flicker: {before} to {got}");
        }
        previous = Some(got);
    }

    // This transition spans two pixels by design. Increase its central contrast
    // while preserving the plateaus and the width of the transition.
    for (index, luma) in bytes[..w * h].iter_mut().enumerate() {
        *luma = match index % w {
            0..=14 => 40,
            15 => 80,
            16 => 160,
            _ => 200,
        };
    }
    let mut st = stage(
        &ctx,
        &m,
        neural_settings(extent, 8),
        &bytes,
        rpv_nn::Precision::Fp32,
    );
    st.pipeline.preserve_anime_source_detail();
    st.next_frame(1);
    let got = unpack(&st.draw(&ctx), [w, h]);
    for row in got[0].chunks_exact(w).skip(4).take(h - 8) {
        assert!((row[16] - row[15]) * 255.0 > 89.0, "soft ink edge");
        assert!((row[14] * 255.0 - 40.0).abs() < 4.02);
        assert!((row[17] * 255.0 - 200.0).abs() < 4.02);
    }
    assert_eq!(ctx.errors.load(Ordering::SeqCst), 0);
}

#[test]
#[ignore = "GPU proof; run only through placa.sh run"]
fn a_held_frame_is_not_recomputed_and_a_new_frame_is() {
    let Some(ctx) = guarded_device("neural::a_held_frame_is_not_recomputed_and_a_new_frame_is")
    else {
        return;
    };
    let m = model("net_C_64x48");
    let extent = [64_u32, 48];
    let (_, bytes) = fixture(extent, 8);
    let mut st = stage(
        &ctx,
        &m,
        neural_settings(extent, 8),
        &bytes,
        rpv_nn::Precision::Fp32,
    );
    let first = st.draw(&ctx);
    assert_eq!(st.runs.get(), 1);
    // The same frame again (held, paused, an overlay change): no recording of the network.
    st.next_frame(1);
    assert!(st.pipeline.neural_holds_frame());
    assert_eq!(
        st.draw(&ctx),
        first,
        "the held frame shows the same picture"
    );
    assert_eq!(st.runs.get(), 1);
    // A recording that was never submitted does not count as computed.
    st.next_frame(2);
    assert!(!st.pipeline.neural_holds_frame());
    submit(&ctx, |cb| unsafe { st.pipeline.record_video(cb).unwrap() });
    assert_eq!(st.runs.get(), 2);
    st.next_frame(2);
    assert_eq!(st.draw(&ctx).len(), first.len());
    assert_eq!(st.runs.get(), 3, "abandoned output is recomputed");
    st.next_frame(2);
    st.draw(&ctx);
    assert_eq!(st.runs.get(), 3);
    assert_eq!(ctx.errors.load(Ordering::SeqCst), 0);
}

#[test]
#[ignore = "GPU proof; run only through placa.sh run"]
fn neural_cost_is_recorded() {
    let Some(ctx) = guarded_device("neural::neural_cost_is_recorded") else {
        return;
    };
    let (c, a) = (model("net_C_64x48"), model("net_A_64x48"));
    fn time(mut frame: impl FnMut(u64)) -> f64 {
        for id in 0..3 {
            frame(id);
        }
        let start = Instant::now();
        for id in 3..11 {
            frame(id);
        }
        start.elapsed().as_secs_f64() * 1000.0 / 8.0
    }
    // 1x at 1080p inside the pipeline: the whole frame with the stage on and off.
    let extent = [1920_u32, 1080];
    let luma = vec![90_u8; (extent[0] * extent[1]) as usize];
    let bytes: Vec<u8> = luma
        .iter()
        .copied()
        .chain(std::iter::repeat_n(
            128,
            (extent[0] * extent[1] / 2) as usize,
        ))
        .enumerate()
        .map(|(i, v)| v.wrapping_add(((i * 7919) % 37) as u8))
        .collect();
    let p = precision(&ctx, &c);
    let mut on = stage(&ctx, &c, neural_settings(extent, 8), &bytes, p);
    let allocated = on.pipeline.allocated_bytes();
    // Not `draw`: its copy of the picture to the host costs several times the network.
    let on_ms = time(|id| {
        on.next_frame(id);
        submit(&ctx, |cb| unsafe { on.pipeline.record_video(cb).unwrap() });
        on.pipeline.neural_committed();
    });
    let off_ms = {
        let mut s = settings(extent, 8, false);
        s.neural = false;
        let mut plain = Pipeline::new(
            ctx.clone(),
            Plan::new(s, bytes.len() as u64).unwrap(),
            bytes.len() as u64,
        )
        .unwrap();
        unsafe { plain.prepare(Input::Cpu(&bytes), 1).unwrap() };
        time(|id| {
            unsafe {
                plain
                    .prepare_frame(Input::Retained, id, None, 0.0, false)
                    .unwrap()
            };
            submit(&ctx, |cb| unsafe { plain.record_video(cb).unwrap() });
        })
    };
    println!(
        "neural cost 1x 1920x1080 ({p:?}): {on_ms:.2} ms per source frame with the stage, {off_ms:.2} ms without; network plan {:.0} MiB",
        (allocated as f64) / 1048576.0
    );
    // 2x at 720p: the engine alone (the stage around it is not wired yet).
    let extent = [1280_u32, 720];
    let p = precision(&ctx, &a);
    let mut plan = rpv_nn::Plan::new(ctx.clone(), &a, extent, p, rpv_nn::NN_BUDGET).unwrap();
    let mib = plan.allocated_bytes() as f64 / 1048576.0;
    let steps = plan.steps();
    let ms = time(|_| {
        submit(&ctx, |cb| unsafe {
            plan.record(cb, 0..steps, None).unwrap()
        })
    });
    println!(
        "neural cost 2x 1280x720 ({p:?}): {ms:.2} ms per source frame, engine alone; network plan {mib:.0} MiB"
    );
    assert_eq!(ctx.errors.load(Ordering::SeqCst), 0);
}

#[test]
#[ignore = "GPU proof; run only through placa.sh run"]
fn neural_2x_stage_equals_the_engine_alone_at_twice_the_size() {
    let Some(ctx) =
        guarded_device("neural::neural_2x_stage_equals_the_engine_alone_at_twice_the_size")
    else {
        return;
    };
    let m = model("net_A_64x48");
    let mut worst = 0_u8;
    let mut mean_worst = 0.0_f64;
    for depth in [8_u8, 10] {
        for extent in [[64_u32, 48], [65, 47]] {
            let (planes, bytes) = fixture(extent, depth);
            let size = extent.map(|n| n as usize);
            let twice = extent.map(|n| n * 2);
            let max = ((1_u32 << depth) - 1) as f32;
            // The engine alone on the lab's input, as 4:4:4 codes at twice the size.
            let mut alone = rpv_nn::Plan::new(
                ctx.clone(),
                &m,
                extent,
                rpv_nn::Precision::Fp32,
                rpv_nn::NN_BUDGET,
            )
            .unwrap();
            let out = alone
                .run_once(
                    queue(&ctx),
                    ctx.family,
                    &lab_input(&planes, size, depth),
                    false,
                )
                .unwrap();
            assert_eq!(alone.output_size(), [3, twice[1], twice[0]]);
            // Reference: the unchanged 4:4:4 path at the enlarged size, fed those codes.
            let mut reference = settings(twice, depth, false);
            reference.source.subsampling = [0, 0];
            reference.source.packing = Packing::Planar;
            let mut ref_bytes = vec![];
            for v in &out {
                let code = (v.clamp(0.0, 1.0) * max).round() as u16;
                if depth == 8 {
                    ref_bytes.push(code as u8);
                } else {
                    ref_bytes.extend_from_slice(&code.to_le_bytes());
                }
            }
            let mut plain = Pipeline::new(
                ctx.clone(),
                Plan::new(reference, ref_bytes.len() as u64).unwrap(),
                ref_bytes.len() as u64,
            )
            .unwrap();
            unsafe { plain.prepare(Input::Cpu(&ref_bytes), 1).unwrap() };
            let want = picture(&ctx, &mut plain, twice);
            // The stage: the same network inside the pipeline, edge geometry, no scaler.
            let mut s = neural_settings(extent, depth);
            s.edge = true;
            s.output = twice;
            s.canvas = twice;
            let mut st = stage(&ctx, &m, s, &bytes, rpv_nn::Precision::Fp32);
            let got = picture(&ctx, &mut st.pipeline, twice);
            assert_eq!(st.runs.get(), 1);
            let diffs: Vec<u8> = got.iter().zip(&want).map(|(a, b)| a.abs_diff(*b)).collect();
            let mean = diffs.iter().map(|&d| f64::from(d)).sum::<f64>() / diffs.len() as f64;
            let top = diffs.iter().max().copied().unwrap();
            assert!(
                top <= 2 && mean < 0.5,
                "{depth}-bit {extent:?}: mean {mean} worst {top}"
            );
            worst = worst.max(top);
            mean_worst = mean_worst.max(mean);
        }
    }
    println!(
        "neural 2x stage: worst {worst} output codes (mean at most {mean_worst:.3}) against the engine alone at twice the size; 8/10-bit, even and odd sizes"
    );
    assert_eq!(ctx.errors.load(Ordering::SeqCst), 0);
}

#[test]
#[ignore = "GPU proof; run only through placa.sh run"]
fn key_off_keeps_the_classic_bytes_and_the_stage_never_runs_without_a_network() {
    let Some(ctx) = guarded_device(
        "neural::key_off_keeps_the_classic_bytes_and_the_stage_never_runs_without_a_network",
    ) else {
        return;
    };
    let net = model("net_C_64x48");
    for depth in [8_u8, 10] {
        for extent in [[64_u32, 48], [65, 47]] {
            let (_, bytes) = fixture(extent, depth);
            // Key off: the settings of today with every restore stage on, no model anywhere.
            let mut s = settings(extent, depth, true);
            (s.clean, s.dering, s.denoise) = (true, true, true);
            assert!(!s.neural);
            let build = || {
                let mut p = Pipeline::new(
                    ctx.clone(),
                    Plan::new(s.clone(), bytes.len() as u64).unwrap(),
                    bytes.len() as u64,
                )
                .unwrap();
                unsafe { p.prepare(Input::Cpu(&bytes), 1).unwrap() };
                p
            };
            let (mut a, mut b) = (build(), build());
            assert_eq!(a.neural_steps(), 0);
            assert_eq!(
                picture(&ctx, &mut a, extent),
                picture(&ctx, &mut b, extent),
                "{depth}-bit {extent:?}"
            );
            {
                let m = &net;
                let plan = rpv_nn::Plan::new(
                    ctx.clone(),
                    m,
                    extent,
                    rpv_nn::Precision::Fp32,
                    rpv_nn::NN_BUDGET,
                )
                .unwrap();
                let runs = Rc::new(Cell::new(0));
                assert!(
                    a.attach_neural(Box::new(Counting { plan, runs })).is_err(),
                    "a plan without the stage takes no network"
                );
            }
            // The stage on and no network attached: an error, never a silently classic picture.
            let mut on = Pipeline::new(
                ctx.clone(),
                Plan::new(neural_settings(extent, depth), bytes.len() as u64).unwrap(),
                bytes.len() as u64,
            )
            .unwrap();
            unsafe { on.prepare(Input::Cpu(&bytes), 1).unwrap() };
            let mut refused = false;
            submit(&ctx, |cb| unsafe {
                refused = on.record_video(cb).is_err();
            });
            assert!(refused);
        }
    }
    assert_eq!(ctx.errors.load(Ordering::SeqCst), 0);
}

/// The network of `p` for the frame in `bytes` in slices of three steps, one command buffer each
/// (one per refresh in the player), then the frame drawn with the output adopted.
fn sliced_picture(
    ctx: &Arc<Device>,
    p: &mut Pipeline,
    canvas: [u32; 2],
    bytes: &[u8],
    id: u64,
) -> Vec<u8> {
    p.enable_slicing().unwrap();
    // A frame is already on screen when a run starts: the images are in their working layout.
    p.sliced_show(false).unwrap();
    picture_after(ctx, p, canvas, None);
    unsafe { p.sliced_begin(Input::Cpu(bytes)).unwrap() };
    let n = p.neural_steps();
    let (mut at, mut first) = (0, true);
    while at < n {
        let end = (at + 3).min(n);
        submit(ctx, |cb| unsafe {
            p.sliced_record(cb, at..end, first).unwrap()
        });
        (at, first) = (end, false);
    }
    p.sliced_show(true).unwrap();
    picture_after(ctx, p, canvas, Some(id))
}

#[test]
#[ignore = "GPU proof; run only through placa.sh run"]
fn a_sliced_run_gives_the_bytes_of_the_whole_run_1x_and_2x() {
    let Some(ctx) =
        guarded_device("neural::a_sliced_run_gives_the_bytes_of_the_whole_run_1x_and_2x")
    else {
        return;
    };
    let (m1, m2) = (model("net_C_64x48"), model("net_A_64x48"));
    let extent = [64_u32, 48];
    let (_, bytes) = fixture(extent, 8);
    for (m, double) in [(&m1, false), (&m2, true)] {
        let mut s = neural_settings(extent, 8);
        if double {
            s.edge = true;
            s.output = extent.map(|n| n * 2);
            s.canvas = s.output;
        }
        let canvas = s.canvas;
        let mut whole = stage(&ctx, m, s.clone(), &bytes, rpv_nn::Precision::Fp32);
        let want = picture(&ctx, &mut whole.pipeline, canvas);
        let mut sliced = stage(&ctx, m, s, &bytes, rpv_nn::Precision::Fp32);
        let got = sliced_picture(&ctx, &mut sliced.pipeline, canvas, &bytes, 1);
        assert!(
            got == want,
            "{}: the sliced run differs from the whole run",
            if double { "2x" } else { "1x" }
        );
        assert!(sliced.pipeline.sliced_holds(1));
        // Held: drawn again with nothing recorded for the network, same bytes.
        sliced.next_frame(1);
        sliced.pipeline.sliced_show(true).unwrap();
        assert!(picture_after(&ctx, &mut sliced.pipeline, canvas, None) == want);
    }
    assert_eq!(ctx.errors.load(Ordering::SeqCst), 0);
}

#[test]
#[ignore = "GPU proof; run only through the offscreen guard"]
fn fresh_2x_pipeline_can_run_slices_before_its_first_redraw() {
    let Some(ctx) =
        guarded_device("neural::fresh_2x_pipeline_can_run_slices_before_its_first_redraw")
    else {
        return;
    };
    let model = model("net_A_64x48");
    let extent = [64, 48];
    let canvas = [96, 72];
    for depth in [8, 10] {
        let (_, bytes_a) = fixture(extent, depth);
        let mut bytes_b = bytes_a.clone();
        bytes_b[17 * usize::from(depth.div_ceil(8)) + usize::from(depth == 10)] ^= 0x10;
        let mut s = neural_settings(extent, depth);
        s.edge = true;
        s.output = canvas;
        s.canvas = canvas;
        let upload_bytes = bytes_a.len() as u64;
        let build = || {
            Pipeline::new(
                ctx.clone(),
                Plan::new(s.clone(), upload_bytes).unwrap(),
                upload_bytes,
            )
            .unwrap()
        };
        for native in [true, false] {
            let mut p = build();
            let net = rpv_nn::Plan::new_ping_pong(
                ctx.clone(),
                &model,
                extent,
                rpv_nn::Precision::Fp32,
                rpv_nn::NN_BUDGET,
            )
            .unwrap();
            p.attach_neural(Box::new(net)).unwrap();
            p.enable_slicing().unwrap();
            p.sliced_start_before_first_draw();
            assert!(p.sliced_is_ping_pong());
            let steps = p.neural_steps();
            let middle = steps / 2;
            assert!(middle > 0);
            for (id, bytes) in [(1, &bytes_a), (2, &bytes_b)] {
                let images = native.then(|| upload(ctx.clone(), bytes, depth, extent));
                let input = || match &images {
                    Some(images) => Input::Gpu(SourceViews {
                        views: [images[0].view, images[1].view, images[1].view],
                        layout: vk::ImageLayout::GENERAL,
                    }),
                    None => Input::Cpu(bytes),
                };
                unsafe { p.sliced_begin(input()).unwrap() };
                submit(&ctx, |cb| unsafe {
                    p.sliced_record(cb, 0..middle, true).unwrap()
                });
                if id == 1 {
                    p.sliced_first_submitted();
                }
                assert!(!p.sliced_finish_first_slice());
                submit(&ctx, |cb| unsafe {
                    p.sliced_record(cb, middle..steps, false).unwrap()
                });
                assert!(p.sliced_adopt_ready(id));
                unsafe { p.prepare(input(), id).unwrap() };
                p.sliced_show(true).unwrap();
                let actual = picture(&ctx, &mut p, canvas);
                let mut whole = stage(&ctx, &model, s.clone(), bytes, rpv_nn::Precision::Fp32);
                unsafe { whole.pipeline.prepare(input(), id).unwrap() };
                assert_eq!(
                    actual,
                    picture(&ctx, &mut whole.pipeline, canvas),
                    "{depth}-bit, native={native}, frame={id}"
                );
            }
        }
    }
    assert_eq!(ctx.errors.load(Ordering::SeqCst), 0);
}

#[test]
#[ignore = "GPU proof; run only through placa.sh run"]
fn a_late_1x_frame_is_the_classic_picture() {
    let Some(ctx) = guarded_device("neural::a_late_1x_frame_is_the_classic_picture") else {
        return;
    };
    let m = model("net_C_64x48");
    let extent = [64_u32, 48];
    let (_, bytes) = fixture(extent, 8);
    // The classic picture: the same source with the key off.
    let off = settings(extent, 8, false);
    let canvas = off.canvas;
    let mut classic = Pipeline::new(
        ctx.clone(),
        Plan::new(off, bytes.len() as u64).unwrap(),
        bytes.len() as u64,
    )
    .unwrap();
    unsafe { classic.prepare(Input::Cpu(&bytes), 1).unwrap() };
    let want = picture(&ctx, &mut classic, canvas);
    let mut st = stage(
        &ctx,
        &m,
        neural_settings(extent, 8),
        &bytes,
        rpv_nn::Precision::Fp32,
    );
    st.pipeline.preserve_anime_source_detail();
    st.pipeline.enable_slicing().unwrap();
    st.pipeline.sliced_show(false).unwrap();
    let got = picture_after(&ctx, &mut st.pipeline, canvas, None);
    assert!(got == want, "the late frame is not the key-off picture");
    assert_eq!(st.runs.get(), 0, "no network work for a late frame");
    assert_eq!(ctx.errors.load(Ordering::SeqCst), 0);
}

#[test]
#[ignore = "GPU proof; run only through the offscreen guard"]
fn anime_1x_slices_keep_the_current_source_on_cpu_and_gpu() {
    let Some(ctx) =
        guarded_device("neural::anime_1x_slices_keep_the_current_source_on_cpu_and_gpu")
    else {
        return;
    };
    let model = model("net_C_64x48");
    let extent = [33, 31];
    for depth in [8, 10] {
        let (_, a) = fixture(extent, depth);
        let mut b = a.clone();
        let change = if depth == 8 { 0x20 } else { 0x80 };
        let high_byte = usize::from(depth > 8);
        for value in b.iter_mut().skip(high_byte).step_by(high_byte + 1) {
            *value ^= change;
        }
        let mut profile = neural_settings(extent, depth);
        profile.denoise = true;
        profile.deband.enabled = true;
        profile.chroma_guided = true;
        let quantizers = [
            Some(restore::level::Quantizer::h26x(
                restore::level::Codec::Hevc,
                38,
            )),
            None,
        ];
        let grain = super::contour::grain_model();
        let grains = [None, Some(&grain)];
        let draw = |bytes: &[u8], id, quantizer, grain: Option<&restore::grain::Model>| {
            let mut st = stage(
                &ctx,
                &model,
                profile.clone(),
                bytes,
                rpv_nn::Precision::Fp32,
            );
            st.pipeline.preserve_anime_source_detail();
            unsafe {
                st.pipeline
                    .prepare_frame(Input::Retained, id, quantizer, 0.1, grain.is_some())
                    .unwrap();
                st.pipeline.set_grain(true, grain, false).unwrap();
            };
            picture(&ctx, &mut st.pipeline, extent)
        };
        let want_a = draw(&a, 1, quantizers[0], grains[0]);
        let want_b = draw(&b, 2, quantizers[1], grains[1]);
        assert_ne!(
            want_a,
            draw(&a, 1, None, None),
            "A exercises compression cleanup"
        );
        assert_eq!(
            want_a,
            draw(&a, 3, quantizers[0], grains[0]),
            "a static picture stays static"
        );
        assert_ne!(want_a, want_b, "different source pictures");
        let mut classic = profile.clone();
        classic.neural = false;
        let (_, want_fallback, _) = run_grained(
            ctx.clone(),
            classic,
            &b,
            2,
            false,
            quantizers[1],
            (grains[1], false),
        );
        for native in [false, true] {
            let images = native.then(|| {
                [
                    upload(ctx.clone(), &a, depth, extent),
                    upload(ctx.clone(), &b, depth, extent),
                ]
            });
            let input = |index: usize| match &images {
                Some(images) => Input::Gpu(SourceViews {
                    views: [
                        images[index][0].view,
                        images[index][1].view,
                        images[index][1].view,
                    ],
                    layout: vk::ImageLayout::GENERAL,
                }),
                None => Input::Cpu([&a[..], &b[..]][index]),
            };
            let mut sliced = stage(&ctx, &model, profile.clone(), &a, rpv_nn::Precision::Fp32);
            let p = &mut sliced.pipeline;
            p.preserve_anime_source_detail();
            p.enable_slicing().unwrap();
            unsafe {
                p.prepare_frame(input(0), 0, quantizers[0], 0.1, false)
                    .unwrap()
            };
            p.sliced_show(false).unwrap();
            picture(&ctx, p, extent);
            for (index, quantizer) in quantizers.into_iter().enumerate() {
                let id = index as u64 + 1;
                let grain = grains[index];
                unsafe { p.sliced_begin(input(index)).unwrap() };
                let steps = p.neural_steps();
                let middle = steps / 2;
                assert!(middle > 0);
                submit(&ctx, |cb| unsafe {
                    p.sliced_record(cb, 0..middle, true).unwrap()
                });
                if index == 1 {
                    // Drawing the held picture while the next source is in flight must
                    // neither change its pixels nor clobber the rest of the next picture.
                    assert!(picture_after(&ctx, p, extent, None) == want_a);
                }
                submit(&ctx, |cb| unsafe {
                    p.sliced_record(cb, middle..steps, false).unwrap()
                });
                unsafe {
                    p.prepare_frame(input(index), id, quantizer, 0.1, grain.is_some())
                        .unwrap();
                    p.set_grain(true, grain, false).unwrap();
                }
                p.sliced_show(true).unwrap();
                let expected = [&want_a, &want_b][index];
                assert!(&picture_after(&ctx, p, extent, Some(id)) == expected);
                unsafe {
                    p.prepare_frame(Input::Retained, id, quantizer, 0.1, grain.is_some())
                        .unwrap();
                }
                p.sliced_show(true).unwrap();
                assert!(&picture_after(&ctx, p, extent, None) == expected);
            }
            p.sliced_show(false).unwrap();
            assert_eq!(picture_after(&ctx, p, extent, None), want_fallback);
        }
    }
    assert_eq!(ctx.errors.load(Ordering::SeqCst), 0);
}

/// A plan of `m` at `size` split into `counts(step)` bands per step, run once on a fixed input (two submissions
/// when `split`): the output's bits and the plan's step count.
fn banded_run(
    ctx: &Arc<Device>,
    m: &rpv_nn::Model,
    p: rpv_nn::Precision,
    size: [u32; 2],
    counts: impl Fn(usize) -> u32,
    split: bool,
) -> (Vec<u32>, usize) {
    let mut plan = rpv_nn::Plan::new(ctx.clone(), m, size, p, rpv_nn::NN_BUDGET).unwrap();
    let ops = plan.steps();
    plan.split_bands(&(0..ops).map(&counts).collect::<Vec<_>>())
        .unwrap();
    let [c, h, w] = plan.input_shape();
    let mut state = 0x9e37_79b9_u32;
    let input: Vec<f32> = (0..c * h * w)
        .map(|_| {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (state >> 8) as f32 / (1u32 << 24) as f32
        })
        .collect();
    let out = plan
        .run_once(queue(ctx), ctx.family, &input, split)
        .unwrap();
    (out.iter().map(|v| v.to_bits()).collect(), plan.steps())
}

#[test]
#[ignore = "GPU proof; run only through placa.sh run"]
fn banded_steps_give_the_bytes_of_the_unbanded_plan_int8_and_fp32() {
    let Some(ctx) =
        guarded_device("neural::banded_steps_give_the_bytes_of_the_unbanded_plan_int8_and_fp32")
    else {
        return;
    };
    let embedded = |bytes: &[u8]| rpv_nn::Model::parse(bytes, &rpv_nn::sha256(bytes)).unwrap();
    let mut models = vec![
        (
            "selftest fp32",
            embedded(include_bytes!("../../../rpv-nn/selftest/model.rpvnn")),
        ),
        (
            "selftest int8",
            embedded(include_bytes!("../../../rpv-nn/selftest/model_int8.rpvnn")),
        ),
    ];
    for (name, net) in [("1x", "net_C_64x48"), ("2x", "net_A_64x48")] {
        models.push((name, model(net)));
    }
    // An odd height with 17 rows of 8-row workgroups, the last one three rows tall.
    let size = [13_u32, 131];
    let mut compared = 0;
    for (name, m) in &models {
        let mut precisions = vec![rpv_nn::Precision::Fp32];
        if ctx.int8 && m.has_int8() {
            precisions.push(rpv_nn::Precision::Int8);
        }
        for p in precisions {
            let (want, whole) = banded_run(&ctx, m, p, size, |_| 1, false);
            for count in [2_u32, 3, 16] {
                for split in [false, true] {
                    let (got, steps) = banded_run(&ctx, m, p, size, |_| count, split);
                    assert!(
                        steps > whole,
                        "{name} {p:?} x{count}: no step was split ({steps} steps)"
                    );
                    assert!(
                        got == want,
                        "{name} {p:?} x{count} split={split}: the banded output differs"
                    );
                    compared += 1;
                }
            }
            // Different counts on different steps.
            let (got, _) = banded_run(&ctx, m, p, size, |i| (i as u32 * 5) % 16 + 1, true);
            assert!(got == want, "{name} {p:?}: mixed band counts differ");
            eprintln!("banded == unbanded: {name} {p:?} ({whole} steps whole)");
        }
    }
    assert!(compared >= 12, "only {compared} comparisons ran");
    assert_eq!(ctx.errors.load(Ordering::SeqCst), 0);
}

/// One decoded 8-bit 4:2:0 frame through the 2x stage inside the pipeline, with a network file in the precision
/// the player picks (int8 on a device with the int8 path), like `neural_2x_stage_equals_the_engine_alone_at_twice_the_size`.
/// Writes the network's output buffer as the plan holds it (float, channels in quads per pixel, `net.f32`) and the
/// encoded picture at twice the size, edge geometry, no scaler (`picture.rgba`), for the comparison with the lab's
/// int8 simulation of the same frame. Env: `RPV_NN_FRAME_MODEL` (.rpvnn), `RPV_NN_FRAME` (yuv420p bytes),
/// `RPV_NN_FRAME_SIZE` (WxH), `RPV_NN_FRAME_OUT` (an existing directory).
#[test]
#[ignore = "GPU proof; run only through the screen guard"]
fn a_source_frame_through_the_2x_stage_dumps_the_network_output() {
    let Some(ctx) =
        guarded_device("neural::a_source_frame_through_the_2x_stage_dumps_the_network_output")
    else {
        return;
    };
    let var = |k: &str| PathBuf::from(std::env::var_os(k).unwrap_or_else(|| panic!("{k} unset")));
    let file = std::fs::read(var("RPV_NN_FRAME_MODEL")).unwrap();
    let m = rpv_nn::Model::parse(&file, &rpv_nn::sha256(&file)).unwrap();
    let size = std::env::var("RPV_NN_FRAME_SIZE").expect("RPV_NN_FRAME_SIZE unset");
    let (w, h) = size.split_once('x').unwrap();
    let extent = [w.parse::<u32>().unwrap(), h.parse::<u32>().unwrap()];
    let [w, h] = extent.map(|n| n as usize);
    let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
    let yuv = std::fs::read(var("RPV_NN_FRAME")).unwrap();
    assert_eq!(yuv.len(), w * h + 2 * cw * ch, "not a {size} yuv420p frame");
    // The pipeline's 8-bit layout (NV12): the luma plane, then Cb and Cr interleaved.
    let mut nv12 = yuv[..w * h].to_vec();
    let (cb, cr) = yuv[w * h..].split_at(cw * ch);
    for (b, r) in cb.iter().zip(cr) {
        nv12.extend_from_slice(&[*b, *r]);
    }
    let p = precision(&ctx, &m);
    let twice = extent.map(|n| n * 2);
    let mut s = neural_settings(extent, 8);
    s.edge = true;
    s.output = twice;
    s.canvas = twice;
    let mut st = stage(&ctx, &m, s, &nv12, p);
    let picture = picture(&ctx, &mut st.pipeline, twice);
    assert_eq!(st.runs.get(), 1);
    let (buffer, len) = st.net_output;
    let net = rpv_nn::download(&*ctx, queue(&ctx), ctx.family, buffer, len).unwrap();
    let out = var("RPV_NN_FRAME_OUT");
    std::fs::write(out.join("net.f32"), &net).unwrap();
    std::fs::write(out.join("picture.rgba"), &picture).unwrap();
    println!(
        "2x stage on {size}: precision {p:?}, network output {} bytes ({:?} c,h,w), picture {} bytes",
        net.len(),
        st.net_size,
        picture.len()
    );
    assert_eq!(st.net_size, [3, twice[1], twice[0]]);
    assert_eq!(ctx.errors.load(Ordering::SeqCst), 0);
}

#[test]
#[ignore = "GPU proof; run only through placa.sh run"]
fn direct_2x_encode_matches_unfused_stage_14_and_encode_bit_for_bit() {
    let Some(ctx) =
        guarded_device("neural::direct_2x_encode_matches_unfused_stage_14_and_encode_bit_for_bit")
    else {
        return;
    };
    let m = model("net_A_64x48");
    let extent = [64_u32, 48];
    let twice = extent.map(|n| n * 2);
    for depth in [8_u8, 10] {
        let (_, bytes) = fixture(extent, depth);
        for (dither, origin, canvas) in [
            (false, [0_u32, 0], twice),
            (true, [0, 0], twice),
            (true, [16, 8], [twice[0] + 32, twice[1] + 24]),
        ] {
            let mut s = neural_settings(extent, depth);
            s.edge = true;
            s.output = twice;
            s.origin = origin;
            s.canvas = canvas;
            s.dither = dither;
            s.target = rpv_image::Target::sdr(203.0);
            let mut unfused = stage(&ctx, &m, s.clone(), &bytes, rpv_nn::Precision::Fp32);
            let want = picture(&ctx, &mut unfused.pipeline, canvas);

            let mut fused = stage(&ctx, &m, s, &bytes, rpv_nn::Precision::Fp32);
            assert!(fused.pipeline.can_direct_encode_2x());
            let output = Buffer::new(ctx.clone(), u64::from(canvas[0] * canvas[1]) * 4);
            submit(&ctx, |cb| unsafe {
                fused.pipeline.record_video_direct_encode(cb).unwrap();
                ctx.device.cmd_copy_image_to_buffer(
                    cb,
                    fused.pipeline.encoded().0,
                    vk::ImageLayout::GENERAL,
                    output.handle,
                    &[vk::BufferImageCopy::default()
                        .image_subresource(
                            vk::ImageSubresourceLayers::default()
                                .aspect_mask(vk::ImageAspectFlags::COLOR)
                                .layer_count(1),
                        )
                        .image_extent(vk::Extent3D {
                            width: canvas[0],
                            height: canvas[1],
                            depth: 1,
                        })],
                );
                ctx.device.cmd_pipeline_barrier2(
                    cb,
                    &vk::DependencyInfo::default().memory_barriers(&[vk::MemoryBarrier2::default(
                    )
                    .src_stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS)
                    .src_access_mask(vk::AccessFlags2::MEMORY_WRITE)
                    .dst_stage_mask(vk::PipelineStageFlags2::HOST)
                    .dst_access_mask(vk::AccessFlags2::HOST_READ)]),
                );
            });
            assert_eq!(
                output.bytes(),
                want,
                "depth={depth} dither={dither} origin={origin:?}"
            );
        }
    }
    assert_eq!(ctx.errors.load(Ordering::SeqCst), 0);
}

#[test]
#[ignore = "GPU proof; run only through placa.sh run"]
fn sliced_first_step_is_isolated_from_subsequent_prepare_frame() {
    let Some(ctx) =
        guarded_device("neural::sliced_first_step_is_isolated_from_subsequent_prepare_frame")
    else {
        return;
    };
    let m = model("net_C_64x48");
    let extent = [64_u32, 48];
    let (mut planes_a, bytes_a) = fixture(extent, 8);
    let bytes_b: Vec<u8> = bytes_a.iter().map(|&v| v.wrapping_add(37)).collect();
    let _ = &mut planes_a;
    let s = neural_settings(extent, 8);

    // Reference: normal sliced run of A (preserve_anime_source_detail + source_id = 1).
    let mut ref_st = stage(&ctx, &m, s.clone(), &bytes_a, rpv_nn::Precision::Fp32);
    ref_st.pipeline.preserve_anime_source_detail();
    let want = sliced_picture(&ctx, &mut ref_st.pipeline, extent, &bytes_a, 1);

    // Isolated: begin slice A, then overwrite main pipeline params with frame B (CPU) before finishing A.
    let mut iso_st = stage(&ctx, &m, s, &bytes_a, rpv_nn::Precision::Fp32);
    let p = &mut iso_st.pipeline;
    p.preserve_anime_source_detail();
    p.enable_slicing().unwrap();
    p.sliced_show(false).unwrap();
    picture_after(&ctx, p, extent, None);

    unsafe { p.sliced_begin(Input::Cpu(&bytes_a)).unwrap() };
    let steps = p.neural_steps();
    let mid = (steps / 2).max(1);
    submit(&ctx, |cb| unsafe {
        p.sliced_record(cb, 0..mid, true).unwrap()
    });
    // Overwrite `buffers[0]` and `buffers[2]` with frame B on CPU path via prepare_frame.
    unsafe {
        p.prepare_frame(Input::Cpu(&bytes_b), 99, None, 0.0, false)
            .unwrap()
    };
    submit(&ctx, |cb| unsafe {
        p.sliced_record(cb, mid..steps, false).unwrap()
    });
    // Now prepare back for frame A (id 1) and adopt its finished neural output.
    unsafe {
        p.prepare_frame(Input::Cpu(&bytes_a), 1, None, 0.0, false)
            .unwrap()
    };
    p.sliced_show(true).unwrap();
    let got = picture_after(&ctx, p, extent, Some(1));
    assert_eq!(
        got, want,
        "sliced first step was corrupted by prepare_frame"
    );
    assert_eq!(ctx.errors.load(Ordering::SeqCst), 0);
}

#[test]
#[ignore = "GPU proof; run only through placa.sh run"]
fn anime_1x_luma_only_matches_three_channel_zero_ulp() {
    let Some(ctx) = guarded_device("neural::anime_1x_luma_only_matches_three_channel_zero_ulp")
    else {
        return;
    };
    let m = model("net_C_64x48");
    for extent in [[64_u32, 48], [63, 47]] {
        let (_, bytes) = fixture(extent, 8);
        let mut s = neural_settings(extent, 8);
        s.denoise = true;

        let mut p_full = Pipeline::new(
            ctx.clone(),
            Plan::new(s.clone(), bytes.len() as u64).unwrap(),
            bytes.len() as u64,
        )
        .unwrap();
        let net_full = rpv_nn::Plan::new(
            ctx.clone(),
            &m,
            extent,
            rpv_nn::Precision::Int8,
            rpv_nn::NN_BUDGET,
        )
        .unwrap();
        assert!(!net_full.luma_only());
        p_full.attach_neural(Box::new(net_full)).unwrap();
        p_full.preserve_anime_source_detail();
        unsafe { p_full.prepare(Input::Cpu(&bytes), 1).unwrap() };
        let want = picture(&ctx, &mut p_full, extent);

        let mut p_luma = Pipeline::new(
            ctx.clone(),
            Plan::new(s, bytes.len() as u64).unwrap(),
            bytes.len() as u64,
        )
        .unwrap();
        let net_luma = rpv_nn::Plan::new_luma_only(
            ctx.clone(),
            &m,
            extent,
            rpv_nn::Precision::Int8,
            rpv_nn::NN_BUDGET,
        )
        .unwrap();
        assert!(net_luma.luma_only());
        assert_eq!(net_luma.output_size(), [1, extent[1], extent[0]]);
        assert_eq!(
            net_luma.output().1,
            (u64::from(extent[0]) * u64::from(extent[1])).div_ceil(4) * 16
        );
        p_luma.attach_neural(Box::new(net_luma)).unwrap();
        p_luma.preserve_anime_source_detail();
        unsafe { p_luma.prepare(Input::Cpu(&bytes), 1).unwrap() };
        let got = picture(&ctx, &mut p_luma, extent);
        assert_eq!(got, want, "{extent:?} direct luma-only differed from 3ch");

        let sliced = sliced_picture(&ctx, &mut p_luma, extent, &bytes, 2);
        assert_eq!(
            sliced, want,
            "{extent:?} sliced luma-only differed from 3ch"
        );

        // Also check 1080p 4x buffer reduction on allocation.
        if extent == [64, 48] {
            let hd_full = rpv_nn::Plan::new(
                ctx.clone(),
                &m,
                [1920, 1080],
                rpv_nn::Precision::Int8,
                rpv_nn::NN_BUDGET,
            )
            .unwrap();
            let hd_luma = rpv_nn::Plan::new_luma_only(
                ctx.clone(),
                &m,
                [1920, 1080],
                rpv_nn::Precision::Int8,
                rpv_nn::NN_BUDGET,
            )
            .unwrap();
            assert_eq!(hd_full.output().1, 16 * 1920 * 1080);
            assert_eq!(hd_luma.output().1, 4 * 1920 * 1080);
        }
    }
    assert_eq!(ctx.errors.load(Ordering::SeqCst), 0);
}

#[test]
#[ignore = "GPU proof; run only through placa.sh run"]
fn neural_2x_fused_scale_h_matches_reference_and_cuts_vram() {
    let Some(ctx) =
        guarded_device("neural::neural_2x_fused_scale_h_matches_reference_and_cuts_vram")
    else {
        return;
    };
    let m = model("net_A_64x48");
    let extent = [64_u32, 48];
    let seen = extent.map(|n| n * 2);
    let (_, bytes) = fixture(extent, 8);
    let p = precision(&ctx, &m);
    for out_extent in [[96_u32, 72], [96, 96], [160, 120]] {
        let mut s = neural_settings(extent, 8);
        s.edge = true;
        s.filter = rpv_image::Filter::Lanczos3;
        s.antiring = 1.0;
        s.dither = false;
        s.output = out_extent;
        s.canvas = out_extent;
        let plan = Plan::new(s.clone(), bytes.len() as u64).unwrap();
        assert!(
            plan.fuse_2x_scale_h(),
            "expected Pass 21 for {out_extent:?}"
        );
        if out_extent[1] != seen[1] {
            assert_eq!(
                plan.float_extents(),
                &[[out_extent[0], seen[1]], out_extent]
            );
        } else {
            assert_eq!(plan.float_extents(), &[out_extent]);
        }

        let mut st = stage(&ctx, &m, s.clone(), &bytes, p);
        let got = picture(&ctx, &mut st.pipeline, out_extent);
        assert_eq!(st.runs.get(), 1);
        let (buf, len) = st.net_output;
        let net_bytes = rpv_nn::download(&*ctx, queue(&ctx), ctx.family, buf, len).unwrap();
        let floats: Vec<f32> = net_bytes
            .as_chunks::<4>()
            .0
            .iter()
            .map(|c| f32::from_le_bytes(*c))
            .collect();

        let t = rpv_image::color::Transform::new(s.color, s.target).unwrap();
        let gamut = t.gamut_matrix();
        let to_source = rpv_image::color::inverse(gamut);
        let domain = plan.scale_domain();
        let mut src_rgb = Vec::with_capacity((seen[0] * seen[1]) as usize);
        for k in 0..(seen[0] * seen[1]) as usize {
            let max = 255.0_f64;
            let code = [
                f64::from(floats[k * 4]) * max,
                f64::from(floats[k * 4 + 1]) * max,
                f64::from(floats[k * 4 + 2]) * max,
            ];
            let lin = t.decode_rgb(t.ycbcr_to_rgb(code));
            let in_dom = if domain == rpv_image::filter::Domain::Linear {
                lin
            } else {
                rpv_image::color::apply(to_source, lin).map(|c| domain.forward(c))
            };
            src_rgb.push(in_dom);
        }

        let fx = if out_extent[0] < seen[0] {
            rpv_image::Filter::Lanczos3
        } else {
            s.filter.separable()
        };
        let wx = rpv_image::filter::weights(fx, seen[0], out_extent[0], 0.0).unwrap();
        let mut horiz = vec![[0.0_f64; 3]; (out_extent[0] * seen[1]) as usize];
        for y in 0..seen[1] as usize {
            let row = &src_rgb[y * seen[0] as usize..(y + 1) * seen[0] as usize];
            for x in 0..out_extent[0] as usize {
                for ch in 0..3 {
                    let col_vals: Vec<f64> = row.iter().map(|p| p[ch]).collect();
                    horiz[y * out_extent[0] as usize + x][ch] =
                        wx.sample(x, &col_vals, f64::from(s.antiring)).unwrap();
                }
            }
        }

        let vertical = if out_extent[1] != seen[1] {
            let fy = if out_extent[1] < seen[1] {
                rpv_image::Filter::Lanczos3
            } else {
                s.filter.separable()
            };
            let wy = rpv_image::filter::weights(fy, seen[1], out_extent[1], 0.0).unwrap();
            let mut out = vec![[0.0_f64; 3]; (out_extent[0] * out_extent[1]) as usize];
            for y in 0..out_extent[1] as usize {
                for x in 0..out_extent[0] as usize {
                    for ch in 0..3 {
                        let col_vals: Vec<f64> = (0..seen[1] as usize)
                            .map(|r| horiz[r * out_extent[0] as usize + x][ch])
                            .collect();
                        out[y * out_extent[0] as usize + x][ch] =
                            wy.sample(y, &col_vals, f64::from(s.antiring)).unwrap();
                    }
                }
            }
            out
        } else {
            horiz
        };

        for (px, (g, lin)) in got.as_chunks::<4>().0.iter().zip(&vertical).enumerate() {
            let back = if domain == rpv_image::filter::Domain::Linear {
                *lin
            } else {
                rpv_image::color::apply(gamut, lin.map(|c| domain.inverse(c)))
            };
            let enc = t.encode_rgb(back.map(|c| c.clamp(0.0, s.target.peak_nits)));
            for ch in 0..3 {
                let want = (enc[ch].clamp(0.0, 1.0) * 255.0 + 0.5).floor() as u8;
                assert!(
                    g[ch].abs_diff(want) <= 1,
                    "{out_extent:?} px={px} ch={ch}: got={} want={want}",
                    g[ch]
                );
            }
        }
    }

    // Verify 1080p 2x -> 1440p VRAM saving: 3840x2160 RGBA32F eliminated (`-126.56 MiB`).
    let mut hd = neural_settings([1920, 1080], 8);
    hd.edge = true;
    hd.filter = rpv_image::Filter::Lanczos3;
    hd.output = [2560, 1440];
    hd.canvas = [2560, 1440];
    let hd_plan = Plan::new(hd, 0).unwrap();
    assert!(hd_plan.fuse_2x_scale_h());
    assert_eq!(hd_plan.float_extents(), &[[2560, 2160], [2560, 1440]]);
    assert_eq!(ctx.errors.load(Ordering::SeqCst), 0);
}

#[test]
#[ignore = "GPU proof; run only through placa.sh run"]
fn duplicate_frame_skips_neural_while_updating_grain_and_detects_single_pixel_diff() {
    let Some(ctx) = guarded_device(
        "neural::duplicate_frame_skips_neural_while_updating_grain_and_detects_single_pixel_diff",
    ) else {
        return;
    };
    let m = model("net_C_64x48");
    let extent = [64, 48];
    let mut s = neural_settings(extent, 8);
    s.dither = true;
    let grain = super::contour::grain_model();
    let y_len = (extent[0] * extent[1]) as usize;
    let uv_len = (extent[0].div_ceil(2) * extent[1].div_ceil(2)) as usize;
    let base: Vec<u8> = (0..(y_len + 2 * uv_len))
        .map(|k| ((k * 73 + 17) & 0xff) as u8)
        .collect();
    let prec = precision(&ctx, &m);

    struct PingPongCount {
        plan: rpv_nn::Plan,
        full_records: Rc<Cell<usize>>,
        cond_records: Rc<Cell<usize>>,
    }
    impl NeuralNet for PingPongCount {
        fn input(&self) -> (vk::Buffer, u64) {
            self.plan.input()
        }
        fn output(&self) -> (vk::Buffer, u64) {
            self.plan.output()
        }
        fn output_pair(&self) -> Option<[(vk::Buffer, u64); 2]> {
            self.plan.output_pair()
        }
        fn output_slot(&self) -> usize {
            self.plan.output_slot()
        }
        fn set_output_slot(&mut self, slot: usize) {
            self.plan.set_output_slot(slot);
        }
        fn preserves_input(&self) -> bool {
            self.plan.preserves_input()
        }
        fn enable_dup_gate(
            &mut self,
            flag_buf: vk::Buffer,
            flag_word: u32,
        ) -> rpv_image_vk::Result<()> {
            NeuralNet::enable_dup_gate(&mut self.plan, flag_buf, flag_word)
        }
        fn output_size(&self) -> [u32; 3] {
            self.plan.output_size()
        }
        fn steps(&self) -> usize {
            self.plan.steps()
        }
        unsafe fn record(
            &mut self,
            cb: vk::CommandBuffer,
            steps: std::ops::Range<usize>,
        ) -> rpv_image_vk::Result<()> {
            self.full_records.set(self.full_records.get() + 1);
            unsafe { NeuralNet::record(&mut self.plan, cb, steps) }
        }
        unsafe fn record_if_nonzero(
            &mut self,
            cb: vk::CommandBuffer,
            steps: std::ops::Range<usize>,
        ) -> rpv_image_vk::Result<bool> {
            self.cond_records.set(self.cond_records.get() + 1);
            unsafe { NeuralNet::record_if_nonzero(&mut self.plan, cb, steps) }
        }
    }

    let ref_draw = |bytes: &[u8], id: u64| {
        let mut p = Pipeline::new(
            ctx.clone(),
            Plan::new(s.clone(), bytes.len() as u64).unwrap(),
            bytes.len() as u64,
        )
        .unwrap();
        let net = rpv_nn::Plan::new(ctx.clone(), &m, extent, prec, rpv_nn::NN_BUDGET).unwrap();
        p.attach_neural(Box::new(net)).unwrap();
        p.preserve_anime_source_detail();
        unsafe {
            p.prepare_frame(Input::Cpu(bytes), id, None, 0.0, true)
                .unwrap();
            p.set_grain(true, Some(&grain), false).unwrap();
        }
        picture(&ctx, &mut p, extent)
    };

    let full_records = Rc::new(Cell::new(0));
    let cond_records = Rc::new(Cell::new(0));
    let mut p = Pipeline::new(
        ctx.clone(),
        Plan::new(s.clone(), base.len() as u64).unwrap(),
        base.len() as u64,
    )
    .unwrap();
    let pp = rpv_nn::Plan::new_ping_pong(ctx.clone(), &m, extent, prec, rpv_nn::NN_BUDGET).unwrap();
    assert!(pp.preserves_input());
    p.attach_neural(Box::new(PingPongCount {
        plan: pp,
        full_records: full_records.clone(),
        cond_records: cond_records.clone(),
    }))
    .unwrap();
    p.preserve_anime_source_detail();

    unsafe {
        p.prepare_frame(Input::Cpu(&base), 1, None, 0.0, true)
            .unwrap();
        p.set_grain(true, Some(&grain), false).unwrap();
    }
    let out_1 = picture(&ctx, &mut p, extent);
    assert_eq!(out_1, ref_draw(&base, 1));
    assert_eq!(full_records.get(), 1);
    assert_eq!(cond_records.get(), 0);

    // Frame 2: identical Y/Cb/Cr bytes with different id -> conditional gate skips neural while
    // updating grain seed & dither_id to match fresh reference with id=2 bit-for-bit.
    unsafe {
        p.prepare_frame(Input::Cpu(&base), 2, None, 0.0, true)
            .unwrap();
        p.set_grain(true, Some(&grain), false).unwrap();
    }
    let out_2 = picture(&ctx, &mut p, extent);
    let want_2 = ref_draw(&base, 2);
    assert_eq!(cond_records.get(), 1);
    assert_eq!(full_records.get(), 1);
    assert_eq!(out_2, want_2);
    assert_ne!(
        out_2, out_1,
        "grain/dither must still update on duplicate frames"
    );

    // 1-pixel change in Y, Cb, and Cr each triggers rpv-nn via histogram[256] != 0.
    for (offset, id) in [(0usize, 3u64), (y_len + 5, 4), (y_len + uv_len + 3, 5)] {
        let mut edited = base.clone();
        edited[offset] ^= 1;
        unsafe {
            p.prepare_frame(Input::Cpu(&edited), id, None, 0.0, true)
                .unwrap();
            p.set_grain(true, Some(&grain), false).unwrap();
        }
        let got = picture(&ctx, &mut p, extent);
        let want = ref_draw(&edited, id);
        assert_eq!(got, want, "1-pixel diff at offset {offset} mismatch");
    }
    assert_eq!(ctx.errors.load(Ordering::SeqCst), 0);
}

#[test]
#[ignore = "GPU proof; run only through placa.sh run"]
fn ping_pong_sliced_adopt_matches_hold_copy_and_skips_sliced_dup() {
    let Some(ctx) =
        guarded_device("neural::ping_pong_sliced_adopt_matches_hold_copy_and_skips_sliced_dup")
    else {
        return;
    };
    let m = model("net_C_64x48");
    let extent = [64, 48];
    let s = neural_settings(extent, 8);
    let y_len = (extent[0] * extent[1]) as usize;
    let uv_len = (extent[0].div_ceil(2) * extent[1].div_ceil(2)) as usize;
    let bytes_a: Vec<u8> = (0..(y_len + 2 * uv_len))
        .map(|k| (k & 0xff) as u8)
        .collect();
    let mut bytes_b = bytes_a.clone();
    bytes_b[17] ^= 0x15;
    let prec = precision(&ctx, &m);

    // Reference: non-ping-pong hold-copy sliced pipeline.
    let run_hold_ref = |bytes: &[u8], id: u64| {
        let mut p = Pipeline::new(
            ctx.clone(),
            Plan::new(s.clone(), bytes.len() as u64).unwrap(),
            bytes.len() as u64,
        )
        .unwrap();
        let net = rpv_nn::Plan::new(ctx.clone(), &m, extent, prec, rpv_nn::NN_BUDGET).unwrap();
        p.attach_neural(Box::new(net)).unwrap();
        p.preserve_anime_source_detail();
        unsafe {
            p.prepare_frame(Input::Cpu(bytes), id, None, 0.0, false)
                .unwrap()
        };
        picture(&ctx, &mut p, extent)
    };

    let mut pp = Pipeline::new(
        ctx.clone(),
        Plan::new(s.clone(), bytes_a.len() as u64).unwrap(),
        bytes_a.len() as u64,
    )
    .unwrap();
    let net_pp =
        rpv_nn::Plan::new_ping_pong(ctx.clone(), &m, extent, prec, rpv_nn::NN_BUDGET).unwrap();
    assert!(net_pp.output_pair().is_some());
    pp.attach_neural(Box::new(net_pp)).unwrap();
    pp.preserve_anime_source_detail();
    pp.enable_slicing().unwrap();
    unsafe {
        pp.prepare_frame(Input::Cpu(&bytes_a), 10, None, 0.0, false)
            .unwrap()
    };
    pp.sliced_show(false).unwrap();
    let _classic_0 = picture(&ctx, &mut pp, extent);

    let steps = pp.neural_steps();
    let mid = (steps / 2).max(1);

    // Frame 0 sliced -> adopted into hold_slot=0.
    unsafe { pp.sliced_begin(Input::Cpu(&bytes_a)).unwrap() };
    submit(&ctx, |cb| unsafe {
        pp.sliced_record(cb, 0..mid, true).unwrap()
    });
    assert!(!pp.sliced_finish_first_slice());
    submit(&ctx, |cb| unsafe {
        pp.sliced_record(cb, mid..steps, false).unwrap()
    });
    unsafe {
        pp.prepare_frame(Input::Cpu(&bytes_a), 10, None, 0.0, false)
            .unwrap()
    };
    pp.sliced_show(true).unwrap();
    let got_0 = picture_after(&ctx, &mut pp, extent, Some(10));
    assert_eq!(got_0, run_hold_ref(&bytes_a, 10));

    // Frame 1 duplicate of bytes_a -> slice 0 sets dup_reused=true, skipping second slice cleanly.
    unsafe { pp.sliced_begin(Input::Cpu(&bytes_a)).unwrap() };
    submit(&ctx, |cb| unsafe {
        pp.sliced_record(cb, 0..mid, true).unwrap()
    });
    assert!(
        pp.sliced_finish_first_slice(),
        "identical frame in ping-pong sliced mode must detect duplicate"
    );
    unsafe {
        pp.prepare_frame(Input::Cpu(&bytes_a), 11, None, 0.0, false)
            .unwrap()
    };
    pp.sliced_show(true).unwrap();
    let got_1 = picture_after(&ctx, &mut pp, extent, Some(11));
    assert_eq!(got_1, run_hold_ref(&bytes_a, 11));

    // Frame 2 mutated bytes_b -> slice 0 sees diff, completes remaining steps, swaps hold slot 0 -> 1.
    unsafe { pp.sliced_begin(Input::Cpu(&bytes_b)).unwrap() };
    submit(&ctx, |cb| unsafe {
        pp.sliced_record(cb, 0..mid, true).unwrap()
    });
    assert!(
        !pp.sliced_finish_first_slice(),
        "modified pixel must not report duplicate"
    );
    submit(&ctx, |cb| unsafe {
        pp.sliced_record(cb, mid..steps, false).unwrap()
    });
    unsafe {
        pp.prepare_frame(Input::Cpu(&bytes_b), 12, None, 0.0, false)
            .unwrap()
    };
    pp.sliced_show(true).unwrap();
    let got_2 = picture_after(&ctx, &mut pp, extent, Some(12));
    assert_eq!(got_2, run_hold_ref(&bytes_b, 12));

    // Frame 3 back to bytes_a -> swaps hold slot 1 -> 0 cleanly.
    unsafe { pp.sliced_begin(Input::Cpu(&bytes_a)).unwrap() };
    submit(&ctx, |cb| unsafe {
        pp.sliced_record(cb, 0..mid, true).unwrap()
    });
    assert!(!pp.sliced_finish_first_slice());
    submit(&ctx, |cb| unsafe {
        pp.sliced_record(cb, mid..steps, false).unwrap()
    });
    unsafe {
        pp.prepare_frame(Input::Cpu(&bytes_a), 13, None, 0.0, false)
            .unwrap()
    };
    pp.sliced_show(true).unwrap();
    let got_3 = picture_after(&ctx, &mut pp, extent, Some(13));
    assert_eq!(got_3, run_hold_ref(&bytes_a, 13));
    assert_eq!(ctx.errors.load(Ordering::SeqCst), 0);
}

#[test]
#[ignore = "GPU proof; run only through placa.sh run"]
fn record_encode_from_matches_copy_plus_record_encode_zero_ulp() {
    let Some(ctx) =
        guarded_device("neural::record_encode_from_matches_copy_plus_record_encode_zero_ulp")
    else {
        return;
    };
    let extent = [64, 48];
    let mut s = settings(extent, 8, false);
    s.dither = true;
    let y_len = (extent[0] * extent[1]) as usize;
    let uv_len = (extent[0].div_ceil(2) * extent[1].div_ceil(2)) as usize;
    let bytes: Vec<u8> = (0..(y_len + 2 * uv_len))
        .map(|k| ((k * 29) & 0xff) as u8)
        .collect();
    let mut p = Pipeline::new(
        ctx.clone(),
        Plan::new(s.clone(), bytes.len() as u64).unwrap(),
        bytes.len() as u64,
    )
    .unwrap();
    unsafe {
        p.prepare_frame(Input::Cpu(&bytes), 5, None, 0.0, false)
            .unwrap()
    };
    let saved = Image::new(ctx.clone(), p.linear().2, p.linear_format());
    let copy_encode = Buffer::new(ctx.clone(), u64::from(extent[0] * extent[1]) * 4);
    let direct_encode = Buffer::new(ctx.clone(), u64::from(extent[0] * extent[1]) * 4);

    let read_enc = |cb: vk::CommandBuffer, img: vk::Image, dst: vk::Buffer| unsafe {
        ctx.device.cmd_copy_image_to_buffer(
            cb,
            img,
            vk::ImageLayout::GENERAL,
            dst,
            &[vk::BufferImageCopy::default()
                .image_subresource(
                    vk::ImageSubresourceLayers::default()
                        .aspect_mask(vk::ImageAspectFlags::COLOR)
                        .layer_count(1),
                )
                .image_extent(vk::Extent3D {
                    width: extent[0],
                    height: extent[1],
                    depth: 1,
                })],
        );
        ctx.device.cmd_pipeline_barrier2(
            cb,
            &vk::DependencyInfo::default().memory_barriers(&[vk::MemoryBarrier2::default()
                .src_stage_mask(vk::PipelineStageFlags2::TRANSFER)
                .src_access_mask(vk::AccessFlags2::TRANSFER_WRITE)
                .dst_stage_mask(vk::PipelineStageFlags2::HOST)
                .dst_access_mask(vk::AccessFlags2::HOST_READ)]),
        );
    };

    // Pass 1: record_video -> copy linear to saved -> record_dither_id(77) -> record_encode.
    submit(&ctx, |cb| unsafe {
        p.record_video(cb).unwrap();
        let (lin_img, _, _) = p.linear();
        for (image, old, new, src_s, src_a, dst_s, dst_a) in [
            (
                lin_img,
                vk::ImageLayout::GENERAL,
                vk::ImageLayout::GENERAL,
                vk::PipelineStageFlags2::COMPUTE_SHADER,
                vk::AccessFlags2::SHADER_WRITE,
                vk::PipelineStageFlags2::TRANSFER,
                vk::AccessFlags2::TRANSFER_READ,
            ),
            (
                saved.handle,
                vk::ImageLayout::UNDEFINED,
                vk::ImageLayout::GENERAL,
                vk::PipelineStageFlags2::NONE,
                vk::AccessFlags2::NONE,
                vk::PipelineStageFlags2::TRANSFER,
                vk::AccessFlags2::TRANSFER_WRITE,
            ),
        ] {
            ctx.device.cmd_pipeline_barrier2(
                cb,
                &vk::DependencyInfo::default().image_memory_barriers(&[
                    vk::ImageMemoryBarrier2::default()
                        .image(image)
                        .subresource_range(range())
                        .old_layout(old)
                        .new_layout(new)
                        .src_stage_mask(src_s)
                        .src_access_mask(src_a)
                        .dst_stage_mask(dst_s)
                        .dst_access_mask(dst_a),
                ]),
            );
        }
        let layers = vk::ImageSubresourceLayers::default()
            .aspect_mask(vk::ImageAspectFlags::COLOR)
            .layer_count(1);
        ctx.device.cmd_copy_image(
            cb,
            lin_img,
            vk::ImageLayout::GENERAL,
            saved.handle,
            vk::ImageLayout::GENERAL,
            &[vk::ImageCopy::default()
                .src_subresource(layers)
                .dst_subresource(layers)
                .extent(vk::Extent3D {
                    width: extent[0],
                    height: extent[1],
                    depth: 1,
                })],
        );
        ctx.device.cmd_pipeline_barrier2(
            cb,
            &vk::DependencyInfo::default().image_memory_barriers(&[
                vk::ImageMemoryBarrier2::default()
                    .image(saved.handle)
                    .subresource_range(range())
                    .old_layout(vk::ImageLayout::GENERAL)
                    .new_layout(vk::ImageLayout::GENERAL)
                    .src_stage_mask(vk::PipelineStageFlags2::TRANSFER)
                    .src_access_mask(vk::AccessFlags2::TRANSFER_WRITE)
                    .dst_stage_mask(vk::PipelineStageFlags2::COMPUTE_SHADER)
                    .dst_access_mask(vk::AccessFlags2::SHADER_READ),
            ]),
        );
        p.record_dither_id(cb, 77).unwrap();
        p.record_encode(cb).unwrap();
        read_enc(cb, p.encoded().0, copy_encode.handle);
    });

    // Pass 2: record_dither_id(77) -> record_encode_from(saved.view).
    submit(&ctx, |cb| unsafe {
        p.record_dither_id(cb, 77).unwrap();
        p.record_encode_from(cb, saved.view).unwrap();
        read_enc(cb, p.encoded().0, direct_encode.handle);
    });
    assert_eq!(direct_encode.bytes(), copy_encode.bytes());
    assert_eq!(ctx.errors.load(Ordering::SeqCst), 0);
}

#[test]
#[ignore = "GPU proof; run only through placa.sh run"]
fn entry_barrier_preserves_encoded_and_retained_input_syncs_across_slots() {
    let Some(ctx) = guarded_device(
        "neural::entry_barrier_preserves_encoded_and_retained_input_syncs_across_slots",
    ) else {
        return;
    };
    let extent = [64, 48];
    let s = settings(extent, 8, false);
    let y_len = (extent[0] * extent[1]) as usize;
    let uv_len = (extent[0].div_ceil(2) * extent[1].div_ceil(2)) as usize;
    let bytes: Vec<u8> = (0..(y_len + 2 * uv_len))
        .map(|k| ((k * 41) & 0xff) as u8)
        .collect();
    let mut p = Pipeline::new(
        ctx.clone(),
        Plan::new(s.clone(), bytes.len() as u64).unwrap(),
        bytes.len() as u64,
    )
    .unwrap();
    assert!(!p.shared_slot_buffers(true));

    // Reference on single slot with id=2.
    let want_2 = {
        let mut r = Pipeline::new(
            ctx.clone(),
            Plan::new(s, bytes.len() as u64).unwrap(),
            bytes.len() as u64,
        )
        .unwrap();
        unsafe { r.prepare(Input::Cpu(&bytes), 2).unwrap() };
        picture(&ctx, &mut r, extent)
    };

    // Slot 0 uploads CPU payload and encodes.
    p.set_slot(0);
    unsafe { p.prepare(Input::Cpu(&bytes), 1).unwrap() };
    let enc_slot0 = picture(&ctx, &mut p, extent);

    // Slot 1 uses Input::Retained (synced from retained_cpu) and calls record_video ONLY:
    // encoded must stay untouched by entry_barrier.
    p.set_slot(1);
    unsafe { p.prepare(Input::Retained, 2).unwrap() };
    let after_video_only = Buffer::new(ctx.clone(), u64::from(extent[0] * extent[1]) * 4);
    submit(&ctx, |cb| unsafe {
        p.record_video(cb).unwrap();
        ctx.device.cmd_pipeline_barrier2(
            cb,
            &vk::DependencyInfo::default().image_memory_barriers(&[
                vk::ImageMemoryBarrier2::default()
                    .image(p.encoded().0)
                    .subresource_range(range())
                    .old_layout(vk::ImageLayout::GENERAL)
                    .new_layout(vk::ImageLayout::GENERAL)
                    .src_stage_mask(vk::PipelineStageFlags2::COMPUTE_SHADER)
                    .src_access_mask(vk::AccessFlags2::SHADER_WRITE)
                    .dst_stage_mask(vk::PipelineStageFlags2::TRANSFER)
                    .dst_access_mask(vk::AccessFlags2::TRANSFER_READ),
            ]),
        );
        ctx.device.cmd_copy_image_to_buffer(
            cb,
            p.encoded().0,
            vk::ImageLayout::GENERAL,
            after_video_only.handle,
            &[vk::BufferImageCopy::default()
                .image_subresource(
                    vk::ImageSubresourceLayers::default()
                        .aspect_mask(vk::ImageAspectFlags::COLOR)
                        .layer_count(1),
                )
                .image_extent(vk::Extent3D {
                    width: extent[0],
                    height: extent[1],
                    depth: 1,
                })],
        );
        ctx.device.cmd_pipeline_barrier2(
            cb,
            &vk::DependencyInfo::default().memory_barriers(&[vk::MemoryBarrier2::default()
                .src_stage_mask(vk::PipelineStageFlags2::TRANSFER)
                .src_access_mask(vk::AccessFlags2::TRANSFER_WRITE)
                .dst_stage_mask(vk::PipelineStageFlags2::HOST)
                .dst_access_mask(vk::AccessFlags2::HOST_READ)]),
        );
    });
    assert_eq!(after_video_only.bytes(), enc_slot0);

    // Encoding slot 1 produces bit-exact reference for retained slot 1 payload.
    let enc_slot1 = Buffer::new(ctx.clone(), u64::from(extent[0] * extent[1]) * 4);
    submit(&ctx, |cb| unsafe {
        p.record_encode(cb).unwrap();
        ctx.device.cmd_copy_image_to_buffer(
            cb,
            p.encoded().0,
            vk::ImageLayout::GENERAL,
            enc_slot1.handle,
            &[vk::BufferImageCopy::default()
                .image_subresource(
                    vk::ImageSubresourceLayers::default()
                        .aspect_mask(vk::ImageAspectFlags::COLOR)
                        .layer_count(1),
                )
                .image_extent(vk::Extent3D {
                    width: extent[0],
                    height: extent[1],
                    depth: 1,
                })],
        );
        ctx.device.cmd_pipeline_barrier2(
            cb,
            &vk::DependencyInfo::default().memory_barriers(&[vk::MemoryBarrier2::default()
                .src_stage_mask(vk::PipelineStageFlags2::TRANSFER)
                .src_access_mask(vk::AccessFlags2::TRANSFER_WRITE)
                .dst_stage_mask(vk::PipelineStageFlags2::HOST)
                .dst_access_mask(vk::AccessFlags2::HOST_READ)]),
        );
    });
    assert_eq!(enc_slot1.bytes(), want_2);
    assert_eq!(ctx.errors.load(Ordering::SeqCst), 0);
}

/// Separate regions with known ground truth. Changing the compression input
/// leaves weights, motion, source samples and the grain protection unchanged.
#[test]
#[ignore = "GPU proof; run only through the offscreen guard"]
fn cleanup_tradeoff_at_480p() {
    let Some(ctx) = guarded_device("neural::cleanup_tradeoff_at_480p") else {
        return;
    };
    let model = model("net_C_64x48");
    let (w, h) = (720usize, 480usize);
    let extent = [w as u32, h as u32];
    let mut settings = neural_settings(extent, 8);
    settings.clean = true;
    settings.denoise = true;
    settings.guard = true;
    let mut bytes = vec![128u8; w * h * 3 / 2];
    for qp in [0, 30, 40] {
        let mut stage = stage(
            &ctx,
            &model,
            settings.clone(),
            &bytes,
            precision(&ctx, &model),
        );
        stage.pipeline.preserve_anime_source_detail();
        let mut total = [0.0_f64; 5];
        for t in 0..4usize {
            for (i, pixel) in bytes[..w * h].iter_mut().enumerate() {
                let (x, y) = (i % w, i / w);
                let mut noise = (i + t * w * h) as u32;
                noise ^= noise >> 16;
                noise = noise.wrapping_mul(0x7feb352d);
                noise ^= noise >> 15;
                *pixel = match y {
                    0..160 => {
                        if (x / 8 + y / 8) % 2 == 0 {
                            124
                        } else {
                            132
                        }
                    }
                    160..320 => 122 + (noise % 13) as u8,
                    _ => {
                        if (x + y / 3 + t * 3) % 23 == 0 {
                            48
                        } else {
                            176
                        }
                    }
                };
            }
            let q = restore::level::Quantizer::h26x(restore::level::Codec::Hevc, qp);
            unsafe {
                stage
                    .pipeline
                    .prepare_frame(Input::Cpu(&bytes), t as u64 + 2, Some(q), 1.0 / 24.0, false)
                    .unwrap();
            }
            let out = unpack(&stage.draw(&ctx), [w, h]);
            for (i, &sample) in out[0].iter().enumerate() {
                let y = i / w;
                let measured = f64::from(sample) * 255.0;
                let src = f64::from(bytes[i]);
                match y {
                    4..156 => {
                        total[0] += (measured - 128.0).abs();
                        total[1] += 1.0;
                    }
                    164..316 => {
                        total[2] += (measured - 128.0) * (src - 128.0);
                        total[3] += (src - 128.0).powi(2);
                    }
                    324..476 => total[4] += (measured - src).abs(),
                    _ => {}
                }
            }
        }
        let (blocks, grain, lines) = (
            total[0] / total[1],
            total[2] / total[3],
            total[4] / total[1],
        );
        println!(
            "480p qp={qp} frames=4 block_mae={blocks:.4} grain_gain={grain:.4} line_mae={lines:.4}"
        );
        assert_eq!(stage.runs.get(), 4);
        assert!(blocks < 5.0 && grain > 0.0 && lines < 5.0);
    }
    assert_eq!(ctx.errors.load(Ordering::SeqCst), 0);
}
