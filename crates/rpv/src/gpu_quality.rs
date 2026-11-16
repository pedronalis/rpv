//! Experimental float graph; the compatibility renderer remains the default.
use super::*;
use rpv::{
    image_quality::{self, Cache, Key},
    neural::{self, Choice, Content, Net, NeuralKey, Situation},
    playback::Frame,
};
use rpv_image_vk::{
    Result as ImageResult,
    graph::Plan,
    production::{DeviceOwner, Input, NeuralNet, Pipeline, SourceViews},
};
use std::{cell::RefCell, rc::Rc, sync::Arc};
struct Owner(Arc<rpv_vkvideo::DeviceContext>, bool, bool);
// The adopted context owns the same enabled synchronization2 device and queues
// as Gpu; Quality is destroyed only after the presentation fences/device idle.
unsafe impl DeviceOwner for Owner {
    fn device(&self) -> &ash::Device {
        &self.0.device
    }
    fn memory(&self) -> vk::PhysicalDeviceMemoryProperties {
        unsafe {
            self.0
                .instance
                .get_physical_device_memory_properties(self.0.pdev)
        }
    }
    fn format(&self, f: vk::Format) -> vk::FormatProperties {
        unsafe {
            self.0
                .instance
                .get_physical_device_format_properties(self.0.pdev, f)
        }
    }
    fn limits(&self) -> vk::PhysicalDeviceLimits {
        unsafe { self.0.instance.get_physical_device_properties(self.0.pdev) }.limits
    }
    fn fma32_enabled(&self) -> bool {
        self.1
    }
    fn int8_dot_enabled(&self) -> bool {
        self.2
    }
    fn check(&self) -> ImageResult<()> {
        Ok(())
    }
}
/// The network side of the quality path: the models loading in the background, the one-time
/// check of the device, and the plan kept across pipeline rebuilds (its memory is the big one).
pub(super) struct NeuralState {
    models: Option<Arc<std::sync::OnceLock<neural::Models>>>,
    /// Whether the int8 path works on this device; checked the first time a network is wanted.
    device_ok: Option<bool>,
    /// Networks the memory budget refused at a source extent.
    refused: Vec<(Net, [u32; 2])>,
    pub(super) plans: Option<(Net, [u32; 2], Rc<RefCell<rpv_nn::Plan>>)>,
}
impl NeuralState {
    pub(super) fn new(key: NeuralKey) -> Self {
        Self {
            models: (key != NeuralKey::Off).then(neural::load_in_background),
            device_ok: None,
            refused: vec![],
            plans: None,
        }
    }
}
/// One plan shared by every pipeline built over the same source extent.
struct SharedPlan(Rc<RefCell<rpv_nn::Plan>>);
impl NeuralNet for SharedPlan {
    fn input(&self) -> (vk::Buffer, u64) {
        self.0.borrow().input()
    }
    fn output(&self) -> (vk::Buffer, u64) {
        self.0.borrow().output()
    }
    fn output_size(&self) -> [u32; 3] {
        self.0.borrow().output_size()
    }
    fn steps(&self) -> usize {
        self.0.borrow().steps()
    }
    unsafe fn record(
        &mut self,
        cb: vk::CommandBuffer,
        steps: std::ops::Range<usize>,
    ) -> ImageResult<()> {
        unsafe { NeuralNet::record(&mut *self.0.borrow_mut(), cb, steps) }
    }
}
pub(super) struct Quality {
    pub(super) pipeline: Pipeline,
    cache: Cache,
    retained: Option<rpv_vkvideo::GpuFrame>,
    last_source_ns: Option<i64>,
}
impl Quality {
    fn new(
        ctx: Arc<rpv_vkvideo::DeviceContext>,
        key: &Key,
        upload: u64,
        fma_enabled: bool,
        int8_enabled: bool,
        net: Option<Rc<RefCell<rpv_nn::Plan>>>,
    ) -> ImageResult<Self> {
        let mut pipeline = Pipeline::new(
            Arc::new(Owner(ctx, fma_enabled, int8_enabled)),
            Plan::new(key.settings.clone(), upload)?,
            upload,
        )?;
        if let Some(net) = net.filter(|_| key.settings.neural) {
            pipeline.attach_neural(Box::new(SharedPlan(net)))?;
        }
        Ok(Self {
            pipeline,
            cache: Cache::default(),
            retained: None,
            last_source_ns: None,
        })
    }
}
impl Gpu {
    /// Whether the int8 path works here: the features were enabled and the engine's own check
    /// passes. Off otherwise, said once; the classic path runs.
    fn neural_device_ok(&mut self) -> bool {
        if let Some(ok) = self.quality_neural.device_ok {
            return ok;
        }
        let checked = match (&self.decode_context, self.quality_int8) {
            (Some(ctx), true) => {
                let owner: Arc<dyn DeviceOwner> =
                    Arc::new(Owner(ctx.clone(), self.quality_fma, true));
                rpv_nn::Plan::probe(&*owner).and_then(|()| {
                    let _lock = ctx.submit_lock.lock().unwrap_or_else(|p| p.into_inner());
                    rpv_nn::Plan::self_test(
                        owner,
                        self.queue,
                        self.queue_family,
                        rpv_nn::Precision::Int8,
                    )
                    .map(|_| ())
                })
            }
            _ => Err(rpv_nn::Error::Invalid(
                "the device has no int8 dot product".into(),
            )),
        };
        if let Err(e) = &checked {
            neural::say_once(format!("network off, {e}"));
        }
        let ok = checked.is_ok();
        self.quality_neural.device_ok = Some(ok);
        ok
    }
    /// The network this picture gets, if any: `neural::decide`, then what the device allows.
    fn neural_net(&mut self, key: &Key, loss: f64) -> Option<Net> {
        if self.quality_options.neural == NeuralKey::Off {
            return None;
        }
        let models = self.quality_neural.models.as_ref()?.get()?.available();
        let s = key.settings.source;
        let choice = neural::decide(&Situation {
            key: self.quality_options.neural,
            detected: Content::Unknown,
            source: s.visible,
            output: key.settings.output,
            hdr: matches!(key.settings.color.transfer, 16 | 18),
            strength: loss,
            models,
            memory_ok: true,
        });
        let net = match choice {
            Choice::Restore1x(Content::Anime) => Net::Restore1xAnime,
            Choice::Restore1x(Content::Film) => Net::Restore1xFilm,
            Choice::Upscale2x => Net::Restore2xAnime,
            _ => return None,
        };
        // The 2x picture did not fit before for this geometry: this file takes the classic path.
        if net == Net::Restore2xAnime
            && self.quality_edge_blocked == Some((s.visible, key.settings.canvas))
        {
            return None;
        }
        if self.quality_neural.refused.contains(&(net, s.extent)) || !self.neural_device_ok() {
            return None;
        }
        Some(net)
    }
    /// The plan of `net` at the source extent, kept while the extent and network stay the same.
    /// `None` (and remembered) when the budget refuses it.
    fn neural_plan(
        &mut self,
        ctx: &Arc<rpv_vkvideo::DeviceContext>,
        net: Net,
        extent: [u32; 2],
    ) -> Option<Rc<RefCell<rpv_nn::Plan>>> {
        if let Some((n, e, plan)) = &self.quality_neural.plans
            && (*n, *e) == (net, extent)
        {
            return Some(plan.clone());
        }
        self.quality_neural.plans = None;
        let model = self
            .quality_neural
            .models
            .as_ref()?
            .get()?
            .get(net)?
            .clone();
        let owner = Arc::new(Owner(ctx.clone(), self.quality_fma, true));
        match rpv_nn::Plan::new(
            owner,
            &model,
            extent,
            rpv_nn::Precision::Int8,
            rpv_nn::NN_BUDGET,
        ) {
            Ok(plan) => {
                let plan = Rc::new(RefCell::new(plan));
                self.quality_neural.plans = Some((net, extent, plan.clone()));
                Some(plan)
            }
            Err(e) => {
                neural::say_once(format!("network off at {}x{}, {e}", extent[0], extent[1]));
                self.quality_neural.refused.push((net, extent));
                None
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

    pub fn set_upscaled_master(&mut self, marked: bool) {
        self.quality_upscaled_master = marked;
    }

    fn quality_fallback(
        &mut self,
        error: rpv_image_vk::Error,
        frame: &Frame,
        overlay: Option<&[u32]>,
    ) -> Res<Vec<Row>> {
        if matches!(
            error,
            rpv_image_vk::Error::Vulkan(_) | rpv_image_vk::Error::Guard(_)
        ) {
            return Err(Box::new(error));
        }
        self.restore_hdr()?;
        eprintln!("rpv: image-quality unsupported: {error}; using compatibility renderer");
        self.quality.take();
        self.quality_enabled = false;
        self.subtitles.take();
        self.destroy_osd();
        self.osd = Some(self.create_osd()?);
        self.subtitle_dirty = true;
        self.overlay_dirty = true;
        self.video_pts = None;
        self.draw_video(frame, overlay)
    }
    pub(super) fn draw_quality(&mut self, frame: &Frame, overlay: Option<&[u32]>) -> Res<Vec<Row>> {
        unsafe {
            self.device.wait_for_fences(&self.fences, true, u64::MAX)?;
        }
        if self.overlay_dirty || self.subtitle_dirty {
            self.quality_overlay_epoch = self.quality_overlay_epoch.wrapping_add(1);
        }
        self.prepare_subtitles();
        let mut key = match image_quality::request_with(
            frame,
            [self.sc.extent.width, self.sc.extent.height],
            self.quality_overlay_epoch.wrapping_mul(2) | u64::from(overlay.is_some()),
            self.quality_options,
        ) {
            Ok(v) => v,
            Err(e) => return self.quality_fallback(e, frame, overlay),
        };
        // The mark arrives per file, after playback started; the edge stage it may switch on
        // is part of the graph, so this rebuilds the pipeline once.
        key.set_upscaled_master(self.quality_upscaled_master);
        if self.quality_edge_blocked == Some((key.settings.source.visible, key.settings.canvas)) {
            key.forbid_edge();
        }
        let source_ns = self
            .metadata
            .get(&(self.present_id + 1))
            .map(|m| m.0.saturating_mul(1000));
        let reset_peak = self.video_pts.is_none();
        // Grain and cleanup must reset the same compression history on seek/open.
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
        let wanted_net = self.neural_net(&key, loss);
        key.set_neural(
            wanted_net.is_some(),
            wanted_net == Some(Net::Restore2xAnime),
        );
        // The file's own grain, whatever the resynthesis key says: a scan that measured no
        // grain has nothing to protect, so the contour cleanup keeps its full limits.
        key.grain_model = self
            .quality_grain_model
            .as_ref()
            .is_some_and(|m| !rpv_image::restore::grain::is_empty(m));
        let replace = self
            .quality
            .as_ref()
            .is_none_or(|q| key.requires_pipeline(q.pipeline.settings()));
        let redraw = replace
            || self
                .quality
                .as_ref()
                .is_some_and(|q| q.cache.needs_redraw(&key));
        if redraw {
            let same_picture = !replace
                && self
                    .quality
                    .as_ref()
                    .is_some_and(|q| q.cache_picture() == Some(key.picture));
            let bytes = if !same_picture {
                if let Frame::Cpu(f) = frame {
                    match image_quality::canonical(f) {
                        Ok(v) => Some(v),
                        Err(e) => return self.quality_fallback(e, frame, overlay),
                    }
                } else {
                    None
                }
            } else {
                None
            };
            if replace {
                let Some(ctx) = self.decode_context.clone() else {
                    return self.quality_fallback(
                        rpv_image_vk::Error::Invalid("owned device context unavailable"),
                        frame,
                        overlay,
                    );
                };
                let fma_enabled = self.quality_fma;
                let int8_enabled = self.quality_int8;
                let upload = bytes.as_ref().map_or(4, |b| b.len().max(4)) as u64;
                let mut net = match wanted_net.filter(|_| key.settings.neural) {
                    Some(n) => {
                        let plan = self.neural_plan(&ctx, n, key.settings.source.extent);
                        if plan.is_none() {
                            // Not enough memory: this picture takes the classic path.
                            key.set_neural(false, false);
                        }
                        plan
                    }
                    None => None,
                };
                let mut built = replace_completed(&mut self.quality, || {
                    Quality::new(
                        ctx.clone(),
                        &key,
                        upload,
                        fma_enabled,
                        int8_enabled,
                        net.clone(),
                    )
                });
                if built.is_err() && key.settings.edge {
                    // The 2x picture did not fit the budget: keep the normal path for this
                    // geometry rather than the compatibility renderer.
                    self.quality_edge_blocked =
                        Some((key.settings.source.visible, key.settings.canvas));
                    key.forbid_edge();
                    if key.settings.neural {
                        // The 2x network needs the enlarged picture: classic path instead.
                        key.set_neural(false, false);
                        net = None;
                    }
                    built = replace_completed(&mut self.quality, || {
                        Quality::new(ctx, &key, upload, fma_enabled, int8_enabled, net)
                    });
                }
                if let Err(e) = built {
                    return self.quality_fallback(e, frame, overlay);
                }
            }
            let q = self.quality.as_mut().unwrap();
            let input = if same_picture {
                Input::Retained
            } else {
                match frame {
                    Frame::Cpu(_) => Input::Cpu(bytes.as_deref().unwrap()),
                    Frame::Gpu(f) => Input::Gpu(SourceViews {
                        views: [f.luma, f.chroma, f.chroma],
                        layout: vk::ImageLayout::GENERAL,
                    }),
                }
            };
            if let Err(e) = unsafe {
                q.pipeline.prepare_frame(
                    input,
                    key.picture,
                    key.metadata.quantizer,
                    delta,
                    key.grain_model,
                )
            } {
                return self.quality_fallback(e, frame, overlay);
            }
            let grain = rpv_image::restore::grain::decode(&key.grain);
            if let Err(e) = unsafe {
                q.pipeline.set_grain(
                    self.quality_options.grain,
                    grain.as_ref(),
                    key.metadata.stream_grain,
                )
            } {
                return self.quality_fallback(e, frame, overlay);
            }
            if key.settings.measure_peak {
                let delta = source_ns
                    .zip(q.last_source_ns)
                    .map(|(now, last)| (i128::from(now) - i128::from(last)) as f64 / 1e9);
                let reset = reset_peak || delta.is_none_or(|dt| !(0.0..=86400.0).contains(&dt));
                if let Err(e) = unsafe {
                    q.pipeline
                        .set_timing(if reset { 0.0 } else { delta.unwrap() }, reset)
                } {
                    return self.quality_fallback(e, frame, overlay);
                }
            }
            if !same_picture {
                q.retained = match frame {
                    Frame::Gpu(f) => Some(f.clone()),
                    _ => None,
                };
            }
            if let Some(bytes) = bytes {
                self.uploaded_bytes += bytes.len() as u64;
            }
        }
        self.upload_osd(overlay)?;
        self.overlay_dirty = false;
        let f = self.frame;
        if let Some(profile) = &mut self.profile {
            profile.collect(&self.device, f)?;
        }
        let acquired = unsafe {
            self.swapchain_fn.acquire_next_image(
                self.sc.handle,
                u64::MAX,
                self.acquired[f],
                vk::Fence::null(),
            )
        };
        // The window changed under the swapchain (a fullscreen change, something over it): rebuild
        // it and draw the next frame, as the test pattern does; the fences are still signaled.
        let (index, _) = match acquired {
            Err(vk::Result::ERROR_OUT_OF_DATE_KHR) => {
                let e = self.sc.extent;
                self.recreate(e.width, e.height)?;
                return Ok(vec![]);
            }
            other => other?,
        };
        let cb = self.cmds[f];
        let image = self.sc.images[index as usize];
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
                p.begin(&self.device, cb, f, self.present_id + 1, redraw);
            }
            if let Some(p) = &self.profile {
                p.mark(&self.device, cb, f, 1);
            }
            if redraw {
                self.quality.as_mut().unwrap().pipeline.record_video(cb)?;
            }
            if let Some(p) = &self.profile {
                p.mark(&self.device, cb, f, 2);
                p.mark(&self.device, cb, f, 3);
                p.mark(&self.device, cb, f, 4);
            }
            if redraw {
                let (linear, view, _) = self.quality.as_ref().unwrap().pipeline.linear();
                self.draw_osd(cb, linear, view, overlay.is_some())?;
                self.quality.as_ref().unwrap().pipeline.record_encode(cb)?;
            }
            if let Some(p) = &self.profile {
                p.mark(&self.device, cb, f, 5);
            }
            barrier(
                &self.device,
                cb,
                image,
                (
                    vk::ImageLayout::UNDEFINED,
                    vk::PipelineStageFlags2::NONE,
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
            self.device.cmd_blit_image(
                cb,
                self.quality.as_ref().unwrap().pipeline.encoded().0,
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
            if overlay.is_some() && self.interface_after_encode() {
                self.draw_interface(cb, image, self.sc.views[index as usize])?;
            }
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
            if let Some(p) = &self.profile {
                p.mark(&self.device, cb, f, 6);
            }
            self.device.end_command_buffer(cb)?;
            let mut waits = vec![
                vk::SemaphoreSubmitInfo::default()
                    .semaphore(self.acquired[f])
                    .stage_mask(vk::PipelineStageFlags2::TRANSFER),
            ];
            if redraw && let Frame::Gpu(src) = frame {
                waits.push(
                    vk::SemaphoreSubmitInfo::default()
                        .semaphore(src.ready.0)
                        .value(src.ready.1)
                        .stage_mask(vk::PipelineStageFlags2::COMPUTE_SHADER),
                );
            }
            let signals = [vk::SemaphoreSubmitInfo::default()
                .semaphore(self.sc.render_done[index as usize])
                .stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS)];
            let cbs = [vk::CommandBufferSubmitInfo::default().command_buffer(cb)];
            let _lock = self
                .decode_context
                .as_ref()
                .map(|c| c.submit_lock.lock().unwrap_or_else(|p| p.into_inner()));
            self.device.reset_fences(&[self.fences[f]])?;
            self.device.queue_submit2(
                self.queue,
                &[vk::SubmitInfo2::default()
                    .wait_semaphore_infos(&waits)
                    .signal_semaphore_infos(&signals)
                    .command_buffer_infos(&cbs)],
                self.fences[f],
            )?;
        }
        if redraw {
            let q = self.quality.as_mut().unwrap();
            q.last_source_ns = source_ns;
            q.pipeline.neural_committed();
            q.cache.submitted(key);
        }
        self.video_pts = Some(frame.pts());
        self.frame = (f + 1) % FRAMES_IN_FLIGHT;
        self.present(index)
    }
}
impl Quality {
    fn cache_picture(&self) -> Option<u64> {
        self.cache.picture()
    }
}

// All presentation fences have completed before reaching this replacement.
fn replace_completed<T, E>(
    slot: &mut Option<T>,
    create: impl FnOnce() -> std::result::Result<T, E>,
) -> std::result::Result<(), E> {
    drop(slot.take());
    *slot = Some(create()?);
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    #[test]
    fn resize_never_coexists_with_the_previous_full_budget_graph() {
        struct Allocation<'a>(&'a Cell<u64>);
        impl Drop for Allocation<'_> {
            fn drop(&mut self) {
                self.0.set(self.0.get() - 256);
            }
        }
        let used = Cell::new(256);
        let mut slot = Some(Allocation(&used));
        replace_completed::<_, ()>(&mut slot, || {
            assert_eq!(
                used.get(),
                0,
                "new graph allocated while old memory still exists"
            );
            used.set(256);
            Ok(Allocation(&used))
        })
        .unwrap();
        assert_eq!(used.get(), 256);
        drop(slot);
        assert_eq!(used.get(), 0);
    }
}
