//! The network inside the pipeline: the 1x stage against the engine run alone on the same
//! converted input, the chroma conversion against the lab, held frames, and the recorded cost.
use super::*;
use rpv_image_vk::production::NeuralNet;
use std::{cell::Cell, path::PathBuf, rc::Rc, time::Instant};

const VECTORS: &str = "/home/pedro/dev/worktrees/rpv-restauro2-nn/target/phase9/vectors";

/// A test network (random weights, the real architecture), or `None` with a message.
fn model(net: &str) -> Option<rpv_nn::Model> {
    let dir = std::env::var_os("RPV_NN_VECTORS").map_or(PathBuf::from(VECTORS), PathBuf::from);
    let path = dir.join(net).join("model.rpvnn");
    let Ok(bytes) = std::fs::read(&path) else {
        eprintln!("SKIP: test network {} is absent", path.display());
        return None;
    };
    Some(rpv_nn::Model::parse(&bytes, &rpv_nn::sha256(&bytes)).unwrap())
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
    pipeline
        .attach_neural(Box::new(Counting {
            plan,
            runs: runs.clone(),
        }))
        .unwrap();
    let compact = Buffer::new(ctx.clone(), pipeline.restored_buffer().unwrap().1);
    unsafe { pipeline.prepare(Input::Cpu(bytes), 1).unwrap() };
    Stage {
        pipeline,
        runs,
        compact,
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
    let Some(m) = model("net_C_64x48") else {
        return;
    };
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
#[ignore = "GPU proof; run only through placa.sh run"]
fn a_held_frame_is_not_recomputed_and_a_new_frame_is() {
    let Some(ctx) = guarded_device("neural::a_held_frame_is_not_recomputed_and_a_new_frame_is")
    else {
        return;
    };
    let Some(m) = model("net_C_64x48") else {
        return;
    };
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
    let (Some(c), Some(a)) = (model("net_C_64x48"), model("net_A_64x48")) else {
        return;
    };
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
    let on_ms = time(|id| {
        on.next_frame(id);
        on.draw(&ctx);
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
