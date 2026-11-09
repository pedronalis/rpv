//! Output capability observations; advertising HDR is not activating HDR.
use ash::vk;

pub(super) fn sdr_format(formats: &[vk::SurfaceFormatKHR]) -> Option<vk::SurfaceFormatKHR> {
    let offered = formats
        .iter()
        .find(|f| {
            f.format == vk::Format::B8G8R8A8_UNORM
                && f.color_space == vk::ColorSpaceKHR::SRGB_NONLINEAR
        })
        .or_else(|| {
            formats.iter().find(|f| {
                f.color_space == vk::ColorSpaceKHR::SRGB_NONLINEAR
                    && matches!(
                        f.format,
                        vk::Format::B8G8R8A8_UNORM
                            | vk::Format::R8G8B8A8_UNORM
                            | vk::Format::UNDEFINED
                    )
            })
        })?;
    Some(vk::SurfaceFormatKHR {
        format: if offered.format == vk::Format::UNDEFINED {
            vk::Format::B8G8R8A8_UNORM
        } else {
            offered.format
        },
        color_space: offered.color_space,
    })
}

pub(super) fn overlay_format(quality: bool, swapchain: vk::Format) -> vk::Format {
    if quality {
        vk::Format::R32G32B32A32_SFLOAT
    } else {
        swapchain
    }
}

const INTERMEDIATE_FEATURES: vk::FormatFeatureFlags = vk::FormatFeatureFlags::from_raw(
    vk::FormatFeatureFlags::SAMPLED_IMAGE.as_raw()
        | vk::FormatFeatureFlags::STORAGE_IMAGE.as_raw()
        | vk::FormatFeatureFlags::COLOR_ATTACHMENT.as_raw()
        | vk::FormatFeatureFlags::COLOR_ATTACHMENT_BLEND.as_raw()
        | vk::FormatFeatureFlags::TRANSFER_SRC.as_raw()
        | vk::FormatFeatureFlags::TRANSFER_DST.as_raw(),
);

fn intermediate_usable(features: vk::FormatFeatureFlags) -> bool {
    features.contains(INTERMEDIATE_FEATURES)
}

pub(super) fn report(
    instance: &ash::Instance,
    pdev: vk::PhysicalDevice,
    extended_color_spaces: bool,
    formats: &[vk::SurfaceFormatKHR],
) {
    eprintln!(
        "rpv: image colorspace_extension={} capability_query=1",
        u8::from(extended_color_spaces)
    );
    let selected = sdr_format(formats);
    if let Some(requested) = selected {
        eprintln!(
            "rpv: image requested_format={} requested_colorspace={}",
            requested.format.as_raw(),
            requested.color_space.as_raw()
        );
    }
    for offered in formats {
        eprintln!(
            "rpv: image surface_format={} colorspace={} sdr_selected={}",
            offered.format.as_raw(),
            offered.color_space.as_raw(),
            u8::from(selected.is_some_and(
                |s| s.format == offered.format && s.color_space == offered.color_space
            ))
        );
    }
    for format in [
        vk::Format::R16G16B16A16_SFLOAT,
        vk::Format::R32G32B32A32_SFLOAT,
    ] {
        // These immutable properties describe the selected device; no images or queues are created.
        let properties = unsafe { instance.get_physical_device_format_properties(pdev, format) };
        let flags = properties.optimal_tiling_features;
        eprintln!(
            "rpv: image float_format={} optimal_features={} required_features={} usable={} linear_filter={}",
            format.as_raw(),
            flags.as_raw(),
            INTERMEDIATE_FEATURES.as_raw(),
            u8::from(intermediate_usable(flags)),
            u8::from(flags.contains(vk::FormatFeatureFlags::SAMPLED_IMAGE_FILTER_LINEAR))
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn format(format: vk::Format, color_space: vk::ColorSpaceKHR) -> vk::SurfaceFormatKHR {
        vk::SurfaceFormatKHR {
            format,
            color_space,
        }
    }
    #[test]
    fn hdr_swapchain_transitions_preserve_float_overlay_attachments() {
        for swapchain in [
            vk::Format::B8G8R8A8_UNORM,
            vk::Format::A2B10G10R10_UNORM_PACK32,
            vk::Format::A2R10G10B10_UNORM_PACK32,
        ] {
            assert_eq!(
                overlay_format(true, swapchain),
                vk::Format::R32G32B32A32_SFLOAT
            );
            assert_eq!(overlay_format(false, swapchain), swapchain);
        }
    }
    #[test]
    fn encoded_unorm_video_cannot_be_blitted_into_a_second_srgb_encoding() {
        let srgb = format(vk::Format::B8G8R8A8_SRGB, vk::ColorSpaceKHR::SRGB_NONLINEAR);
        assert!(sdr_format(&[srgb]).is_none());
        let rgba = format(
            vk::Format::R8G8B8A8_UNORM,
            vk::ColorSpaceKHR::SRGB_NONLINEAR,
        );
        assert_eq!(sdr_format(&[srgb, rgba]).unwrap().format, rgba.format);
    }
    #[test]
    fn intermediate_requires_every_used_image_operation() {
        assert!(intermediate_usable(INTERMEDIATE_FEATURES));
        for flag in [
            vk::FormatFeatureFlags::SAMPLED_IMAGE,
            vk::FormatFeatureFlags::STORAGE_IMAGE,
            vk::FormatFeatureFlags::COLOR_ATTACHMENT,
            vk::FormatFeatureFlags::COLOR_ATTACHMENT_BLEND,
            vk::FormatFeatureFlags::TRANSFER_SRC,
            vk::FormatFeatureFlags::TRANSFER_DST,
        ] {
            assert!(!intermediate_usable(INTERMEDIATE_FEATURES & !flag));
        }
    }
    #[test]
    fn sdr_never_silently_chooses_an_hdr_transfer() {
        let hdr = format(
            vk::Format::A2B10G10R10_UNORM_PACK32,
            vk::ColorSpaceKHR::HDR10_ST2084_EXT,
        );
        let sdr = format(
            vk::Format::B8G8R8A8_UNORM,
            vk::ColorSpaceKHR::SRGB_NONLINEAR,
        );
        assert!(sdr_format(&[hdr]).is_none());
        assert!(sdr_format(&[]).is_none());
        assert_eq!(sdr_format(&[hdr, sdr]).unwrap().format, sdr.format);
    }
    #[test]
    fn undefined_surface_format_allows_the_existing_sdr_format() {
        let offered = format(vk::Format::UNDEFINED, vk::ColorSpaceKHR::SRGB_NONLINEAR);
        assert_eq!(
            sdr_format(&[offered]).unwrap().format,
            vk::Format::B8G8R8A8_UNORM
        );
    }
}
