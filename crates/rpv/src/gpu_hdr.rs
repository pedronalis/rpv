//! Per-surface HDR; no compositor-global monitor mutations.
use super::*;
use rpv::hdr_output::{self as control, Backend};
pub(super) fn format(formats: &[vk::SurfaceFormatKHR]) -> Option<vk::SurfaceFormatKHR> {
    formats.iter().copied().find(|f| {
        f.color_space == vk::ColorSpaceKHR::HDR10_ST2084_EXT
            && matches!(
                f.format,
                vk::Format::A2B10G10R10_UNORM_PACK32 | vk::Format::A2R10G10B10_UNORM_PACK32
            )
    })
}
#[derive(Debug, PartialEq)]
pub(super) enum Selection {
    Selected(vk::SurfaceFormatKHR),
    RestoreSdr,
    Unsupported,
}
pub(super) fn selection(
    encoding: control::Encoding,
    formats: &[vk::SurfaceFormatKHR],
    owned: bool,
) -> Selection {
    match encoding {
        control::Encoding::Sdr => output::sdr_format(formats)
            .map(Selection::Selected)
            .unwrap_or(Selection::Unsupported),
        control::Encoding::Hdr10Pq => {
            format(formats).map(Selection::Selected).unwrap_or_else(|| {
                if owned && output::sdr_format(formats).is_some() {
                    Selection::RestoreSdr
                } else {
                    Selection::Unsupported
                }
            })
        }
    }
}
pub(super) fn float_pipeline_supported(quality: bool, storage16: bool, format_ok: bool) -> bool {
    quality && storage16 && format_ok
}
pub(super) fn support(
    instance: &ash::Instance,
    pdev: vk::PhysicalDevice,
    formats: &[vk::SurfaceFormatKHR],
    metadata: bool,
    quality: bool,
    storage16: bool,
) -> control::SurfaceSupport {
    let features = |format| unsafe {
        instance
            .get_physical_device_format_properties(pdev, format)
            .optimal_tiling_features
    };
    let hdr10 = format(formats)
        .is_some_and(|f| features(f.format).contains(vk::FormatFeatureFlags::BLIT_DST));
    let format_ok = features(vk::Format::R16G16B16A16_UNORM)
        .contains(vk::FormatFeatureFlags::STORAGE_IMAGE | vk::FormatFeatureFlags::BLIT_SRC);
    let float_pipeline = float_pipeline_supported(quality, storage16, format_ok);
    control::SurfaceSupport {
        hdr10,
        metadata,
        float_pipeline,
    }
}
impl Backend for Gpu {
    type Error = String;
    fn observed(&self) -> control::SurfaceState {
        self.surface_state
    }
    fn apply(
        &mut self,
        expected: u64,
        config: control::Config,
    ) -> Result<control::SurfaceState, control::ApplyFailure<String>> {
        if expected != self.surface_state.generation {
            return Err(control::ApplyFailure {
                error: "stale HDR surface generation".into(),
                changed_to: None,
            });
        }
        let old = self.surface_state.config;
        self.surface_state.config = config;
        let extent = self.sc.extent;
        let result = self.recreate(extent.width, extent.height);
        if let Err(error) = result {
            self.surface_state.config = old;
            return Err(control::ApplyFailure {
                error: error.to_string(),
                changed_to: (expected != self.surface_state.generation)
                    .then_some(self.surface_state.generation),
            });
        }
        self.quality_options.target = config.target;
        self.quality.take();
        // HDR changes the swapchain encoding, not the RGBA32F overlay attachment.
        // Keep mask residency and pipelines; target primaries are push constants.
        self.subtitle_dirty = true;
        self.overlay_dirty = true;
        self.video_pts = None;
        Ok(self.surface_state)
    }
}
impl Gpu {
    pub fn update_hdr(
        &mut self,
        enabled: bool,
        fullscreen: bool,
        output: Option<control::OutputDescription>,
        source: control::Source,
    ) -> Res<()> {
        if enabled {
            self.hdr_support = self.hdr_support_cache.get(output.map(|v| v.key), || {
                let formats = unsafe {
                    self.surface_fn
                        .get_physical_device_surface_formats(self.pdev, self.surface)
                }?;
                Ok::<_, vk::Result>(support(
                    &self.instance,
                    self.pdev,
                    &formats,
                    self.hdr_metadata.is_some(),
                    self.quality_enabled,
                    self.quality_storage16,
                ))
            })?;
        }
        let mut state = std::mem::take(&mut self.hdr_state);
        let request = control::Request {
            enabled,
            quality: self.quality_enabled,
            fullscreen,
            source,
            output,
            support: self.hdr_support,
        };
        let result = state.reconcile(request, self);
        self.hdr_state = state;
        match result {
            Ok(control::Outcome::Hdr) => eprintln!(
                "rpv: HDR surface_active=1 colorspace=HDR10_ST2084 depth=10 peak_nits={}",
                self.surface_state.config.target.peak_nits
            ),
            Ok(control::Outcome::Restored) => eprintln!("rpv: HDR surface_active=0 restored=1"),
            Ok(control::Outcome::FellBack(error)) => eprintln!("rpv: HDR fallback to SDR: {error}"),
            Ok(_) => {}
            Err(error) => return Err(error.into()),
        }
        Ok(())
    }
    pub(super) fn restore_hdr(&mut self) -> Res<()> {
        self.update_hdr(false, false, None, Default::default())
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn lost_hdr_surface_capability_requests_owned_sdr_restoration_instead_of_closing() {
        let formats = [vk::SurfaceFormatKHR {
            format: vk::Format::B8G8R8A8_UNORM,
            color_space: vk::ColorSpaceKHR::SRGB_NONLINEAR,
        }];
        assert_eq!(
            selection(control::Encoding::Hdr10Pq, &formats, true),
            Selection::RestoreSdr
        );
        assert_eq!(
            selection(control::Encoding::Hdr10Pq, &formats, false),
            Selection::Unsupported
        );
        assert_eq!(
            selection(control::Encoding::Sdr, &formats, true),
            Selection::Selected(formats[0])
        );
        assert_eq!(
            selection(control::Encoding::Hdr10Pq, &[], true),
            Selection::Unsupported
        );
    }
    #[test]
    fn hdr_format_requires_actual_pq_bt2020_surface_pair_and_ten_bits() {
        let sdr = vk::SurfaceFormatKHR {
            format: vk::Format::A2B10G10R10_UNORM_PACK32,
            color_space: vk::ColorSpaceKHR::SRGB_NONLINEAR,
        };
        let bad = vk::SurfaceFormatKHR {
            format: vk::Format::R8G8B8A8_UNORM,
            color_space: vk::ColorSpaceKHR::HDR10_ST2084_EXT,
        };
        assert!(format(&[sdr, bad]).is_none());
        for f in [
            vk::Format::A2B10G10R10_UNORM_PACK32,
            vk::Format::A2R10G10B10_UNORM_PACK32,
        ] {
            let expected = vk::SurfaceFormatKHR {
                format: f,
                color_space: vk::ColorSpaceKHR::HDR10_ST2084_EXT,
            };
            assert_eq!(format(&[sdr, expected]), Some(expected));
        }
    }
    #[test]
    fn float_pipeline_gate_requires_storage16_feature() {
        assert!(!float_pipeline_supported(true, false, true));
        assert!(!float_pipeline_supported(false, true, true));
        assert!(!float_pipeline_supported(true, true, false));
        assert!(float_pipeline_supported(true, true, true));
    }
}
