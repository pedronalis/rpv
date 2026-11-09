//! Synchronous oracle around the real production recorder; never called by the player.
use crate::{
    Context, Error, Result,
    engine::{Buffer, checked_queue, finish_wait},
    graph::{BUDGET, Plan},
    production::{Input, Pipeline},
};
use ash::vk;
use std::sync::Arc;
#[derive(Debug)]
pub struct Readback {
    pub linear: Vec<[f32; 4]>,
    pub encoded: Vec<[u16; 4]>,
    pub stage_ns: [f64; 7],
    pub production_bytes: u64,
    pub buffer_memory_types: Vec<u32>,
    pub oracle_bytes: u64,
    pub histogram: Option<Vec<u32>>,
    pub peak: Option<[f32; 2]>,
}
struct Commands {
    ctx: Arc<Context>,
    pool: vk::CommandPool,
    fence: vk::Fence,
    queries: vk::QueryPool,
}
impl Drop for Commands {
    fn drop(&mut self) {
        unsafe {
            let d = self.ctx.dev();
            let _ = finish_wait(d.device_wait_idle(), || d.device_wait_idle());
            d.destroy_query_pool(self.queries, None);
            d.destroy_fence(self.fence, None);
            d.destroy_command_pool(self.pool, None);
        }
    }
}
/// Read selected coordinates with bounded extra memory, including actual native
/// texture writes and output UNORM conversion. Full 4K processing still executes.
pub struct HistoryFrame<'a> {
    pub bytes: &'a [u8],
    pub source_id: u64,
    pub delta_seconds: f64,
    pub reset: bool,
    pub overlay: Option<[f32; 4]>,
}
pub fn run(
    ctx: Arc<Context>,
    plan: Plan,
    bytes: &[u8],
    source_id: u64,
    positions: &[[u32; 2]],
) -> Result<Readback> {
    run_impl(
        ctx,
        plan,
        &[HistoryFrame {
            bytes,
            source_id,
            delta_seconds: 0.0,
            reset: true,
            overlay: None,
        }],
        positions,
        false,
    )
    .map(|mut v| v.remove(0))
}
pub fn run_native(
    ctx: Arc<Context>,
    plan: Plan,
    bytes: &[u8],
    source_id: u64,
    positions: &[[u32; 2]],
) -> Result<Readback> {
    run_impl(
        ctx,
        plan,
        &[HistoryFrame {
            bytes,
            source_id,
            delta_seconds: 0.0,
            reset: true,
            overlay: None,
        }],
        positions,
        true,
    )
    .map(|mut v| v.remove(0))
}
pub fn run_overlay(
    ctx: Arc<Context>,
    plan: Plan,
    bytes: &[u8],
    source_id: u64,
    positions: &[[u32; 2]],
    overlay: [f32; 4],
) -> Result<Readback> {
    run_impl(
        ctx,
        plan,
        &[HistoryFrame {
            bytes,
            source_id,
            delta_seconds: 0.0,
            reset: true,
            overlay: Some(overlay),
        }],
        positions,
        false,
    )
    .map(|mut v| v.remove(0))
}
pub fn run_history(
    ctx: Arc<Context>,
    plan: Plan,
    frames: &[HistoryFrame<'_>],
    positions: &[[u32; 2]],
) -> Result<Vec<Readback>> {
    run_impl(ctx, plan, frames, positions, false)
}
fn run_impl(
    ctx: Arc<Context>,
    plan: Plan,
    frames: &[HistoryFrame<'_>],
    positions: &[[u32; 2]],
    native: bool,
) -> Result<Vec<Readback>> {
    if frames.is_empty() || frames.len() > 64 || native && frames.len() != 1 {
        return Err(Error::Invalid("production oracle history"));
    }
    let bytes = frames[0].bytes;
    if native {
        crate::native_proof::validate_payload(plan.settings().source, bytes.len())?;
    }
    let _queue = checked_queue(
        || ctx.queue_lock.lock().unwrap_or_else(|p| p.into_inner()),
        || ctx.check(),
    )?;
    let output = plan.settings().canvas;
    if positions.is_empty()
        || positions.len() > 49152
        || positions
            .iter()
            .any(|p| p[0] >= output[0] || p[1] >= output[1])
    {
        return Err(Error::Invalid("production oracle positions"));
    }
    let bits = unsafe {
        ctx.instance
            .get_physical_device_queue_family_properties(ctx.physical)
    }[ctx.family as usize]
        .timestamp_valid_bits;
    if bits == 0 {
        return Err(Error::Invalid("production oracle timestamps unavailable"));
    }
    let period = unsafe { ctx.instance.get_physical_device_properties(ctx.physical) }
        .limits
        .timestamp_period;
    let source = plan.settings().source;
    let mut pipeline = Pipeline::new(
        ctx.clone(),
        plan,
        if native { 4 } else { bytes.len().max(4) as u64 },
    )?;
    let mut commands = Commands {
        ctx: ctx.clone(),
        pool: vk::CommandPool::null(),
        fence: vk::Fence::null(),
        queries: vk::QueryPool::null(),
    };
    let mut remaining = BUDGET - pipeline.allocated_bytes();
    let native = if native {
        Some(crate::native_proof::Native::new(
            ctx.clone(),
            source,
            bytes,
            &mut remaining,
        )?)
    } else {
        None
    };
    let source_bytes = BUDGET - pipeline.allocated_bytes() - remaining;
    let linear = Buffer::new_bounded(ctx.clone(), positions.len() * 4, remaining)?;
    let linear_bytes = unsafe {
        ctx.dev()
            .get_buffer_memory_requirements(linear.info().buffer)
    }
    .size;
    let wide = pipeline.settings().target.bit_depth > 8;
    let encoded = Buffer::new_bounded(
        ctx.clone(),
        positions.len() * if wide { 2 } else { 1 },
        remaining - linear_bytes,
    )?;
    let d = ctx.dev();
    let oracle_bytes = source_bytes
        + unsafe { d.get_buffer_memory_requirements(linear.info().buffer) }.size
        + unsafe { d.get_buffer_memory_requirements(encoded.info().buffer) }.size;
    if pipeline.allocated_bytes() + oracle_bytes > BUDGET {
        return Err(Error::Invalid(
            "production plus bounded oracle memory budget",
        ));
    }
    let mut results = vec![];
    unsafe {
        commands.pool = d.create_command_pool(
            &vk::CommandPoolCreateInfo::default().queue_family_index(ctx.family),
            None,
        )?;
        commands.fence = d.create_fence(&vk::FenceCreateInfo::default(), None)?;
        commands.queries = d.create_query_pool(
            &vk::QueryPoolCreateInfo::default()
                .query_type(vk::QueryType::TIMESTAMP)
                .query_count(8),
            None,
        )?;
    }
    for frame in frames {
        unsafe {
            pipeline.prepare(
                if let Some(n) = &native {
                    Input::Gpu(n.views())
                } else {
                    Input::Cpu(frame.bytes)
                },
                frame.source_id,
            )?;
            pipeline.set_timing(frame.delta_seconds, frame.reset)?;
            if let Some(overlay) = frame.overlay {
                pipeline.set_overlay(overlay)?;
            }
            d.reset_command_pool(commands.pool, vk::CommandPoolResetFlags::empty())?;
            let cb = d.allocate_command_buffers(
                &vk::CommandBufferAllocateInfo::default()
                    .command_pool(commands.pool)
                    .level(vk::CommandBufferLevel::PRIMARY)
                    .command_buffer_count(1),
            )?[0];
            d.begin_command_buffer(
                cb,
                &vk::CommandBufferBeginInfo::default()
                    .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT),
            )?;
            d.cmd_reset_query_pool(cb, commands.queries, 0, 8);
            if let Some(n) = &native {
                n.record(cb);
            }
            pipeline.record_video_timed(cb, Some(commands.queries))?;
            if frame.overlay.is_some() {
                pipeline.record_overlay(cb)?;
            }
            d.cmd_write_timestamp2(
                cb,
                vk::PipelineStageFlags2::ALL_COMMANDS,
                commands.queries,
                5,
            );
            pipeline.record_encode(cb)?;
            d.cmd_write_timestamp2(
                cb,
                vk::PipelineStageFlags2::ALL_COMMANDS,
                commands.queries,
                6,
            );
            let copies = |stride: u64| {
                positions
                    .iter()
                    .enumerate()
                    .map(|(i, p)| {
                        vk::BufferImageCopy::default()
                            .buffer_offset(i as u64 * stride)
                            .image_subresource(
                                vk::ImageSubresourceLayers::default()
                                    .aspect_mask(vk::ImageAspectFlags::COLOR)
                                    .layer_count(1),
                            )
                            .image_offset(vk::Offset3D {
                                x: p[0] as i32,
                                y: p[1] as i32,
                                z: 0,
                            })
                            .image_extent(vk::Extent3D {
                                width: 1,
                                height: 1,
                                depth: 1,
                            })
                    })
                    .collect::<Vec<_>>()
            };
            d.cmd_copy_image_to_buffer(
                cb,
                pipeline.linear().0,
                vk::ImageLayout::GENERAL,
                linear.info().buffer,
                &copies(16),
            );
            d.cmd_copy_image_to_buffer(
                cb,
                pipeline.encoded().0,
                vk::ImageLayout::GENERAL,
                encoded.info().buffer,
                &copies(if wide { 8 } else { 4 }),
            );
            d.cmd_pipeline_barrier2(
                cb,
                &vk::DependencyInfo::default().memory_barriers(&[vk::MemoryBarrier2::default()
                    .src_stage_mask(vk::PipelineStageFlags2::TRANSFER)
                    .src_access_mask(vk::AccessFlags2::TRANSFER_WRITE)
                    .dst_stage_mask(vk::PipelineStageFlags2::HOST)
                    .dst_access_mask(vk::AccessFlags2::HOST_READ)]),
            );
            d.cmd_write_timestamp2(
                cb,
                vk::PipelineStageFlags2::ALL_COMMANDS,
                commands.queries,
                7,
            );
            d.end_command_buffer(cb)?;
            ctx.check()?;
            d.reset_fences(&[commands.fence])?;
            let submitted = d.queue_submit(
                d.get_device_queue(ctx.family, 0),
                &[vk::SubmitInfo::default().command_buffers(&[cb])],
                commands.fence,
            );
            if let Err(error) = submitted {
                finish_wait(Err(error), || d.device_wait_idle())?;
            }
            finish_wait(d.wait_for_fences(&[commands.fence], true, u64::MAX), || {
                d.device_wait_idle()
            })?;
            ctx.check()?;
            let mut ticks = [0u64; 8];
            d.get_query_pool_results(
                commands.queries,
                0,
                &mut ticks,
                vk::QueryResultFlags::TYPE_64 | vk::QueryResultFlags::WAIT,
            )?;
            let mask = u64::MAX >> (64 - bits);
            let stage_ns = std::array::from_fn(|i| {
                (ticks[i + 1].wrapping_sub(ticks[i]) & mask) as f64 * f64::from(period)
            });
            let linear = linear
                .read()?
                .as_chunks::<4>()
                .0
                .iter()
                .map(|p| std::array::from_fn(|i| f32::from_bits(p[i])))
                .collect();
            let raw = encoded.read()?;
            let encoded = if wide {
                raw.as_chunks::<2>()
                    .0
                    .iter()
                    .map(|p| {
                        [
                            p[0] as u16,
                            (p[0] >> 16) as u16,
                            p[1] as u16,
                            (p[1] >> 16) as u16,
                        ]
                    })
                    .collect()
            } else {
                raw.iter()
                    .map(|w| std::array::from_fn(|i| ((w >> (i * 8)) & 255) as u16))
                    .collect()
            };
            results.push(Readback {
                linear,
                encoded,
                stage_ns,
                production_bytes: pipeline.allocated_bytes(),
                buffer_memory_types: pipeline.buffer_memory_types(),
                oracle_bytes,
                histogram: if pipeline.settings().measure_peak {
                    Some(pipeline.histogram()?.to_vec())
                } else {
                    None
                },
                peak: if pipeline.settings().measure_peak {
                    Some(pipeline.peak()?)
                } else {
                    None
                },
            });
        }
    }
    Ok(results)
}
