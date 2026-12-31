//! Experimental float graph; the compatibility renderer remains the default.
use super::*;
use rpv::{
    image_quality::{self, Cache, Key},
    neural::{self, Content, Net, NetOff, NeuralKey},
    neural_slices::{self, Kept, Scheduler, Shown},
    playback::Frame,
};
use rpv_image_vk::{
    Result as ImageResult,
    graph::{Plan, Settings},
    production::{DeviceOwner, Input, Pipeline, PreparedShaders, SourceViews},
};
use std::{cell::RefCell, rc::Rc, sync::Arc};
pub(super) struct Owner {
    pub(super) ctx: Arc<rpv_vkvideo::DeviceContext>,
    pub(super) fma: bool,
    pub(super) int8: bool,
    pub(super) coop: bool,
    pub(super) coop_k_tile: u32,
    pub(super) coop_subgroup: bool,
    pub(super) storage16: bool,
    pub(super) has_memory_budget: bool,
}
// The adopted context owns the same enabled synchronization2 device and queues
// as Gpu; Quality is destroyed only after the presentation fences/device idle.
unsafe impl DeviceOwner for Owner {
    fn device(&self) -> &ash::Device {
        &self.ctx.device
    }
    fn memory(&self) -> vk::PhysicalDeviceMemoryProperties {
        unsafe {
            self.ctx
                .instance
                .get_physical_device_memory_properties(self.ctx.pdev)
        }
    }
    fn format(&self, f: vk::Format) -> vk::FormatProperties {
        unsafe {
            self.ctx
                .instance
                .get_physical_device_format_properties(self.ctx.pdev, f)
        }
    }
    fn limits(&self) -> vk::PhysicalDeviceLimits {
        unsafe {
            self.ctx
                .instance
                .get_physical_device_properties(self.ctx.pdev)
        }
        .limits
    }
    fn fma32_enabled(&self) -> bool {
        self.fma
    }
    fn int8_dot_enabled(&self) -> bool {
        self.int8
    }
    fn coop_matrix_int8_16x16x32(&self) -> bool {
        self.coop_k_tile == 32
    }
    fn coop_matrix_k_tile(&self) -> u32 {
        if self.coop { self.coop_k_tile } else { 0 }
    }
    fn coop_matrix_needs_subgroup_size_control(&self) -> bool {
        self.coop_subgroup
    }
    fn coop_matrix_fp16(&self) -> bool {
        self.ctx.coop_matrix_fp16()
    }
    fn storage16_enabled(&self) -> bool {
        self.storage16
    }
    fn pipeline_creation_cache_control(&self) -> bool {
        self.ctx.pipeline_creation_cache_control
    }
    fn available_vram_bytes(&self) -> Option<u64> {
        super::output::query_vram(&self.ctx.instance, self.ctx.pdev, self.has_memory_budget).0
    }
    fn check(&self) -> ImageResult<()> {
        Ok(())
    }
    fn submit_lock(&self) -> Option<&std::sync::Mutex<()>> {
        let q = unsafe { self.ctx.device.get_device_queue(self.ctx.compute_family, 0) };
        Some(self.ctx.queue_lock(q))
    }
    fn pipeline_cache(&self) -> Option<&std::sync::RwLock<vk::PipelineCache>> {
        self.ctx.pipeline_cache.as_deref()
    }
    fn pipeline_cache_seeded(&self) -> bool {
        self.ctx
            .pipeline_cache_seeded
            .load(std::sync::atomic::Ordering::Relaxed)
    }
    fn mark_pipeline_cache_seeded(&self) {
        self.ctx
            .pipeline_cache_seeded
            .store(true, std::sync::atomic::Ordering::Relaxed);
    }
    fn transfer_queue(&self) -> Option<(vk::Queue, u32)> {
        let q = unsafe { self.ctx.device.get_device_queue(self.ctx.compute_family, 0) };
        Some((q, self.ctx.compute_family))
    }
}

pub(super) use super::neural_jobs::*;
pub(super) struct SavedCanvas {
    device: ash::Device,
    pub(super) image: vk::Image,
    pub(super) view: vk::ImageView,
    memory: vk::DeviceMemory,
    extent: [u32; 2],
    format: vk::Format,
    initialized: bool,
}
impl Drop for SavedCanvas {
    fn drop(&mut self) {
        unsafe {
            self.device.destroy_image_view(self.view, None);
            self.device.destroy_image(self.image, None);
            self.device.free_memory(self.memory, None);
        }
    }
}
/// Says once when the camera lock asks to move the picture on an axis the scaler does not
/// resample (shown at its own size there): that axis stays as drawn.
fn lock_moved(shift: [f32; 2], moved: bool) {
    static SAID: std::sync::Once = std::sync::Once::new();
    if shift != [0.0; 2] {
        rpv::motion_path::set_scaler_moves(moved);
    }
    if !moved {
        SAID.call_once(|| eprintln!("rpv: camera lock: an axis at its own size stays as drawn"));
    }
}
#[derive(Default)]
pub(super) struct SavedSlot {
    pub(super) canvas: Option<SavedCanvas>,
    pub(super) key: Option<Key>,
    kept: Kept,
    grain_opt: bool,
}
impl SavedSlot {
    pub(super) fn invalidate(&mut self) {
        self.key = None;
        self.grain_opt = false;
    }
    pub(super) fn kept(&self) -> Option<Kept> {
        self.key.as_ref().map(|_| self.kept)
    }
    /// Restored with the same choices, whatever the picture.
    fn matches(&self, candidate: &Key, grain_opt: bool) -> bool {
        self.key.as_ref().is_some_and(|saved| {
            saved.grain_model == candidate.grain_model
                && saved.grain_floor == candidate.grain_floor
                && saved.upscaled_master == candidate.upscaled_master
        }) && self.matches_but_scans(candidate, grain_opt)
    }
    /// Restored with the same choices, whatever the background scans told of the file.
    fn matches_but_scans(&self, candidate: &Key, grain_opt: bool) -> bool {
        let Some(saved) = &self.key else {
            return false;
        };
        self.grain_opt == grain_opt
            && saved.settings == candidate.settings
            && saved.metadata == candidate.metadata
            && saved.edge_upscale == candidate.edge_upscale
            && saved.shift == candidate.shift
    }
}
/// A picture the command buffer of this refresh restores into `slot`.
pub(super) struct Restore {
    pub(super) slot: usize,
    pub(super) key: Key,
    /// The decoded picture behind `key.picture`.
    pub(super) raw: u64,
    pub(super) adopt: Option<u64>,
    pub(super) wait: Option<rpv_vkvideo::GpuFrame>,
}
fn baseline_settings(s: &Settings, restored_fp16: bool) -> Settings {
    Settings {
        deband: rpv_image::noise::Deband {
            enabled: false,
            ..Default::default()
        },
        deblock: false,
        clean: false,
        dering: false,
        denoise: false,
        guard: false,
        edge: false,
        neural: false,
        chroma_guided: false,
        soft_gamut: s.soft_gamut,
        linear_fp16: restored_fp16,
        ..s.clone()
    }
}

pub(super) struct AbBaseline {
    pipeline: Pipeline,
    upload_capacity: u64,
    picture_id: Option<u64>,
    overlay_token: Option<u64>,
}

pub(super) struct Quality {
    in_flight_gpu: [Vec<rpv_vkvideo::GpuFrame>; FRAMES_IN_FLIGHT],
    pub(super) saved: [SavedSlot; 3],
    saved_tick: u64,
    pub(super) saved_disabled: bool,
    pub(super) saved_overlay: Option<u64>,
    pub(super) encoded_id: Option<u64>,
    /// The last draw took its picture from a kept clean canvas.
    clean_kept: bool,
    /// Clean copies of the picture on screen when it is drawn from no kept canvas: the restored
    /// one in `saved[0]` and, beside the A/B curtain, the file's own in `saved[1]`.
    pub(super) clean_copies: usize,
    pub(super) last_synth_id: Option<u64>,
    ab_baseline: Option<AbBaseline>,
    pub(super) ab_linear_ready: bool,
    pub(super) ab_encoded: Option<(u64, u32)>,
    ab_overlay_token: Option<u64>,
    pub(super) pipeline: Pipeline,
    /// Present with a network: what to record per refresh and what a shown frame gets.
    pub(super) slicer: Option<Scheduler>,
    /// The plan the slicer cuts: only that plan's new cut reaches it.
    pub(super) sliced: Option<Rc<RefCell<rpv_nn::Plan>>>,
    /// The next frame's GPU planes, kept until the first slice that reads them has completed.
    pub(super) lease: Option<Frame>,
    pub(super) lease_armed: bool,
    /// The picture of the last run begun with interpolation on, and the decoded one behind it.
    pub(super) begun: Option<(rpv_vkvideo::GpuFrame, u64)>,
    pub(super) cache: Cache,
    retained: Option<rpv_vkvideo::GpuFrame>,
    pub(super) last_source_ns: Option<i64>,
    pub(super) dual_slot_frame: Option<usize>,
}
impl Quality {
    #[allow(clippy::too_many_arguments)]
    fn new(
        ctx: Arc<rpv_vkvideo::DeviceContext>,
        key: &Key,
        upload: u64,
        fma_enabled: bool,
        int8_enabled: bool,
        coop_enabled: bool,
        coop_k_tile: u32,
        coop_subgroup: bool,
        storage16: bool,
        has_memory_budget: bool,
        net: Option<(Net, SlicedPlan)>,
        prepared: Option<Arc<PreparedShaders>>,
    ) -> ImageResult<Self> {
        let mut pipeline = {
            rpv::crash_win32::set_startup_stage(rpv::crash_win32::Stage::FirstFrameQualityCompile);
            Pipeline::with_prepared_shaders(
                Arc::new(Owner {
                    ctx,
                    fma: fma_enabled,
                    int8: int8_enabled,
                    coop: coop_enabled,
                    coop_k_tile,
                    coop_subgroup,
                    storage16,
                    has_memory_budget,
                }),
                Plan::new(key.settings.clone(), upload)?,
                upload,
                prepared,
            )?
        };
        let (mut slicer, mut sliced) = (None, None);
        if let Some((kind, (net, cuts))) = net.filter(|_| key.settings.neural) {
            sliced = Some(net.clone());
            pipeline.attach_neural(Box::new(SharedPlan(net)))?;
            if kind == Net::Restore1xAnime {
                pipeline.preserve_anime_source_detail();
            }
            pipeline.enable_slicing()?;
            slicer = Some(Scheduler::new(cuts));
        }
        Ok(Self {
            in_flight_gpu: std::array::from_fn(|_| Vec::new()),
            saved: Default::default(),
            saved_tick: 0,
            saved_disabled: false,
            saved_overlay: None,
            encoded_id: None,
            clean_kept: false,
            clean_copies: 0,
            last_synth_id: None,
            ab_baseline: None,
            ab_linear_ready: false,
            ab_encoded: None,
            ab_overlay_token: None,
            pipeline,
            slicer,
            sliced,
            lease: None,
            lease_armed: false,
            begun: None,
            cache: Cache::default(),
            retained: None,
            last_source_ns: None,
            dual_slot_frame: None,
        })
    }
    pub(super) fn saved_ids_all(&self) -> [Option<u64>; 3] {
        [
            self.saved[0].kept().map(|k| k.raw),
            self.saved[1].kept().map(|k| k.raw),
            self.saved[2].kept().map(|k| k.raw),
        ]
    }
    pub(super) fn pick_saved_slot(&self, raw: u64, exclude: &[usize], allow_third: bool) -> usize {
        pick_saved_slot_for(
            [
                self.saved[0].kept(),
                self.saved[1].kept(),
                self.saved[2].kept(),
            ],
            raw,
            exclude,
            allow_third,
        )
    }
    /// The slot of the picture whose names are `raw` and `copy`, restored with the choices of `key`.
    /// When a scan of the file ends meanwhile, the network's picture stays: its output is gone, and
    /// drawing it again would take the network away.
    pub(super) fn find_saved(
        &self,
        key: &Key,
        raw: u64,
        copy: u64,
        grain_opt: bool,
    ) -> Option<usize> {
        let finished = neural_slices::finished(self.slicer.as_ref(), raw, copy);
        let serves = |s: &SavedSlot| {
            !self.saved_disabled && s.canvas.is_some() && s.kept.serves(raw, finished)
        };
        self.saved
            .iter()
            .position(|s| serves(s) && s.matches(key, grain_opt))
            .or_else(|| {
                self.saved.iter().position(|s| {
                    serves(s) && s.kept.network && !finished && s.matches_but_scans(key, grain_opt)
                })
            })
    }
    /// Forgets the pictures kept ahead of their turn: a seek, or a picture restored at its turn
    /// without them (they were skipped).
    fn drop_unshown(&mut self) {
        for s in &mut self.saved {
            if s.kept().is_some_and(|k| k.shown.is_none()) {
                s.invalidate();
            }
        }
    }
    /// The picture of `slot` is on screen at this refresh.
    fn show_saved(&mut self, slot: usize) {
        self.saved_tick += 1;
        self.saved[slot].kept.shown = Some(self.saved_tick);
    }
    /// `slot` holds `raw`, drawn as `key` by the command buffer just submitted.
    pub(super) fn keep(&mut self, slot: usize, key: &Key, raw: u64, grain_opt: bool) {
        let network = self.pipeline.sliced_holds(key.picture);
        let s = &mut self.saved[slot];
        if let Some(c) = &mut s.canvas {
            c.initialized = true;
        }
        s.key = Some(key.clone());
        s.grain_opt = grain_opt;
        s.kept = Kept {
            raw,
            shown: None,
            network,
        };
        // Its planes are free: it is drawn from the slot from now on.
        self.begun.take_if(|(_, begun)| *begun == raw);
    }
}
impl Gpu {
    pub(super) fn try_submit_restore_finalize(
        &mut self,
        cand: &Frame,
        cand_ns: Option<i64>,
        protect_ids: [u64; 2],
        allow_gentle_cleanup: bool,
    ) -> bool {
        if self.pending_2x.is_some()
            || self.quality_neural.pending_restore_finalize.is_some()
            || (self.lock_shift.is_some()
                && !self
                    .steady_next
                    .is_some_and(|(id, _)| id == cand.identity()))
        {
            return false;
        }
        let cpu = matches!(cand, Frame::Cpu(_));
        let Some(q) = self.quality.as_ref() else {
            return false;
        };
        if q.saved_disabled
            || q.clean_copies > 0
            || q.dual_slot_frame.is_some()
            || q.pipeline.shared_dual_slot(cpu)
        {
            return false;
        }
        if let Frame::Gpu(g) = cand {
            let done = unsafe { self.device.get_semaphore_counter_value(g.ready.0) }
                .is_ok_and(|v| v >= g.ready.1);
            if !done {
                return false;
            }
        }
        let raw = cand.identity();
        if let Some(s) = q.slicer.as_ref()
            && !s.finished(raw)
        {
            return false;
        }
        let Ok((base_key, _)) = self.inspect_quality_key(cand, 0, allow_gentle_cleanup) else {
            return false;
        };
        let (dst_slot, canvas) = {
            let q = self.quality.as_ref().unwrap();
            if base_key.requires_pipeline(q.pipeline.settings())
                || q.find_saved(&base_key, raw, raw, self.quality_options.grain)
                    .is_some()
            {
                return false;
            }
            let mut exclude = Vec::with_capacity(2);
            for pid in protect_ids {
                if let Some(idx) = q
                    .saved
                    .iter()
                    .position(|s| s.kept().is_some_and(|k| k.raw == pid))
                    && !exclude.contains(&idx)
                {
                    exclude.push(idx);
                }
            }
            (
                q.pick_saved_slot(raw, &exclude, true),
                base_key.settings.canvas,
            )
        };
        if !self.ensure_saved_slot(dst_slot, canvas) {
            return false;
        }
        let Ok((key, _, _)) =
            self.prepare_quality_key(cand, 0, allow_gentle_cleanup, cand_ns, false)
        else {
            return false;
        };
        if key.requires_pipeline(self.quality.as_ref().unwrap().pipeline.settings()) {
            return false;
        }
        // Leave `pipeline` on slot 2 after submitting: `set_slot` immediately flushes dirty params
        // to its target, and the next `draw_quality` waits `wait_slot_fence(f)` before calling it.
        self.quality.as_mut().unwrap().pipeline.set_slot(2);
        let Ok(r) = self.prepare_saved_restore(cand, raw, dst_slot, key, cand_ns, false) else {
            return false;
        };
        let submit_res: Res<()> = (|| unsafe {
            let (slot, cb, fence) = self.slice_begin()?;
            self.record_restore(cb, &r)?;
            let mut waits = Vec::new();
            if let Some(g) = &r.wait {
                waits.push(decode_wait(g));
            }
            self.slice_send(slot, cb, fence, &waits, SliceOwner::RestoreFinalize)?;
            Ok(())
        })();
        match submit_res {
            Ok(()) => {
                self.quality_neural.pending_restore_finalize = Some((r, cand_ns));
                true
            }
            Err(e) => {
                eprintln!("rpv: restore-finalize slice failed: {e}");
                false
            }
        }
    }

    pub fn set_grain_model(&mut self, model: Option<rpv_image::restore::grain::Model>) {
        if model.is_none() && self.quality_grain_model.is_some() {
            self.quality_grain_ramp = Default::default();
            self.quality_grain_level = Default::default();
        }
        self.quality_grain_model = model;
    }

    pub fn set_grain_floor(&mut self, floor: [f64; 8]) {
        self.quality_grain_floor = floor;
    }

    pub fn set_upscaled_master(&mut self, marked: bool) {
        self.quality_upscaled_master = marked;
    }

    pub fn set_content(&mut self, content: Content) {
        self.quality_content = content;
    }
    pub fn set_anime_shelf(&mut self, shelf: bool) {
        self.quality_anime_shelf = shelf;
    }

    /// Applies image-quality and restoration options in place without tearing down the Vulkan
    /// device, audio stream, or demuxer. Waits for work that uses the active graph before the
    /// next frame builds the passes needed for the new mode.
    pub fn apply_image_options(
        &mut self,
        requested: bool,
        opts: rpv::image_quality::Options,
    ) -> Res<()> {
        let started = std::time::Instant::now();
        let new_off = rpv::stats::quality_off(
            requested,
            self.decode_context.is_some(),
            self.quality_float_ok,
        );
        let new_enabled = new_off.is_none();
        let was_enabled = self.quality_enabled;
        let old_neural = self.quality_options.neural;
        let old_edge = self.quality_options.edge_upscale;

        if was_enabled && new_enabled && !self.paired_engaged() {
            // Presentation and slice slots retain the restoration graphs; the decode and
            // motion queues and plan workers own separate resources.
            self.wait_all_fences()?;
            self.wait_slices_with(true)?;
        } else {
            self.wait_slices();
            self.wait_idle()?;
        }

        if was_enabled && !new_enabled {
            self.restore_hdr()?;
            self.camera_rife_reset();
        }
        if !new_enabled {
            self.quality_neural.cancel_quality_shader_job();
        }
        if was_enabled != new_enabled {
            self.hdr_support_cache.invalidate();
        }

        // Preserve active HDR target when staying on the float path; `restore_hdr()` already
        // reset `surface_state.config.target` to SDR when turning quality off.
        let target = self.surface_state.config.target;
        self.quality_requested = requested;
        self.quality_enabled = new_enabled;
        self.quality_rotated = false;
        self.quality_progressive_active = false;
        self.quality_neural.quality_shader_failed = None;
        self.quality_off = new_off;
        self.quality_options = rpv::image_quality::Options {
            target,
            aspect: self.aspect_override,
            ..opts
        };

        // Preserve the live graph when staying on the float path; runtime preset switches keep
        // rendering on the current graph while the new shaders compile on the background worker.
        let keep_quality =
            was_enabled && new_enabled && !self.paired_engaged() && self.quality.is_some();
        if let Some(q) = self.quality.as_mut().filter(|_| keep_quality) {
            q.cache.invalidate();
            for slot in &mut q.saved {
                slot.invalidate();
            }
            q.saved_overlay = None;
            q.encoded_id = None;
            q.last_synth_id = None;
            self.pending_2x.take();
        } else {
            if let Some(s) = self.quality.as_ref().and_then(|q| q.slicer.as_ref()) {
                let (done, late) = s.counts();
                self.quality_neural.base.0 += done;
                self.quality_neural.base.1 += late;
            }
            self.quality.take();
            self.pending_2x.take();
        }
        self.quality_neural.set_next(None);
        self.quality_neural.next_seen = None;
        self.quality_neural.discard_prepared();
        if old_edge != opts.edge_upscale {
            self.quality_edge_blocked = None;
        }

        // Switching to or from Auto changes the source of the content verdict.
        if (old_neural == NeuralKey::Auto) != (opts.neural == NeuralKey::Auto) {
            self.quality_neural.content.reset();
        }
        if !new_enabled || opts.neural == NeuralKey::Off {
            self.quality_neural.cancel_plan();
            self.quality_neural.plans = None;
            self.quality_neural.costs.clear();
            self.quality_neural.cuts.clear();
            self.quality_neural.cost_entry = None;
            self.quality_neural.want = None;
            self.quality_neural.off = None;
            self.quality_neural.skipped = None;
            self.quality_neural.decided = None;
            self.quality_neural.restoration = None;
            self.quality_neural.restoration_net = None;
            self.quality_neural.unified_logged = None;
            if old_neural != opts.neural {
                self.quality_neural.paired_aside = false;
                self.quality_neural.paired_turned = false;
                self.quality_neural.paired_said = false;
                self.quality_neural.paired_co_refused = false;
            }
        } else {
            if self.quality_neural.models.is_none() {
                self.quality_neural.models = Some(neural::load_in_background());
            }
            if old_neural != opts.neural {
                self.quality_neural.cancel_plan();
                self.quality_neural.paired_aside = false;
                self.quality_neural.paired_turned = false;
                self.quality_neural.paired_said = false;
                self.quality_neural.paired_co_refused = false;
            }
            self.quality_neural.off = None;
            self.quality_neural.skipped = None;
            self.quality_neural.decided = None;
            self.quality_neural.restoration = None;
            self.quality_neural.restoration_net = None;
            self.quality_neural.unified_logged = None;
        }

        self.ensure_osd_format()?;
        if let Err(e) = self.ensure_subtitle_format() {
            eprintln!("rpv: subtitle pipeline format: {e}");
        }
        self.subtitle_dirty = true;
        self.overlay_dirty = true;
        self.must_present = true;
        self.video_pts = None;
        if let Some(p) = &mut self.profile {
            p.forget_cost();
        }
        eprintln!(
            "rpv: image-mode switch {:.1} ms enabled={} deband={} clean={} dering={} neural={:?}",
            started.elapsed().as_secs_f64() * 1e3,
            self.quality_enabled,
            self.quality_options.deband,
            self.quality_options.clean,
            self.quality_options.dering,
            self.quality_options.neural,
        );
        Ok(())
    }

    /// Tries again what a full card refused, once there is room for it. True when the whole picture
    /// treatment was off for it and is back.
    pub fn retry_after_full_vram(&mut self) -> Res<bool> {
        let now = std::time::Instant::now();
        let treatment = self.quality_off
            == Some(rpv::stats::QualityOff::Failed(
                rpv::stats::EngineReason::OutOfMemory,
            ));
        if !self.quality_neural.vram_look_due(now, treatment) {
            return Ok(false);
        }
        // A card that does not tell its free memory counts as one with room for a network.
        let room = self
            .available_vram_bytes()
            .map_or(rpv_nn::NN_BUDGET, |free| {
                free.saturating_sub(neural::VRAM_HEADROOM)
            });
        let picture_full = self.quality_neural.picture_full;
        if !self.quality_neural.retry_with_room(now, room, treatment) {
            return Ok(false);
        }
        eprintln!(
            "rpv: {} MiB of video memory to use, trying again what did not fit",
            room >> 20
        );
        if picture_full && !self.quality_neural.picture_full {
            self.quality_edge_blocked = None;
        }
        if treatment {
            self.apply_image_options(self.quality_requested, self.quality_options)?;
        }
        Ok(treatment)
    }

    fn quality_fallback(
        &mut self,
        error: rpv_image_vk::Error,
        frame: &Frame,
        overlay: Option<&[u32]>,
    ) -> Res<Vec<Row>> {
        if is_fatal_quality_error(&error) {
            return Err(Box::new(error));
        }
        let _ = self.wait_all_fences();
        if is_oom(&error) {
            let has_paired = self.quality_neural.shared_rife.is_some()
                || self.quality_neural.camera_rife_job.is_some();
            let has_neural = self.quality_neural.plans.is_some()
                || self.quality_neural.job.is_some()
                || self
                    .quality
                    .as_ref()
                    .is_some_and(|q| q.pipeline.settings().neural);
            match next_oom_step(has_paired, has_neural) {
                OomStep::DropPaired => {
                    self.release_paired_for_oom();
                    return self.draw_video(frame, overlay, false);
                }
                OomStep::DropNeural => {
                    let wanted = self
                        .quality_neural
                        .decided
                        .map(|(n, _)| n)
                        .or_else(|| self.quality_neural.plans.as_ref().map(|(n, ..)| *n));
                    let canvas = [self.sc.extent.width, self.sc.extent.height];
                    self.release_neural_for_oom(wanted, [frame.width(), frame.height()], canvas);
                    self.quality.take();
                    return self.draw_video(frame, overlay, false);
                }
                OomStep::CompatibilityFallback => {}
            }
        }
        self.restore_hdr()?;
        eprintln!("rpv: image-quality unsupported: {error}; using compatibility renderer");
        self.wait_slices();
        self.camera_rife_reset();
        self.quality.take();
        self.pending_2x.take();
        self.quality_neural.cancel_plan();
        self.quality_neural.plans = None;
        self.quality_neural.prepared = None;
        self.quality_neural.costs.clear();
        self.quality_neural.cuts.clear();
        self.quality_neural.cost_entry = None;
        self.quality_neural.set_next(None);
        self.quality_neural.next_seen = None;
        self.quality_neural.decided = None;
        self.quality_neural.restoration = None;
        self.quality_neural.restoration_net = None;
        self.quality_enabled = false;
        self.quality_off = Some(rpv::stats::QualityOff::Failed(
            rpv::stats::EngineReason::classify(&error.to_string()),
        ));
        if self.subtitles.is_some() {
            let _ = self.ensure_subtitle_format();
        } else {
            self.subtitles = self.create_subtitles().ok();
        }
        if self.osd.is_some() {
            self.ensure_osd_format()?;
        } else {
            self.osd = Some(self.create_osd()?);
        }
        self.subtitle_dirty = true;
        self.overlay_dirty = true;
        self.video_pts = None;
        self.draw_video(frame, overlay, false)
    }
    fn create_saved_canvas(&self, extent: [u32; 2], format: vk::Format) -> Res<SavedCanvas> {
        unsafe {
            let image = self.device.create_image(
                &vk::ImageCreateInfo::default()
                    .image_type(vk::ImageType::TYPE_2D)
                    .format(format)
                    .extent(vk::Extent3D {
                        width: extent[0],
                        height: extent[1],
                        depth: 1,
                    })
                    .mip_levels(1)
                    .array_layers(1)
                    .samples(vk::SampleCountFlags::TYPE_1)
                    .tiling(vk::ImageTiling::OPTIMAL)
                    .usage(
                        vk::ImageUsageFlags::SAMPLED
                            | vk::ImageUsageFlags::TRANSFER_SRC
                            | vk::ImageUsageFlags::TRANSFER_DST,
                    )
                    .sharing_mode(vk::SharingMode::EXCLUSIVE),
                None,
            )?;
            let req = self.device.get_image_memory_requirements(image);
            let memory = match self
                .memory_type(req.memory_type_bits, vk::MemoryPropertyFlags::DEVICE_LOCAL)
                .and_then(|ty| {
                    Ok(self.device.allocate_memory(
                        &vk::MemoryAllocateInfo::default()
                            .allocation_size(req.size)
                            .memory_type_index(ty),
                        None,
                    )?)
                }) {
                Ok(m) => m,
                Err(e) => {
                    self.device.destroy_image(image, None);
                    return Err(e);
                }
            };
            let view = (|| -> Res<vk::ImageView> {
                self.device.bind_image_memory(image, memory, 0)?;
                Ok(self.device.create_image_view(
                    &vk::ImageViewCreateInfo::default()
                        .image(image)
                        .view_type(vk::ImageViewType::TYPE_2D)
                        .format(format)
                        .subresource_range(COLOR_RANGE),
                    None,
                )?)
            })();
            let view = match view {
                Ok(v) => v,
                Err(e) => {
                    self.device.destroy_image(image, None);
                    self.device.free_memory(memory, None);
                    return Err(e);
                }
            };
            Ok(SavedCanvas {
                device: self.device.clone(),
                image,
                view,
                memory,
                extent,
                format,
                initialized: false,
            })
        }
    }
    /// Allocates or resizes pre-OSD slot `slot` to `extent` and `linear_format`; disables saving cleanly on OOM.
    fn ensure_saved_slot(&mut self, slot: usize, extent: [u32; 2]) -> bool {
        let (needs, format) = {
            let Some(q) = self.quality.as_ref() else {
                return false;
            };
            if q.saved_disabled {
                return false;
            }
            let format = q.pipeline.linear_format();
            let needs = q.saved[slot]
                .canvas
                .as_ref()
                .is_none_or(|c| c.extent != extent || c.format != format);
            (needs, format)
        };
        if !needs {
            return true;
        }
        let _ = self.wait_all_fences();
        self.wait_pending_restore_finalize();
        if let Some(q) = self.quality.as_mut() {
            q.saved[slot].invalidate();
            q.saved[slot].canvas = None;
        }
        match self.create_saved_canvas(extent, format) {
            Ok(canvas) => {
                if let Some(q) = self.quality.as_mut() {
                    q.saved[slot].canvas = Some(canvas);
                }
                true
            }
            Err(_) => {
                if let Some(q) = self.quality.as_mut() {
                    q.saved_disabled = true;
                    for s in &mut q.saved {
                        s.invalidate();
                        s.canvas = None;
                    }
                }
                false
            }
        }
    }
    /// The first `count` saved slots, ready to take the clean copies of the next picture; none
    /// without the memory for them.
    fn ensure_clean_copies(&mut self, count: usize, extent: [u32; 2]) -> usize {
        if !(0..count).all(|slot| self.ensure_saved_slot(slot, extent)) {
            return 0;
        }
        for s in &mut self.quality.as_mut().unwrap().saved[..count] {
            s.invalidate();
        }
        count
    }
    /// Records the copy of `linear`, before anything is drawn over the picture, to saved slot
    /// `slot`.
    unsafe fn record_keep_canvas(&self, cb: vk::CommandBuffer, linear: vk::Image, slot: usize) {
        let c = self.quality.as_ref().unwrap().saved[slot]
            .canvas
            .as_ref()
            .unwrap();
        let layout = if c.initialized {
            vk::ImageLayout::GENERAL
        } else {
            vk::ImageLayout::UNDEFINED
        };
        unsafe {
            self.record_copy_canvas(
                cb,
                linear,
                vk::ImageLayout::GENERAL,
                c.image,
                layout,
                c.extent,
            );
        }
    }
    /// Records an exact `R32G32B32A32_SFLOAT` image copy from `src` to `dst` in `cb`.
    pub(super) unsafe fn record_copy_canvas(
        &self,
        cb: vk::CommandBuffer,
        src: vk::Image,
        src_old_layout: vk::ImageLayout,
        dst: vk::Image,
        dst_old_layout: vk::ImageLayout,
        extent: [u32; 2],
    ) {
        unsafe {
            barrier(
                &self.device,
                cb,
                src,
                (
                    src_old_layout,
                    vk::PipelineStageFlags2::ALL_COMMANDS,
                    vk::AccessFlags2::MEMORY_READ | vk::AccessFlags2::MEMORY_WRITE,
                ),
                (
                    vk::ImageLayout::GENERAL,
                    vk::PipelineStageFlags2::TRANSFER,
                    vk::AccessFlags2::TRANSFER_READ,
                ),
            );
            barrier(
                &self.device,
                cb,
                dst,
                (
                    dst_old_layout,
                    vk::PipelineStageFlags2::ALL_COMMANDS,
                    vk::AccessFlags2::MEMORY_READ | vk::AccessFlags2::MEMORY_WRITE,
                ),
                (
                    vk::ImageLayout::GENERAL,
                    vk::PipelineStageFlags2::TRANSFER,
                    vk::AccessFlags2::TRANSFER_WRITE,
                ),
            );
            let region = [vk::ImageCopy::default()
                .src_subresource(
                    vk::ImageSubresourceLayers::default()
                        .aspect_mask(vk::ImageAspectFlags::COLOR)
                        .layer_count(1),
                )
                .dst_subresource(
                    vk::ImageSubresourceLayers::default()
                        .aspect_mask(vk::ImageAspectFlags::COLOR)
                        .layer_count(1),
                )
                .extent(vk::Extent3D {
                    width: extent[0],
                    height: extent[1],
                    depth: 1,
                })];
            self.device.cmd_copy_image(
                cb,
                src,
                vk::ImageLayout::GENERAL,
                dst,
                vk::ImageLayout::GENERAL,
                &region,
            );
            barrier(
                &self.device,
                cb,
                dst,
                (
                    vk::ImageLayout::GENERAL,
                    vk::PipelineStageFlags2::TRANSFER,
                    vk::AccessFlags2::TRANSFER_WRITE,
                ),
                (
                    vk::ImageLayout::GENERAL,
                    vk::PipelineStageFlags2::ALL_COMMANDS,
                    vk::AccessFlags2::MEMORY_READ | vk::AccessFlags2::MEMORY_WRITE,
                ),
            );
            barrier(
                &self.device,
                cb,
                src,
                (
                    vk::ImageLayout::GENERAL,
                    vk::PipelineStageFlags2::TRANSFER,
                    vk::AccessFlags2::TRANSFER_READ,
                ),
                (
                    vk::ImageLayout::GENERAL,
                    vk::PipelineStageFlags2::ALL_COMMANDS,
                    vk::AccessFlags2::MEMORY_READ | vk::AccessFlags2::MEMORY_WRITE,
                ),
            );
        }
    }
    /// Computes a key for `frame` purely without mutating ramps, latches or neural state.
    pub(super) fn inspect_quality_key(
        &self,
        frame: &Frame,
        overlay_token: u64,
        allow_gentle_cleanup: bool,
    ) -> ImageResult<(Key, Option<Net>)> {
        let mut key = image_quality::request_with(
            frame,
            [self.sc.extent.width, self.sc.extent.height],
            overlay_token,
            self.quality_options,
        )?;
        key.set_upscaled_master(self.quality_upscaled_master);
        key.restrict_gentle_cleanup(allow_gentle_cleanup);
        key.shift = if let Some((id, shift)) = self.steady_next
            && id == frame.identity()
        {
            shift
        } else {
            self.lock_shift.unwrap_or_default()
        };
        if self.quality_edge_blocked == Some((key.settings.source.visible, key.settings.canvas)) {
            key.forbid_edge();
        }
        let wanted_net = self.peek_neural_net(&key);
        key.set_neural(wanted_net.is_some(), wanted_net.is_some_and(Net::is_2x));
        key.settings.linear_fp16 = self.quality_float16;
        key.grain_model = self
            .quality_grain_model
            .as_ref()
            .is_some_and(|m| !rpv_image::restore::grain::is_empty(m));
        key.grain_floor = if self.quality_options.grain_guard {
            self.quality_grain_floor
        } else {
            [0.0; 8]
        };
        Ok((key, wanted_net))
    }
    pub(super) fn prepare_quality_start(
        &mut self,
        frame: &Frame,
        allow_gentle_cleanup: bool,
    ) -> ImageResult<()> {
        let (mut key, net) = self.inspect_quality_key(frame, 0, allow_gentle_cleanup)?;
        if self
            .quality
            .as_ref()
            .is_some_and(|q| !key.requires_pipeline(q.pipeline.settings()))
        {
            return Ok(());
        }
        let upload = match frame {
            Frame::Cpu(frame) => image_quality::canonical_len(frame)?,
            Frame::Gpu(_) => 0,
        };
        if self.can_compile_quality_async(&key.settings, false) {
            self.start_quality_shader_job(key.settings.clone());
            let fast = self
                .quality_neural
                .quality_shader_job
                .as_ref()
                .map(|j| j.done.recv_timeout(std::time::Duration::from_millis(25)));
            match fast {
                Some(Ok(Ok(shaders))) => {
                    if let Some(job) = self.quality_neural.quality_shader_job.take() {
                        let _ = job.thread.join();
                    }
                    self.quality_neural.cache_prepared_shaders(shaders);
                    self.quality_neural.quality_shader_failed = None;
                    return self.rebuild_quality_for(&mut key, net, upload);
                }
                Some(Ok(Err(rpv_image_vk::Error::Cancelled))) => {
                    if let Some(job) = self.quality_neural.quality_shader_job.take() {
                        let _ = job.thread.join();
                    }
                    return Ok(());
                }
                Some(Ok(Err(_))) | Some(Err(std::sync::mpsc::RecvTimeoutError::Disconnected)) => {
                    if let Some(job) = self.quality_neural.quality_shader_job.take() {
                        let _ = job.thread.join();
                        self.quality_neural.quality_shader_failed = Some(job.settings);
                    }
                    return self.rebuild_quality_for(&mut key, net, upload);
                }
                Some(Err(std::sync::mpsc::RecvTimeoutError::Timeout)) | None => {
                    let was_linear = self.uses_linear_overlay();
                    self.quality_progressive_active = true;
                    self.quality_rotated = false;
                    if was_linear != self.uses_linear_overlay() {
                        let _ = self.ensure_osd_format();
                        if let Err(e) = self.ensure_subtitle_format() {
                            eprintln!("rpv: subtitle pipeline format: {e}");
                        }
                        self.overlay_dirty = true;
                        self.subtitle_dirty = true;
                    }
                    if let Err(e) = self.prepare_classic_video(frame) {
                        eprintln!("rpv: progressive intro fallback prepare: {e}");
                    }
                    return Ok(());
                }
            }
        }
        self.rebuild_quality_for(&mut key, net, upload)
    }
    /// Computes a full key for `frame`, advancing compression/grain ramps in display order.
    fn prepare_quality_key(
        &mut self,
        frame: &Frame,
        overlay_token: u64,
        allow_gentle_cleanup: bool,
        source_ns: Option<i64>,
        reset_peak: bool,
    ) -> ImageResult<(Key, Option<Net>, Option<i64>)> {
        let mut key = image_quality::request_with(
            frame,
            [self.sc.extent.width, self.sc.extent.height],
            overlay_token,
            self.quality_options,
        )?;
        key.set_upscaled_master(self.quality_upscaled_master);
        key.restrict_gentle_cleanup(allow_gentle_cleanup);
        key.shift = if let Some((id, shift)) = self.steady_next
            && id == frame.identity()
        {
            shift
        } else {
            self.lock_shift.unwrap_or_default()
        };
        if self.quality_edge_blocked == Some((key.settings.source.visible, key.settings.canvas)) {
            key.forbid_edge();
        }
        let wanted_net = self.update_quality_key(&mut key, source_ns, reset_peak, false);
        key.settings.linear_fp16 = self.quality_float16;
        key.grain_model = self
            .quality_grain_model
            .as_ref()
            .is_some_and(|m| !rpv_image::restore::grain::is_empty(m));
        key.grain_floor = if self.quality_options.grain_guard {
            self.quality_grain_floor
        } else {
            [0.0; 8]
        };
        Ok((key, wanted_net, source_ns))
    }
    // A dual draw already checked both keys against one pipeline. Advance grain and the next
    // neural decision without changing the pipeline selected for either endpoint.
    fn update_quality_key(
        &mut self,
        key: &mut Key,
        source_ns: Option<i64>,
        reset_peak: bool,
        pipeline_selected: bool,
    ) -> Option<Net> {
        let delta = if reset_peak {
            0.0
        } else {
            source_ns
                .zip(self.quality.as_ref().and_then(|q| q.last_source_ns))
                .map_or(1.0 / 24.0, |(now, last)| {
                    (i128::from(now) - i128::from(last)) as f64 / 1e9
                })
        };
        let model = self
            .quality_grain_model
            .as_ref()
            .filter(|_| self.quality_options.grain);
        let ramp = self.quality_grain_ramp.update(model, key.picture, delta);
        let loss = self
            .quality_grain_level
            .update(key.picture, key.metadata.quantizer, delta);
        key.set_grain(model, loss, ramp);
        let wanted_net = self.neural_net(key, loss);
        apply_neural_decision(key, wanted_net, pipeline_selected);
        wanted_net
    }
    /// Starts warming up a sliced 2x `Quality` pipeline behind an active classic pipeline.
    fn try_start_pending_2x(&mut self, key: &Key, wanted_net: Option<Net>, frame: &Frame) {
        let Some(ctx) = self.decode_context.clone() else {
            return;
        };
        let Some(net) = wanted_net.filter(|_| key.settings.neural && key.settings.edge) else {
            return;
        };
        let Some(plan) = self.neural_plan(net, key.settings.source.extent) else {
            return;
        };
        let upload = match frame {
            Frame::Cpu(f) => image_quality::canonical_len(f).unwrap_or(0).max(4),
            Frame::Gpu(_) => 4,
        };
        let prepared = self
            .quality_neural
            .prepared
            .take()
            .filter(|s| s.settings() == &key.settings)
            .or_else(|| self.quality_neural.take_cached_shaders(&key.settings));
        if let Ok(mut q) = Quality::new(
            ctx,
            key,
            upload,
            self.quality_fma,
            self.quality_int8,
            self.quality_coop,
            self.quality_coop_k_tile,
            self.quality_coop_subgroup,
            self.quality_storage16,
            self.has_memory_budget,
            Some((net, plan)),
            prepared,
        ) && q.pipeline.sliced_is_ping_pong()
        {
            q.pipeline.sliced_start_before_first_draw();
            self.quality_neural
                .cache_prepared_shaders(q.pipeline.prepared_shaders());
            q.pipeline.set_slot(self.frame);
            self.pending_2x = Some(q);
        }
    }
    /// Swaps a warmed `pending_2x` pipeline into `self.quality` once its first neural frame is ready.
    fn promote_pending_2x(&mut self) -> ImageResult<()> {
        self.wait_all_fences()
            .map_err(rpv_image_vk::Error::Vulkan)?;
        self.wait_slices();
        let Some(mut warm) = self.pending_2x.take() else {
            return Ok(());
        };
        if let Some(ready_id) = warm.slicer.as_ref().and_then(|s| s.finished_ids()[1]) {
            let adopted = warm.pipeline.sliced_adopt_ready(ready_id);
            debug_assert!(adopted);
        }
        warm.pipeline.set_slot(self.frame);
        self.quality = Some(warm);
        self.ensure_osd_format()
            .map_err(|_| rpv_image_vk::Error::Invalid("osd pipeline format"))?;
        if let Err(e) = self.ensure_subtitle_format() {
            eprintln!("rpv: subtitle pipeline format: {e}");
        }
        Ok(())
    }
    /// Tight canonical CPU upload byte length for `frame` (`0` for GPU frames).
    fn frame_upload_len(frame: &Frame) -> ImageResult<u64> {
        match frame {
            Frame::Cpu(f) => image_quality::canonical_len(f),
            Frame::Gpu(_) => Ok(0),
        }
    }

    /// Replaces or builds `self.quality` for `key` after waiting for any slice in flight.
    fn rebuild_quality_for(
        &mut self,
        key: &mut Key,
        wanted_net: Option<Net>,
        bytes_len: u64,
    ) -> ImageResult<()> {
        let Some(ctx) = self.decode_context.clone() else {
            return Err(rpv_image_vk::Error::Invalid(
                "owned device context unavailable",
            ));
        };
        let fma_enabled = self.quality_fma;
        let int8_enabled = self.quality_int8;
        let coop_enabled = self.quality_coop;
        let coop_k_tile = self.quality_coop_k_tile;
        let coop_subgroup = self.quality_coop_subgroup;
        let has_memory_budget = self.has_memory_budget;
        let upload = bytes_len.max(4);
        let mut net = match wanted_net.filter(|_| key.settings.neural) {
            Some(n) => {
                let plan = self.neural_plan(n, key.settings.source.extent);
                if plan.is_none() {
                    key.set_neural(false, false);
                }
                plan.map(|plan| (n, plan))
            }
            None => None,
        };
        if let Some(s) = self.quality.as_ref().and_then(|q| q.slicer.as_ref()) {
            let (done, late) = s.counts();
            self.quality_neural.base.0 += done;
            self.quality_neural.base.1 += late;
        }
        self.quality_neural.set_next(None);
        self.quality_neural.next_seen = None;
        self.wait_all_fences()
            .map_err(rpv_image_vk::Error::Vulkan)?;
        self.wait_slices();
        self.pending_2x.take();
        let (old_source, began) = (
            self.quality.as_ref().map(|q| q.pipeline.settings().source),
            std::time::Instant::now(),
        );
        let mut prepared = self
            .quality_neural
            .prepared
            .take()
            .filter(|s| s.settings() == &key.settings)
            .or_else(|| self.quality_neural.take_cached_shaders(&key.settings));
        let held = (self.quality_neural.no_room.len(), self.quality_edge_blocked);
        let mut full = false;
        let built = loop {
            let attempt = build_settled(
                key,
                wanted_net,
                &mut self.quality_neural.no_room,
                &mut self.quality_edge_blocked,
                is_fatal_quality_error,
                |k, with_net| {
                    let made = replace_completed(&mut self.quality, is_oom, || {
                        Quality::new(
                            ctx.clone(),
                            k,
                            upload,
                            fma_enabled,
                            int8_enabled,
                            coop_enabled,
                            coop_k_tile,
                            coop_subgroup,
                            self.quality_storage16,
                            has_memory_budget,
                            net.clone().filter(|_| with_net),
                            prepared.take().filter(|s| s.settings() == &k.settings),
                        )
                    });
                    full |= made.as_ref().is_err_and(is_oom);
                    made
                },
            );
            match attempt {
                Err(ref e) if is_oom(e) => {
                    let has_paired = self.quality_neural.shared_rife.is_some()
                        || self.quality_neural.camera_rife_job.is_some();
                    let has_neural = net.is_some()
                        || self.quality_neural.plans.is_some()
                        || self.quality_neural.job.is_some()
                        || key.settings.neural;
                    match next_oom_step(has_paired, has_neural) {
                        OomStep::DropPaired => {
                            self.release_paired_for_oom();
                            continue;
                        }
                        OomStep::DropNeural => {
                            net = None;
                            prepared = None;
                            self.release_neural_for_oom(
                                wanted_net,
                                key.settings.source.extent,
                                key.settings.canvas,
                            );
                            key.set_neural(false, false);
                            continue;
                        }
                        OomStep::CompatibilityFallback => break attempt,
                    }
                }
                other => break other,
            }
        };
        // Something waits for room only when the picture was made without it, not when freeing the
        // in-between engine was enough.
        self.quality_neural.picture_full |=
            full && held != (self.quality_neural.no_room.len(), self.quality_edge_blocked);
        if let Some(p) = &mut self.profile {
            p.forget_cost();
        }
        if built.is_ok() {
            if let Some(q) = self.quality.as_mut() {
                q.pipeline.set_slot(self.frame);
                self.quality_neural
                    .cache_prepared_shaders(q.pipeline.prepared_shaders());
            }
            self.ensure_osd_format()
                .map_err(|_| rpv_image_vk::Error::Invalid("osd pipeline format"))?;
            if let Err(e) = self.ensure_subtitle_format() {
                eprintln!("rpv: subtitle pipeline format: {e}");
            }
            trace(
                self.present_id + 1,
                format_args!(
                    "pipeline {:.1} ms from {old_source:?} to {:?}",
                    began.elapsed().as_secs_f64() * 1e3,
                    key.settings.source
                ),
            );
        }
        built
    }
    /// Prepares `q.pipeline` and `slicer` to restore `frame` (`key`) on the GPU.
    /// Returns `(adopt_id, uploaded_bytes, gpu_wait)`.
    fn prepare_restore_endpoint(
        &mut self,
        frame: &Frame,
        key: &Key,
        same_picture: bool,
        source_ns: Option<i64>,
        reset_peak: bool,
        allow_slicer_show: bool,
    ) -> ImageResult<(Option<u64>, u64, Option<rpv_vkvideo::GpuFrame>)> {
        self.prepare_restore_endpoint_with_views(
            frame,
            key,
            same_picture,
            source_ns,
            reset_peak,
            allow_slicer_show,
            None,
        )
    }
    #[allow(clippy::too_many_arguments)]
    fn prepare_restore_endpoint_with_views(
        &mut self,
        frame: &Frame,
        key: &Key,
        same_picture: bool,
        source_ns: Option<i64>,
        reset_peak: bool,
        allow_slicer_show: bool,
        deint_views: Option<[vk::ImageView; 3]>,
    ) -> ImageResult<(Option<u64>, u64, Option<rpv_vkvideo::GpuFrame>)> {
        let is_cpu = deint_views.is_none() && !same_picture && matches!(frame, Frame::Cpu(_));
        if self
            .quality
            .as_ref()
            .is_some_and(|q| q.pipeline.shared_slot_buffers(is_cpu))
        {
            self.wait_all_fences()
                .map_err(rpv_image_vk::Error::Vulkan)?;
        }
        let need_cpu_upload = deint_views.is_none()
            && matches!(frame, Frame::Cpu(_))
            && (!same_picture
                || self
                    .quality
                    .as_ref()
                    .is_some_and(|q| q.pipeline.retained_cpu_needs_slot_copy()));
        let cpu_upload_len = if need_cpu_upload && let Frame::Cpu(f) = frame {
            let len = image_quality::canonical_len(f)? as usize;
            let mapped = self
                .quality
                .as_mut()
                .unwrap()
                .pipeline
                .active_upload_slice_mut(len);
            if let Some(dst) = mapped {
                image_quality::write_canonical_into(f, dst)?;
                Some((len, true))
            } else {
                image_quality::canonical_into(f, &mut self.cpu_upload_scratch)?;
                Some((self.cpu_upload_scratch.len(), false))
            }
        } else {
            None
        };
        let now_ns = rpv_core::clock::monotonic_ns();
        let refresh_ns = match self.known_refresh_ns() {
            Some(ns) if now_ns >= self.quality_neural.awake_ns => ns,
            _ => 0,
        };
        let paused = self
            .metadata
            .get(&(self.present_id + 1))
            .is_some_and(|m| m.3);
        let q = self.quality.as_mut().unwrap();
        let input = if let Some(views) = deint_views {
            Input::Gpu(SourceViews {
                views,
                layout: vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
            })
        } else if let Some((len, mapped)) = cpu_upload_len {
            if mapped {
                Input::CpuMapped(len)
            } else {
                Input::Cpu(&self.cpu_upload_scratch)
            }
        } else if same_picture {
            Input::Retained
        } else {
            match frame {
                Frame::Cpu(_) => unreachable!("CPU frame without upload length"),
                Frame::Gpu(f) => Input::Gpu(SourceViews {
                    views: [f.luma, f.chroma, f.chroma],
                    layout: vk::ImageLayout::GENERAL,
                }),
            }
        };
        q.pipeline.set_guard_floor(&key.grain_floor);
        q.pipeline.set_block_qp(
            frame
                .block_qp()
                .map(|m| (m.cols, m.rows, m.codec, m.step_q2.as_slice())),
        );
        q.pipeline.set_cleanup_codec(key.metadata.cleanup_codec);
        unsafe {
            q.pipeline.prepare_frame(
                input,
                key.picture,
                key.metadata.quantizer,
                if reset_peak {
                    0.0
                } else {
                    source_ns
                        .zip(q.last_source_ns)
                        .map_or(1.0 / 24.0, |(now, last)| {
                            (i128::from(now) - i128::from(last)) as f64 / 1e9
                        })
                },
                key.grain_model,
            )?;
        }
        let grain = rpv_image::restore::grain::decode(&key.grain);
        unsafe {
            q.pipeline.set_grain(
                self.quality_options.grain,
                grain.as_ref(),
                key.metadata.stream_grain,
            )?;
        }
        if key.settings.measure_peak {
            let delta = source_ns
                .zip(q.last_source_ns)
                .map(|(now, last)| (i128::from(now) - i128::from(last)) as f64 / 1e9);
            let reset = reset_peak || delta.is_none_or(|dt| !(0.0..=86400.0).contains(&dt));
            unsafe {
                q.pipeline
                    .set_timing(if reset { 0.0 } else { delta.unwrap() }, reset)?;
            }
        }
        if !same_picture {
            // The pipeline's input is this picture's now, not that of the last one drawn as decoded.
            q.cache.invalidate();
        }
        let need_reset = q.slicer.as_ref().is_some_and(|s| {
            let held_ahead = !s.tracks(key.picture)
                && q.saved.iter().any(|kept| {
                    kept.kept().is_some_and(|k| k.shown.is_none())
                        && kept.key.as_ref().is_some_and(|k| {
                            k.picture != key.picture && q.pipeline.sliced_holds(k.picture)
                        })
                });
            reset_peak || held_ahead
        });
        if need_reset {
            self.wait_all_fences()
                .map_err(rpv_image_vk::Error::Vulkan)?;
            self.wait_slices();
        }
        let paired_engaged = self.paired_engaged();
        let q = self.quality.as_mut().unwrap();
        let mut adopt = None;
        let mut co_late_yield = false;
        if let Some(s) = q.slicer.as_mut() {
            if need_reset {
                s.reset();
                q.pipeline.sliced_reset();
                q.lease = None;
                q.begun = None;
            }
            if allow_slicer_show {
                let shown = s.show(
                    key.picture,
                    paused,
                    now_ns,
                    refresh_ns,
                    self.quality_neural.next_seen,
                );
                let whole = q.pipeline.sliced_makes_whole();
                if shown == Shown::Classic && whole {
                    s.made_whole(key.picture);
                } else if shown == Shown::Classic && paused && s.wants_own(key.picture) {
                    let (cpu, gpu) = match frame {
                        Frame::Gpu(g) => (None, Some(Frame::Gpu(g.clone()))),
                        Frame::Cpu(_) if matches!(cpu_upload_len, Some((_, false))) => {
                            (Some(self.cpu_upload_scratch.clone()), None)
                        }
                        Frame::Cpu(f) => {
                            let mut scratch = self.quality_neural.take_next_cpu_scratch();
                            image_quality::canonical_into(f, &mut scratch)?;
                            (Some(scratch), None)
                        }
                    };
                    self.quality_neural.set_next(Some(Next {
                        id: key.picture,
                        raw: None,
                        cpu,
                        gpu,
                        own: true,
                    }));
                    // What follows it is offered again once its run began.
                    self.quality_neural.next_seen = None;
                }
                if shown == Shown::Classic && !whole {
                    let next = self.quality_neural.next.as_ref().map(|n| n.id);
                    let kept = [q.saved[0].kept(), q.saved[1].kept(), q.saved[2].kept()];
                    let begun = q.begun.as_ref().map(|(g, raw)| (g.identity(), *raw));
                    trace_at(
                        self.present_id + 1,
                        format_args!(
                            "nn classic {} next={next:?} {s:?} begun={begun:?} {kept:?}",
                            key.picture
                        ),
                    );
                }
                if s.settled_late()
                    && let Some((net, e, _)) = &self.quality_neural.plans
                {
                    let plan = (*net, *e);
                    let n = &mut self.quality_neural;
                    if paired_engaged {
                        neural::say_once(format!(
                            "rife2x off beside {:?}, restoration could not keep up at {}x{}",
                            plan.0, plan.1[0], plan.1[1]
                        ));
                        n.paired_co_refused = true;
                        s.forgive_late();
                        co_late_yield = true;
                    } else {
                        match neural::late_step(plan, &n.interp_yielded, n.interp) {
                            // The network stays and is judged anew without the in-between pictures.
                            neural::LateStep::Yield => {
                                neural::say_once(format!(
                                    "interpolation off beside {:?}, they did not keep up with the frames at {}x{}",
                                    plan.0, plan.1[0], plan.1[1]
                                ));
                                n.interp_yielded.push(plan);
                                s.forgive_late();
                            }
                            neural::LateStep::GiveUp => {
                                neural::say_once(format!(
                                    "network off, it could not keep up with the frames at {}x{}",
                                    plan.1[0], plan.1[1]
                                ));
                                n.slow.push((plan.0, plan.1, NetOff::Slow));
                                if !neural_slices::no_slack(n.cuts.len(), n.frame_draws) {
                                    forget_costs(&mut n.cost_entry);
                                }
                            }
                        }
                    }
                }
                q.pipeline.sliced_show(shown == Shown::Network || whole)?;
                if shown == Shown::Network && !whole && !q.pipeline.sliced_holds(key.picture) {
                    adopt = Some(key.picture);
                }
            } else {
                let ready_or_held = q.pipeline.sliced_holds(key.picture);
                q.pipeline.sliced_show(ready_or_held)?;
            }
        }
        if !same_picture {
            q.retained = match frame {
                Frame::Gpu(f) => Some(f.clone()),
                _ => None,
            };
        }
        let gpu_wait = match frame {
            Frame::Gpu(g) => Some(g.clone()),
            _ => None,
        };
        if co_late_yield {
            self.quality_neural.paired_co_refused = true;
            if self.quality_neural.paired_refused.is_none() {
                eprintln!("rpv: image-neural: rife2x off, it could not keep up beside restoration");
                self.quality_neural.paired_refused = Some(rpv::stats::EngineReason::classify(
                    "it could not keep up beside restoration",
                ));
            }
            self.sync_unified_cuts();
        }
        Ok((
            adopt,
            cpu_upload_len.map_or(0, |(len, _)| len as u64),
            gpu_wait,
        ))
    }
    /// Restores a missing endpoint into `saved[slot]` immediately when both `(A, B)` miss on
    /// a cold start, so the main command buffer can prepare the second endpoint cleanly.
    #[allow(clippy::too_many_arguments)]
    fn restore_saved_sync(
        &mut self,
        frame: &Frame,
        raw: u64,
        key: &Key,
        slot: usize,
        source_ns: Option<i64>,
        reset_peak: bool,
        allow_slicer_show: bool,
    ) -> ImageResult<()> {
        self.wait_all_fences()
            .map_err(rpv_image_vk::Error::Vulkan)?;
        if !self.ensure_saved_slot(slot, key.settings.canvas) {
            return Err(rpv_image_vk::Error::Invalid(
                "saved canvas allocation failed",
            ));
        }
        let (adopt, uploaded, gpu_wait) = self.prepare_restore_endpoint(
            frame,
            key,
            false,
            source_ns,
            reset_peak,
            allow_slicer_show,
        )?;
        self.uploaded_bytes += uploaded;
        let f = self.frame;
        let cb = self.cmds[f];
        let (linear, _, _) = self.quality.as_ref().unwrap().pipeline.linear();
        let (dst_img, dst_init) = {
            let s = &mut self.quality.as_mut().unwrap().saved[slot];
            s.invalidate();
            let c = s.canvas.as_ref().unwrap();
            (c.image, c.initialized)
        };
        unsafe {
            self.device
                .reset_command_buffer(cb, vk::CommandBufferResetFlags::empty())
                .map_err(rpv_image_vk::Error::Vulkan)?;
            self.device
                .begin_command_buffer(
                    cb,
                    &vk::CommandBufferBeginInfo::default()
                        .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT),
                )
                .map_err(rpv_image_vk::Error::Vulkan)?;
            let p = &mut self.quality.as_mut().unwrap().pipeline;
            if let Some(id) = adopt {
                p.sliced_adopt(cb, id)?;
            }
            lock_moved(key.shift, p.record_shift(cb, key.shift)?);
            p.record_video(cb)?;
            self.record_copy_canvas(
                cb,
                linear,
                vk::ImageLayout::GENERAL,
                dst_img,
                if dst_init {
                    vk::ImageLayout::GENERAL
                } else {
                    vk::ImageLayout::UNDEFINED
                },
                key.settings.canvas,
            );
            self.device
                .end_command_buffer(cb)
                .map_err(rpv_image_vk::Error::Vulkan)?;
            let mut waits = Vec::new();
            if let Some(g) = &gpu_wait {
                waits.push(
                    vk::SemaphoreSubmitInfo::default()
                        .semaphore(g.ready.0)
                        .value(g.ready.1)
                        .stage_mask(vk::PipelineStageFlags2::COMPUTE_SHADER),
                );
            }
            let cbs = [vk::CommandBufferSubmitInfo::default().command_buffer(cb)];
            self.reset_and_submit_slot(
                f,
                &[vk::SubmitInfo2::default()
                    .wait_semaphore_infos(&waits)
                    .command_buffer_infos(&cbs)],
            )
            .map_err(rpv_image_vk::Error::Vulkan)?;
            self.wait_slot_fence(f)
                .map_err(rpv_image_vk::Error::Vulkan)?;
        }
        let q = self.quality.as_mut().unwrap();
        q.last_source_ns = source_ns;
        q.pipeline.neural_committed();
        q.keep(slot, key, raw, self.quality_options.grain);
        Ok(())
    }
    /// Prepares `frame` (behind it, the decoded `raw`) to be restored into `slot` by this refresh's
    /// command buffer, beside what it shows. `None` when that needs another pipeline or the memory
    /// is not there: nothing was touched, the picture is restored at its turn.
    fn prepare_store(
        &mut self,
        frame: &Frame,
        raw: u64,
        slot: usize,
        source_ns: Option<i64>,
        allow_gentle_cleanup: bool,
    ) -> ImageResult<Option<Restore>> {
        let (key, _, _) =
            self.prepare_quality_key(frame, 0, allow_gentle_cleanup, source_ns, false)?;
        let fits = self
            .quality
            .as_ref()
            .is_some_and(|q| !key.requires_pipeline(q.pipeline.settings()));
        if !fits || !self.ensure_saved_slot(slot, key.settings.canvas) {
            return Ok(None);
        }
        self.prepare_saved_restore(frame, raw, slot, key, source_ns, false)
            .map(Some)
    }
    fn prepare_saved_restore(
        &mut self,
        frame: &Frame,
        raw: u64,
        slot: usize,
        key: Key,
        source_ns: Option<i64>,
        reset_peak: bool,
    ) -> ImageResult<Restore> {
        let (adopt, uploaded, wait) =
            self.prepare_restore_endpoint(frame, &key, false, source_ns, reset_peak, true)?;
        self.uploaded_bytes += uploaded;
        self.quality.as_mut().unwrap().saved[slot].invalidate();
        trace_at(
            self.present_id + 1,
            format_args!("nn stored {} of {raw}", key.picture),
        );
        Ok(Restore {
            slot,
            key,
            raw,
            adopt,
            wait,
        })
    }
    /// With the picture on screen (`on_screen`) drawn from `slot`: the finished picture that
    /// follows it goes to the other slot now, so the run of the one after it can start.
    fn store_ahead(
        &mut self,
        slot: usize,
        on_screen: u64,
        source_ns: Option<i64>,
        allow_gentle_cleanup: bool,
    ) -> ImageResult<Option<Restore>> {
        // With the camera lock each picture has a place of its own, known at its turn (or frozen
        // in `steady_next` when `Mode::Steady` prefetches the upcoming frame).
        if self.lock_shift.is_some() && self.steady_next.is_none() {
            return Ok(None);
        }
        let offered = self.quality_neural.next_seen;
        let allow_third = self.camera_rife_engaged() || self.steady_mode_active;
        let steady_b_raw = self.steady_mix.map(|(b, _)| b);
        let Some((next, raw, other)) = self.quality.as_ref().and_then(|q| {
            let (g, raw) = q.begun.as_ref()?;
            let mut exclude = [slot, slot];
            let exclude_slice = if let Some(b_raw) = steady_b_raw
                && let Some(bs) = q
                    .saved
                    .iter()
                    .position(|s| s.kept().is_some_and(|k| k.raw == b_raw))
                && bs != slot
            {
                exclude[1] = bs;
                &exclude[..2]
            } else {
                &exclude[..1]
            };
            let other = q.pick_saved_slot(*raw, exclude_slice, allow_third);
            let shift_ready = self.lock_shift.is_none()
                || self.steady_next.is_some_and(|(id, _)| id == *raw);
            let due = *raw != on_screen
                && shift_ready
                && offered == Some(g.identity())
                && q.slicer.as_ref()?.finished(g.identity())
                && neural_slices::stores_ahead(q.saved[other].kept(), *raw);
            due.then(|| (g.clone(), *raw, other))
        }) else {
            return Ok(None);
        };
        self.prepare_store(
            &Frame::Gpu(next),
            raw,
            other,
            source_ns,
            allow_gentle_cleanup,
        )
    }
    /// Records the restoration of `r` and its copy to the slot.
    unsafe fn record_restore(&mut self, cb: vk::CommandBuffer, r: &Restore) -> ImageResult<()> {
        let q = self.quality.as_mut().unwrap();
        let p = &mut q.pipeline;
        unsafe {
            if let Some(id) = r.adopt {
                p.sliced_adopt(cb, id)?;
            }
            lock_moved(r.key.shift, p.record_shift(cb, r.key.shift)?);
            p.record_video(cb)?;
            let linear = p.linear().0;
            self.record_keep_canvas(cb, linear, r.slot);
        }
        Ok(())
    }
    /// The command buffer that records `r` was submitted on slot `slot`.
    fn commit_restore(&mut self, slot: usize, r: Restore, source_ns: Option<i64>) {
        let grain_opt = self.quality_options.grain;
        let q = self.quality.as_mut().unwrap();
        q.last_source_ns = source_ns;
        q.pipeline.neural_committed();
        q.in_flight_gpu[slot].extend(r.wait);
        q.keep(r.slot, &r.key, r.raw, grain_opt);
    }

    fn ensure_ab_baseline(
        &mut self,
        restored_settings: &Settings,
        restored_fp16: bool,
        upload_len: u64,
    ) -> ImageResult<()> {
        let Some(ctx) = self.decode_context.clone() else {
            return Err(rpv_image_vk::Error::Invalid(
                "owned device context unavailable",
            ));
        };
        let target_settings = baseline_settings(restored_settings, restored_fp16);
        let upload = upload_len.max(4);
        let needs_new = self
            .quality
            .as_ref()
            .and_then(|q| q.ab_baseline.as_ref())
            .is_none_or(|b| {
                b.pipeline.settings() != &target_settings || b.upload_capacity < upload
            });
        if !needs_new {
            return Ok(());
        }
        let _ = self.wait_all_fences();
        if let Some(q) = self.quality.as_mut() {
            q.ab_baseline = None;
            q.ab_encoded = None;
        }
        let prepared = self.quality_neural.take_cached_shaders(&target_settings);
        let pipeline = Pipeline::with_prepared_shaders(
            Arc::new(Owner {
                ctx,
                fma: self.quality_fma,
                int8: self.quality_int8,
                coop: self.quality_coop,
                coop_k_tile: self.quality_coop_k_tile,
                coop_subgroup: self.quality_coop_subgroup,
                storage16: self.quality_storage16,
                has_memory_budget: self.has_memory_budget,
            }),
            Plan::new(target_settings, upload)?,
            upload,
            prepared,
        )?;
        self.quality_neural
            .cache_prepared_shaders(pipeline.prepared_shaders());
        if let Some(q) = self.quality.as_mut() {
            q.ab_baseline = Some(AbBaseline {
                pipeline,
                upload_capacity: upload,
                picture_id: None,
                overlay_token: None,
            });
        }
        Ok(())
    }

    pub(super) fn draw_quality(
        &mut self,
        frame: &Frame,
        synth: Option<SynthDraw<'_>>,
        overlay: Option<&[u32]>,
        allow_gentle_cleanup: bool,
        hold: bool,
    ) -> Res<Vec<Row>> {
        self.draw_quality_with_deint(
            frame,
            synth,
            None,
            None,
            overlay,
            allow_gentle_cleanup,
            hold,
            None,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn draw_quality_with_deint(
        &mut self,
        frame: &Frame,
        synth: Option<SynthDraw<'_>>,
        deint: Option<DeintRequest<'_>>,
        comb_probe: Option<Option<&Frame>>,
        overlay: Option<&[u32]>,
        allow_gentle_cleanup: bool,
        hold: bool,
        steady_next_frame: Option<&Frame>,
    ) -> Res<Vec<Row>> {
        rpv::crash_win32::set_startup_stage(rpv::crash_win32::Stage::FirstFrameQualityDraw);
        self.quality_rotated = false;
        self.steady_mix_used = false;
        let f = self.frame;
        self.wait_slot_fence(f)?;
        self.collect_deint_slot(f);
        if let Some(q) = self.quality.as_mut() {
            q.in_flight_gpu[f].clear();
            if q.dual_slot_frame == Some(f) {
                q.dual_slot_frame = None;
            }
            q.pipeline.set_slot(f);
        }
        // A seek or an open: "rife2x" starts over (the classic path does the same).
        if self.video_pts.is_none() {
            self.camera_rife_reset();
        }
        // The presenting submits are complete. A slice runs after its refresh's present and is
        // seen complete here only when its fence says so (the first slice of a run is waited
        // for: the next draw rewrites the parameters it reads).
        self.poll_slices(self.present_id + 1, "draw");
        self.neural_poll();
        let ab_active = self.ab_mode != AbMode::Off;
        let ahead = rpv::interp::chain_ahead() && !ab_active && deint.is_none();
        let keeps_clean = self.quality.as_mut().is_none_or(|q| {
            q.clean_kept = ahead && !q.saved_disabled;
            if ahead {
                q.clean_copies = 0;
            }
            !q.saved_disabled
        });
        let halves = ab_active && self.quality.as_ref().is_none_or(Quality::halves_match);
        // The shades go into the encoded picture only while a clean canvas of it can be kept
        // and, where the picture is not drawn from one, there are subtitles to clear.
        self.shades_below =
            keeps_clean && (ahead || ((halves || !ab_active) && self.has_subtitles(overlay)));
        let shades = self.shades_below && overlay.is_some_and(super::osd::has_shade_items);
        let shades_moved = std::mem::replace(&mut self.encoded_shades, shades) != shades;
        let osd_linear = self.linear_items(overlay);
        // Behind the curtain or deinterlaced, the picture is drawn from no kept canvas: a clean
        // copy is put aside while the shades are in it, or for the screenshot that waits.
        let copies_due = if keeps_clean && !ahead && (shades || self.clean_wanted) {
            1 + usize::from(halves)
        } else {
            0
        };
        if self.subtitle_dirty
            || shades_moved
            || self
                .quality
                .as_ref()
                .is_some_and(|q| q.clean_copies < copies_due)
            || (self.overlay_dirty && (osd_linear || self.quality_had_osd_linear))
        {
            self.quality_overlay_epoch = self.quality_overlay_epoch.wrapping_add(1);
        }
        self.quality_had_osd_linear = osd_linear;
        self.prepare_subtitles();
        let linear_overlay = !self.subtitle_frame.images.is_empty() || osd_linear;
        let has_interface = self.encoded_items(overlay);
        let overlay_token = self.quality_overlay_epoch.wrapping_mul(2) | u64::from(linear_overlay);
        let source_ns = self
            .metadata
            .get(&(self.present_id + 1))
            .map(|m| m.0.saturating_mul(1000));
        let reset_peak = self.video_pts.is_none();
        // A picture stored ahead of a seek is not shown any more.
        if reset_peak {
            self.wait_pending_restore_finalize();
            if let Some(q) = self.quality.as_mut() {
                q.drop_unshown();
            }
        }

        if !ahead || synth.is_none() {
            let key_overlay = if ahead { 0 } else { overlay_token };
            let (base_key, _) =
                match self.inspect_quality_key(frame, key_overlay, allow_gentle_cleanup) {
                    Ok(v) => v,
                    Err(e) => return self.quality_fallback(e, frame, overlay),
                };
            let replace = self
                .quality
                .as_ref()
                .is_none_or(|q| base_key.requires_pipeline(q.pipeline.settings()));
            let raw = frame.identity();
            // The name the network ran this picture under, when it is not the file's own.
            let copy = self
                .quality
                .as_ref()
                .filter(|q| ahead && !replace && !q.saved_disabled)
                .and_then(|q| q.begun.as_ref())
                .filter(|(_, of)| *of == raw)
                .map(|(g, _)| g.clone());
            let copy_id = copy.as_ref().map_or(raw, |g| g.identity());
            if self
                .quality_neural
                .pending_restore_finalize
                .as_ref()
                .is_some_and(|(r, _)| r.raw == raw)
            {
                self.wait_pending_restore_finalize();
            }
            let saved_hit = self
                .quality
                .as_ref()
                .filter(|_| ahead && !replace)
                .and_then(|q| q.find_saved(&base_key, raw, copy_id, self.quality_options.grain));
            let mut store = None;
            if let Some(slot_idx) = saved_hit {
                store = match self.store_ahead(slot_idx, raw, source_ns, allow_gentle_cleanup) {
                    Ok(v) => v,
                    Err(e) => return self.quality_fallback(e, frame, overlay),
                };
                if store.is_some() {
                    self.wait_pending_restore_finalize();
                }
            }
            // No memory for the next picture drops every canvas kept: this one is restored again.
            let mut active_mix: Option<(usize, rpv_image_vk::production::SteadyMix)> = None;
            if let Some(slot_idx) = saved_hit
                && !self.quality.as_ref().unwrap().saved_disabled
                && let Some((b_raw, mix)) = self.steady_mix
                && b_raw != raw
                && !ab_active
            {
                if self
                    .quality_neural
                    .pending_restore_finalize
                    .as_ref()
                    .is_some_and(|(r, _)| r.raw == b_raw)
                {
                    self.wait_pending_restore_finalize();
                }
                let want_shift = self
                    .steady_next
                    .filter(|&(id, _)| id == b_raw)
                    .map(|(_, s)| s);
                let mut b_slot = if store.as_ref().is_some_and(|r| r.raw == b_raw) {
                    store.as_ref().map(|r| r.slot)
                } else {
                    let q = self.quality.as_ref().unwrap();
                    q.saved.iter().position(|s| {
                        s.kept().is_some_and(|k| k.raw == b_raw)
                            && s.key.as_ref().is_some_and(|k| {
                                k.settings == base_key.settings
                                    && want_shift.is_none_or(|sh| k.shift == sh)
                            })
                    })
                };
                if b_slot.is_none()
                    && store.is_none()
                    && self
                        .quality
                        .as_ref()
                        .is_some_and(|q| q.slicer.as_ref().is_none_or(|s| s.finished(b_raw)))
                    && let Some(fb) = steady_next_frame.filter(|f| f.identity() == b_raw)
                {
                    let other = self
                        .quality
                        .as_ref()
                        .unwrap()
                        .pick_saved_slot(b_raw, &[slot_idx], true);
                    match self.prepare_store(fb, b_raw, other, source_ns, allow_gentle_cleanup) {
                        Ok(Some(r)) => {
                            b_slot = Some(r.slot);
                            store = Some(r);
                        }
                        Ok(None) => {}
                        Err(e) => eprintln!("rpv: steady oversample store_b: {e}"),
                    }
                }
                if let Some(bs) = b_slot.filter(|&bs| bs != slot_idx) {
                    active_mix = Some((bs, mix));
                }
            }
            let saved_hit = saved_hit.filter(|_| !self.quality.as_ref().unwrap().saved_disabled);
            if let Some(slot_idx) = saved_hit {
                let active_mix = active_mix.filter(|&(bs, _)| bs != slot_idx);
                let need_encode = {
                    let q = self.quality.as_mut().unwrap();
                    q.last_synth_id = None;
                    q.show_saved(slot_idx);
                    if let Some((bs, _)) = active_mix {
                        q.show_saved(bs);
                        true
                    } else {
                        q.saved_overlay != Some(overlay_token)
                            || q.encoded_id != Some(base_key.picture)
                    }
                };
                self.steady_mix_used = active_mix.is_some();
                self.quality_neural.new_picture = store.is_some();
                self.neural_pump(&base_key);
                self.start_ahead();
                if hold
                    && store.is_none()
                    && !need_encode
                    && !self.must_present
                    && !self.overlay_dirty
                    && self.neural_idle()
                {
                    self.still = true;
                    self.missed.hold(self.present_id + 1);
                    return Ok(vec![]);
                }
                self.upload_osd(overlay)?;
                let f = self.frame;
                if let Some(profile) = &mut self.profile {
                    profile.collect(&self.device, f)?;
                }
                let Some(index) = self.acquire_image(f)? else {
                    return Ok(vec![]);
                };
                let cb = self.cmds[f];
                let image = self.sc.images[index as usize];
                let submit_res: Res<()> = (|| {
                    unsafe {
                        self.device
                            .reset_command_buffer(cb, vk::CommandBufferResetFlags::empty())?;
                        self.device.begin_command_buffer(
                            cb,
                            &vk::CommandBufferBeginInfo::default()
                                .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT),
                        )?;
                        self.record_subtitle_uploads(cb);
                        if let Some(p) = &mut self.profile {
                            p.begin(
                                &self.device,
                                cb,
                                f,
                                self.present_id + 1,
                                store.is_some(),
                                true,
                                need_encode,
                                false,
                            );
                        }
                        if let Some(p) = &self.profile {
                            p.mark(&self.device, cb, f, 1);
                        }
                        if let Some(r) = &store {
                            self.record_restore(cb, r)?;
                        }
                        if let Some(p) = &self.profile {
                            p.mark(&self.device, cb, f, 2);
                        }
                        if need_encode {
                            if let Some((b_slot, mix)) = active_mix {
                                if !self.has_linear_overlay(overlay) {
                                    if let Some(p) = &self.profile {
                                        p.mark(&self.device, cb, f, 3);
                                        p.mark(&self.device, cb, f, 4);
                                    }
                                    let q = self.quality.as_mut().unwrap();
                                    let view_a = q.saved[slot_idx].canvas.as_ref().unwrap().view;
                                    let view_b = q.saved[b_slot].canvas.as_ref().unwrap().view;
                                    q.pipeline.record_dither_id(cb, base_key.picture)?;
                                    q.pipeline.record_encode_mix(cb, view_a, view_b, mix)?;
                                } else {
                                    let (linear, view, view_a, view_b) = {
                                        let q = self.quality.as_ref().unwrap();
                                        let (l, v, _) = q.pipeline.linear();
                                        (
                                            l,
                                            v,
                                            q.saved[slot_idx].canvas.as_ref().unwrap().view,
                                            q.saved[b_slot].canvas.as_ref().unwrap().view,
                                        )
                                    };
                                    if let Some(p) = &self.profile {
                                        p.mark(&self.device, cb, f, 3);
                                        p.mark(&self.device, cb, f, 4);
                                    }
                                    let q = self.quality.as_mut().unwrap();
                                    q.pipeline.record_dither_id(cb, base_key.picture)?;
                                    q.pipeline.record_linear_mix(cb, view_a, view_b, mix)?;
                                    self.draw_osd(cb, linear, view, overlay.is_some())?;
                                    self.quality.as_ref().unwrap().pipeline.record_encode(cb)?;
                                }
                            } else if !self.has_linear_overlay(overlay) {
                                if let Some(p) = &self.profile {
                                    p.mark(&self.device, cb, f, 3);
                                    p.mark(&self.device, cb, f, 4);
                                }
                                let q = self.quality.as_mut().unwrap();
                                let saved_view = q.saved[slot_idx].canvas.as_ref().unwrap().view;
                                q.pipeline.record_dither_id(cb, base_key.picture)?;
                                q.pipeline.record_encode_from(cb, saved_view)?;
                            } else {
                                let q = self.quality.as_mut().unwrap();
                                let saved_img = q.saved[slot_idx].canvas.as_ref().unwrap().image;
                                let (linear, view, canvas) = q.pipeline.linear();
                                self.record_copy_canvas(
                                    cb,
                                    saved_img,
                                    vk::ImageLayout::GENERAL,
                                    linear,
                                    vk::ImageLayout::UNDEFINED,
                                    canvas,
                                );
                                if let Some(p) = &self.profile {
                                    p.mark(&self.device, cb, f, 3);
                                    p.mark(&self.device, cb, f, 4);
                                }
                                self.quality
                                    .as_mut()
                                    .unwrap()
                                    .pipeline
                                    .record_dither_id(cb, base_key.picture)?;
                                self.draw_osd(cb, linear, view, overlay.is_some())?;
                                self.quality.as_ref().unwrap().pipeline.record_encode(cb)?;
                            }
                        } else if let Some(p) = &self.profile {
                            p.mark(&self.device, cb, f, 3);
                            p.mark(&self.device, cb, f, 4);
                        }
                        if let Some(p) = &self.profile {
                            p.mark(&self.device, cb, f, 5);
                        }
                        self.blit_and_present_setup(cb, image, index, has_interface)?;
                        if let Some(p) = &self.profile {
                            p.mark(&self.device, cb, f, 6);
                        }
                        self.device.end_command_buffer(cb)?;
                        let mut waits = vec![
                            vk::SemaphoreSubmitInfo::default()
                                .semaphore(self.acquired[f])
                                .stage_mask(vk::PipelineStageFlags2::TRANSFER),
                        ];
                        if let Some(g) = store.as_ref().and_then(|r| r.wait.as_ref()) {
                            waits.push(
                                vk::SemaphoreSubmitInfo::default()
                                    .semaphore(g.ready.0)
                                    .value(g.ready.1)
                                    .stage_mask(vk::PipelineStageFlags2::COMPUTE_SHADER),
                            );
                        }
                        let signals = [vk::SemaphoreSubmitInfo::default()
                            .semaphore(self.sc.render_done[index as usize])
                            .stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS)];
                        let cbs = [vk::CommandBufferSubmitInfo::default().command_buffer(cb)];
                        self.reset_and_submit_slot(
                            f,
                            &[vk::SubmitInfo2::default()
                                .wait_semaphore_infos(&waits)
                                .signal_semaphore_infos(&signals)
                                .command_buffer_infos(&cbs)],
                        )?;
                        if !self.paired_engaged() && !self.camera_rife_engaged() {
                            self.submit_slice_checked();
                        }
                    }
                    Ok(())
                })();
                if let Err(err) = submit_res {
                    self.recycle_acquired_semaphore(f);
                    return Err(err);
                }
                self.overlay_dirty = false;
                self.commit_subtitle_uploads();
                if let Some(r) = store {
                    self.commit_restore(f, r, source_ns);
                }
                if need_encode {
                    let q = self.quality.as_mut().unwrap();
                    q.saved_overlay = Some(overlay_token);
                    q.encoded_id = if active_mix.is_some() {
                        None
                    } else {
                        Some(base_key.picture)
                    };
                }
                self.video_pts = Some(frame.pts());
                self.frame = (f + 1) % FRAMES_IN_FLIGHT;
                return self.present(index);
            }

            // Restored under the name its run has.
            self.wait_pending_restore_finalize();
            let restored = copy
                .filter(|_| {
                    let s = self.quality.as_ref().and_then(|q| q.slicer.as_ref());
                    neural_slices::as_copy(s, raw, copy_id, false)
                })
                .map(Frame::Gpu);
            let source = restored.as_ref().unwrap_or(frame);
            let (mut key, mut wanted_net, source_ns) = match self.prepare_quality_key(
                source,
                key_overlay,
                allow_gentle_cleanup,
                source_ns,
                reset_peak,
            ) {
                Ok(v) => v,
                Err(e) => return self.quality_fallback(e, frame, overlay),
            };
            let mut prepared_deint = None;
            let mut prepared_comb = None;
            if let Some(req) = deint.as_ref() {
                let run_comb = comb_probe.is_some();
                if self.ensure_deinterlacer().is_ok() {
                    let props = unsafe {
                        self.instance
                            .get_physical_device_memory_properties(self.pdev)
                    };
                    let mem_fn = |bits: u32, flags: vk::MemoryPropertyFlags| -> Res<u32> {
                        (0..props.memory_type_count)
                            .find(|&i| {
                                bits & (1 << i) != 0
                                    && props.memory_types[i as usize]
                                        .property_flags
                                        .contains(flags)
                            })
                            .ok_or_else(|| "no compatible Vulkan memory".into())
                    };
                    let d = self.deinterlacer.as_mut().unwrap();
                    match d.prepare_deinterlace(&self.device, &mem_fn, f, source, req, run_comb) {
                        Ok(p) => {
                            image_quality::apply_deinterlaced_source(
                                &mut key,
                                source,
                                req.picture_id,
                            );
                            prepared_deint = Some(p);
                        }
                        Err(e) => eprintln!("rpv: quality deinterlace prepare: {e}"),
                    }
                }
            } else if let Some(probe_prev) = comb_probe
                && let Frame::Gpu(g_cur) = source
                && self.ensure_deinterlacer().is_ok()
            {
                let prev_gpu = probe_prev.and_then(|pf| match pf {
                    Frame::Gpu(g) => Some(g),
                    Frame::Cpu(_) => None,
                });
                let d = self.deinterlacer.as_mut().unwrap();
                if let Ok(pc) = d.prepare_comb_probe(f, g_cur, prev_gpu) {
                    prepared_comb = Some(pc);
                }
            }
            let deint_views = prepared_deint.as_ref().map(|p| p.views);
            if let Some(ref p) = self.pending_2x {
                let valid = !reset_peak
                    && deint.is_none()
                    && !key.requires_pipeline(p.pipeline.settings())
                    && self
                        .quality_neural
                        .plans
                        .as_ref()
                        .zip(p.sliced.as_ref())
                        .is_some_and(|((_, _, plan), s)| Rc::ptr_eq(plan, s));
                if !valid {
                    self.wait_slices();
                    self.pending_2x.take();
                } else if p.slicer.as_ref().is_some_and(|s| {
                    pending_2x_ready(
                        s.finished_ids(),
                        key.picture,
                        self.quality_neural.next_seen,
                        None,
                    )
                }) && let Err(e) = self.promote_pending_2x()
                {
                    return self.quality_fallback(e, frame, overlay);
                }
            }
            if self.pending_2x.is_none()
                && deint.is_none()
                && let Some(old) = self.quality.as_ref()
                && key.requires_pipeline(old.pipeline.settings())
                && !old.pipeline.settings().neural
                && key.settings.neural
                && key.settings.edge
                && old.pipeline.settings().source == key.settings.source
                && !reset_peak
                && self.quality_neural.cuts.len() > 1
                && self.quality_neural.costs.iter().sum::<f64>() > neural_slices::SLICE_BUDGET_MS
                && self.available_vram_bytes().is_none_or(|v| v >= 128 << 20)
            {
                self.try_start_pending_2x(&key, wanted_net, source);
            }
            if self.pending_2x.is_some() {
                key.set_neural(false, false);
                if self.quality_neural.next.is_none()
                    && self
                        .pending_2x
                        .as_ref()
                        .and_then(|p| p.slicer.as_ref())
                        .is_some_and(|s| s.tracked_id().is_none())
                {
                    let next = match source {
                        Frame::Gpu(g) => Some((None, Some(Frame::Gpu(g.clone())))),
                        Frame::Cpu(f) => {
                            let mut scratch = self.quality_neural.take_next_cpu_scratch();
                            if image_quality::canonical_into(f, &mut scratch).is_ok() {
                                Some((Some(scratch), None))
                            } else {
                                self.quality_neural.recycle_next_cpu_scratch(Some(scratch));
                                None
                            }
                        }
                    };
                    if let Some((cpu, gpu)) = next {
                        self.quality_neural.set_next(Some(Next {
                            id: key.picture,
                            raw: None,
                            cpu,
                            gpu,
                            own: true,
                        }));
                    }
                }
            }
            let mut replace = self
                .quality
                .as_ref()
                .is_none_or(|q| key.requires_pipeline(q.pipeline.settings()));
            if replace
                && let Some(active) = self.quality.as_ref().map(|q| q.pipeline.settings().clone())
                && quality_can_hold_frame(&active, &key.settings)
                && self.can_compile_quality_async(&key.settings, true)
            {
                self.start_quality_shader_job(key.settings.clone());
                key.settings = active;
                if !key.settings.neural {
                    wanted_net = None;
                }
                replace = false;
            }
            let refresh_due = self
                .quality
                .as_ref()
                .and_then(|q| q.slicer.as_ref())
                .is_some_and(|s| s.refresh_due());
            let same_picture = !replace
                && self
                    .quality
                    .as_ref()
                    .is_some_and(|q| q.cache_picture() == Some(key.picture));
            let ab_split_px = self.ab_mode.split_px(key.settings.canvas[0]);
            let ab_need_linear = ab_active
                && self.quality.as_ref().is_some_and(|q| {
                    !q.ab_linear_ready || q.ab_overlay_token != Some(overlay_token)
                });
            let ab_exit_encode = !ab_active
                && self
                    .quality
                    .as_ref()
                    .is_some_and(|q| q.ab_encoded.is_some());
            let redraw = replace
                || ab_need_linear
                || ab_exit_encode
                || self
                    .quality
                    .as_ref()
                    .is_some_and(|q| q.cache.needs_redraw(&key))
                || (ahead
                    && self
                        .quality
                        .as_ref()
                        .is_some_and(|q| q.saved_overlay != Some(overlay_token)))
                || refresh_due;
            // Subtitle/OSD animations on the same video picture must not starve the
            // unified neural/RIFE slice scheduler across consecutive refreshes.
            self.quality_neural.new_picture = redraw && (!same_picture || replace || refresh_due);
            let ab_peak_timing: Option<(f64, bool)> = key.settings.measure_peak.then(|| {
                let delta = source_ns
                    .zip(self.quality.as_ref().and_then(|q| q.last_source_ns))
                    .map(|(now, last)| (i128::from(now) - i128::from(last)) as f64 / 1e9);
                let reset = reset_peak || delta.is_none_or(|dt| !(0.0..=86400.0).contains(&dt));
                (if reset { 0.0 } else { delta.unwrap() }, reset)
            });
            let mut adopt = None;
            let mut save_slot = None;
            if redraw {
                if let Some(q) = self.quality.as_mut() {
                    q.last_synth_id = None;
                }
                let upload_len = if deint_views.is_none()
                    && !same_picture
                    && let Frame::Cpu(f) = source
                {
                    match image_quality::canonical_len(f) {
                        Ok(len) => len,
                        Err(e) => return self.quality_fallback(e, frame, overlay),
                    }
                } else {
                    0
                };
                if replace
                    && let Err(e) = self.rebuild_quality_for(&mut key, wanted_net, upload_len)
                {
                    return self.quality_fallback(e, frame, overlay);
                }
                let (ad, uploaded, _) = match self.prepare_restore_endpoint_with_views(
                    source,
                    &key,
                    same_picture,
                    source_ns,
                    reset_peak,
                    true,
                    deint_views,
                ) {
                    Ok(v) => v,
                    Err(e) => return self.quality_fallback(e, frame, overlay),
                };
                adopt = ad;
                self.uploaded_bytes += uploaded;
                let direct_eligible = allow_gentle_cleanup
                    && !ab_active
                    && !self.camera_rife_engaged()
                    && !linear_overlay
                    && self.lock_shift.is_none()
                    && self.steady_mix.is_none()
                    && !self.steady_mode_active
                    && self
                        .quality
                        .as_ref()
                        .is_some_and(|q| q.pipeline.can_direct_encode());
                if ahead && !direct_eligible {
                    let allow_third = self.camera_rife_engaged() || self.steady_mode_active;
                    let q = self.quality.as_mut().unwrap();
                    q.drop_unshown();
                    let pick = q.pick_saved_slot(raw, &[], allow_third);
                    if self.ensure_saved_slot(pick, key.settings.canvas) {
                        self.quality.as_mut().unwrap().saved[pick].invalidate();
                        save_slot = Some(pick);
                    }
                }
            }
            // Prepare A/B baseline after any `rebuild_quality_for` so replacing `self.quality`
            // never drops a freshly constructed baseline before the submit closure reads it.
            let mut ab_active = ab_active;
            let mut ab_base_dirty = false;
            if ab_active {
                let ab_upload = Self::frame_upload_len(source).unwrap_or(0);
                let restored_fp16 = self
                    .quality
                    .as_ref()
                    .is_some_and(|q| q.pipeline.linear_format() == vk::Format::R16G16B16A16_SFLOAT);
                if let Err(e) = self.ensure_ab_baseline(&key.settings, restored_fp16, ab_upload) {
                    eprintln!("rpv: ab baseline: {e}");
                    self.ab_mode = AbMode::Off;
                    ab_active = false;
                } else if let Some(b) = self.quality.as_mut().and_then(|q| q.ab_baseline.as_mut()) {
                    ab_base_dirty = redraw
                        || b.picture_id != Some(key.picture)
                        || b.overlay_token != Some(overlay_token);
                    if ab_base_dirty {
                        b.pipeline.set_slot(self.frame);
                        let input = if let Some(views) = deint_views {
                            Some(Input::Gpu(SourceViews {
                                views,
                                layout: vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
                            }))
                        } else {
                            match source {
                                Frame::Cpu(f) => {
                                    if let Ok(len) = image_quality::canonical_len(f) {
                                        if let Some(dst) =
                                            b.pipeline.active_upload_slice_mut(len as usize)
                                        {
                                            if image_quality::write_canonical_into(f, dst).is_ok() {
                                                Some(Input::CpuMapped(len as usize))
                                            } else {
                                                None
                                            }
                                        } else if image_quality::canonical_into(
                                            f,
                                            &mut self.cpu_upload_scratch,
                                        )
                                        .is_ok()
                                        {
                                            Some(Input::Cpu(&self.cpu_upload_scratch))
                                        } else {
                                            None
                                        }
                                    } else {
                                        None
                                    }
                                }
                                Frame::Gpu(g) => Some(Input::Gpu(SourceViews {
                                    views: [g.luma, g.chroma, g.chroma],
                                    layout: vk::ImageLayout::GENERAL,
                                })),
                            }
                        };
                        if let Some(input) = input {
                            let res = (|| -> ImageResult<()> {
                                if b.pipeline.settings().measure_peak {
                                    let (dt, reset) = ab_peak_timing.unwrap_or((0.0, true));
                                    let first = b.picture_id.is_none();
                                    unsafe {
                                        b.pipeline.set_timing(dt, reset || first)?;
                                    }
                                }
                                unsafe {
                                    b.pipeline
                                        .prepare_frame(input, key.picture, None, 0.0, false)
                                }
                            })();
                            if let Err(e) = res {
                                eprintln!("rpv: ab baseline prepare: {e}");
                                self.ab_mode = AbMode::Off;
                                ab_active = false;
                                ab_base_dirty = false;
                            }
                        } else {
                            self.ab_mode = AbMode::Off;
                            ab_active = false;
                            ab_base_dirty = false;
                        }
                    }
                }
            }
            let clean_copies = if redraw && copies_due > 0 {
                let halves = ab_active && self.quality.as_ref().unwrap().halves_match();
                self.ensure_clean_copies(1 + usize::from(halves), key.settings.canvas)
            } else {
                0
            };
            let ab_need_encode = ab_active
                && self
                    .quality
                    .as_ref()
                    .is_some_and(|q| q.ab_encoded != Some((key.picture, ab_split_px)));
            self.neural_pump(&key);
            self.start_ahead();
            if hold
                && !redraw
                && !ab_need_encode
                && !self.must_present
                && !self.overlay_dirty
                && self.neural_idle()
            {
                self.still = true;
                self.missed.hold(self.present_id + 1);
                return Ok(vec![]);
            }
            self.upload_osd(overlay)?;
            let f = self.frame;
            if let Some(profile) = &mut self.profile {
                profile.collect(&self.device, f)?;
            }
            let Some(index) = self.acquire_image(f)? else {
                return Ok(vec![]);
            };
            let cb = self.cmds[f];
            let image = self.sc.images[index as usize];
            let mut did_direct_encode = false;
            let submit_res: Res<()> = (|| {
                unsafe {
                    self.device
                        .reset_command_buffer(cb, vk::CommandBufferResetFlags::empty())?;
                    self.device.begin_command_buffer(
                        cb,
                        &vk::CommandBufferBeginInfo::default()
                            .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT),
                    )?;
                    self.record_subtitle_uploads(cb);
                    if (redraw || ab_base_dirty)
                        && let Some(pd) = prepared_deint.as_ref()
                    {
                        if let Some(d) = self.deinterlacer.as_mut() {
                            d.record_deinterlace(&self.device, cb, pd);
                        }
                    } else if let Some(pc) = prepared_comb.as_ref()
                        && let Some(d) = self.deinterlacer.as_mut()
                    {
                        d.record_comb_probe(&self.device, cb, pc);
                    }
                    let direct_encode = redraw
                        && !ab_active
                        && save_slot.is_none()
                        && clean_copies == 0
                        && !linear_overlay
                        && self.lock_shift.is_none()
                        && self.steady_mix.is_none()
                        && !self.steady_mode_active
                        && self
                            .quality
                            .as_ref()
                            .is_some_and(|q| q.pipeline.can_direct_encode());
                    did_direct_encode = direct_encode;
                    if let Some(p) = &mut self.profile {
                        p.begin(
                            &self.device,
                            cb,
                            f,
                            self.present_id + 1,
                            redraw,
                            true,
                            redraw && !direct_encode,
                            false,
                        );
                    }
                    if let Some(p) = &self.profile {
                        p.mark(&self.device, cb, f, 1);
                    }
                    if redraw {
                        let p = &mut self.quality.as_mut().unwrap().pipeline;
                        if let Some(id) = adopt {
                            p.sliced_adopt(cb, id)?;
                        }
                        lock_moved(key.shift, p.record_shift(cb, key.shift)?);
                        if direct_encode {
                            p.record_video_direct_encode(cb)?;
                        } else {
                            p.record_video(cb)?;
                        }
                        if let Some(slot) = save_slot.or((clean_copies > 0).then_some(0)) {
                            let linear = self.quality.as_ref().unwrap().pipeline.linear().0;
                            self.record_keep_canvas(cb, linear, slot);
                        }
                    }
                    if let Some(p) = &self.profile {
                        p.mark(&self.device, cb, f, 2);
                        p.mark(&self.device, cb, f, 3);
                        p.mark(&self.device, cb, f, 4);
                    }
                    if redraw && !direct_encode {
                        let (linear, view, _) = self.quality.as_ref().unwrap().pipeline.linear();
                        if self.has_linear_overlay(overlay) {
                            self.draw_osd(cb, linear, view, overlay.is_some())?;
                        }
                        if !ab_active {
                            self.quality.as_ref().unwrap().pipeline.record_encode(cb)?;
                        }
                    }
                    if ab_active {
                        if ab_base_dirty {
                            let (b_linear, b_view, formats_match) = {
                                let q = self.quality.as_mut().unwrap();
                                let q_fmt = q.pipeline.linear_format();
                                let b = q.ab_baseline.as_mut().unwrap();
                                b.pipeline.record_dither_id(cb, key.picture)?;
                                b.pipeline.record_video(cb)?;
                                let (img, view, _) = b.pipeline.linear();
                                (img, view, b.pipeline.linear_format() == q_fmt)
                            };
                            if clean_copies == 2 {
                                self.record_keep_canvas(cb, b_linear, 1);
                            }
                            if formats_match && self.has_linear_overlay(overlay) {
                                self.draw_osd(cb, b_linear, b_view, overlay.is_some())?;
                            }
                        }
                        if redraw || ab_need_encode || ab_base_dirty {
                            let q = self.quality.as_mut().unwrap();
                            let r_view = q.pipeline.linear().1;
                            let b_view = q.ab_baseline.as_ref().unwrap().pipeline.linear().1;
                            q.pipeline.record_dither_id(cb, key.picture)?;
                            q.pipeline
                                .record_encode_ab(cb, r_view, b_view, ab_split_px)?;
                        }
                    }
                    if let Some(p) = &self.profile {
                        p.mark(&self.device, cb, f, 5);
                    }
                    self.blit_and_present_setup(cb, image, index, overlay.is_some())?;
                    if let Some(p) = &self.profile {
                        p.mark(&self.device, cb, f, 6);
                    }
                    self.device.end_command_buffer(cb)?;
                    let mut waits = vec![
                        vk::SemaphoreSubmitInfo::default()
                            .semaphore(self.acquired[f])
                            .stage_mask(vk::PipelineStageFlags2::TRANSFER),
                    ];
                    if let Some(pd) = prepared_deint.as_ref()
                        && (redraw || ab_base_dirty)
                    {
                        for &(sem, val) in &pd.wait_sems {
                            if let Some(existing) = waits.iter_mut().find(|w| w.semaphore == sem) {
                                existing.value = existing.value.max(val);
                            } else {
                                waits.push(
                                    vk::SemaphoreSubmitInfo::default()
                                        .semaphore(sem)
                                        .value(val)
                                        .stage_mask(vk::PipelineStageFlags2::COMPUTE_SHADER),
                                );
                            }
                        }
                    } else {
                        if (redraw || ab_base_dirty)
                            && let Frame::Gpu(src) = source
                        {
                            waits.push(
                                vk::SemaphoreSubmitInfo::default()
                                    .semaphore(src.ready.0)
                                    .value(src.ready.1)
                                    .stage_mask(vk::PipelineStageFlags2::COMPUTE_SHADER),
                            );
                        }
                        if let Some(pc) = prepared_comb.as_ref() {
                            for &(sem, val) in &pc.wait_sems {
                                if let Some(existing) =
                                    waits.iter_mut().find(|w| w.semaphore == sem)
                                {
                                    existing.value = existing.value.max(val);
                                } else {
                                    waits.push(
                                        vk::SemaphoreSubmitInfo::default()
                                            .semaphore(sem)
                                            .value(val)
                                            .stage_mask(vk::PipelineStageFlags2::COMPUTE_SHADER),
                                    );
                                }
                            }
                        }
                    }
                    let signals = [vk::SemaphoreSubmitInfo::default()
                        .semaphore(self.sc.render_done[index as usize])
                        .stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS)];
                    let cbs = [vk::CommandBufferSubmitInfo::default().command_buffer(cb)];
                    self.reset_and_submit_slot(
                        f,
                        &[vk::SubmitInfo2::default()
                            .wait_semaphore_infos(&waits)
                            .signal_semaphore_infos(&signals)
                            .command_buffer_infos(&cbs)],
                    )?;
                    if !self.paired_engaged() && !self.camera_rife_engaged() {
                        self.submit_slice_checked();
                    }
                }
                Ok(())
            })();
            if let Err(err) = submit_res {
                self.recycle_acquired_semaphore(f);
                return Err(err);
            }
            self.overlay_dirty = false;
            self.commit_subtitle_uploads();
            if redraw || ab_active {
                let key_picture = key.picture;
                let q = self.quality.as_mut().unwrap();
                if redraw {
                    q.clean_copies = clean_copies;
                    for s in &mut q.saved[..clean_copies] {
                        s.canvas.as_mut().unwrap().initialized = true;
                    }
                    q.last_source_ns = source_ns;
                    q.pipeline.neural_committed();
                    if let Frame::Gpu(src) = source {
                        q.in_flight_gpu[f].push(src.clone());
                    } else if same_picture && let Some(ret) = &q.retained {
                        q.in_flight_gpu[f].push(ret.clone());
                    }
                    if did_direct_encode {
                        q.ab_linear_ready = false;
                        q.ab_overlay_token = None;
                    } else {
                        q.ab_linear_ready = true;
                        q.ab_overlay_token = Some(overlay_token);
                    }
                    if ahead {
                        if let Some(slot) = save_slot {
                            q.keep(slot, &key, raw, self.quality_options.grain);
                            q.show_saved(slot);
                        }
                        q.saved_overlay = Some(overlay_token);
                        q.encoded_id = Some(raw);
                        q.cache.submitted(key);
                    } else {
                        q.cache.submitted(key);
                    }
                }
                if ab_active {
                    if ab_base_dirty {
                        if !redraw && let Frame::Gpu(src) = source {
                            q.in_flight_gpu[f].push(src.clone());
                        }
                        if let Some(b) = q.ab_baseline.as_mut() {
                            b.picture_id = Some(key_picture);
                            b.overlay_token = Some(overlay_token);
                        }
                    }
                    if redraw || ab_need_encode || ab_base_dirty {
                        q.ab_encoded = Some((key_picture, ab_split_px));
                    }
                } else if redraw {
                    q.ab_encoded = None;
                }
            }
            self.video_pts = Some(frame.pts());
            self.frame = (f + 1) % FRAMES_IN_FLIGHT;
            return self.present(index);
        }

        let cr_synth = match synth.unwrap() {
            SynthDraw::CameraRife(cs, frame_a, frame_b) => (cs, frame_a, frame_b),
        };
        let (cs, frame_a, frame_b) = cr_synth;
        if self.quality.as_ref().is_some_and(|q| q.saved_disabled) {
            return self.draw_quality(frame, None, overlay, allow_gentle_cleanup, hold);
        }
        // Once the pair's features are gone its last picture cannot be composed again: a new subtitle or
        // interface waits one refresh, since drawing A instead would jump the pan back.
        let taken = !self.camera_rife_can_synth((frame_a.identity(), frame_b.identity()));
        let can_reuse_blit = !reset_peak
            && self.pending_2x.is_none()
            && self.quality_neural.camera_rife.last_drawn_synth_id == Some(cs.id)
            && self
                .quality
                .as_ref()
                .and_then(|q| q.saved_overlay)
                .is_some_and(|saved| taken || saved == overlay_token);
        if can_reuse_blit {
            self.quality_neural.new_picture = false;
            self.start_ahead();
            self.upload_osd(overlay)?;
            let f = self.frame;
            if let Some(profile) = &mut self.profile {
                profile.collect(&self.device, f)?;
            }
            let Some(index) = self.acquire_image(f)? else {
                return Ok(vec![]);
            };
            let cb = self.cmds[f];
            let image = self.sc.images[index as usize];
            let submit_res: Res<()> = (|| {
                unsafe {
                    self.device
                        .reset_command_buffer(cb, vk::CommandBufferResetFlags::empty())?;
                    self.device.begin_command_buffer(
                        cb,
                        &vk::CommandBufferBeginInfo::default()
                            .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT),
                    )?;
                    self.record_subtitle_uploads(cb);
                    if let Some(p) = &mut self.profile {
                        p.begin(
                            &self.device,
                            cb,
                            f,
                            self.present_id + 1,
                            false,
                            true,
                            false,
                            false,
                        );
                    }
                    if let Some(p) = &self.profile {
                        p.mark(&self.device, cb, f, 1);
                        p.mark(&self.device, cb, f, 2);
                        p.mark(&self.device, cb, f, 3);
                        p.mark(&self.device, cb, f, 4);
                        p.mark(&self.device, cb, f, 5);
                    }
                    self.blit_and_present_setup(cb, image, index, overlay.is_some())?;
                    if let Some(p) = &self.profile {
                        p.mark(&self.device, cb, f, 6);
                    }
                    self.device.end_command_buffer(cb)?;
                    let waits = [vk::SemaphoreSubmitInfo::default()
                        .semaphore(self.acquired[f])
                        .stage_mask(vk::PipelineStageFlags2::TRANSFER)];
                    let signals = [vk::SemaphoreSubmitInfo::default()
                        .semaphore(self.sc.render_done[index as usize])
                        .stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS)];
                    let cbs = [vk::CommandBufferSubmitInfo::default().command_buffer(cb)];
                    self.reset_and_submit_slot(
                        f,
                        &[vk::SubmitInfo2::default()
                            .wait_semaphore_infos(&waits)
                            .signal_semaphore_infos(&signals)
                            .command_buffer_infos(&cbs)],
                    )?;
                }
                Ok(())
            })();
            if let Err(err) = submit_res {
                self.recycle_acquired_semaphore(f);
                return Err(err);
            }
            self.overlay_dirty = false;
            self.commit_subtitle_uploads();
            self.video_pts = Some(cs.pts);
            self.frame = (f + 1) % FRAMES_IN_FLIGHT;
            return self.present(index);
        }
        let pair = (frame_a.identity(), frame_b.identity());
        if !self.camera_rife_can_synth(pair) {
            return self.draw_quality(frame, None, overlay, allow_gentle_cleanup, hold);
        }
        let (raw_a, raw_b) = (frame_a.identity(), frame_b.identity());
        let (mut base_a, _) = match self.inspect_quality_key(frame_a, 0, allow_gentle_cleanup) {
            Ok(v) => v,
            Err(e) => return self.quality_fallback(e, frame, overlay),
        };
        let (mut base_b, _) = match self.inspect_quality_key(frame_b, 0, allow_gentle_cleanup) {
            Ok(v) => v,
            Err(e) => return self.quality_fallback(e, frame, overlay),
        };
        if let Some(ref p) = self.pending_2x {
            let matches = !reset_peak
                && !base_a.requires_pipeline(p.pipeline.settings())
                && !base_b.requires_pipeline(p.pipeline.settings())
                && self
                    .quality_neural
                    .plans
                    .as_ref()
                    .zip(p.sliced.as_ref())
                    .is_some_and(|((_, _, plan), s)| Rc::ptr_eq(plan, s));
            if !matches {
                self.wait_slices();
                self.pending_2x.take();
            } else if p.slicer.as_ref().is_some_and(|s| {
                pending_2x_ready(
                    s.finished_ids(),
                    raw_a,
                    Some(raw_b),
                    self.quality_neural.next_seen,
                )
            }) {
                if let Err(e) = self.promote_pending_2x() {
                    return self.quality_fallback(e, frame, overlay);
                }
            } else if self
                .quality
                .as_ref()
                .is_some_and(|q| !q.pipeline.settings().neural)
            {
                base_a.set_neural(false, false);
                base_b.set_neural(false, false);
            }
        }
        let mut replace = self.quality.as_ref().is_none_or(|q| {
            base_a.requires_pipeline(q.pipeline.settings())
                || base_b.requires_pipeline(q.pipeline.settings())
        });
        if replace
            && let Some(active) = self.quality.as_ref().map(|q| q.pipeline.settings().clone())
            && quality_can_hold_frame(&active, &base_a.settings)
            && quality_can_hold_frame(&active, &base_b.settings)
        {
            let want_settings = if base_a.requires_pipeline(&active) {
                base_a.settings.clone()
            } else {
                base_b.settings.clone()
            };
            if self.can_compile_quality_async(&want_settings, true) {
                self.start_quality_shader_job(want_settings);
                base_a.settings = active.clone();
                base_b.settings = active;
                replace = false;
            }
        }
        if replace {
            self.wait_pending_restore_finalize();
            let (mut k, wanted_net, _) = match self.prepare_quality_key(
                frame_a,
                0,
                allow_gentle_cleanup,
                source_ns,
                reset_peak,
            ) {
                Ok(v) => v,
                Err(e) => return self.quality_fallback(e, frame, overlay),
            };
            let upload_len = match Self::frame_upload_len(frame_a) {
                Ok(n) => n,
                Err(e) => return self.quality_fallback(e, frame, overlay),
            };
            if let Err(e) = self.rebuild_quality_for(&mut k, wanted_net, upload_len) {
                return self.quality_fallback(e, frame, overlay);
            }
        }
        if self
            .quality_neural
            .pending_restore_finalize
            .as_ref()
            .is_some_and(|(r, _)| r.raw == raw_a || r.raw == raw_b)
        {
            self.wait_pending_restore_finalize();
        }
        let grain_opt = self.quality_options.grain;
        let canon_a = self.quality_neural.camera_rife.canonical_pair(pair).0;
        let (mut slot_a, mut slot_b, held, stores) = {
            let q = self.quality.as_ref().unwrap();
            let slot_a = q.find_saved(&base_a, raw_a, raw_a, grain_opt).or_else(|| {
                (canon_a != raw_a)
                    .then(|| q.find_saved(&base_a, canon_a, canon_a, grain_opt))
                    .flatten()
            });
            let slot_b = q.find_saved(&base_b, raw_b, raw_b, grain_opt);
            let s = q.slicer.as_ref();
            let finished = neural_slices::finished(s, raw_b, raw_b);
            (
                slot_a,
                slot_b,
                neural_slices::holds_near(true, false, s.is_some(), slot_b.is_some(), finished),
                finished
                    && slot_b.is_none()
                    && slot_a.is_some_and(|a| {
                        let other = q.pick_saved_slot(raw_b, &[a], true);
                        neural_slices::stores_ahead(q.saved[other].kept(), raw_b)
                    }),
            )
        };
        let need_b = !held;
        if slot_a.is_none() || (slot_b.is_none() && (need_b || stores)) {
            self.wait_pending_restore_finalize();
        }
        let mut dual_cold = false;
        let mut prepared_miss: Option<Restore> = None;
        let f = self.frame;
        if slot_a.is_none() && slot_b.is_none() && need_b {
            let dual_cpu = matches!(frame_a, Frame::Cpu(_)) || matches!(frame_b, Frame::Cpu(_));
            let can_dual = self.quality.as_ref().is_some_and(|q| {
                q.slicer.is_none()
                    && !q.pipeline.shared_dual_slot(dual_cpu)
                    && !base_a.requires_pipeline(q.pipeline.settings())
                    && !base_b.requires_pipeline(q.pipeline.settings())
            });
            if can_dual {
                if let Some(other) = self
                    .quality
                    .as_ref()
                    .unwrap()
                    .dual_slot_frame
                    .filter(|&o| o != f)
                    && let Err(e) = self.wait_slot_fence(other)
                {
                    return self.quality_fallback(rpv_image_vk::Error::Vulkan(e), frame, overlay);
                }
                if let Some(q) = self.quality.as_mut() {
                    q.dual_slot_frame = None;
                }
                if !self.ensure_saved_slot(0, base_a.settings.canvas)
                    || !self.ensure_saved_slot(1, base_a.settings.canvas)
                {
                    return self.draw_quality(frame, None, overlay, allow_gentle_cleanup, hold);
                }
                dual_cold = true;
                slot_a = Some(0);
                slot_b = Some(1);
            } else {
                let (key_a, _, _) = match self.prepare_quality_key(
                    frame_a,
                    0,
                    allow_gentle_cleanup,
                    source_ns,
                    reset_peak,
                ) {
                    Ok(v) => v,
                    Err(e) => return self.quality_fallback(e, frame, overlay),
                };
                let allow_a = self
                    .quality
                    .as_ref()
                    .and_then(|q| q.slicer.as_ref())
                    .is_none_or(|s| s.tracks(raw_a) || !s.tracks(raw_b));
                if let Err(e) = self
                    .restore_saved_sync(frame_a, raw_a, &key_a, 0, source_ns, reset_peak, allow_a)
                {
                    return self.quality_fallback(e, frame, overlay);
                }
                slot_a = Some(0);
            }
        }
        let miss_endpoint = if dual_cold {
            None
        } else {
            let q = self.quality.as_ref().unwrap();
            match (slot_a, slot_b) {
                (None, Some(sb)) => Some((frame_a, raw_a, q.pick_saved_slot(raw_a, &[sb], true))),
                (None, None) => Some((frame_a, raw_a, q.pick_saved_slot(raw_a, &[], true))),
                (Some(sa), None) if need_b || stores => {
                    Some((frame_b, raw_b, q.pick_saved_slot(raw_b, &[sa], true)))
                }
                _ => None,
            }
        };
        if let Some((ep_frame, raw, slot_miss)) = miss_endpoint {
            if !self.ensure_saved_slot(slot_miss, base_a.settings.canvas) {
                return self.draw_quality(frame, None, overlay, allow_gentle_cleanup, hold);
            }
            let (mut key_m, wanted_m, _) = match self.prepare_quality_key(
                ep_frame,
                0,
                allow_gentle_cleanup,
                source_ns,
                reset_peak && slot_a.is_none(),
            ) {
                Ok(v) => v,
                Err(e) => return self.quality_fallback(e, frame, overlay),
            };
            if self
                .quality
                .as_ref()
                .is_some_and(|q| key_m.requires_pipeline(q.pipeline.settings()))
            {
                if let Some(active) = self.quality.as_ref().map(|q| q.pipeline.settings().clone())
                    && quality_can_hold_frame(&active, &key_m.settings)
                    && self.can_compile_quality_async(&key_m.settings, true)
                {
                    self.start_quality_shader_job(key_m.settings.clone());
                    key_m.settings = active;
                } else {
                    let upload_len = match Self::frame_upload_len(ep_frame) {
                        Ok(n) => n,
                        Err(e) => return self.quality_fallback(e, frame, overlay),
                    };
                    if let Err(e) = self.rebuild_quality_for(&mut key_m, wanted_m, upload_len) {
                        return self.quality_fallback(e, frame, overlay);
                    }
                    return self.draw_quality(frame, None, overlay, allow_gentle_cleanup, hold);
                }
            }
            let (ad, uploaded, gpu_wait) = match self.prepare_restore_endpoint(
                ep_frame,
                &key_m,
                false,
                source_ns,
                reset_peak && slot_a.is_none(),
                true,
            ) {
                Ok(v) => v,
                Err(e) => return self.quality_fallback(e, frame, overlay),
            };
            self.uploaded_bytes += uploaded;
            self.quality.as_mut().unwrap().saved[slot_miss].invalidate();
            prepared_miss = Some(Restore {
                slot: slot_miss,
                key: key_m,
                raw,
                adopt: ad,
                wait: gpu_wait,
            });
            if slot_a.is_none() {
                slot_a = Some(slot_miss);
            } else {
                slot_b = Some(slot_miss);
            }
        }
        let fresh = dual_cold || prepared_miss.is_some();
        let reused_synth =
            !fresh && self.quality_neural.camera_rife.last_drawn_synth_id == Some(cs.id);
        let need_encode = !reused_synth
            || self
                .quality
                .as_ref()
                .is_some_and(|q| q.saved_overlay != Some(overlay_token));
        let inline_restore = dual_cold || prepared_miss.as_ref().is_some_and(|r| r.adopt.is_none());
        self.quality_neural.new_picture = inline_restore;
        self.neural_pump(&base_a);
        self.start_ahead();
        self.upload_osd(overlay)?;
        let f = self.frame;
        if let Some(profile) = &mut self.profile {
            profile.collect(&self.device, f)?;
        }
        let Some(index) = self.acquire_image(f)? else {
            return Ok(vec![]);
        };
        let cb = self.cmds[f];
        let image = self.sc.images[index as usize];
        let sa = slot_a.unwrap();
        let sb = if held {
            sa
        } else {
            slot_b.unwrap_or(sa)
        };
        let mut dual_restored: Option<(Restore, Restore)> = None;
        let submit_res: Res<()> = (|| {
            unsafe {
                self.device
                    .reset_command_buffer(cb, vk::CommandBufferResetFlags::empty())?;
                self.device.begin_command_buffer(
                    cb,
                    &vk::CommandBufferBeginInfo::default()
                        .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT),
                )?;
                self.record_subtitle_uploads(cb);
                if let Some(p) = &mut self.profile {
                    p.begin(
                        &self.device,
                        cb,
                        f,
                        self.present_id + 1,
                        fresh,
                        true,
                        need_encode,
                        need_encode,
                    );
                }
                if let Some(p) = &self.profile {
                    p.mark(&self.device, cb, f, 1);
                }
                if dual_cold {
                    self.quality.as_mut().unwrap().pipeline.set_slot(2);
                    self.update_quality_key(&mut base_a, source_ns, reset_peak, true);
                    let r_a = self
                        .prepare_saved_restore(frame_a, raw_a, 0, base_a, source_ns, reset_peak)
                        .map_err(|e| format!("dual endpoint A prepare: {e}"))?;
                    self.record_restore(cb, &r_a)?;
                    self.quality.as_mut().unwrap().pipeline.set_slot(f);
                    self.update_quality_key(&mut base_b, source_ns, false, true);
                    let r_b = self
                        .prepare_saved_restore(frame_b, raw_b, 1, base_b, source_ns, false)
                        .map_err(|e| format!("dual endpoint B prepare: {e}"))?;
                    self.record_restore(cb, &r_b)?;
                    dual_restored = Some((r_a, r_b));
                } else if let Some(r) = &prepared_miss {
                    self.record_restore(cb, r)?;
                }
                if let Some(p) = &self.profile {
                    p.mark(&self.device, cb, f, 2);
                    p.mark(&self.device, cb, f, 3);
                }
                if need_encode {
                    let q = self.quality.as_ref().unwrap();
                    let (linear, view, canvas) = q.pipeline.linear();
                    let settings = q.pipeline.settings();
                    let view_a = q.saved[sa].canvas.as_ref().unwrap().view;
                    let view_b = q.saved[sb].canvas.as_ref().unwrap().view;
                    let fp16 = q.pipeline.linear_format() == vk::Format::R16G16B16A16_SFLOAT;
                    barrier(
                        &self.device,
                        cb,
                        linear,
                        (
                            vk::ImageLayout::UNDEFINED,
                            vk::PipelineStageFlags2::ALL_COMMANDS,
                            vk::AccessFlags2::MEMORY_READ | vk::AccessFlags2::MEMORY_WRITE,
                        ),
                        (
                            vk::ImageLayout::GENERAL,
                            vk::PipelineStageFlags2::COMPUTE_SHADER,
                            vk::AccessFlags2::SHADER_WRITE,
                        ),
                    );
                    let shared = self
                        .quality_neural
                        .shared_rife
                        .as_mut()
                        .ok_or("missing shared rife")?;
                    let cr = &mut self.quality_neural.camera_rife;
                    let run_gen = cr.generation;
                    if !held {
                        if let Some((p, t_pred)) = cr.half1_done.take()
                            && cr.matches_active_pair(p)
                            && (t_pred - cs.t).abs() <= 0.03
                        {
                            let (_, half2) = shared.rife.instant_flow_split_steps();
                            shared
                                .rife
                                .record_instant_range(run_gen, cb, t_pred, half2)?;
                            cr.half1_gen = cr.half1_gen.wrapping_add(1);
                            cr.last_was_sliced = true;
                        } else {
                            cr.half1_gen = cr.half1_gen.wrapping_add(1);
                            shared.rife.record_instant(run_gen, cb, cs.t)?;
                            cr.last_was_sliced = false;
                        }
                    }
                    let target = camera_rife::canvas_target(
                        view_a,
                        view_b,
                        view,
                        fp16,
                        canvas,
                        settings.origin,
                        settings.output,
                        settings.target.black_nits as f32,
                        settings.target.peak_nits as f32,
                        need_b,
                    );
                    shared.rife.record_final_canvas(run_gen, cb, &target)?;
                }
                if let Some(p) = &self.profile {
                    p.mark(&self.device, cb, f, 4);
                }
                if need_encode {
                    let q = self.quality.as_mut().unwrap();
                    let (linear, view, _) = q.pipeline.linear();
                    q.pipeline.record_dither_id(cb, cs.id)?;
                    if self.has_linear_overlay(overlay) {
                        self.draw_osd(cb, linear, view, overlay.is_some())?;
                    }
                    self.quality.as_ref().unwrap().pipeline.record_encode(cb)?;
                }
                if let Some(p) = &self.profile {
                    p.mark(&self.device, cb, f, 5);
                }
                self.blit_and_present_setup(cb, image, index, overlay.is_some())?;
                if let Some(p) = &self.profile {
                    p.mark(&self.device, cb, f, 6);
                }
                self.device.end_command_buffer(cb)?;
                let mut waits = vec![
                    vk::SemaphoreSubmitInfo::default()
                        .semaphore(self.acquired[f])
                        .stage_mask(vk::PipelineStageFlags2::TRANSFER),
                ];
                if let Some((r_a, r_b)) = &dual_restored {
                    if let Some(g) = &r_a.wait {
                        waits.push(
                            vk::SemaphoreSubmitInfo::default()
                                .semaphore(g.ready.0)
                                .value(g.ready.1)
                                .stage_mask(vk::PipelineStageFlags2::COMPUTE_SHADER),
                        );
                    }
                    if let Some(g) = &r_b.wait {
                        waits.push(
                            vk::SemaphoreSubmitInfo::default()
                                .semaphore(g.ready.0)
                                .value(g.ready.1)
                                .stage_mask(vk::PipelineStageFlags2::COMPUTE_SHADER),
                        );
                    }
                }
                if let Some(g) = prepared_miss.as_ref().and_then(|r| r.wait.as_ref()) {
                    waits.push(
                        vk::SemaphoreSubmitInfo::default()
                            .semaphore(g.ready.0)
                            .value(g.ready.1)
                            .stage_mask(vk::PipelineStageFlags2::COMPUTE_SHADER),
                    );
                }
                let signals = [vk::SemaphoreSubmitInfo::default()
                    .semaphore(self.sc.render_done[index as usize])
                    .stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS)];
                let cbs = [vk::CommandBufferSubmitInfo::default().command_buffer(cb)];
                self.reset_and_submit_slot(
                    f,
                    &[vk::SubmitInfo2::default()
                        .wait_semaphore_infos(&waits)
                        .signal_semaphore_infos(&signals)
                        .command_buffer_infos(&cbs)],
                )?;
            }
            Ok(())
        })();
        if let Err(err) = submit_res {
            self.recycle_acquired_semaphore(f);
            return Err(err);
        }
        self.overlay_dirty = false;
        self.commit_subtitle_uploads();
        if let Some((r_a, r_b)) = dual_restored {
            self.commit_restore(f, r_a, source_ns);
            self.commit_restore(f, r_b, source_ns);
            self.quality.as_mut().unwrap().dual_slot_frame = Some(f);
        }
        if let Some(r) = prepared_miss {
            self.commit_restore(f, r, source_ns);
        }
        let q = self.quality.as_mut().unwrap();
        q.show_saved(sa);
        if need_b {
            q.show_saved(sb);
        }
        q.encoded_id = None;
        if need_encode {
            q.saved_overlay = Some(overlay_token);
            q.last_synth_id = None;
            self.quality_neural.camera_rife.last_drawn_synth_id = (!held).then_some(cs.id);
        }
        self.video_pts = Some(cs.pts);
        self.frame = (f + 1) % FRAMES_IN_FLIGHT;
        self.present(index)
    }

    unsafe fn blit_and_present_setup(
        &self,
        cb: vk::CommandBuffer,
        image: vk::Image,
        index: u32,
        has_interface: bool,
    ) -> Res<()> {
        unsafe {
            barrier(
                &self.device,
                cb,
                image,
                (
                    vk::ImageLayout::UNDEFINED,
                    vk::PipelineStageFlags2::TRANSFER,
                    vk::AccessFlags2::NONE,
                ),
                (
                    vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                    vk::PipelineStageFlags2::TRANSFER,
                    vk::AccessFlags2::TRANSFER_WRITE,
                ),
            );
            let layers = vk::ImageSubresourceLayers::default()
                .aspect_mask(vk::ImageAspectFlags::COLOR)
                .layer_count(1);
            let end = vk::Offset3D {
                x: self.sc.extent.width as i32,
                y: self.sc.extent.height as i32,
                z: 1,
            };
            let (enc_img, enc_fmt, enc_ext) = self.quality.as_ref().unwrap().pipeline.encoded();
            if enc_fmt == self.sc.format && enc_ext == [self.sc.extent.width, self.sc.extent.height]
            {
                self.device.cmd_copy_image(
                    cb,
                    enc_img,
                    vk::ImageLayout::GENERAL,
                    image,
                    vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                    &[vk::ImageCopy::default()
                        .src_subresource(layers)
                        .dst_subresource(layers)
                        .extent(vk::Extent3D {
                            width: self.sc.extent.width,
                            height: self.sc.extent.height,
                            depth: 1,
                        })],
                );
            } else {
                self.device.cmd_blit_image(
                    cb,
                    enc_img,
                    vk::ImageLayout::GENERAL,
                    image,
                    vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                    &[vk::ImageBlit::default()
                        .src_subresource(layers)
                        .dst_subresource(layers)
                        .src_offsets([vk::Offset3D::default(), end])
                        .dst_offsets([vk::Offset3D::default(), end])],
                    vk::Filter::NEAREST,
                );
            }
            let transitioned = has_interface
                && self.interface_after_encode()
                && self.draw_interface(cb, image, self.sc.views[index as usize])?;
            if !transitioned {
                barrier(
                    &self.device,
                    cb,
                    image,
                    (
                        vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                        vk::PipelineStageFlags2::TRANSFER,
                        vk::AccessFlags2::TRANSFER_WRITE,
                    ),
                    (
                        vk::ImageLayout::PRESENT_SRC_KHR,
                        vk::PipelineStageFlags2::NONE,
                        vk::AccessFlags2::NONE,
                    ),
                );
            }
        }
        Ok(())
    }
}
impl Quality {
    fn cache_picture(&self) -> Option<u64> {
        self.cache.picture()
    }
    /// Whether the interface is drawn on both halves of the A/B curtain: its pipeline takes
    /// one float format, and a scale in two passes leaves the original in the other.
    fn halves_match(&self) -> bool {
        self.ab_baseline
            .as_ref()
            .is_none_or(|b| b.pipeline.linear_format() == self.pipeline.linear_format())
    }
    /// The file's own picture beside the A/B curtain and the curtain's column, when the
    /// picture last encoded has one.
    pub(super) fn curtain(&self) -> Option<(&Pipeline, u32)> {
        let (_, split) = self.ab_encoded?;
        Some((&self.ab_baseline.as_ref()?.pipeline, split))
    }
    /// The kept canvas, before the subtitles and the interface, of the picture on screen; of
    /// the file's own picture beside it when an interpolated one is up.
    pub(super) fn clean_slot(&self) -> Option<usize> {
        let extent = self.pipeline.linear().2;
        let fits = |s: &SavedSlot| s.canvas.as_ref().is_some_and(|c| c.extent == extent);
        if self.clean_copies > 0 {
            return self.saved[..self.clean_copies]
                .iter()
                .all(fits)
                .then_some(0);
        }
        self.saved.iter().position(|s| {
            self.clean_kept
                && fits(s)
                && match self.encoded_id {
                    Some(id) => {
                        s.kept().is_some_and(|k| k.raw == id)
                            || s.key.as_ref().is_some_and(|k| k.picture == id)
                    }
                    None => s.kept().is_some_and(|k| k.shown == Some(self.saved_tick)),
                }
        })
    }
    pub(super) fn rendered_canvas(&self) -> Option<(vk::Image, vk::Format, [u32; 2])> {
        (self.encoded_id.is_some()
            || self.last_synth_id.is_some()
            || self.cache.picture().is_some())
        .then(|| self.pipeline.encoded())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum OomStep {
    /// Step 1: release RIFE (`Completa` -> `Câmera`), keeping restoration on.
    DropPaired,
    /// Step 2: release neural restoration plan, falling back to classic restoration.
    DropNeural,
    /// Step 3: fall back to the compatibility renderer (never exit on OOM).
    CompatibilityFallback,
}

pub(super) fn is_oom(error: &rpv_image_vk::Error) -> bool {
    matches!(
        error,
        rpv_image_vk::Error::Vulkan(
            vk::Result::ERROR_OUT_OF_DEVICE_MEMORY | vk::Result::ERROR_OUT_OF_HOST_MEMORY
        )
    )
}

/// Fatal Vulkan/guard errors (`ERROR_DEVICE_LOST`, etc.) still propagate; OOM degrades gracefully.
pub(super) fn is_fatal_quality_error(error: &rpv_image_vk::Error) -> bool {
    matches!(error, rpv_image_vk::Error::Guard(_))
        || (matches!(error, rpv_image_vk::Error::Vulkan(_)) && !is_oom(error))
}

pub(super) fn quality_sync_open_forced() -> bool {
    std::env::var_os("RPV_QUALITY_SYNC_OPEN").as_deref() == Some(std::ffi::OsStr::new("1"))
        || std::env::var_os("RPV_PROOF_DUMP").is_some()
        || std::env::var_os("RPV_INTERP_DUMP_ENCODED").is_some()
        || std::env::var_os("RPV_INTERP_DUMP_PTS").is_some()
        || std::env::var_os("RPV_INTERP_DUMP_EVERY").is_some()
        || std::env::var_os("RPV_RIFE2X_DUMP").is_some()
        || std::env::var_os("RPV_STEADY_DUMP").is_some()
}

/// Whether an already-live `Quality` graph can safely draw `wanted` frames while `wanted`'s
/// shaders compile in the background (preventing freezes or raw `VideoGpu` flashes on preset
/// switches).
pub(super) fn quality_can_hold_frame(active: &Settings, wanted: &Settings) -> bool {
    active.source == wanted.source
        && active.output == wanted.output
        && active.canvas == wanted.canvas
        && active.target == wanted.target
        && active.color == wanted.color
        && active.origin == wanted.origin
        && active.linear_fp16 == wanted.linear_fp16
}

pub(super) fn should_compile_quality_async(
    has_ctx: bool,
    output_hdr: bool,
    has_live_quality: bool,
    cached_or_prepared: bool,
    failed_same: bool,
    sync_forced: bool,
) -> bool {
    if !has_ctx || cached_or_prepared || failed_same || sync_forced {
        return false;
    }
    if output_hdr {
        return has_live_quality;
    }
    true
}

fn next_oom_step(has_paired: bool, has_neural: bool) -> OomStep {
    if has_paired {
        OomStep::DropPaired
    } else if has_neural {
        OomStep::DropNeural
    } else {
        OomStep::CompatibilityFallback
    }
}

fn build_settled<T, E>(
    key: &mut Key,
    wanted: Option<Net>,
    no_room: &mut Vec<(Net, [u32; 2], [u32; 2])>,
    edge_blocked: &mut Option<([u32; 2], [u32; 2])>,
    is_fatal: impl Fn(&E) -> bool,
    mut build: impl FnMut(&Key, bool) -> std::result::Result<T, E>,
) -> std::result::Result<T, E> {
    let mut built = build(key, true);
    if built.as_ref().is_err_and(&is_fatal) {
        return built;
    }
    if built.is_err() && key.settings.neural {
        if let Some(net) = wanted {
            let [w, h] = key.settings.source.extent;
            neural::say_once(format!("network off at {w}x{h}, the picture did not fit"));
            let entry = (net, key.settings.source.extent, key.settings.canvas);
            if !no_room.contains(&entry) {
                no_room.push(entry);
            }
        }
        key.set_neural(false, false);
        built = build(key, false);
        if built.as_ref().is_err_and(&is_fatal) {
            return built;
        }
    }
    if built.is_err() && key.settings.edge {
        // The 2x picture did not fit the budget: keep the normal path for this geometry rather
        // than the compatibility renderer.
        *edge_blocked = Some((key.settings.source.visible, key.settings.canvas));
        key.forbid_edge();
        built = build(key, false);
    }
    built
}

// All presentation fences have completed before reaching this replacement.
// Build the new graph before discarding a valid previous one so non-OOM failures leave `slot`
// intact; only on OOM while an old graph holds VRAM do we release it first and retry once.
fn replace_completed<T, E>(
    slot: &mut Option<T>,
    is_oom_err: impl Fn(&E) -> bool,
    mut create: impl FnMut() -> std::result::Result<T, E>,
) -> std::result::Result<(), E> {
    match create() {
        Ok(new) => {
            *slot = Some(new);
            Ok(())
        }
        Err(e) if is_oom_err(&e) && slot.is_some() => {
            drop(slot.take());
            *slot = Some(create()?);
            Ok(())
        }
        Err(e) => Err(e),
    }
}
#[cfg(test)]
#[allow(clippy::items_after_test_module)]
mod tests {
    use super::*;
    use rpv::plan_cost;
    use std::cell::Cell;
    fn big_key(source: [u32; 2], canvas: [u32; 2]) -> Key {
        use rpv_core::{ColorInfo, PixelFormat, VideoFrame, VideoFrameParts};
        let f = Frame::Cpu(VideoFrame::new(VideoFrameParts {
            pts: 0,
            width: source[0],
            height: source[1],
            format: PixelFormat::Yuv420p,
            color: ColorInfo {
                matrix: 1,
                primaries: 1,
                transfer: 1,
                full_range: false,
            },
            planes: vec![],
        }));
        image_quality::request(&f, canvas, 0).unwrap()
    }
    #[test]
    fn frame_upload_len_returns_exact_10bit_yuv420_bytes() {
        use rpv_core::{ColorInfo, PixelFormat, Plane, VideoFrame, VideoFrameParts};
        let (w, h) = (1920usize, 1080usize);
        let cw = w / 2;
        let ch = h / 2;
        let f = Frame::Cpu(VideoFrame::new(VideoFrameParts {
            pts: 0,
            width: w as u32,
            height: h as u32,
            format: PixelFormat::Yuv420p10,
            color: ColorInfo {
                matrix: 1,
                primaries: 1,
                transfer: 1,
                full_range: false,
            },
            planes: vec![
                Plane {
                    data: vec![0u8; w * 2 * h],
                    stride: w * 2,
                },
                Plane {
                    data: vec![0u8; cw * 2 * ch],
                    stride: cw * 2,
                },
                Plane {
                    data: vec![0u8; cw * 2 * ch],
                    stride: cw * 2,
                },
            ],
        }));
        assert_eq!(Gpu::frame_upload_len(&f).unwrap(), 6_220_800);
    }
    #[test]
    fn pick_saved_slot_for_respects_exclusions_and_three_slot_ring() {
        let k = |raw: u64, shown: Option<u64>| {
            Some(Kept {
                raw,
                shown,
                network: true,
            })
        };
        // Prefers matching raw when unexcluded.
        assert_eq!(
            pick_saved_slot_for([k(1, Some(1)), k(2, Some(2)), k(3, Some(3))], 2, &[0], true),
            1
        );
        // Prefers empty slot over evicting shown ones.
        assert_eq!(
            pick_saved_slot_for([k(1, Some(1)), k(2, Some(2)), None], 9, &[0, 1], true),
            2
        );
        // Evicts oldest shown slot among unexcluded slots, never an unshown picture.
        assert_eq!(
            pick_saved_slot_for([k(1, Some(5)), k(2, None), k(3, Some(2))], 9, &[0], true),
            2
        );
        // Respects allow_third=false and never underflows when exclude contains 2.
        assert_eq!(
            pick_saved_slot_for(
                [k(1, Some(5)), k(2, Some(3)), k(3, Some(1))],
                9,
                &[2],
                false
            ),
            1
        );
    }
    #[test]
    fn dual_endpoints_keep_the_selected_pipeline_when_a_2x_plan_arrives() {
        let a = big_key([1920, 1080], [2560, 1440]);
        let b = big_key([1920, 1080], [2560, 1440]);
        assert!(!a.settings.neural && !a.settings.edge);
        let ready = Some(Net::Restore2xAnime);
        let mut a_now = a.clone();
        let mut b_now = b;
        apply_neural_decision(&mut a_now, None, true);
        apply_neural_decision(&mut b_now, ready, true);
        assert!(!a_now.requires_pipeline(&a.settings));
        assert!(!b_now.requires_pipeline(&a.settings));
        apply_neural_decision(&mut b_now, ready, false);
        assert!(b_now.settings.neural && b_now.settings.edge);
        assert!(b_now.requires_pipeline(&a.settings));
    }

    #[test]
    fn a_plan_that_cannot_keep_up_forgets_its_cached_costs() {
        // The restoration and the paired refusals on "could not keep up" share this helper.
        let dir = std::env::temp_dir().join(format!("rpv-forget-costs-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("entry");
        std::fs::write(&path, b"costs").unwrap();
        let mut entry = Some(path.clone());
        forget_costs(&mut entry);
        assert!(entry.is_none());
        assert!(!path.exists());
        // Measured, not cached: nothing to remove.
        let mut measured = None;
        forget_costs(&mut measured);
        assert!(measured.is_none());
        let _ = std::fs::remove_dir(&dir);
    }
    #[test]
    fn complete_motion_beside_the_larger_2x_network_runs_as_camera_mode_even_when_it_fits() {
        // 640x360 anime at 24 fps on 165 Hz: the larger 2x network (~2.8 ms) and RIFE fit one
        // unified cut, yet "all" beside that network runs as the camera mode.
        let (draws, present) = (Some(6), Some(6_060_606));
        let rife = vec![1.9 / 162.0; 162];
        let state = |net| {
            let mut n = NeuralState::new(neural::NeuralKey::Off);
            n.restoration = Some(true);
            n.decided = Some((net, [640, 360]));
            n.costs = vec![2.8 / 18.0; 18];
            (n.frame_draws, n.present_ns) = (draws, present);
            n
        };
        let fits =
            neural_slices::unified_cut(&state(Net::Restore2xAnime).costs, &rife, draws, present);
        assert!(fits.is_some(), "the scenario fits a unified cut");
        // The larger 2x network: no unified cut, Completa struck through, camera mode beside it.
        let sd = state(Net::Restore2xAnimeSd);
        assert_eq!(Gpu::co_cut(&sd, &rife, draws, present), None);
        assert_eq!(Gpu::co_fits_from_state(&sd), Some(false));
        let beside = neural::rife2x_beside_unified(sd.restoration, Gpu::co_fits_from_state(&sd));
        assert_eq!(beside, neural::Beside::Off);
        assert_eq!(
            neural::interp_beside(sd.decided, &[], rpv::interp::Mode::All),
            rpv::interp::Mode::Camera
        );
        // The 2x and 1x networks: the unified cut as before, bit for bit.
        for net in [Net::Restore2xAnime, Net::Restore1xAnime] {
            let n = state(net);
            assert_eq!(Gpu::co_cut(&n, &rife, draws, present), fits);
            assert_eq!(
                Gpu::co_fits_from_state(&n),
                None,
                "no plan yet: waits, as before"
            );
        }
    }

    #[test]
    fn a_fresh_paired_measurement_is_measured_again_after_give_up() {
        let root = std::env::temp_dir().join(format!("rpv-forget-fresh-{}", std::process::id()));
        let pair = (
            plan_cost::Cache::new(root.clone()),
            plan_cost::Key {
                model: [0; 32],
                extent: [1920, 1080],
                precision: rpv_nn::Precision::Int8,
                device: "test".into(),
                driver: 0,
                shaders: [0; 32],
                plan_layout: [0; 32],
                paired: true,
            },
        );
        let measure =
            |ms| plan_cost::paired_costs(Some(&pair), 1, 3.0, || Ok::<_, ()>(vec![ms])).unwrap();
        let mut fresh = measure(1.0);
        assert!(!fresh.cached && fresh.path.is_some());
        forget_costs(&mut fresh.path);
        let again = measure(2.0);
        assert!(!again.cached);
        assert_eq!(again.steps, vec![2.0]);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_network_plan_that_does_not_fit_ends_classic_with_image_quality_on() {
        // 4K to 1440p with the 1x network: the hold buffer and the second upload do not fit
        // the 256 MiB budget; the build must end in the classic plan, not an error.
        let mut key = big_key([3840, 2160], [2560, 1440]);
        let upload = 24_883_200u64;
        assert!(key.set_neural(true, false));
        let (mut refused, mut blocked) = (vec![], None);
        let mut tries = vec![];
        let built = build_settled(
            &mut key,
            Some(Net::Restore1xAnime),
            &mut refused,
            &mut blocked,
            is_fatal_quality_error,
            |k, with_net| {
                tries.push((k.settings.neural, with_net));
                Plan::new(k.settings.clone(), upload)
            },
        );
        let plan = built.expect("image-quality survives");
        assert!(!plan.settings().neural && !key.settings.neural);
        assert_eq!(tries, vec![(true, true), (false, false)]);
        assert_eq!(
            refused,
            vec![(Net::Restore1xAnime, [3840, 2160], [2560, 1440])]
        );
        assert_eq!(blocked, None, "the edge stage was never the problem");
        // A network that fits builds at once and refuses nothing.
        let mut key = big_key([1920, 1080], [2560, 1440]);
        assert!(key.set_neural(true, false));
        let (mut refused, mut blocked) = (vec![], None);
        let plan = build_settled(
            &mut key,
            Some(Net::Restore1xAnime),
            &mut refused,
            &mut blocked,
            is_fatal_quality_error,
            |k, _| Plan::new(k.settings.clone(), 3_110_400),
        )
        .unwrap();
        assert!(plan.settings().neural && refused.is_empty());
    }
    #[test]
    fn the_2x_network_at_1080_lines_builds_and_a_refused_allocation_falls_to_the_1x() {
        // 1080p on 1440p and 4K: the 2x plan fits its ceiling and builds at once.
        for canvas in [[2560, 1440], [3840, 2160]] {
            let mut key = big_key([1920, 1080], canvas);
            assert!(key.set_neural(true, true));
            let (mut refused, mut blocked) = (vec![], None);
            let plan = build_settled(
                &mut key,
                Some(Net::Restore2xAnime),
                &mut refused,
                &mut blocked,
                is_fatal_quality_error,
                |k, _| Plan::new(k.settings.clone(), 6_220_800),
            )
            .unwrap();
            assert!(plan.neural_2x(), "{canvas:?}");
            assert!(refused.is_empty() && blocked.is_none());
        }
        // A card that cannot allocate the 2x picture: the network is refused for this size
        // (the next decision takes the 1x candidate), the picture goes on classic meanwhile,
        // and the edge stage is not blocked for the geometry.
        let mut key = big_key([1920, 1080], [2560, 1440]);
        assert!(key.set_neural(true, true));
        let (mut refused, mut blocked) = (vec![], None);
        let mut tries = vec![];
        let built = build_settled(
            &mut key,
            Some(Net::Restore2xAnime),
            &mut refused,
            &mut blocked,
            is_fatal_quality_error,
            |k, with_net| {
                tries.push((k.settings.neural, k.settings.edge, with_net));
                if with_net {
                    Err(rpv_image_vk::Error::Invalid("out of device memory"))
                } else {
                    Plan::new(k.settings.clone(), 6_220_800)
                }
            },
        );
        let plan = built.expect("image-quality survives");
        assert!(!plan.neural());
        assert_eq!(tries[0], (true, true, true));
        assert_eq!(tries.len(), 2);
        assert_eq!(
            refused,
            vec![(Net::Restore2xAnime, [1920, 1080], [2560, 1440])]
        );
        assert_eq!(blocked, None);
        // Fused Pass 14 + Pass 1 H fits 1080p 2x onto a 3440x1935 canvas; above 4K (4096x2304)
        // exceeds the neural ceiling and falls back cleanly to classic (`1x` on the next choice).
        let mut key = big_key([1920, 1080], [3440, 1935]);
        assert!(key.set_neural(true, true));
        let (mut refused, mut blocked) = (vec![], None);
        let plan = build_settled(
            &mut key,
            Some(Net::Restore2xAnime),
            &mut refused,
            &mut blocked,
            is_fatal_quality_error,
            |k, _| Plan::new(k.settings.clone(), 6_220_800),
        )
        .unwrap();
        assert!(plan.neural_2x());
        assert!(refused.is_empty());

        let mut key = big_key([1920, 1080], [4096, 2304]);
        assert!(key.set_neural(true, true));
        let (mut refused, mut blocked) = (vec![], None);
        let plan = build_settled(
            &mut key,
            Some(Net::Restore2xAnime),
            &mut refused,
            &mut blocked,
            is_fatal_quality_error,
            |k, _| Plan::new(k.settings.clone(), 6_220_800),
        )
        .unwrap();
        assert!(!plan.neural());
        assert_eq!(
            refused,
            vec![(Net::Restore2xAnime, [1920, 1080], [4096, 2304])]
        );
    }
    #[test]
    fn the_overlays_keep_a_pipeline_for_both_canvases_the_2x_switches_between() {
        // Fused Pass 14 + Pass 1 H keeps 2x `linear_index == 1` in fp16 alongside classic 1440p;
        // separable 2D downscaling stays fp32, so the OSD/subtitle prebuilt pair still covers both.
        let fmt = |p: &Plan| {
            if p.linear_fp16() {
                vk::Format::R16G16B16A16_SFLOAT
            } else {
                vk::Format::R32G32B32A32_SFLOAT
            }
        };
        let mut key = big_key([1920, 1080], [2560, 1440]);
        key.settings.linear_fp16 = true;
        let classic = Plan::new(key.settings.clone(), 6_220_800).unwrap();
        assert!(key.set_neural(true, true));
        let (mut refused, mut blocked) = (vec![], None);
        let two = build_settled(
            &mut key,
            Some(Net::Restore2xAnime),
            &mut refused,
            &mut blocked,
            is_fatal_quality_error,
            |k, _| Plan::new(k.settings.clone(), 6_220_800),
        )
        .unwrap();
        assert!(two.neural_2x());
        assert_eq!(fmt(&classic), vk::Format::R16G16B16A16_SFLOAT);
        assert_eq!(fmt(&two), vk::Format::R16G16B16A16_SFLOAT);

        let mut down_key = big_key([1920, 1080], [1280, 720]);
        down_key.settings.linear_fp16 = true;
        let down = Plan::new(down_key.settings.clone(), 6_220_800).unwrap();
        assert_eq!(fmt(&down), vk::Format::R32G32B32A32_SFLOAT);
        assert_eq!(super::super::osd::other_linear(fmt(&two)), Some(fmt(&down)));
        assert_eq!(super::super::osd::other_linear(fmt(&down)), Some(fmt(&two)));
    }
    #[test]
    fn resize_never_coexists_with_the_previous_full_budget_graph() {
        struct Allocation<'a>(&'a Cell<u64>, u32);
        impl Drop for Allocation<'_> {
            fn drop(&mut self) {
                self.0.set(self.0.get() - 256);
            }
        }
        let used = Cell::new(256);
        let mut slot = Some(Allocation(&used, 1));
        // Non-OOM failure preserves the existing valid graph intact.
        let err = replace_completed(
            &mut slot,
            is_oom,
            || -> std::result::Result<Allocation<'_>, rpv_image_vk::Error> {
                Err(rpv_image_vk::Error::Invalid("bad format"))
            },
        );
        assert!(err.is_err());
        assert_eq!(slot.as_ref().map(|a| a.1), Some(1));
        assert_eq!(used.get(), 256);

        // Tight-VRAM OOM drops the old graph before retrying so full-budget graphs never coexist.
        replace_completed(&mut slot, is_oom, || {
            if used.get() + 256 > 256 {
                return Err(rpv_image_vk::Error::Vulkan(
                    vk::Result::ERROR_OUT_OF_DEVICE_MEMORY,
                ));
            }
            used.set(used.get() + 256);
            Ok(Allocation(&used, 2))
        })
        .unwrap();
        assert_eq!(slot.as_ref().map(|a| a.1), Some(2));
        assert_eq!(used.get(), 256);
        drop(slot);
        assert_eq!(used.get(), 0);
    }

    #[test]
    fn oom_ladder_drops_paired_then_neural_then_compat_while_device_lost_is_fatal() {
        let oom = rpv_image_vk::Error::Vulkan(vk::Result::ERROR_OUT_OF_DEVICE_MEMORY);
        let host_oom = rpv_image_vk::Error::Vulkan(vk::Result::ERROR_OUT_OF_HOST_MEMORY);
        let lost = rpv_image_vk::Error::Vulkan(vk::Result::ERROR_DEVICE_LOST);
        assert!(is_oom(&oom) && !is_fatal_quality_error(&oom));
        assert!(is_oom(&host_oom) && !is_fatal_quality_error(&host_oom));
        assert!(!is_oom(&lost) && is_fatal_quality_error(&lost));

        // 3-step ladder priority: restoration always beats interpolation.
        let (mut has_paired, mut has_neural) = (true, true);
        let mut steps = Vec::new();
        loop {
            let step = next_oom_step(has_paired, has_neural);
            steps.push(step);
            match step {
                OomStep::DropPaired => has_paired = false,
                OomStep::DropNeural => has_neural = false,
                OomStep::CompatibilityFallback => break,
            }
        }
        assert_eq!(
            steps,
            vec![
                OomStep::DropPaired,
                OomStep::DropNeural,
                OomStep::CompatibilityFallback,
            ]
        );

        // ERROR_DEVICE_LOST short-circuits `build_settled` immediately without retry.
        let mut key = big_key([1920, 1080], [2560, 1440]);
        assert!(key.set_neural(true, true));
        let (mut refused, mut blocked) = (vec![], None);
        let mut calls = 0usize;
        let res: ImageResult<()> = build_settled(
            &mut key,
            Some(Net::Restore2xAnime),
            &mut refused,
            &mut blocked,
            is_fatal_quality_error,
            |_, _| {
                calls += 1;
                Err(rpv_image_vk::Error::Vulkan(vk::Result::ERROR_DEVICE_LOST))
            },
        );
        assert!(matches!(
            res,
            Err(rpv_image_vk::Error::Vulkan(vk::Result::ERROR_DEVICE_LOST))
        ));
        assert_eq!(calls, 1, "DEVICE_LOST must never be retried or downgraded");
        assert!(refused.is_empty() && blocked.is_none());
    }

    #[test]
    fn etapa32_plan_matches_decided_rejects_stale_plan() {
        let p = Some((Net::Restore1xAnime, [1280, 720]));
        assert!(plan_entry_matches_decided(
            p,
            Some((Net::Restore1xAnime, [1280, 720]))
        ));
        assert!(!plan_entry_matches_decided(p, None));
        assert!(!plan_entry_matches_decided(
            p,
            Some((Net::Restore2xAnime, [1280, 720]))
        ));
        assert!(!plan_entry_matches_decided(
            p,
            Some((Net::Restore1xAnime, [1920, 1080]))
        ));
        assert!(!plan_entry_matches_decided(
            None,
            Some((Net::Restore1xAnime, [1280, 720]))
        ));
        // `co_fits_from_state` waits (`None`) when `plans` is missing or mismatched.
        let mut n = NeuralState::new(neural::NeuralKey::Off);
        n.decided = Some((Net::Restore1xAnime, [1280, 720]));
        n.frame_draws = Some(6);
        n.present_ns = Some(6_060_606);
        assert_eq!(Gpu::co_fits_from_state(&n), None);
        assert_eq!(Gpu::co_net(&n), Some(Net::Restore1xAnime));
    }

    #[test]
    fn failed_slice_wait_preserves_the_graph_only_for_a_cancelled_mode_change() {
        let pending = Some((0, SliceOwner::Restore));
        let mut slots = SliceSlots {
            cmds: Vec::new(),
            fences: vec![vk::Fence::null(); SLICE_SLOTS],
            next: 1,
            pending,
            waitable: [true, false, false],
        };
        let fail = |fences: &[vk::Fence]| {
            assert_eq!(fences.len(), 1);
            Err(vk::Result::ERROR_DEVICE_LOST)
        };
        assert_eq!(
            slots.wait_then_take(true, fail),
            Err(vk::Result::ERROR_DEVICE_LOST)
        );
        assert_eq!(slots.pending, pending);
        assert_eq!(slots.wait_then_take(false, fail), Ok(pending));
        assert_eq!(slots.pending, None);
    }

    #[test]
    fn paired_pending_abandon_drains_before_next_push() {
        let mut pending_abandon = true;
        let mut generation = 1u64;
        let mut admitted = true;
        let mut abandons_before_push = 0u32;
        let mut abandons_after_push = 0u32;

        // paired_start_at drains before pushing the next generation.
        apply_pending_abandon(&mut pending_abandon, || {
            admitted = false;
            abandons_before_push += 1;
        });
        assert!(!pending_abandon);
        assert!(!admitted);
        assert_eq!(abandons_before_push, 1);

        // Next push starts a new admitted generation.
        generation += 1;
        admitted = true;

        // Subsequent drains in paired_after_draw / paired_submit are no-ops.
        apply_pending_abandon(&mut pending_abandon, || {
            admitted = false;
            abandons_after_push += 1;
        });
        apply_pending_abandon(&mut pending_abandon, || {
            admitted = false;
            abandons_after_push += 1;
        });

        assert_eq!(generation, 2);
        assert!(admitted);
        assert_eq!(abandons_after_push, 0);
    }

    #[test]
    fn etapa32_no_room_scoped_by_canvas_and_debounced_on_shrink() {
        use std::time::{Duration, Instant};
        let mut n = NeuralState::new(neural::NeuralKey::Off);
        let src = [1920, 1080];
        n.note_no_room(Net::Restore2xAnime, src, [3840, 2160]);
        assert!(n.is_no_room(Net::Restore2xAnime, src, [3840, 2160]));
        assert!(
            !n.is_no_room(Net::Restore2xAnime, src, [2560, 1440]),
            "smaller canvas is not blocked by 4K NoRoom"
        );
        assert!(!n.is_no_room(Net::Restore1xAnime, src, [3840, 2160]));
        let t0 = Instant::now();
        // Growing never schedules a clear.
        n.on_window_resize([2560, 1440], [3840, 2160], t0);
        assert!(!n.poll_no_room_debounce(t0 + Duration::from_millis(500)));
        assert!(n.is_no_room(Net::Restore2xAnime, src, [3840, 2160]));
        // Shrinking schedules a 250 ms settle debounce.
        n.on_window_resize([3840, 2160], [2560, 1440], t0);
        assert!(!n.poll_no_room_debounce(t0 + Duration::from_millis(249)));
        assert!(n.is_no_room(Net::Restore2xAnime, src, [3840, 2160]));
        // A second shrink pushes the deadline forward.
        n.on_window_resize([2560, 1440], [1920, 1080], t0 + Duration::from_millis(200));
        assert!(!n.poll_no_room_debounce(t0 + Duration::from_millis(400)));
        assert!(n.poll_no_room_debounce(t0 + Duration::from_millis(450)));
        assert!(n.no_room.is_empty());
    }

    const FULL: rpv::stats::EngineReason = rpv::stats::EngineReason::OutOfMemory;
    const MIB: u64 = 1 << 20;

    /// What a 1080p file opened on a full card leaves, with the sizes its plans asked for.
    fn refused_by_a_full_card() -> NeuralState {
        let src = [1920, 1080];
        let mut n = NeuralState::new(neural::NeuralKey::Off);
        for (net, bytes) in [
            (Net::Restore2xAnime, 298_598_400),
            (Net::Restore1xAnime, 141_004_800),
        ] {
            n.refused.push((net, src, NetOff::Failed(FULL)));
            n.asked.push((Waits::Net(net, src), bytes, None));
        }
        n.camera_rife_failed = Some(FULL);
        n.paired_refused = Some(FULL);
        n.paired_co_refused = true;
        n.asked.push((Waits::Camera, 83_654_720, None));
        n
    }

    #[test]
    fn what_a_full_card_refused_comes_back_with_its_room() {
        use Net::{Restore1xAnime as X1, Restore2xAnime as X2};
        // MiB of room, whether the whole treatment is down too; then whether anything is tried,
        // the networks still refused and whether the in-between pictures still are.
        for (mib, treatment, tried, nets, camera) in [
            (40, false, false, vec![X2, X1], true),
            (100, false, true, vec![X2, X1], false),
            // Room for either one alone: the restoration goes first.
            (140, false, true, vec![X2], true),
            (290, false, true, vec![], true),
            (400, false, true, vec![], false),
            // The treatment carries the others: nothing comes back before it.
            (511, true, false, vec![X2, X1], true),
            (512, true, true, vec![X2, X1], true),
            (512 + 140, true, true, vec![X2], true),
            (512 + 400, true, true, vec![], false),
        ] {
            let mut n = refused_by_a_full_card();
            let now = std::time::Instant::now();
            assert_eq!(n.retry_with_room(now, mib * MIB, treatment), tried, "{mib}");
            let left: Vec<Net> = n.refused.iter().map(|r| r.0).collect();
            assert_eq!(left, nets, "{mib} MiB");
            assert_eq!(n.camera_rife_failed.is_some(), camera, "{mib} MiB");
            assert_eq!(n.paired_refused.is_some(), camera, "{mib} MiB");
            assert_eq!(n.paired_co_refused, camera, "{mib} MiB");
        }
    }

    #[test]
    fn a_full_card_try_that_failed_waits_for_more_room() {
        let (src, canvas) = ([1920, 1080], [2560, 1440]);
        let mut n = NeuralState::new(neural::NeuralKey::Off);
        let start = std::time::Instant::now();
        let at = |s| start + std::time::Duration::from_secs(s);
        n.slow
            .push((Net::Restore1xAnime, src, NetOff::Failed(FULL)));
        n.note_no_room(Net::Restore2xAnime, src, canvas);
        assert!(n.vram_look_due(at(60), false));
        assert!(!n.retry_with_room(at(60), 511 * MIB, false));
        assert!(n.is_no_room(Net::Restore2xAnime, src, canvas));
        assert!(!n.vram_look_due(at(64), false));
        assert!(n.vram_look_due(at(65), false));
        assert!(n.retry_with_room(at(65), 512 * MIB, false));
        assert!(n.slow.is_empty() && n.no_room.is_empty() && !n.picture_full);
        // It fails again with that much: the next try waits half a minute and more room.
        n.note_no_room(Net::Restore2xAnime, src, canvas);
        assert!(!n.vram_look_due(at(94), false));
        assert!(n.vram_look_due(at(95), false));
        assert!(!n.retry_with_room(at(95), 512 * MIB, false));
        assert!(n.vram_look_due(at(100), false));
        assert!(n.retry_with_room(at(100), 640 * MIB, false));
        // That one lasted: the next full card starts over.
        assert!(!n.vram_look_due(at(130), false));
        n.note_no_room(Net::Restore2xAnime, src, canvas);
        assert!(n.vram_look_due(at(135), false));
        assert!(n.retry_with_room(at(135), 512 * MIB, false));
    }

    #[test]
    fn a_failed_try_is_not_repeated_with_the_same_room() {
        // Room of the card, then of one that does not tell it.
        for room in [3 << 30, rpv_nn::NN_BUDGET] {
            let mut n = NeuralState::new(neural::NeuralKey::Off);
            let start = std::time::Instant::now();
            let mut tries = vec![];
            for s in (0..=660).step_by(5) {
                let now = start + std::time::Duration::from_secs(s + 1);
                if n.vram_look_due(now, true) && n.retry_with_room(now, room, true) {
                    tries.push(s);
                }
            }
            assert_eq!(
                tries,
                [0, 300, 600],
                "{room}: no blinking, and never given up"
            );
        }
        let mut n = NeuralState::new(neural::NeuralKey::Off);
        let at = std::time::Instant::now() + std::time::Duration::from_secs(60);
        assert!(n.retry_with_room(at, 3 << 30, true));
        assert!(
            n.retry_with_room(at, (3 << 30) + 128 * MIB, true),
            "more room"
        );
    }

    #[test]
    fn what_came_back_does_not_raise_what_the_others_wait_for() {
        let src = [1920, 1080];
        let mut n = NeuralState::new(neural::NeuralKey::Off);
        let start = std::time::Instant::now();
        let at = |s| start + std::time::Duration::from_secs(s);
        // A network over the most one may take waits for good.
        n.refused
            .push((Net::Restore2xAnime, src, NetOff::Failed(FULL)));
        let what = Waits::Net(Net::Restore2xAnime, src);
        n.asked.push((what, rpv_nn::NN_BUDGET + 1, None));
        assert!(n.retry_with_room(at(1), 600 * MIB, true));
        assert!(n.vram_look_due(at(31), false), "the treatment is back");
        assert!(!n.retry_with_room(at(31), 600 * MIB, false));
        // The card fills again and the same room is back.
        assert!(n.vram_look_due(at(36), true));
        assert!(n.retry_with_room(at(36), 600 * MIB, true));
    }

    #[test]
    fn a_new_file_does_not_wait_for_the_last_one() {
        let (src, canvas) = ([1920, 1080], [2560, 1440]);
        let mut n = refused_by_a_full_card();
        let start = std::time::Instant::now();
        let at = |s| start + std::time::Duration::from_secs(s);
        n.note_no_room(Net::Restore2xAnime, src, canvas);
        assert!(n.retry_with_room(at(1), 700 * MIB, true));
        n.new_file_room(at(2));
        assert!(!n.picture_full && n.no_room.is_empty());
        assert!(n.vram_look_due(at(2), true), "looked at right away");
        assert!(n.retry_with_room(at(2), 700 * MIB, true));
    }

    #[test]
    fn room_brings_back_only_what_a_full_card_refused() {
        use rpv::stats::EngineReason as R;
        let src = [1920, 1080];
        let mut n = NeuralState::new(neural::NeuralKey::Off);
        let start = std::time::Instant::now();
        let at = |s| start + std::time::Duration::from_secs(s);
        n.refused
            .push((Net::Restore2xAnime, src, NetOff::Failed(R::SelfTestFailed)));
        n.slow.push((Net::Restore1xAnime, src, NetOff::Slow));
        // Over the picture's own budget at this window size, however free the card is.
        n.no_room.push((Net::Restore2xAnime, src, [7680, 4320]));
        n.camera_rife_failed = Some(R::Failed);
        assert!(!n.vram_look_due(at(60), false));
        assert!(n.vram_look_due(at(65), true), "the treatment waits");
        assert!(!n.retry_with_room(at(65), 8000 * MIB, false));
        assert_eq!((n.refused.len(), n.slow.len(), n.no_room.len()), (1, 1, 1));
        assert_eq!(n.camera_rife_failed, Some(R::Failed));
        // A plan above the most a network may take never fits, so it is never tried again.
        let mut n = refused_by_a_full_card();
        n.asked[0].1 = rpv_nn::NN_BUDGET + 1;
        assert!(n.retry_with_room(at(0), 8000 * MIB, false));
        assert_eq!(n.refused.len(), 1);
    }

    #[test]
    fn etapa32_peek_active_net_is_pure_and_respects_no_room() {
        let src = [1920, 1080];
        let canvas = [3840, 2160];
        let plan = Some((Net::Restore2xAnime, src));
        let decided = Some((Net::Restore2xAnime, src));
        assert_eq!(
            peek_active_net(
                NeuralKey::Auto,
                plan,
                decided,
                src,
                src,
                canvas,
                None,
                &[],
                &[],
                &[],
            ),
            Some(Net::Restore2xAnime)
        );
        // Blocked for this canvas only:
        assert_eq!(
            peek_active_net(
                NeuralKey::Auto,
                plan,
                decided,
                src,
                src,
                canvas,
                None,
                &[(Net::Restore2xAnime, src, canvas)],
                &[],
                &[],
            ),
            None
        );
        // Unblocked at a smaller canvas:
        assert_eq!(
            peek_active_net(
                NeuralKey::Auto,
                plan,
                decided,
                src,
                src,
                [2560, 1440],
                None,
                &[(Net::Restore2xAnime, src, canvas)],
                &[],
                &[],
            ),
            Some(Net::Restore2xAnime)
        );
        // Mismatched plan/decided yields None:
        assert_eq!(
            peek_active_net(
                NeuralKey::Auto,
                Some((Net::Restore1xAnime, src)),
                decided,
                src,
                src,
                canvas,
                None,
                &[],
                &[],
                &[],
            ),
            None
        );
    }

    #[test]
    fn etapa32_paired_mode_unavailable_reports_off() {
        assert_eq!(
            paired_mode_unavailable_guard(false),
            Some((rpv::interp::Mode::Off, false))
        );
        assert_eq!(paired_mode_unavailable_guard(true), None);
    }

    #[test]
    fn etapa32_find_paired_frames_scans_beyond_first_three() {
        let queue = [(10u64, 100i64), (11, 200), (12, 300), (13, 400), (14, 500)];
        let (run, before_pts, from_pts) =
            find_paired_frames(queue.iter(), [14, 13, 11], |&(id, pts)| (id, pts));
        assert_eq!(run, Some(&(14, 500)));
        assert_eq!((before_pts, from_pts), (Some(400), Some(200)));
        // The held drawing's first frame already behind the queue: no time for it.
        let (_, _, from_pts) =
            find_paired_frames(queue.iter(), [14, 13, 9], |&(id, pts)| (id, pts));
        assert_eq!(from_pts, None);
    }

    #[test]
    fn a_warm_2x_pipeline_enters_once_even_when_its_picture_already_left() {
        // Nothing finished yet, or a picture still to come: wait.
        assert!(!pending_2x_ready([None, None], 10, Some(11), None));
        assert!(!pending_2x_ready([None, Some(11)], 10, Some(11), None));
        assert!(!pending_2x_ready([None, Some(12)], 10, Some(11), Some(12)));
        // The picture on screen.
        assert!(pending_2x_ready([None, Some(11)], 11, Some(12), None));
        // One that already left, the busy card's case (29/12): thrown away, it was built again
        // some three times a second and neither the network nor Camera ever came.
        assert!(pending_2x_ready([None, Some(11)], 12, Some(13), None));
        assert!(pending_2x_ready([None, Some(11)], 12, None, None));
    }

    #[test]
    fn shader_cache_lru_evicts_least_recently_used() {
        let mut entries = Vec::new();
        for v in 1u32..=8 {
            lru_insert(&mut entries, 8, v, |a, b| a == b);
        }
        assert_eq!(lru_touch(&mut entries, |&v| v == 2).copied(), Some(2));
        lru_insert(&mut entries, 8, 9, |a, b| a == b);
        assert_eq!(entries, vec![3, 4, 5, 6, 7, 8, 2, 9]);
    }
}

/// Converts a decoded `Frame` (GPU or CPU) into packed 8-bit 4:2:0 bytes for `RPV_INTERP_DEBUG`.
pub fn frame_to_yuv420_bytes(frame: &Frame) -> (Vec<u8>, u32, u32) {
    let owned;
    let v = match frame {
        Frame::Gpu(g) => {
            owned = g.download();
            &owned
        }
        Frame::Cpu(c) => c,
    };
    let (w, h) = (v.width as usize, v.height as usize);
    let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
    let mut out = Vec::with_capacity(w * h + cw * ch * 2);
    let bd = v.format.bit_depth();
    let max_val = ((1u32 << bd) - 1) as f32;
    let is_16 = bd > 8;
    let high_shift = if matches!(v.format, rpv_core::PixelFormat::P010) {
        6u32
    } else {
        0u32
    };
    let sample = |plane: &rpv_core::Plane, x: usize, y: usize, pw: usize, ph: usize| -> u8 {
        let sx = x.min(pw.saturating_sub(1));
        let sy = y.min(ph.saturating_sub(1));
        if is_16 {
            let at = sy * plane.stride + sx * 2;
            let raw = u16::from_le_bytes([plane.data[at], plane.data[at + 1]]) >> high_shift;
            ((f32::from(raw) * 255.0 / max_val).round()).clamp(0.0, 255.0) as u8
        } else {
            plane.data[sy * plane.stride + sx]
        }
    };
    let y_plane = &v.planes[0];
    for y in 0..h {
        for x in 0..w {
            out.push(sample(y_plane, x, y, w, h));
        }
    }
    match v.format {
        rpv_core::PixelFormat::Nv12 | rpv_core::PixelFormat::P010 => {
            let uv = &v.planes[1];
            for ch_idx in 0..2 {
                for y in 0..ch {
                    for x in 0..cw {
                        let px = if is_16 {
                            let at = y * uv.stride + (x * 2 + ch_idx) * 2;
                            let raw =
                                u16::from_le_bytes([uv.data[at], uv.data[at + 1]]) >> high_shift;
                            ((f32::from(raw) * 255.0 / max_val).round()).clamp(0.0, 255.0) as u8
                        } else {
                            uv.data[y * uv.stride + x * 2 + ch_idx]
                        };
                        out.push(px);
                    }
                }
            }
        }
        _ => {
            let (pw, ph) = match v.format {
                rpv_core::PixelFormat::Yuv422p
                | rpv_core::PixelFormat::Yuv422p10
                | rpv_core::PixelFormat::Yuv422p12 => (cw, h),
                rpv_core::PixelFormat::Yuv440p
                | rpv_core::PixelFormat::Yuv440p10
                | rpv_core::PixelFormat::Yuv440p12 => (w, ch),
                rpv_core::PixelFormat::Yuv444p
                | rpv_core::PixelFormat::Yuv444p10
                | rpv_core::PixelFormat::Yuv444p12
                | rpv_core::PixelFormat::Gbrp10
                | rpv_core::PixelFormat::Gbrp12 => (w, h),
                _ => (cw, ch),
            };
            for p in &v.planes[1..=2] {
                for y in 0..ch {
                    let sy = if ph == h { (y * 2).min(h - 1) } else { y };
                    for x in 0..cw {
                        let sx = if pw == w { (x * 2).min(w - 1) } else { x };
                        out.push(sample(p, sx, sy, pw, ph));
                    }
                }
            }
        }
    }
    (out, v.width, v.height)
}

fn pick_saved_slot_for(
    kept: [Option<Kept>; 3],
    raw: u64,
    exclude: &[usize],
    allow_third: bool,
) -> usize {
    let limit = if allow_third { kept.len() } else { 2 };
    if let Some(i) = (0..limit)
        .filter(|i| !exclude.contains(i))
        .find(|&i| kept[i].is_some_and(|k| k.raw == raw))
    {
        return i;
    }
    if let Some(i) = (0..limit)
        .filter(|i| !exclude.contains(i))
        .find(|&i| kept[i].is_none())
    {
        return i;
    }
    let age = |i: usize| kept[i].and_then(|k| k.shown).unwrap_or(u64::MAX);
    (0..limit)
        .filter(|i| !exclude.contains(i))
        .min_by_key(|&i| age(i))
        .unwrap_or(0)
}

/// Whether the pipeline warming behind the one on screen takes its place: once its first picture is
/// finished, unless that picture is still to come (`ahead`), which is worth the wait. A picture
/// that already left counts too: it is drawn without the network, as any late one, and the
/// pipeline is as warm. Building one and drawing its first picture outlasts a picture on screen,
/// so on a busy card every one finished late, was thrown away for it and built again without end.
fn pending_2x_ready(
    finished_ids: [Option<u64>; 2],
    target: u64,
    ahead_a: Option<u64>,
    ahead_b: Option<u64>,
) -> bool {
    finished_ids[1].is_some_and(|id| id == target || (ahead_a != Some(id) && ahead_b != Some(id)))
}

#[cfg(test)]
mod progressive_open_tests {
    use super::*;

    #[test]
    fn progressive_async_compile_gates_hdr_cache_failure_and_sync_override() {
        // SDR cold open and live switch compile asynchronously.
        assert!(should_compile_quality_async(
            true, false, false, false, false, false
        ));
        assert!(should_compile_quality_async(
            true, false, true, false, false, false
        ));
        // HDR10 cold open stays synchronous, while live HDR10 preset switch compiles async.
        assert!(!should_compile_quality_async(
            true, true, false, false, false, false
        ));
        assert!(should_compile_quality_async(
            true, true, true, false, false, false
        ));
        // Missing context, cached shaders, previous failure, and sync override disable async.
        assert!(!should_compile_quality_async(
            false, false, false, false, false, false
        ));
        assert!(!should_compile_quality_async(
            true, false, false, true, false, false
        ));
        assert!(!should_compile_quality_async(
            true, false, false, false, true, false
        ));
        assert!(!should_compile_quality_async(
            true, false, false, false, false, true
        ));
    }

    #[test]
    fn quality_can_hold_frame_allows_preset_changes_and_rejects_geometry_or_format_changes() {
        let base = Settings {
            source: rpv_image_vk::graph::Source {
                extent: [1920, 1080],
                crop: [0, 0],
                visible: [1920, 1080],
                subsampling: [1, 1],
                depth: 8,
                packing: rpv_image_vk::graph::Packing::Planar,
            },
            output: [2560, 1440],
            canvas: [1920, 1080],
            origin: [0, 0],
            color: rpv_image::ColorSpec {
                matrix: 1,
                primaries: 1,
                transfer: 1,
                range: rpv_image::Range::Limited,
                chroma_location: Some(rpv_image::ChromaLocation::Left),
                bit_depth: 8,
            },
            target: rpv_image::Target::sdr(100.0),
            source_peak_nits: 100.0,
            filter: rpv_image::Filter::CatmullRom,
            tone: rpv_image::ToneMap::Bt2390,
            tone_domain: rpv_image::ToneDomain::Ipt,
            antiring: 0.0,
            dither: true,
            deband: rpv_image::noise::Deband::default(),
            deblock: false,
            clean: false,
            dering: false,
            denoise: false,
            guard: false,
            edge: false,
            neural: false,
            chroma_guided: false,
            measure_peak: false,
            soft_gamut: false,
            linear_fp16: true,
        };
        let mut preset = base.clone();
        preset.deband.enabled = true;
        preset.clean = true;
        preset.dering = true;
        preset.denoise = true;
        preset.neural = true;
        preset.edge = true;
        assert!(quality_can_hold_frame(&base, &preset));

        let mut resized_canvas = base.clone();
        resized_canvas.canvas = [3840, 2160];
        assert!(!quality_can_hold_frame(&base, &resized_canvas));

        let mut resized = base.clone();
        resized.output = [1920, 1080];
        assert!(!quality_can_hold_frame(&base, &resized));

        let mut new_source = base.clone();
        new_source.source.extent = [1280, 720];
        assert!(!quality_can_hold_frame(&base, &new_source));

        let mut fp32 = base.clone();
        fp32.linear_fp16 = false;
        assert!(!quality_can_hold_frame(&base, &fp32));
    }

    #[test]
    fn baseline_settings_preserves_measure_peak_and_fp16_while_disabling_restoration() {
        let mut s = Settings {
            source: rpv_image_vk::graph::Source {
                extent: [1920, 1080],
                crop: [0, 0],
                visible: [1920, 1080],
                subsampling: [1, 1],
                depth: 10,
                packing: rpv_image_vk::graph::Packing::Planar,
            },
            output: [2560, 1440],
            canvas: [2560, 1440],
            origin: [0, 0],
            color: rpv_image::ColorSpec {
                matrix: 9,
                primaries: 9,
                transfer: 16,
                range: rpv_image::Range::Limited,
                chroma_location: Some(rpv_image::ChromaLocation::Left),
                bit_depth: 10,
            },
            target: rpv_image::Target::sdr(100.0),
            source_peak_nits: 1000.0,
            filter: rpv_image::Filter::CatmullRom,
            tone: rpv_image::ToneMap::Bt2390,
            tone_domain: rpv_image::ToneDomain::Ipt,
            antiring: 0.0,
            dither: true,
            deband: rpv_image::noise::Deband {
                enabled: true,
                ..Default::default()
            },
            deblock: true,
            clean: true,
            dering: true,
            denoise: true,
            guard: true,
            edge: true,
            neural: true,
            chroma_guided: true,
            measure_peak: true,
            soft_gamut: true,
            linear_fp16: true,
        };
        let b = baseline_settings(&s, true);
        assert!(b.measure_peak);
        assert!(b.soft_gamut);
        assert!(b.linear_fp16);
        assert!(!b.deband.enabled);
        assert!(
            !b.deblock
                && !b.clean
                && !b.dering
                && !b.denoise
                && !b.guard
                && !b.edge
                && !b.neural
                && !b.chroma_guided
        );
        s.measure_peak = false;
        let b_off = baseline_settings(&s, false);
        assert!(!b_off.measure_peak);
        assert!(!b_off.linear_fp16);
    }
}
