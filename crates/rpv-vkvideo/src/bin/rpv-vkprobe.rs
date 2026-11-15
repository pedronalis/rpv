use ash::vk::TaggedStructure;
use rpv_vkvideo::DeviceContext;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let ctx = DeviceContext::headless()?;
    let props = unsafe { ctx.instance.get_physical_device_properties(ctx.pdev) };
    println!(
        "{}: decode family {}, compute family {}, status queries {}, unified video layouts {}",
        props.device_name_as_c_str()?.to_string_lossy(),
        ctx.decode.0,
        ctx.compute_family,
        ctx.requirements.query_status,
        ctx.requirements.unified_layouts
    );
    if let Some((family, _)) = ctx.optical_flow {
        let mut of = ash::vk::PhysicalDeviceOpticalFlowPropertiesNV::default();
        let mut p2 = ash::vk::PhysicalDeviceProperties2::default().push(&mut of);
        unsafe {
            ctx.instance
                .get_physical_device_properties2(ctx.pdev, &mut p2)
        };
        println!(
            "optical flow family {family}: grids {:?}, hint {}, cost {}, both directions {}, global {}, {}x{}..{}x{}",
            of.supported_output_grid_sizes,
            of.hint_supported,
            of.cost_supported,
            of.bidirectional_flow_supported,
            of.global_flow_supported,
            of.min_width,
            of.min_height,
            of.max_width,
            of.max_height
        );
        let api = ash::nv::optical_flow::Instance::load(&ctx.entry, &ctx.instance);
        for usage in [
            ash::vk::OpticalFlowUsageFlagsNV::INPUT,
            ash::vk::OpticalFlowUsageFlagsNV::OUTPUT,
            ash::vk::OpticalFlowUsageFlagsNV::COST,
            ash::vk::OpticalFlowUsageFlagsNV::GLOBAL_FLOW,
        ] {
            let info = ash::vk::OpticalFlowImageFormatInfoNV::default().usage(usage);
            let f = api.fp().get_physical_device_optical_flow_image_formats_nv;
            let mut n = 0;
            unsafe { f(ctx.pdev, &info, &mut n, std::ptr::null_mut()) }.result()?;
            let mut out = vec![ash::vk::OpticalFlowImageFormatPropertiesNV::default(); n as usize];
            unsafe { f(ctx.pdev, &info, &mut n, out.as_mut_ptr()) }.result()?;
            println!(
                "  {usage:?}: {:?}",
                out.iter().map(|f| f.format).collect::<Vec<_>>()
            );
        }
    } else {
        println!("optical flow: unavailable");
    }
    for c in &ctx.requirements.codecs {
        println!(
            "{:?} profile {}: {} bits {:?}, {}x{}..{}x{}, DPB {}, active refs {}, maximum StdVideo level {:?}, {:?} (coincide {}, distinct {}), film grain {}, {:?}, bitstream alignment {}/{}",
            c.codec,
            c.profile,
            c.bit_depth,
            c.chroma,
            c.min_extent.width,
            c.min_extent.height,
            c.max_extent.width,
            c.max_extent.height,
            c.max_dpb_slots,
            c.max_active_refs,
            c.max_level,
            c.output,
            c.coincide,
            c.distinct,
            c.film_grain,
            c.format,
            c.bitstream_offset_alignment,
            c.bitstream_size_alignment
        );
    }
    Ok(())
}
