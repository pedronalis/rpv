//! Self-contained per-pass GPU + wall-clock benchmark and quality gate for motion/interpolation.

use crate::{
    AnalysisDetail, BenchTimings, CanvasTarget, DeviceContext, Motion, PairVerdict,
    resource::{Buffer, CommandPool, memory_type},
    vk_error,
};
use ash::vk;
use rpv_core::{ColorInfo, Error, PixelFormat, Plane, Result, VideoFrame, VideoFrameParts};
use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::sync::Arc;
use std::time::{Duration, Instant};

const FRAME_BUDGET_MS: f64 = 1000.0 / 24.0;
const REFRESH_BUDGET_MS: f64 = 1000.0 / 165.0;
const SAMPLE_COUNT: usize = 512;

#[derive(Clone, Debug, Default)]
pub struct BenchConfig {
    pub native_only: bool,
    pub quick: bool,
    pub with_cold: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BenchProfile {
    pub name: &'static str,
    pub src_w: u32,
    pub src_h: u32,
    pub canvas_w: u32,
    pub canvas_h: u32,
    pub ten_bit: bool,
}

pub const PROFILES: &[BenchProfile] = &[
    BenchProfile {
        name: "1080p_nv12",
        src_w: 1920,
        src_h: 1080,
        canvas_w: 1920,
        canvas_h: 1080,
        ten_bit: false,
    },
    BenchProfile {
        name: "1080p_p010",
        src_w: 1920,
        src_h: 1080,
        canvas_w: 1920,
        canvas_h: 1080,
        ten_bit: true,
    },
    BenchProfile {
        name: "1080p_to_4k",
        src_w: 1920,
        src_h: 1080,
        canvas_w: 3840,
        canvas_h: 2160,
        ten_bit: false,
    },
    BenchProfile {
        name: "4k_to_4k",
        src_w: 3840,
        src_h: 2160,
        canvas_w: 3840,
        canvas_h: 2160,
        ten_bit: false,
    },
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SceneKind {
    PanSlow,
    PanParallax,
    PanFast,
    StillAnim,
    Cut,
}

impl SceneKind {
    pub fn name(self) -> &'static str {
        match self {
            Self::PanSlow => "pan_slow",
            Self::PanParallax => "pan_parallax",
            Self::PanFast => "pan_fast",
            Self::StillAnim => "still_anim",
            Self::Cut => "cut",
        }
    }
    pub fn expected_shift(self) -> [f32; 2] {
        match self {
            Self::PanSlow => [3.5, -1.5],
            Self::PanParallax => [6.0, -2.0],
            Self::PanFast => [25.0, -8.0],
            Self::StillAnim | Self::Cut => [0.0, 0.0],
        }
    }
    pub fn expected_verdict(self) -> &'static str {
        match self {
            Self::Cut => "Cut",
            Self::PanSlow | Self::PanParallax | Self::PanFast | Self::StillAnim => "Motion",
        }
    }
}

pub const ALL_SCENES: &[SceneKind] = &[
    SceneKind::PanSlow,
    SceneKind::PanParallax,
    SceneKind::PanFast,
    SceneKind::StillAnim,
    SceneKind::Cut,
];

#[derive(Clone, Debug, Default)]
pub struct StatSummary {
    pub p50: f64,
    pub p95: f64,
    pub max: f64,
}

impl StatSummary {
    fn from_samples(samples: &[f64]) -> Self {
        if samples.is_empty() {
            return Self::default();
        }
        let mut sorted = samples.to_vec();
        sorted.sort_by(f64::total_cmp);
        let idx = |pct: f64| -> usize {
            ((sorted.len() - 1) as f64 * pct)
                .round()
                .clamp(0.0, (sorted.len() - 1) as f64) as usize
        };
        Self {
            p50: sorted[idx(0.50)],
            p95: sorted[idx(0.95)],
            max: *sorted.last().unwrap_or(&0.0),
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct PassMetric {
    pub gpu_ms: StatSummary,
    pub wall_ms: StatSummary,
    pub cold_gpu_ms: Option<f64>,
    pub cold_wall_ms: Option<f64>,
}

#[derive(Clone, Debug)]
pub struct ModeBudget {
    pub mode: String,
    pub analysis_ms: f64,
    pub per_source_ms: f64,
    pub per_refresh_ms: f64,
    pub est_refreshes: u32,
    pub status: String,
}

#[derive(Clone, Debug)]
pub struct SceneQuality {
    pub scene: String,
    pub global: [f32; 2],
    pub verdict: String,
    pub consistent: f32,
    pub camera: f32,
    pub warp_checksum: u64,
    pub flow_samples: Vec<[i16; 2]>,
    pub blend_checksum: u64,
    pub blend_samples: Vec<u16>,
    pub synth_checksum: u64,
    pub synth_samples: Vec<u16>,
    pub canvas_cam_checksum: u64,
    pub canvas_cam_samples: Vec<u16>,
    pub canvas_all_checksum: u64,
    pub canvas_all_samples: Vec<u16>,
}

#[derive(Clone, Debug)]
pub struct ProfileReport {
    pub profile: String,
    pub src_w: u32,
    pub src_h: u32,
    pub canvas_w: u32,
    pub canvas_h: u32,
    pub ten_bit: bool,
    pub passes: BTreeMap<String, PassMetric>,
    pub budgets: Vec<ModeBudget>,
    pub quality: Vec<SceneQuality>,
}

#[derive(Clone, Debug)]
pub struct BenchReport {
    pub version: u32,
    pub gpu_name: String,
    pub driver_version: u32,
    pub has_optical_flow: bool,
    pub estimator: String,
    pub validation_layer: bool,
    pub quick: bool,
    pub profiles: Vec<ProfileReport>,
}

#[derive(Clone, Debug)]
pub struct CompareResult {
    pub passed: bool,
    pub summary: String,
}

/// Generates a deterministic synthetic 4:2:0 frame (NV12 or P010) with anime-style sharp lines,
/// subtle texture/grain, and a fixed foreground overlay so both motion and fixed-object detection
/// are exercised identically across runs.
pub fn generate_synthetic_frame(
    w: u32,
    h: u32,
    ten_bit: bool,
    scene: SceneKind,
    frame_idx: usize,
) -> VideoFrame {
    let shift = scene.expected_shift();
    let (sx, sy) = match scene {
        SceneKind::PanSlow | SceneKind::PanParallax | SceneKind::PanFast => {
            (shift[0] * frame_idx as f32, shift[1] * frame_idx as f32)
        }
        SceneKind::StillAnim | SceneKind::Cut => (0.0, 0.0),
    };
    let wi = w as usize;
    let hi = h as usize;
    let cw = wi.div_ceil(2);
    let ch = hi.div_ceil(2);
    let bpp = if ten_bit { 2 } else { 1 };
    let mut y_plane = vec![0u8; wi * hi * bpp];
    let mut uv_plane = vec![0u8; cw * ch * 2 * bpp];

    let cut_invert = scene == SceneKind::Cut && (frame_idx % 2 == 1);
    let sprite_cx = (wi as f32 * 0.65) + (frame_idx as f32 * 18.0);
    let sprite_cy = hi as f32 * 0.55;
    let char_cx = (wi as f32 * 0.45) + (frame_idx as f32 * 3.0);
    let char_cy = hi as f32 * 0.42;
    let fg_y0 = hi * 82 / 100;
    let (fg_sx, fg_sy) = (9.5 * frame_idx as f32, -3.0 * frame_idx as f32);
    let hud_x0 = wi / 12;
    let hud_y0 = hi / 10;
    let hud_x1 = hud_x0 + wi / 7;
    let hud_y1 = hud_y0 + hi / 8;

    for y in 0..hi {
        let fy = y as f32;
        for x in 0..wi {
            let fx = x as f32;
            let val8 = if cut_invert {
                let checker = ((x / 32 + y / 32) & 1) as f32;
                40.0 + checker * 170.0 + ((fx * 0.09).sin() * 20.0)
            } else if x >= hud_x0 && x < hud_x1 && y >= hud_y0 && y < hud_y1 {
                // Fixed HUD box (exercises warp + hold_cell)
                let border = x < hud_x0 + 4 || x >= hud_x1 - 4 || y < hud_y0 + 4 || y >= hud_y1 - 4;
                if border { 235.0 } else { 36.0 }
            } else if scene == SceneKind::StillAnim
                && (fx - sprite_cx).hypot(fy - sprite_cy) < (hi as f32 * 0.08)
            {
                215.0
            } else if scene == SceneKind::PanParallax
                && (fx - char_cx).hypot(fy - char_cy) < (hi as f32 * 0.06)
            {
                // Non-rigid character region redrawing on 2s
                let pose = if frame_idx.is_multiple_of(2) {
                    (fx - char_cx) * 0.8 + (fy - char_cy) * 0.6
                } else {
                    (fx - char_cx) * -0.6 + (fy - char_cy) * 0.8
                };
                if pose.rem_euclid(18.0) < 3.0 {
                    95.0
                } else {
                    155.0
                }
            } else {
                // Textured background panning with camera (or distinct foreground parallax layer)
                let (lsx, lsy, amp) = if scene == SceneKind::PanParallax && y >= fg_y0 {
                    (fg_sx, fg_sy, 0.35f32)
                } else {
                    (sx, sy, 1.0f32)
                };
                let wx = fx - lsx;
                let wy = fy - lsy;
                let delta = 34.0 * (wx * 0.031 + (wy * 0.017).sin()).sin()
                    + 24.0 * (wy * 0.047).cos()
                    + 18.0 * (wx * 0.0073 - wy * 0.0051).cos();
                // Crisp anime-style contour lines
                let diag = ((wx * 0.7 + wy * 0.3).rem_euclid(64.0) - 32.0).abs();
                let line = if diag < 1.6 { -58.0 } else { 0.0 };
                // Subtle deterministic hash grain (~2 levels)
                let hval = (wx.round() as i32).wrapping_mul(73856093)
                    ^ (wy.round() as i32).wrapping_mul(19349663);
                let grain = ((hval & 3) as f32 - 1.5) * 1.4;
                116.0 + amp * (delta + line + grain)
            };
            let clamped = val8.clamp(16.0, 235.0);
            let idx = y * wi + x;
            if ten_bit {
                let code16 = ((clamped * 4.0).round() as u16).min(1023) << 6;
                let bytes = code16.to_le_bytes();
                y_plane[idx * 2] = bytes[0];
                y_plane[idx * 2 + 1] = bytes[1];
            } else {
                y_plane[idx] = clamped.round() as u8;
            }
        }
    }

    for y in 0..ch {
        let fy = (y * 2) as f32;
        for x in 0..cw {
            let fx = (x * 2) as f32;
            let (u, v) = if cut_invert {
                (190.0f32, 70.0f32)
            } else {
                let (lsx, lsy, amp) = if scene == SceneKind::PanParallax && y * 2 >= fg_y0 {
                    (fg_sx, fg_sy, 0.35f32)
                } else {
                    (sx, sy, 1.0f32)
                };
                let wx = fx - lsx;
                let wy = fy - lsy;
                (
                    128.0 + amp * 36.0 * (wx * 0.019).sin(),
                    128.0 + amp * 36.0 * (wy * 0.023).cos(),
                )
            };
            let idx = (y * cw + x) * 2;
            if ten_bit {
                for (c, val) in [u, v].into_iter().enumerate() {
                    let code16 = ((val.clamp(16.0, 240.0) * 4.0).round() as u16).min(1023) << 6;
                    let bytes = code16.to_le_bytes();
                    uv_plane[(idx + c) * 2] = bytes[0];
                    uv_plane[(idx + c) * 2 + 1] = bytes[1];
                }
            } else {
                uv_plane[idx] = u.clamp(16.0, 240.0).round() as u8;
                uv_plane[idx + 1] = v.clamp(16.0, 240.0).round() as u8;
            }
        }
    }

    VideoFrame::new(VideoFrameParts {
        pts: frame_idx as i64 * 41_708_333,
        width: w,
        height: h,
        format: if ten_bit {
            PixelFormat::P010
        } else {
            PixelFormat::Nv12
        },
        color: ColorInfo {
            matrix: 1,
            primaries: 1,
            transfer: 1,
            full_range: false,
        },
        planes: vec![
            Plane {
                stride: wi * bpp,
                data: y_plane,
            },
            Plane {
                stride: cw * 2 * bpp,
                data: uv_plane,
            },
        ],
    })
}

struct CanvasRig {
    ctx: Arc<DeviceContext>,
    _pool: CommandPool,
    cmd: vk::CommandBuffer,
    fence: vk::Fence,
    img_a: vk::Image,
    mem_a: vk::DeviceMemory,
    view_a: vk::ImageView,
    img_b: vk::Image,
    mem_b: vk::DeviceMemory,
    view_b: vk::ImageView,
    img_dst: vk::Image,
    mem_dst: vk::DeviceMemory,
    view_dst: vk::ImageView,
    stage_dst: Buffer,
    cw: u32,
    ch: u32,
}

impl CanvasRig {
    fn new(ctx: &Arc<DeviceContext>, cw: u32, ch: u32) -> Result<Self> {
        let d = &ctx.device;
        let pool = CommandPool::new(ctx, ctx.compute_family)?;
        let cmd = pool.allocate(1)?[0];
        let fence =
            unsafe { d.create_fence(&vk::FenceCreateInfo::default(), None) }.map_err(vk_error)?;

        let make_img =
            |usage: vk::ImageUsageFlags| -> Result<(vk::Image, vk::DeviceMemory, vk::ImageView)> {
                let img = unsafe {
                    d.create_image(
                        &vk::ImageCreateInfo::default()
                            .image_type(vk::ImageType::TYPE_2D)
                            .format(vk::Format::R16G16B16A16_SFLOAT)
                            .extent(vk::Extent3D {
                                width: cw,
                                height: ch,
                                depth: 1,
                            })
                            .mip_levels(1)
                            .array_layers(1)
                            .samples(vk::SampleCountFlags::TYPE_1)
                            .tiling(vk::ImageTiling::OPTIMAL)
                            .usage(usage)
                            .initial_layout(vk::ImageLayout::UNDEFINED),
                        None,
                    )
                }
                .map_err(vk_error)?;
                let req = unsafe { d.get_image_memory_requirements(img) };
                let ty = memory_type(
                    ctx,
                    req.memory_type_bits,
                    vk::MemoryPropertyFlags::DEVICE_LOCAL,
                )?;
                let mem = unsafe {
                    d.allocate_memory(
                        &vk::MemoryAllocateInfo::default()
                            .allocation_size(req.size)
                            .memory_type_index(ty),
                        None,
                    )
                }
                .map_err(vk_error)?;
                unsafe { d.bind_image_memory(img, mem, 0) }.map_err(vk_error)?;
                let view = unsafe {
                    d.create_image_view(
                        &vk::ImageViewCreateInfo::default()
                            .image(img)
                            .view_type(vk::ImageViewType::TYPE_2D)
                            .format(vk::Format::R16G16B16A16_SFLOAT)
                            .subresource_range(
                                vk::ImageSubresourceRange::default()
                                    .aspect_mask(vk::ImageAspectFlags::COLOR)
                                    .level_count(1)
                                    .layer_count(1),
                            ),
                        None,
                    )
                }
                .map_err(vk_error)?;
                Ok((img, mem, view))
            };

        let (img_a, mem_a, view_a) =
            make_img(vk::ImageUsageFlags::SAMPLED | vk::ImageUsageFlags::TRANSFER_DST)?;
        let (img_b, mem_b, view_b) =
            make_img(vk::ImageUsageFlags::SAMPLED | vk::ImageUsageFlags::TRANSFER_DST)?;
        let (img_dst, mem_dst, view_dst) =
            make_img(vk::ImageUsageFlags::STORAGE | vk::ImageUsageFlags::TRANSFER_SRC)?;

        let byte_len = u64::from(cw) * u64::from(ch) * 8;
        let stage_src = Buffer::new(ctx, byte_len, vk::BufferUsageFlags::TRANSFER_SRC, None)?;
        let stage_dst = Buffer::new(ctx, byte_len, vk::BufferUsageFlags::TRANSFER_DST, None)?;

        // Seed deterministic fp16 RGBA pixels into img_a and img_b.
        let mut init_bytes = vec![0u8; byte_len as usize];
        let mut b_bytes = vec![0u8; byte_len as usize];
        for y in 0..ch as usize {
            for x in 0..cw as usize {
                let idx = (y * cw as usize + x) * 8;
                let r_a = f32_to_f16(0.2 + 0.6 * ((x as f32 * 0.013).sin() * 0.5 + 0.5));
                let g_a = f32_to_f16(0.2 + 0.6 * ((y as f32 * 0.017).cos() * 0.5 + 0.5));
                let b_a = f32_to_f16(0.4);
                let one = f32_to_f16(1.0);
                for (c, val) in [r_a, g_a, b_a, one].into_iter().enumerate() {
                    init_bytes[idx + c * 2..idx + c * 2 + 2].copy_from_slice(&val.to_le_bytes());
                }
                let r_b = f32_to_f16(0.2 + 0.6 * (((x as f32 - 3.5) * 0.013).sin() * 0.5 + 0.5));
                let g_b = f32_to_f16(0.2 + 0.6 * (((y as f32 + 1.5) * 0.017).cos() * 0.5 + 0.5));
                for (c, val) in [r_b, g_b, b_a, one].into_iter().enumerate() {
                    b_bytes[idx + c * 2..idx + c * 2 + 2].copy_from_slice(&val.to_le_bytes());
                }
            }
        }
        stage_src.write(&init_bytes)?;
        let queue = unsafe { d.get_device_queue(ctx.compute_family, 0) };
        let upload_one = |img: vk::Image, data: &[u8]| -> Result<()> {
            stage_src.write(data)?;
            unsafe {
                d.reset_command_buffer(cmd, vk::CommandBufferResetFlags::empty())
                    .map_err(vk_error)?;
                d.begin_command_buffer(
                    cmd,
                    &vk::CommandBufferBeginInfo::default()
                        .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT),
                )
                .map_err(vk_error)?;
                let b_to_dst = [vk::ImageMemoryBarrier2::default()
                    .src_stage_mask(vk::PipelineStageFlags2::TOP_OF_PIPE)
                    .dst_stage_mask(vk::PipelineStageFlags2::TRANSFER)
                    .dst_access_mask(vk::AccessFlags2::TRANSFER_WRITE)
                    .old_layout(vk::ImageLayout::UNDEFINED)
                    .new_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL)
                    .image(img)
                    .subresource_range(
                        vk::ImageSubresourceRange::default()
                            .aspect_mask(vk::ImageAspectFlags::COLOR)
                            .level_count(1)
                            .layer_count(1),
                    )];
                d.cmd_pipeline_barrier2(
                    cmd,
                    &vk::DependencyInfo::default().image_memory_barriers(&b_to_dst),
                );
                d.cmd_copy_buffer_to_image(
                    cmd,
                    stage_src.handle,
                    img,
                    vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                    &[vk::BufferImageCopy::default()
                        .image_subresource(
                            vk::ImageSubresourceLayers::default()
                                .aspect_mask(vk::ImageAspectFlags::COLOR)
                                .layer_count(1),
                        )
                        .image_extent(vk::Extent3D {
                            width: cw,
                            height: ch,
                            depth: 1,
                        })],
                );
                let b_to_gen = [vk::ImageMemoryBarrier2::default()
                    .src_stage_mask(vk::PipelineStageFlags2::TRANSFER)
                    .src_access_mask(vk::AccessFlags2::TRANSFER_WRITE)
                    .dst_stage_mask(vk::PipelineStageFlags2::COMPUTE_SHADER)
                    .dst_access_mask(vk::AccessFlags2::SHADER_SAMPLED_READ)
                    .old_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL)
                    .new_layout(vk::ImageLayout::GENERAL)
                    .image(img)
                    .subresource_range(
                        vk::ImageSubresourceRange::default()
                            .aspect_mask(vk::ImageAspectFlags::COLOR)
                            .level_count(1)
                            .layer_count(1),
                    )];
                d.cmd_pipeline_barrier2(
                    cmd,
                    &vk::DependencyInfo::default().image_memory_barriers(&b_to_gen),
                );
                d.end_command_buffer(cmd).map_err(vk_error)?;
                let cbs = [vk::CommandBufferSubmitInfo::default().command_buffer(cmd)];
                let lock = ctx.lock_queue(queue);
                d.queue_submit2(
                    queue,
                    &[vk::SubmitInfo2::default().command_buffer_infos(&cbs)],
                    fence,
                )
                .map_err(vk_error)?;
                drop(lock);
                d.wait_for_fences(&[fence], true, 30_000_000_000)
                    .map_err(vk_error)?;
                d.reset_fences(&[fence]).map_err(vk_error)?;
            }
            Ok(())
        };
        upload_one(img_a, &init_bytes)?;
        upload_one(img_b, &b_bytes)?;

        Ok(Self {
            ctx: ctx.clone(),
            _pool: pool,
            cmd,
            fence,
            img_a,
            mem_a,
            view_a,
            img_b,
            mem_b,
            view_b,
            img_dst,
            mem_dst,
            view_dst,
            stage_dst,
            cw,
            ch,
        })
    }

    fn run_canvas(
        &self,
        motion: &mut Motion,
        pair: &crate::Pair,
        a: &crate::GpuFrame,
        b: &crate::GpuFrame,
        local: bool,
        readback: bool,
    ) -> Result<(f64, Option<Vec<u8>>)> {
        let d = &self.ctx.device;
        let queue = unsafe { d.get_device_queue(self.ctx.compute_family, 0) };
        let t0 = Instant::now();
        unsafe {
            d.reset_command_buffer(self.cmd, vk::CommandBufferResetFlags::empty())
                .map_err(vk_error)?;
            d.begin_command_buffer(
                self.cmd,
                &vk::CommandBufferBeginInfo::default()
                    .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT),
            )
            .map_err(vk_error)?;
            let hold = motion.record_synth_canvas(
                self.cmd,
                pair,
                a,
                b,
                a,
                b,
                CanvasTarget {
                    a_view: self.view_a,
                    b_view: self.view_b,
                    dst_image: self.img_dst,
                    dst_view: self.view_dst,
                    canvas: [self.cw, self.ch],
                    origin: [0, 0],
                    output: [self.cw, self.ch],
                    black_nits: 0.0,
                    dst_fp16: true,
                },
                0.5,
                [0.25, -0.15],
                [0.0, 0.0],
                local,
            )?;
            if readback {
                let to_src = [vk::ImageMemoryBarrier2::default()
                    .src_stage_mask(vk::PipelineStageFlags2::COMPUTE_SHADER)
                    .src_access_mask(vk::AccessFlags2::SHADER_STORAGE_WRITE)
                    .dst_stage_mask(vk::PipelineStageFlags2::TRANSFER)
                    .dst_access_mask(vk::AccessFlags2::TRANSFER_READ)
                    .old_layout(vk::ImageLayout::GENERAL)
                    .new_layout(vk::ImageLayout::TRANSFER_SRC_OPTIMAL)
                    .image(self.img_dst)
                    .subresource_range(
                        vk::ImageSubresourceRange::default()
                            .aspect_mask(vk::ImageAspectFlags::COLOR)
                            .level_count(1)
                            .layer_count(1),
                    )];
                d.cmd_pipeline_barrier2(
                    self.cmd,
                    &vk::DependencyInfo::default().image_memory_barriers(&to_src),
                );
                d.cmd_copy_image_to_buffer(
                    self.cmd,
                    self.img_dst,
                    vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                    self.stage_dst.handle,
                    &[vk::BufferImageCopy::default()
                        .image_subresource(
                            vk::ImageSubresourceLayers::default()
                                .aspect_mask(vk::ImageAspectFlags::COLOR)
                                .layer_count(1),
                        )
                        .image_extent(vk::Extent3D {
                            width: self.cw,
                            height: self.ch,
                            depth: 1,
                        })],
                );
                let host_bar = [vk::BufferMemoryBarrier2::default()
                    .src_stage_mask(vk::PipelineStageFlags2::TRANSFER)
                    .src_access_mask(vk::AccessFlags2::TRANSFER_WRITE)
                    .dst_stage_mask(vk::PipelineStageFlags2::HOST)
                    .dst_access_mask(vk::AccessFlags2::HOST_READ)
                    .buffer(self.stage_dst.handle)
                    .size(self.stage_dst.size)];
                d.cmd_pipeline_barrier2(
                    self.cmd,
                    &vk::DependencyInfo::default().buffer_memory_barriers(&host_bar),
                );
            }
            d.end_command_buffer(self.cmd).map_err(vk_error)?;
            let mut waits = Vec::new();
            for (sem, val) in hold.waits() {
                waits.push(
                    vk::SemaphoreSubmitInfo::default()
                        .semaphore(sem)
                        .value(val)
                        .stage_mask(vk::PipelineStageFlags2::COMPUTE_SHADER),
                );
            }
            let cbs = [vk::CommandBufferSubmitInfo::default().command_buffer(self.cmd)];
            let lock = self.ctx.lock_queue(queue);
            d.queue_submit2(
                queue,
                &[vk::SubmitInfo2::default()
                    .wait_semaphore_infos(&waits)
                    .command_buffer_infos(&cbs)],
                self.fence,
            )
            .map_err(vk_error)?;
            drop(lock);
            d.wait_for_fences(&[self.fence], true, 30_000_000_000)
                .map_err(vk_error)?;
            d.reset_fences(&[self.fence]).map_err(vk_error)?;
            drop(hold);
        }
        let wall_ms = t0.elapsed().as_secs_f64() * 1000.0;
        let bytes = if readback {
            Some(self.stage_dst.read()?)
        } else {
            None
        };
        Ok((wall_ms, bytes))
    }
}

impl Drop for CanvasRig {
    fn drop(&mut self) {
        unsafe {
            let d = &self.ctx.device;
            let _ = d.device_wait_idle();
            d.destroy_fence(self.fence, None);
            for v in [self.view_a, self.view_b, self.view_dst] {
                d.destroy_image_view(v, None);
            }
            for i in [self.img_a, self.img_b, self.img_dst] {
                d.destroy_image(i, None);
            }
            for m in [self.mem_a, self.mem_b, self.mem_dst] {
                d.free_memory(m, None);
            }
        }
    }
}

fn fnv1a_bytes(bytes: &[u8]) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    for &b in bytes {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h
}

fn sample_luma_u16(frame: &VideoFrame) -> (u64, Vec<u16>) {
    let p = &frame.planes[0];
    let ten = matches!(frame.format, PixelFormat::P010 | PixelFormat::Yuv420p10);
    let bpp = if ten { 2 } else { 1 };
    let mut hasher = 0xcbf2_9ce4_8422_2325u64;
    for y in 0..frame.height as usize {
        let row = &p.data[y * p.stride..y * p.stride + frame.width as usize * bpp];
        for &b in row {
            hasher ^= u64::from(b);
            hasher = hasher.wrapping_mul(0x0100_0000_01b3);
        }
    }
    let total = frame.width as usize * frame.height as usize;
    let step = (total / SAMPLE_COUNT).max(1);
    let mut samples = Vec::with_capacity(SAMPLE_COUNT);
    for idx in (0..total).step_by(step).take(SAMPLE_COUNT) {
        let x = idx % frame.width as usize;
        let y = idx / frame.width as usize;
        let off = y * p.stride + x * bpp;
        let v = if ten {
            u16::from_le_bytes([p.data[off], p.data[off + 1]]) >> 6
        } else {
            u16::from(p.data[off])
        };
        samples.push(v);
    }
    (hasher, samples)
}

fn sample_canvas_fp16(bytes: &[u8], cw: u32, ch: u32) -> (u64, Vec<u16>) {
    let checksum = fnv1a_bytes(bytes);
    let total = cw as usize * ch as usize;
    let step = (total / SAMPLE_COUNT).max(1);
    let mut samples = Vec::with_capacity(SAMPLE_COUNT);
    for idx in (0..total).step_by(step).take(SAMPLE_COUNT) {
        let off = idx * 8;
        // Sample RGB channels normalized to 0..1023
        let r = f16_to_f32(u16::from_le_bytes([bytes[off], bytes[off + 1]]));
        let g = f16_to_f32(u16::from_le_bytes([bytes[off + 2], bytes[off + 3]]));
        let b = f16_to_f32(u16::from_le_bytes([bytes[off + 4], bytes[off + 5]]));
        let luma = (0.2126 * r + 0.7152 * g + 0.0722 * b).clamp(0.0, 1.0);
        samples.push((luma * 1023.0).round() as u16);
    }
    (checksum, samples)
}

fn sample_flow_vectors(v: &[[i16; 2]]) -> Vec<[i16; 2]> {
    if v.is_empty() {
        return Vec::new();
    }
    let step = (v.len() / 256).max(1);
    v.iter().step_by(step).take(256).copied().collect()
}

fn f32_to_f16(v: f32) -> u16 {
    let bits = v.to_bits();
    let sign = ((bits >> 16) & 0x8000) as u16;
    let exp = ((bits >> 23) & 0xff) as i32 - 127 + 15;
    let mant = (bits >> 13) & 0x3ff;
    if exp <= 0 {
        sign
    } else if exp >= 31 {
        sign | 0x7c00
    } else {
        sign | ((exp as u16) << 10) | (mant as u16)
    }
}

fn f16_to_f32(h: u16) -> f32 {
    let sign = u32::from(h & 0x8000) << 16;
    let exp = u32::from((h >> 10) & 0x1f);
    let mant = u32::from(h & 0x3ff);
    let bits = if exp == 0 {
        if mant == 0 {
            sign
        } else {
            let mut m = mant;
            let mut e = 127 - 14;
            while (m & 0x400) == 0 {
                m <<= 1;
                e -= 1;
            }
            sign | (e << 23) | ((m & 0x3ff) << 13)
        }
    } else if exp == 31 {
        sign | 0x7f80_0000 | (mant << 13)
    } else {
        sign | ((exp + 127 - 15) << 23) | (mant << 13)
    };
    f32::from_bits(bits)
}

fn push_pass(
    samples: &mut BTreeMap<String, (Vec<f64>, Vec<f64>)>,
    name: &str,
    gpu_ms: f64,
    wall_ms: f64,
) {
    let entry = samples.entry(name.to_owned()).or_default();
    entry.0.push(gpu_ms);
    entry.1.push(wall_ms);
}

fn record_analysis_passes(
    samples: &mut BTreeMap<String, (Vec<f64>, Vec<f64>)>,
    t: &BenchTimings,
    wall_analysis_ms: f64,
    is_native: bool,
) {
    push_pass(samples, "luma", t.luma_ms, t.luma_ms);
    if is_native {
        push_pass(samples, "est_down", t.est_down_ms, t.est_down_ms);
        push_pass(samples, "est_global", t.est_global_ms, t.est_global_ms);
        push_pass(samples, "est_pick", t.est_pick_ms, t.est_pick_ms);
        push_pass(samples, "est_settle", t.est_settle_ms, t.est_settle_ms);
        push_pass(samples, "est_search", t.est_search_ms, t.est_search_ms);
        let est_total =
            t.est_down_ms + t.est_global_ms + t.est_pick_ms + t.est_settle_ms + t.est_search_ms;
        push_pass(samples, "est_total", est_total, est_total);
    } else {
        push_pass(samples, "nvof", t.nvof_ms, t.nvof_ms);
    }
    push_pass(samples, "pair", t.pair_ms, t.pair_ms);
    push_pass(
        samples,
        "stats_read_cpu",
        t.stats_read_cpu_ms,
        t.stats_read_cpu_ms,
    );
    push_pass(samples, "classify", t.classify_ms, t.classify_ms);
    push_pass(samples, "warp_seed", t.warp_seed_ms, t.warp_seed_ms);
    push_pass(samples, "warp_rows", t.warp_rows_ms, t.warp_rows_ms);
    push_pass(samples, "warp_cols", t.warp_cols_ms, t.warp_cols_ms);
    let classify_total = t.classify_ms + t.warp_seed_ms + t.warp_rows_ms + t.warp_cols_ms;
    push_pass(samples, "classify_total", classify_total, classify_total);
    let gpu_analysis = t.luma_ms
        + if is_native {
            t.est_down_ms + t.est_global_ms + t.est_pick_ms + t.est_settle_ms + t.est_search_ms
        } else {
            t.nvof_ms
        }
        + t.pair_ms
        + t.stats_read_cpu_ms
        + classify_total;
    push_pass(samples, "analysis_total", gpu_analysis, wall_analysis_ms);
}

fn compute_budgets(passes: &BTreeMap<String, PassMetric>, is_4k_src: bool) -> Vec<ModeBudget> {
    let p50_gpu_or_wall = |name: &str| -> f64 {
        passes.get(name).map_or(0.0, |m| {
            if m.gpu_ms.p50 > 0.0 {
                m.gpu_ms.p50
            } else {
                m.wall_ms.p50
            }
        })
    };
    let steady_ms = passes
        .get("analysis_steady")
        .or_else(|| passes.get("analysis_total"))
        .map_or(0.0, |m| m.wall_ms.p50.max(m.gpu_ms.p50));
    let camera_ms = passes
        .get("analysis_camera_only")
        .or_else(|| passes.get("analysis_total"))
        .map_or(0.0, |m| m.wall_ms.p50.max(m.gpu_ms.p50));
    let all_ms = passes
        .get("analysis_all")
        .or_else(|| passes.get("analysis_total"))
        .map_or(0.0, |m| m.wall_ms.p50.max(m.gpu_ms.p50));
    let blend_ms = if is_4k_src {
        0.0
    } else {
        p50_gpu_or_wall("blend_total")
    };
    let canvas_cam = p50_gpu_or_wall("synth_canvas_camera");
    let canvas_all = p50_gpu_or_wall("synth_canvas_all");

    let mk = |mode: &str, analysis: f64, per_source: f64, per_refresh: f64| -> ModeBudget {
        let est_refreshes = (per_source / REFRESH_BUDGET_MS).ceil().max(1.0) as u32;
        let status =
            if per_source <= FRAME_BUDGET_MS * 0.8 && per_refresh <= REFRESH_BUDGET_MS * 0.8 {
                "FITS"
            } else if per_source <= FRAME_BUDGET_MS && per_refresh <= REFRESH_BUDGET_MS {
                "TIGHT"
            } else {
                "OVER"
            };
        ModeBudget {
            mode: mode.to_owned(),
            analysis_ms: analysis,
            per_source_ms: per_source,
            per_refresh_ms: per_refresh,
            est_refreshes,
            status: status.to_owned(),
        }
    };

    vec![
        mk("steady", steady_ms, steady_ms, canvas_cam),
        mk("camera", camera_ms, camera_ms + blend_ms, canvas_cam),
        mk("all", all_ms, all_ms, canvas_all),
    ]
}

pub fn run_benchmark(cfg: &BenchConfig) -> Result<BenchReport> {
    let ctx = Arc::new(DeviceContext::headless_compute_with_flow(!cfg.native_only)?);
    let is_native = ctx.optical_flow.is_none();
    let warmup = 2usize;
    let iters = if cfg.quick { 4usize } else { 8usize };

    let mut profiles_out = Vec::with_capacity(PROFILES.len());

    for &prof in PROFILES {
        let mut motion = Motion::new(&ctx, prof.src_w, prof.src_h, 41_708_333)?;
        motion.enable_bench_probe()?;

        let mut samples: BTreeMap<String, (Vec<f64>, Vec<f64>)> = BTreeMap::new();
        let mut cold_map: BTreeMap<String, (f64, f64)> = BTreeMap::new();
        let mut quality_out = Vec::with_capacity(ALL_SCENES.len());

        let pan_frames_cpu: Vec<_> = (0..3)
            .map(|i| {
                generate_synthetic_frame(
                    prof.src_w,
                    prof.src_h,
                    prof.ten_bit,
                    SceneKind::PanSlow,
                    i,
                )
            })
            .collect();
        let mut pan_frames_gpu = Vec::with_capacity(3);
        for cpu in &pan_frames_cpu {
            let t0 = Instant::now();
            let g = motion.upload(cpu)?;
            let wall_ms = t0.elapsed().as_secs_f64() * 1000.0;
            let t = motion.take_bench_timings()?;
            push_pass(
                &mut samples,
                "upload_pack_cpu",
                t.upload_pack_cpu_ms,
                wall_ms,
            );
            pan_frames_gpu.push(g);
        }

        let pp_frames_gpu: Vec<_> = (0..3)
            .map(|i| {
                let cpu = generate_synthetic_frame(
                    prof.src_w,
                    prof.src_h,
                    prof.ten_bit,
                    SceneKind::PanParallax,
                    i,
                );
                let g = motion.upload(&cpu)?;
                let _ = motion.take_bench_timings()?;
                Ok(g)
            })
            .collect::<Result<_>>()?;

        let rig = CanvasRig::new(&ctx, prof.canvas_w, prof.canvas_h)?;
        let is_4k_src = prof.src_w > 1920;

        // 1. Quality capture across all 5 scenes
        for &scene in ALL_SCENES {
            let (a, b) = if scene == SceneKind::PanSlow {
                (pan_frames_gpu[0].clone(), pan_frames_gpu[1].clone())
            } else if scene == SceneKind::PanParallax {
                (pp_frames_gpu[0].clone(), pp_frames_gpu[1].clone())
            } else {
                let fa = generate_synthetic_frame(prof.src_w, prof.src_h, prof.ten_bit, scene, 0);
                let fb = generate_synthetic_frame(prof.src_w, prof.src_h, prof.ten_bit, scene, 1);
                let ga = motion.upload(&fa)?;
                let gb = motion.upload(&fb)?;
                let _ = motion.take_bench_timings()?;
                (ga, gb)
            };
            let pair = if scene == SceneKind::PanParallax {
                motion.analyze_with_detail(&a, &b, AnalysisDetail::CameraOnly)?
            } else {
                motion.analyze(&a, &b)?
            };
            let _ = motion.take_bench_timings()?;
            let verdict = match pair.stats.verdict() {
                PairVerdict::Motion => "Motion",
                PairVerdict::Cut => "Cut",
                PairVerdict::Duplicate => "Duplicate",
            }
            .to_owned();

            let mut q = SceneQuality {
                scene: scene.name().to_owned(),
                global: pair.stats.global,
                verdict,
                consistent: pair.stats.consistent,
                camera: pair.stats.camera,
                warp_checksum: 0,
                flow_samples: Vec::new(),
                blend_checksum: 0,
                blend_samples: Vec::new(),
                synth_checksum: 0,
                synth_samples: Vec::new(),
                canvas_cam_checksum: 0,
                canvas_cam_samples: Vec::new(),
                canvas_all_checksum: 0,
                canvas_all_samples: Vec::new(),
            };
            if pair.stats.verdict() == PairVerdict::Motion {
                if scene != SceneKind::PanParallax
                    && pair.stats.global[0].hypot(pair.stats.global[1]) >= 0.5
                {
                    let warp = motion.debug_warp(&pair)?;
                    q.warp_checksum = fnv1a_bytes(&warp);
                }
                if scene != SceneKind::PanParallax {
                    let fwd = motion.debug_flow(&pair, 0)?;
                    q.flow_samples = sample_flow_vectors(&fwd);
                }

                if scene == SceneKind::PanSlow {
                    if !is_4k_src {
                        let blended = motion.blend(
                            &pan_frames_gpu[1],
                            &[
                                (&pan_frames_gpu[0], [3.5, -1.5], 0.5),
                                (&pan_frames_gpu[2], [-3.5, 1.5], 0.5),
                            ],
                        )?;
                        let _ = motion.take_bench_timings()?;
                        let dl = blended.download();
                        (q.blend_checksum, q.blend_samples) = sample_luma_u16(&dl);

                        let synthed = motion.synth(
                            &pair,
                            &a,
                            &b,
                            &a,
                            &b,
                            0.5,
                            [0.25, -0.15],
                            [0.0, 0.0],
                            false,
                        )?;
                        let _ = motion.take_bench_timings()?;
                        let dl_s = synthed.download();
                        (q.synth_checksum, q.synth_samples) = sample_luma_u16(&dl_s);
                    }
                    let (_, cam_bytes) = rig.run_canvas(&mut motion, &pair, &a, &b, false, true)?;
                    let _ = motion.take_bench_timings()?;
                    if let Some(bytes) = cam_bytes {
                        (q.canvas_cam_checksum, q.canvas_cam_samples) =
                            sample_canvas_fp16(&bytes, prof.canvas_w, prof.canvas_h);
                    }
                    let (_, all_bytes) = rig.run_canvas(&mut motion, &pair, &a, &b, true, true)?;
                    let _ = motion.take_bench_timings()?;
                    if let Some(bytes) = all_bytes {
                        (q.canvas_all_checksum, q.canvas_all_samples) =
                            sample_canvas_fp16(&bytes, prof.canvas_w, prof.canvas_h);
                    }
                } else if scene == SceneKind::PanParallax {
                    let hold = motion.debug_hold(&pair)?;
                    assert_eq!(hold[2], 0, "PanParallax tripped global hold: {hold:?}");
                    let (_, cam_bytes) = rig.run_canvas(&mut motion, &pair, &a, &b, false, true)?;
                    let _ = motion.take_bench_timings()?;
                    if let Some(bytes) = cam_bytes {
                        (q.canvas_cam_checksum, q.canvas_cam_samples) =
                            sample_canvas_fp16(&bytes, prof.canvas_w, prof.canvas_h);
                    }
                }
            }
            quality_out.push(q);
        }

        // 2. Warmup (>=450 ms to lift GPU out of low-power P-state) + timed steady-state loop.
        let warm_deadline = Instant::now() + Duration::from_millis(450);
        let mut warm_iter = 0usize;
        while warm_iter < warmup || Instant::now() < warm_deadline {
            let a = &pan_frames_gpu[warm_iter % 3];
            let b = &pan_frames_gpu[(warm_iter + 1) % 3];
            let pair = motion.analyze(a, b)?;
            let _ = motion.take_bench_timings()?;
            let _ = rig.run_canvas(&mut motion, &pair, a, b, true, false)?;
            let _ = motion.take_bench_timings()?;
            warm_iter += 1;
        }
        let mut last_pair = None;
        for iter in 0..(1 + iters) {
            let i0 = iter % 3;
            let i1 = (iter + 1) % 3;
            let i2 = (iter + 2) % 3;
            let (a, b, c) = (
                &pan_frames_gpu[i0],
                &pan_frames_gpu[i1],
                &pan_frames_gpu[i2],
            );

            let t0 = Instant::now();
            let pair = motion.analyze(a, b)?;
            let wall_analysis = t0.elapsed().as_secs_f64() * 1000.0;
            let ta = motion.take_bench_timings()?;

            let mut blend_wall = None;
            let mut tb = BenchTimings::default();
            if !is_4k_src {
                let tb0 = Instant::now();
                let _blended = motion.blend(b, &[(a, [3.5, -1.5], 0.5), (c, [-3.5, 1.5], 0.5)])?;
                blend_wall = Some(tb0.elapsed().as_secs_f64() * 1000.0);
                tb = motion.take_bench_timings()?;
            }

            let mut synth_wall = None;
            let mut ts = BenchTimings::default();
            if !is_4k_src {
                let ts0 = Instant::now();
                let _synthed =
                    motion.synth(&pair, a, b, a, b, 0.5, [0.25, -0.15], [0.0, 0.0], false)?;
                synth_wall = Some(ts0.elapsed().as_secs_f64() * 1000.0);
                ts = motion.take_bench_timings()?;
            }

            let (cam_wall, _) = rig.run_canvas(&mut motion, &pair, a, b, false, false)?;
            let tc_cam = motion.take_bench_timings()?;

            let (all_wall, _) = rig.run_canvas(&mut motion, &pair, a, b, true, false)?;
            let tc_all = motion.take_bench_timings()?;

            let ts0 = Instant::now();
            let pair_steady = motion.analyze_with_detail(a, b, AnalysisDetail::SteadyOnly)?;
            let steady_wall = ts0.elapsed().as_secs_f64() * 1000.0;
            let ts_steady = motion.take_bench_timings()?;
            drop(pair_steady);

            let tcam0 = Instant::now();
            let pair_cam = motion.analyze_with_detail(a, b, AnalysisDetail::CameraOnly)?;
            let cam_analysis_wall = tcam0.elapsed().as_secs_f64() * 1000.0;
            let tcam = motion.take_bench_timings()?;
            drop(pair_cam);

            let pair_pp = motion.analyze_with_detail(
                &pp_frames_gpu[i0],
                &pp_frames_gpu[i1],
                AnalysisDetail::CameraOnly,
            )?;
            let _ = motion.take_bench_timings()?;
            let (pp_cam_wall, _) = rig.run_canvas(
                &mut motion,
                &pair_pp,
                &pp_frames_gpu[i0],
                &pp_frames_gpu[i1],
                false,
                false,
            )?;
            let tc_pp = motion.take_bench_timings()?;
            drop(pair_pp);

            let tall0 = Instant::now();
            let pair_all = motion.analyze_with_detail(a, b, AnalysisDetail::AllMode)?;
            let all_analysis_wall = tall0.elapsed().as_secs_f64() * 1000.0;
            let tall = motion.take_bench_timings()?;
            drop(pair_all);

            if iter >= 1 {
                record_analysis_passes(&mut samples, &ta, wall_analysis, is_native);
                let gpu_sum = |t: &BenchTimings| {
                    t.luma_ms
                        + t.est_down_ms
                        + t.est_global_ms
                        + t.est_pick_ms
                        + t.est_settle_ms
                        + t.est_search_ms
                        + t.nvof_ms
                        + t.pair_ms
                        + t.stats_read_cpu_ms
                        + t.classify_ms
                        + t.warp_seed_ms
                        + t.warp_rows_ms
                        + t.warp_cols_ms
                };
                push_pass(
                    &mut samples,
                    "analysis_steady",
                    gpu_sum(&ts_steady),
                    steady_wall,
                );
                push_pass(
                    &mut samples,
                    "analysis_camera_only",
                    gpu_sum(&tcam),
                    cam_analysis_wall,
                );
                push_pass(
                    &mut samples,
                    "analysis_all",
                    gpu_sum(&tall),
                    all_analysis_wall,
                );
                if let Some(bw) = blend_wall {
                    push_pass(
                        &mut samples,
                        "blend_align",
                        tb.blend_align_ms,
                        tb.blend_align_ms,
                    );
                    push_pass(
                        &mut samples,
                        "blend_mean",
                        tb.blend_mean_ms,
                        tb.blend_mean_ms,
                    );
                    push_pass(&mut samples, "blend_max", tb.blend_max_ms, tb.blend_max_ms);
                    push_pass(&mut samples, "blend_mix", tb.blend_mix_ms, tb.blend_mix_ms);
                    let bt =
                        tb.blend_align_ms + tb.blend_mean_ms + tb.blend_max_ms + tb.blend_mix_ms;
                    push_pass(&mut samples, "blend_total", bt, bw);
                }
                if let Some(sw) = synth_wall {
                    push_pass(&mut samples, "synth", ts.synth_ms, sw);
                }
                push_pass(
                    &mut samples,
                    "synth_canvas_camera",
                    tc_cam.synth_canvas_ms,
                    cam_wall,
                );
                push_pass(
                    &mut samples,
                    "synth_canvas_cam_parallax",
                    tc_pp.synth_canvas_ms,
                    pp_cam_wall,
                );
                push_pass(
                    &mut samples,
                    "synth_canvas_all",
                    tc_all.synth_canvas_ms,
                    all_wall,
                );
            }
            last_pair = Some((pair, a.clone(), b.clone()));
        }

        if cfg.with_cold
            && let Some((pair, a, b)) = last_pair.as_ref()
        {
            std::thread::sleep(Duration::from_millis(500));
            let t0 = Instant::now();
            let _ = motion.analyze(a, b)?;
            let wall_a = t0.elapsed().as_secs_f64() * 1000.0;
            let ta = motion.take_bench_timings()?;
            let gpu_a = ta.luma_ms
                + ta.est_down_ms
                + ta.est_global_ms
                + ta.est_pick_ms
                + ta.est_settle_ms
                + ta.est_search_ms
                + ta.nvof_ms
                + ta.pair_ms
                + ta.classify_ms
                + ta.warp_seed_ms
                + ta.warp_rows_ms
                + ta.warp_cols_ms;
            cold_map.insert("analysis_total".to_owned(), (gpu_a, wall_a));

            std::thread::sleep(Duration::from_millis(500));
            let (cw, _) = rig.run_canvas(&mut motion, pair, a, b, false, false)?;
            let tc = motion.take_bench_timings()?;
            cold_map.insert("synth_canvas_camera".to_owned(), (tc.synth_canvas_ms, cw));
        }

        let mut passes = BTreeMap::new();
        for (name, (gpus, walls)) in samples {
            let cold = cold_map.get(&name).copied();
            passes.insert(
                name,
                PassMetric {
                    gpu_ms: StatSummary::from_samples(&gpus),
                    wall_ms: StatSummary::from_samples(&walls),
                    cold_gpu_ms: cold.map(|c| c.0),
                    cold_wall_ms: cold.map(|c| c.1),
                },
            );
        }
        let budgets = compute_budgets(&passes, is_4k_src);
        profiles_out.push(ProfileReport {
            profile: prof.name.to_owned(),
            src_w: prof.src_w,
            src_h: prof.src_h,
            canvas_w: prof.canvas_w,
            canvas_h: prof.canvas_h,
            ten_bit: prof.ten_bit,
            passes,
            budgets,
            quality: quality_out,
        });
    }

    Ok(BenchReport {
        version: 1,
        gpu_name: ctx.device_name(),
        driver_version: ctx.driver_version(),
        has_optical_flow: ctx.optical_flow.is_some(),
        estimator: if is_native {
            "native".to_owned()
        } else {
            "nvof".to_owned()
        },
        validation_layer: ctx.validation_enabled(),
        quick: cfg.quick,
        profiles: profiles_out,
    })
}

pub fn format_summary(report: &BenchReport) -> String {
    let mut s = String::new();
    let _ = writeln!(
        s,
        "RPV Interpolation Benchmark — GPU: {} (driver {}) | estimator={} | optical_flow={} | validation={}",
        report.gpu_name,
        report.driver_version,
        report.estimator,
        report.has_optical_flow,
        report.validation_layer
    );
    for prof in &report.profiles {
        let _ = writeln!(
            s,
            "\n=== {} ({}x{} {} -> {}x{}) ===",
            prof.profile,
            prof.src_w,
            prof.src_h,
            if prof.ten_bit { "P010" } else { "NV12" },
            prof.canvas_w,
            prof.canvas_h
        );
        let _ = writeln!(
            s,
            "{:<22} {:>9} {:>9} {:>9} {:>9}",
            "pass", "gpu_p50", "gpu_p95", "wall_p50", "wall_p95"
        );
        for (name, m) in &prof.passes {
            let _ = writeln!(
                s,
                "{:<22} {:>8.3}ms {:>8.3}ms {:>8.3}ms {:>8.3}ms",
                name, m.gpu_ms.p50, m.gpu_ms.p95, m.wall_ms.p50, m.wall_ms.p95
            );
        }
        let _ = writeln!(s, "  165Hz / 24fps budget:");
        for b in &prof.budgets {
            let _ = writeln!(
                s,
                "    {:<8} analysis={:.2}ms  per_source={:.2}ms  per_refresh={:.2}ms  refreshes={}  [{}]",
                b.mode, b.analysis_ms, b.per_source_ms, b.per_refresh_ms, b.est_refreshes, b.status
            );
        }
        let _ = writeln!(s, "  Quality signatures:");
        for q in &prof.quality {
            let _ = writeln!(
                s,
                "    {:<10} verdict={:<6} global=[{:.2}, {:.2}] consistent={:.3} camera={:.3} warp={:#018x}",
                q.scene,
                q.verdict,
                q.global[0],
                q.global[1],
                q.consistent,
                q.camera,
                q.warp_checksum
            );
        }
    }
    s
}

fn json_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

pub fn to_json(report: &BenchReport) -> String {
    let mut s = String::with_capacity(32 * 1024);
    let _ = writeln!(s, "{{");
    let _ = writeln!(s, "  \"version\": {},", report.version);
    let _ = writeln!(s, "  \"gpu_name\": {},", json_escape(&report.gpu_name));
    let _ = writeln!(s, "  \"driver_version\": {},", report.driver_version);
    let _ = writeln!(s, "  \"has_optical_flow\": {},", report.has_optical_flow);
    let _ = writeln!(s, "  \"estimator\": {},", json_escape(&report.estimator));
    let _ = writeln!(s, "  \"validation_layer\": {},", report.validation_layer);
    let _ = writeln!(s, "  \"quick\": {},", report.quick);
    let _ = writeln!(s, "  \"profiles\": [");
    for (pi, prof) in report.profiles.iter().enumerate() {
        let _ = writeln!(s, "    {{");
        let _ = writeln!(s, "      \"profile\": {},", json_escape(&prof.profile));
        let _ = writeln!(s, "      \"src_w\": {},", prof.src_w);
        let _ = writeln!(s, "      \"src_h\": {},", prof.src_h);
        let _ = writeln!(s, "      \"canvas_w\": {},", prof.canvas_w);
        let _ = writeln!(s, "      \"canvas_h\": {},", prof.canvas_h);
        let _ = writeln!(s, "      \"ten_bit\": {},", prof.ten_bit);
        let _ = writeln!(s, "      \"passes\": {{");
        let pass_len = prof.passes.len();
        for (i, (name, m)) in prof.passes.iter().enumerate() {
            let comma = if i + 1 < pass_len { "," } else { "" };
            let _ = write!(
                s,
                "        {}: {{\"gpu_p50\": {:.4}, \"gpu_p95\": {:.4}, \"gpu_max\": {:.4}, \"wall_p50\": {:.4}, \"wall_p95\": {:.4}, \"wall_max\": {:.4}",
                json_escape(name),
                m.gpu_ms.p50,
                m.gpu_ms.p95,
                m.gpu_ms.max,
                m.wall_ms.p50,
                m.wall_ms.p95,
                m.wall_ms.max
            );
            if let Some(cg) = m.cold_gpu_ms {
                let _ = write!(s, ", \"cold_gpu_ms\": {cg:.4}");
            }
            if let Some(cw) = m.cold_wall_ms {
                let _ = write!(s, ", \"cold_wall_ms\": {cw:.4}");
            }
            let _ = writeln!(s, "}}{comma}");
        }
        let _ = writeln!(s, "      }},");
        let _ = writeln!(s, "      \"budgets\": [");
        for (bi, b) in prof.budgets.iter().enumerate() {
            let comma = if bi + 1 < prof.budgets.len() { "," } else { "" };
            let _ = writeln!(
                s,
                "        {{\"mode\": {}, \"analysis_ms\": {:.4}, \"per_source_ms\": {:.4}, \"per_refresh_ms\": {:.4}, \"est_refreshes\": {}, \"status\": {}}}{comma}",
                json_escape(&b.mode),
                b.analysis_ms,
                b.per_source_ms,
                b.per_refresh_ms,
                b.est_refreshes,
                json_escape(&b.status)
            );
        }
        let _ = writeln!(s, "      ],");
        let _ = writeln!(s, "      \"quality\": [");
        for (qi, q) in prof.quality.iter().enumerate() {
            let comma = if qi + 1 < prof.quality.len() { "," } else { "" };
            let _ = writeln!(s, "        {{");
            let _ = writeln!(s, "          \"scene\": {},", json_escape(&q.scene));
            let _ = writeln!(
                s,
                "          \"global\": [{:.4}, {:.4}],",
                q.global[0], q.global[1]
            );
            let _ = writeln!(s, "          \"verdict\": {},", json_escape(&q.verdict));
            let _ = writeln!(s, "          \"consistent\": {:.6},", q.consistent);
            let _ = writeln!(s, "          \"camera\": {:.6},", q.camera);
            let _ = writeln!(s, "          \"warp_checksum\": {},", q.warp_checksum);
            let _ = write!(s, "          \"flow_samples\": [");
            for (fi, v) in q.flow_samples.iter().enumerate() {
                if fi > 0 {
                    s.push(',');
                }
                let _ = write!(s, "[{},{}]", v[0], v[1]);
            }
            let _ = writeln!(s, "],");
            let _ = writeln!(s, "          \"blend_checksum\": {},", q.blend_checksum);
            let _ = write!(s, "          \"blend_samples\": [");
            for (si, v) in q.blend_samples.iter().enumerate() {
                if si > 0 {
                    s.push(',');
                }
                let _ = write!(s, "{v}");
            }
            let _ = writeln!(s, "],");
            let _ = writeln!(s, "          \"synth_checksum\": {},", q.synth_checksum);
            let _ = write!(s, "          \"synth_samples\": [");
            for (si, v) in q.synth_samples.iter().enumerate() {
                if si > 0 {
                    s.push(',');
                }
                let _ = write!(s, "{v}");
            }
            let _ = writeln!(s, "],");
            let _ = writeln!(
                s,
                "          \"canvas_cam_checksum\": {},",
                q.canvas_cam_checksum
            );
            let _ = write!(s, "          \"canvas_cam_samples\": [");
            for (si, v) in q.canvas_cam_samples.iter().enumerate() {
                if si > 0 {
                    s.push(',');
                }
                let _ = write!(s, "{v}");
            }
            let _ = writeln!(s, "],");
            let _ = writeln!(
                s,
                "          \"canvas_all_checksum\": {},",
                q.canvas_all_checksum
            );
            let _ = write!(s, "          \"canvas_all_samples\": [");
            for (si, v) in q.canvas_all_samples.iter().enumerate() {
                if si > 0 {
                    s.push(',');
                }
                let _ = write!(s, "{v}");
            }
            let _ = writeln!(s, "]");
            let _ = writeln!(s, "        }}{comma}");
        }
        let _ = writeln!(s, "      ]");
        let pcomma = if pi + 1 < report.profiles.len() {
            ","
        } else {
            ""
        };
        let _ = writeln!(s, "    }}{pcomma}");
    }
    let _ = writeln!(s, "  ]");
    let _ = writeln!(s, "}}");
    s
}

#[derive(Clone, Debug, PartialEq)]
enum JsonVal {
    Null,
    Bool(bool),
    Num(f64),
    Str(String),
    Arr(Vec<JsonVal>),
    Obj(BTreeMap<String, JsonVal>),
}

impl JsonVal {
    fn as_obj(&self) -> Result<&BTreeMap<String, JsonVal>> {
        match self {
            Self::Obj(o) => Ok(o),
            _ => Err(Error::Invalid("expected JSON object".into())),
        }
    }
    fn as_arr(&self) -> Result<&[JsonVal]> {
        match self {
            Self::Arr(a) => Ok(a),
            _ => Err(Error::Invalid("expected JSON array".into())),
        }
    }
    fn as_str(&self) -> Result<&str> {
        match self {
            Self::Str(s) => Ok(s),
            _ => Err(Error::Invalid("expected JSON string".into())),
        }
    }
    fn as_f64(&self) -> Result<f64> {
        match self {
            Self::Num(n) => Ok(*n),
            _ => Err(Error::Invalid("expected JSON number".into())),
        }
    }
    fn as_u64(&self) -> Result<u64> {
        Ok(self.as_f64()?.round() as u64)
    }
    fn as_bool(&self) -> Result<bool> {
        match self {
            Self::Bool(b) => Ok(*b),
            _ => Err(Error::Invalid("expected JSON bool".into())),
        }
    }
    fn field(&self, k: &str) -> Result<&JsonVal> {
        self.as_obj()?
            .get(k)
            .ok_or_else(|| Error::Invalid(format!("missing JSON field {k}")))
    }
}

struct JsonParser<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> JsonParser<'a> {
    fn skip_ws(&mut self) {
        while self.pos < self.bytes.len() && self.bytes[self.pos].is_ascii_whitespace() {
            self.pos += 1;
        }
    }
    fn parse(&mut self) -> Result<JsonVal> {
        self.skip_ws();
        if self.pos >= self.bytes.len() {
            return Err(Error::Invalid("unexpected EOF in JSON".into()));
        }
        match self.bytes[self.pos] {
            b'{' => self.parse_obj(),
            b'[' => self.parse_arr(),
            b'"' => Ok(JsonVal::Str(self.parse_str()?)),
            b't' | b'f' => self.parse_bool(),
            b'n' => {
                if self.bytes[self.pos..].starts_with(b"null") {
                    self.pos += 4;
                    Ok(JsonVal::Null)
                } else {
                    Err(Error::Invalid("invalid JSON literal".into()))
                }
            }
            b'-' | b'0'..=b'9' => self.parse_num(),
            c => Err(Error::Invalid(format!("unexpected JSON byte {c}"))),
        }
    }
    fn parse_bool(&mut self) -> Result<JsonVal> {
        if self.bytes[self.pos..].starts_with(b"true") {
            self.pos += 4;
            Ok(JsonVal::Bool(true))
        } else if self.bytes[self.pos..].starts_with(b"false") {
            self.pos += 5;
            Ok(JsonVal::Bool(false))
        } else {
            Err(Error::Invalid("invalid JSON bool".into()))
        }
    }
    fn parse_str(&mut self) -> Result<String> {
        self.pos += 1; // skip '"'
        let mut out = String::new();
        while self.pos < self.bytes.len() {
            let b = self.bytes[self.pos];
            self.pos += 1;
            if b == b'"' {
                return Ok(out);
            }
            if b == b'\\' {
                if self.pos >= self.bytes.len() {
                    return Err(Error::Invalid("unterminated escape".into()));
                }
                let esc = self.bytes[self.pos];
                self.pos += 1;
                match esc {
                    b'"' => out.push('"'),
                    b'\\' => out.push('\\'),
                    b'/' => out.push('/'),
                    b'n' => out.push('\n'),
                    b'r' => out.push('\r'),
                    b't' => out.push('\t'),
                    _ => out.push(esc as char),
                }
            } else {
                out.push(b as char);
            }
        }
        Err(Error::Invalid("unterminated JSON string".into()))
    }
    fn parse_num(&mut self) -> Result<JsonVal> {
        let start = self.pos;
        while self.pos < self.bytes.len() {
            let b = self.bytes[self.pos];
            if matches!(b, b'-' | b'+' | b'.' | b'e' | b'E' | b'0'..=b'9') {
                self.pos += 1;
            } else {
                break;
            }
        }
        let s = std::str::from_utf8(&self.bytes[start..self.pos])
            .map_err(|_| Error::Invalid("invalid UTF-8 in number".into()))?;
        let v: f64 = s
            .parse()
            .map_err(|_| Error::Invalid(format!("invalid JSON number: {s}")))?;
        Ok(JsonVal::Num(v))
    }
    fn parse_arr(&mut self) -> Result<JsonVal> {
        self.pos += 1;
        let mut out = Vec::new();
        loop {
            self.skip_ws();
            if self.pos >= self.bytes.len() {
                return Err(Error::Invalid("unterminated JSON array".into()));
            }
            if self.bytes[self.pos] == b']' {
                self.pos += 1;
                return Ok(JsonVal::Arr(out));
            }
            out.push(self.parse()?);
            self.skip_ws();
            if self.pos < self.bytes.len() && self.bytes[self.pos] == b',' {
                self.pos += 1;
            }
        }
    }
    fn parse_obj(&mut self) -> Result<JsonVal> {
        self.pos += 1;
        let mut map = BTreeMap::new();
        loop {
            self.skip_ws();
            if self.pos >= self.bytes.len() {
                return Err(Error::Invalid("unterminated JSON object".into()));
            }
            if self.bytes[self.pos] == b'}' {
                self.pos += 1;
                return Ok(JsonVal::Obj(map));
            }
            let key = self.parse_str()?;
            self.skip_ws();
            if self.pos >= self.bytes.len() || self.bytes[self.pos] != b':' {
                return Err(Error::Invalid("expected ':' in JSON object".into()));
            }
            self.pos += 1;
            let val = self.parse()?;
            map.insert(key, val);
            self.skip_ws();
            if self.pos < self.bytes.len() && self.bytes[self.pos] == b',' {
                self.pos += 1;
            }
        }
    }
}

pub fn from_json(text: &str) -> Result<BenchReport> {
    let mut p = JsonParser {
        bytes: text.as_bytes(),
        pos: 0,
    };
    let root = p.parse()?;
    let mut profiles = Vec::new();
    for pj in root.field("profiles")?.as_arr()? {
        let mut passes = BTreeMap::new();
        for (name, pv) in pj.field("passes")?.as_obj()? {
            passes.insert(
                name.clone(),
                PassMetric {
                    gpu_ms: StatSummary {
                        p50: pv.field("gpu_p50")?.as_f64()?,
                        p95: pv.field("gpu_p95")?.as_f64()?,
                        max: pv.field("gpu_max")?.as_f64()?,
                    },
                    wall_ms: StatSummary {
                        p50: pv.field("wall_p50")?.as_f64()?,
                        p95: pv.field("wall_p95")?.as_f64()?,
                        max: pv.field("wall_max")?.as_f64()?,
                    },
                    cold_gpu_ms: pv.field("cold_gpu_ms").ok().and_then(|v| v.as_f64().ok()),
                    cold_wall_ms: pv.field("cold_wall_ms").ok().and_then(|v| v.as_f64().ok()),
                },
            );
        }
        let mut budgets = Vec::new();
        for bj in pj.field("budgets")?.as_arr()? {
            budgets.push(ModeBudget {
                mode: bj.field("mode")?.as_str()?.to_owned(),
                analysis_ms: bj.field("analysis_ms")?.as_f64()?,
                per_source_ms: bj.field("per_source_ms")?.as_f64()?,
                per_refresh_ms: bj.field("per_refresh_ms")?.as_f64()?,
                est_refreshes: bj.field("est_refreshes")?.as_u64()? as u32,
                status: bj.field("status")?.as_str()?.to_owned(),
            });
        }
        let u16_vec = |val: &JsonVal| -> Result<Vec<u16>> {
            val.as_arr()?
                .iter()
                .map(|x| Ok(x.as_u64()? as u16))
                .collect()
        };
        let mut quality = Vec::new();
        for qj in pj.field("quality")?.as_arr()? {
            let g = qj.field("global")?.as_arr()?;
            let mut flow_samples = Vec::new();
            for fv in qj.field("flow_samples")?.as_arr()? {
                let pair = fv.as_arr()?;
                flow_samples.push([pair[0].as_f64()? as i16, pair[1].as_f64()? as i16]);
            }
            quality.push(SceneQuality {
                scene: qj.field("scene")?.as_str()?.to_owned(),
                global: [g[0].as_f64()? as f32, g[1].as_f64()? as f32],
                verdict: qj.field("verdict")?.as_str()?.to_owned(),
                consistent: qj.field("consistent")?.as_f64()? as f32,
                camera: qj.field("camera")?.as_f64()? as f32,
                warp_checksum: qj.field("warp_checksum")?.as_u64()?,
                flow_samples,
                blend_checksum: qj.field("blend_checksum")?.as_u64()?,
                blend_samples: u16_vec(qj.field("blend_samples")?)?,
                synth_checksum: qj.field("synth_checksum")?.as_u64()?,
                synth_samples: u16_vec(qj.field("synth_samples")?)?,
                canvas_cam_checksum: qj.field("canvas_cam_checksum")?.as_u64()?,
                canvas_cam_samples: u16_vec(qj.field("canvas_cam_samples")?)?,
                canvas_all_checksum: qj.field("canvas_all_checksum")?.as_u64()?,
                canvas_all_samples: u16_vec(qj.field("canvas_all_samples")?)?,
            });
        }
        profiles.push(ProfileReport {
            profile: pj.field("profile")?.as_str()?.to_owned(),
            src_w: pj.field("src_w")?.as_u64()? as u32,
            src_h: pj.field("src_h")?.as_u64()? as u32,
            canvas_w: pj.field("canvas_w")?.as_u64()? as u32,
            canvas_h: pj.field("canvas_h")?.as_u64()? as u32,
            ten_bit: pj.field("ten_bit")?.as_bool()?,
            passes,
            budgets,
            quality,
        });
    }
    Ok(BenchReport {
        version: root.field("version")?.as_u64()? as u32,
        gpu_name: root.field("gpu_name")?.as_str()?.to_owned(),
        driver_version: root.field("driver_version")?.as_u64()? as u32,
        has_optical_flow: root.field("has_optical_flow")?.as_bool()?,
        estimator: root.field("estimator")?.as_str()?.to_owned(),
        validation_layer: root.field("validation_layer")?.as_bool()?,
        quick: root.field("quick")?.as_bool()?,
        profiles,
    })
}

fn psnr_and_max_diff(a: &[u16], b: &[u16], peak: f64) -> (f64, f64) {
    if a.is_empty() || a.len() != b.len() {
        return (0.0, 0.0);
    }
    let mut sse = 0.0f64;
    let mut max_d = 0.0f64;
    for (&x, &y) in a.iter().zip(b) {
        let d = (f64::from(x) - f64::from(y)).abs();
        sse += d * d;
        max_d = max_d.max(d);
    }
    let mse = sse / a.len() as f64;
    let psnr = if mse <= 1e-12 {
        99.9
    } else {
        10.0 * ((peak * peak) / mse).log10()
    };
    let scale_255 = 255.0 / peak;
    (psnr, max_d * scale_255)
}

fn mean_epe_px(a: &[[i16; 2]], b: &[[i16; 2]]) -> f64 {
    if a.is_empty() || a.len() != b.len() {
        return 0.0;
    }
    let sum: f64 = a
        .iter()
        .zip(b)
        .map(|(u, v)| {
            let dx = f64::from(u[0] - v[0]) / 32.0;
            let dy = f64::from(u[1] - v[1]) / 32.0;
            dx.hypot(dy)
        })
        .sum();
    sum / a.len() as f64
}

pub fn compare_reports(before: &BenchReport, after: &BenchReport) -> CompareResult {
    let mut s = String::new();
    let mut passed = true;
    let _ = writeln!(
        s,
        "Comparison: {} ({}) -> {} ({})",
        before.gpu_name, before.estimator, after.gpu_name, after.estimator
    );
    if before.estimator != after.estimator {
        let _ = writeln!(
            s,
            "WARN: estimator mismatch ({} vs {})",
            before.estimator, after.estimator
        );
    }
    if before.validation_layer != after.validation_layer {
        let _ = writeln!(
            s,
            "WARN: validation_layer mismatch ({} vs {})",
            before.validation_layer, after.validation_layer
        );
    }

    for ap in &after.profiles {
        let Some(bp) = before.profiles.iter().find(|p| p.profile == ap.profile) else {
            continue;
        };
        let _ = writeln!(s, "\n=== {} ===", ap.profile);
        let _ = writeln!(
            s,
            "{:<22} {:>10} {:>10} {:>9} {:>9}",
            "pass", "before", "after", "delta", "speedup"
        );
        for (name, am) in &ap.passes {
            let Some(bm) = bp.passes.get(name) else {
                continue;
            };
            let b_val = if bm.gpu_ms.p50 > 0.0 {
                bm.gpu_ms.p50
            } else {
                bm.wall_ms.p50
            };
            let a_val = if am.gpu_ms.p50 > 0.0 {
                am.gpu_ms.p50
            } else {
                am.wall_ms.p50
            };
            let speedup = if a_val > 0.0001 { b_val / a_val } else { 0.0 };
            let _ = writeln!(
                s,
                "{:<22} {:>9.3}ms {:>9.3}ms {:>+8.3}ms {:>8.2}x",
                name,
                b_val,
                a_val,
                a_val - b_val,
                speedup
            );
        }
        let _ = writeln!(s, "  Budgets (60Hz / 24fps):");
        for ab in &ap.budgets {
            if let Some(bb) = bp.budgets.iter().find(|b| b.mode == ab.mode) {
                let sp = if ab.per_source_ms > 0.0001 {
                    bb.per_source_ms / ab.per_source_ms
                } else {
                    0.0
                };
                let _ = writeln!(
                    s,
                    "    {:<8} per_source {:.2}ms -> {:.2}ms ({:.2}x) | per_refresh {:.2}ms -> {:.2}ms [{} -> {}]",
                    ab.mode,
                    bb.per_source_ms,
                    ab.per_source_ms,
                    sp,
                    bb.per_refresh_ms,
                    ab.per_refresh_ms,
                    bb.status,
                    ab.status
                );
            }
        }
        let _ = writeln!(s, "  Quality Gate:");
        let peak_luma = if ap.ten_bit { 1023.0 } else { 255.0 };
        for aq in &ap.quality {
            let Some(bq) = bp.quality.iter().find(|q| q.scene == aq.scene) else {
                continue;
            };
            let cam_err = (aq.global[0] - bq.global[0]).hypot(aq.global[1] - bq.global[1]);
            let verdict_ok = aq.verdict == bq.verdict;
            let warp_exact = aq.warp_checksum == bq.warp_checksum;
            let epe = mean_epe_px(&bq.flow_samples, &aq.flow_samples);
            if !verdict_ok || cam_err > 0.25 {
                passed = false;
            }
            let _ = write!(
                s,
                "    {:<10} verdict={}(ok={}) cam_err={:.3}px warp_exact={} epe={:.3}px",
                aq.scene, aq.verdict, verdict_ok, cam_err, warp_exact, epe
            );
            if !bq.blend_samples.is_empty() && !aq.blend_samples.is_empty() {
                let (psnr, max_d) =
                    psnr_and_max_diff(&bq.blend_samples, &aq.blend_samples, peak_luma);
                if psnr < 52.0 || max_d > 1.5 {
                    passed = false;
                }
                let _ = write!(s, " blend_psnr={psnr:.1}dB(max={max_d:.2})");
            }
            if !bq.synth_samples.is_empty() && !aq.synth_samples.is_empty() {
                let (psnr, max_d) =
                    psnr_and_max_diff(&bq.synth_samples, &aq.synth_samples, peak_luma);
                if psnr < 52.0 || max_d > 1.5 {
                    passed = false;
                }
                let _ = write!(s, " synth_psnr={psnr:.1}dB(max={max_d:.2})");
            }
            if !bq.canvas_cam_samples.is_empty() && !aq.canvas_cam_samples.is_empty() {
                let (psnr, max_d) =
                    psnr_and_max_diff(&bq.canvas_cam_samples, &aq.canvas_cam_samples, 1023.0);
                if psnr < 52.0 || max_d > 1.5 {
                    passed = false;
                }
                let _ = write!(s, " canvas_cam_psnr={psnr:.1}dB(max={max_d:.2})");
            }
            if !bq.canvas_all_samples.is_empty() && !aq.canvas_all_samples.is_empty() {
                let (psnr, max_d) =
                    psnr_and_max_diff(&bq.canvas_all_samples, &aq.canvas_all_samples, 1023.0);
                if psnr < 52.0 || max_d > 1.5 {
                    passed = false;
                }
                let _ = write!(s, " canvas_all_psnr={psnr:.1}dB(max={max_d:.2})");
            }
            let _ = writeln!(s);
        }
    }
    let _ = writeln!(
        s,
        "\nQUALITY GATE: {}",
        if passed { "PASS" } else { "FAIL" }
    );
    CompareResult { passed, summary: s }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn synthetic_frames_are_deterministic_and_properly_sized() {
        let f1 = generate_synthetic_frame(320, 180, false, SceneKind::PanSlow, 0);
        let f2 = generate_synthetic_frame(320, 180, false, SceneKind::PanSlow, 0);
        assert_eq!(f1.planes[0].data, f2.planes[0].data);
        assert_eq!(f1.planes[1].data, f2.planes[1].data);

        let f10 = generate_synthetic_frame(320, 180, true, SceneKind::PanFast, 1);
        assert!(matches!(f10.format, PixelFormat::P010));
        assert_eq!(f10.planes[0].data.len(), 320 * 180 * 2);
    }

    #[test]
    fn json_roundtrip_and_compare_preserve_all_fields() {
        let mut passes = BTreeMap::new();
        passes.insert(
            "analysis_total".to_owned(),
            PassMetric {
                gpu_ms: StatSummary {
                    p50: 20.0,
                    p95: 22.0,
                    max: 24.0,
                },
                wall_ms: StatSummary {
                    p50: 21.0,
                    p95: 23.0,
                    max: 25.0,
                },
                cold_gpu_ms: Some(45.0),
                cold_wall_ms: None,
            },
        );
        let rep = BenchReport {
            version: 1,
            gpu_name: "RTX \"Test\"".to_owned(),
            driver_version: 12345,
            has_optical_flow: false,
            estimator: "native".to_owned(),
            validation_layer: false,
            quick: true,
            profiles: vec![ProfileReport {
                profile: "1080p_nv12".to_owned(),
                src_w: 1920,
                src_h: 1080,
                canvas_w: 1920,
                canvas_h: 1080,
                ten_bit: false,
                passes,
                budgets: vec![ModeBudget {
                    mode: "camera".to_owned(),
                    analysis_ms: 20.0,
                    per_source_ms: 25.0,
                    per_refresh_ms: 1.5,
                    est_refreshes: 2,
                    status: "FITS".to_owned(),
                }],
                quality: vec![SceneQuality {
                    scene: "pan_slow".to_owned(),
                    global: [3.5, -1.5],
                    verdict: "Motion".to_owned(),
                    consistent: 0.95,
                    camera: 0.91,
                    warp_checksum: 998877665544,
                    flow_samples: vec![[112, -48], [112, -48]],
                    blend_checksum: 1234,
                    blend_samples: vec![100, 120, 140],
                    synth_checksum: 5678,
                    synth_samples: vec![100, 120, 140],
                    canvas_cam_checksum: 9012,
                    canvas_cam_samples: vec![500, 600],
                    canvas_all_checksum: 3456,
                    canvas_all_samples: vec![500, 600],
                }],
            }],
        };
        let json = to_json(&rep);
        let parsed = from_json(&json).unwrap();
        assert_eq!(parsed.gpu_name, rep.gpu_name);
        assert_eq!(parsed.profiles.len(), 1);
        assert_eq!(
            parsed.profiles[0].quality[0].warp_checksum,
            rep.profiles[0].quality[0].warp_checksum
        );
        let cmp = compare_reports(&rep, &parsed);
        assert!(cmp.passed, "{}", cmp.summary);

        // A verdict mismatch or huge PSNR drop fails the quality gate.
        let mut bad = parsed;
        bad.profiles[0].quality[0].verdict = "Cut".to_owned();
        let cmp_bad = compare_reports(&rep, &bad);
        assert!(!cmp_bad.passed);
    }
}
