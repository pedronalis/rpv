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
