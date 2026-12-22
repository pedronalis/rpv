//! The frame passes of step 5d on synthetic 4:2:0 pictures (8 and 10 bits): gradients, noise, one-pixel
//! saturated colour edges and text-like colour strokes on a flat ground. Runs on any Vulkan device (lavapipe:
//! `VK_DRIVER_FILES=.../lvp_icd.x86_64.json`); `RPV_NN_VALIDATE=1` fails a test on any validation finding.
use super::{FINDINGS, Gpu, open_gpu};
use ash::vk;
use rpv_image_vk::production::DeviceOwner;
use rpv_nn::{FrameIn, FrameOut, download};
use std::sync::atomic::Ordering;

/// Coded planes: luma codes, chroma (Cb, Cr) codes, and per chroma sample whether it sits on or beside a
/// saturated edge or stroke.
struct Picture {
    luma: Vec<u16>,
    chroma: Vec<[u16; 2]>,
    edge: Vec<bool>,
}

fn picture([w, h]: [u32; 2], ten: bool) -> Picture {
    let max: u32 = if ten { 1023 } else { 255 };
    let mut seed = 0x1234_5678u32;
    let mut noise = move || {
        seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        (seed >> 12) % (max + 1)
    };
    let mut luma = Vec::new();
    for y in 0..h {
        for x in 0..w {
            luma.push(match y * 3 / h {
                0 => (x * max / w + y) % (max + 1),
                1 => noise(),
                _ if x % 37 == 0 || y % 29 == 0 => max,
                _ if x % 37 == 1 => 0,
                _ => max / 4,
            } as u16);
        }
    }
    let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
    let flat = [max / 2 + 1; 2];
    let mut chroma = Vec::new();
    for cy in 0..ch {
        for cx in 0..cw {
            let c = match cy * 3 / ch {
                0 => [cx * max / cw, max - cy * max / ch],
                1 => [noise(), noise()],
                // One-sample-wide saturated lines, and a block of strokes like coloured caption text.
                _ if cx % 23 == 0 => [max, 0],
                _ if cy % 17 == 0 => [0, max],
                _ if (cw / 3..cw / 3 + 160).contains(&cx)
                    && (cy % 17 > 3 && cy % 17 < 13)
                    && ((cx / 3 + cy / 2) % 4 == 0 || cx % 7 == 0) =>
                {
                    [max * 9 / 10, max / 10]
                }
                _ => flat,
            };
            chroma.push(c.map(|v| v as u16));
        }
    }
    let at = |x: i64, y: i64| (y * i64::from(cw) + x) as usize;
    let mut edge = vec![false; chroma.len()];
    for cy in 0..i64::from(ch) {
        for cx in 0..i64::from(cw) {
            if (cy as u32) * 3 / ch < 2 {
                continue;
            }
            edge[at(cx, cy)] = (-1..=1).any(|dy| {
                (-1..=1).any(|dx| {
                    let (x, y) = (cx + dx, cy + dy);
                    x >= 0
                        && y >= 0
                        && x < i64::from(cw)
                        && y < i64::from(ch)
                        && chroma[at(x, y)] != flat.map(|v| v as u16)
                })
            });
        }
    }
    Picture { luma, chroma, edge }
}

/// Records with `f` into one command buffer, submits and waits.
fn run(g: &Gpu, f: impl FnOnce(vk::CommandBuffer)) {
    let d = &g.device;
    unsafe {
        let pool = d
            .create_command_pool(
                &vk::CommandPoolCreateInfo::default().queue_family_index(g.family),
                None,
            )
            .unwrap();
        let cb = d
            .allocate_command_buffers(
                &vk::CommandBufferAllocateInfo::default()
                    .command_pool(pool)
                    .command_buffer_count(1),
            )
            .unwrap()[0];
        d.begin_command_buffer(cb, &vk::CommandBufferBeginInfo::default())
            .unwrap();
        f(cb);
        d.end_command_buffer(cb).unwrap();
        let fence = d
            .create_fence(&vk::FenceCreateInfo::default(), None)
            .unwrap();
        d.queue_submit(
            g.queue,
            &[vk::SubmitInfo::default().command_buffers(&[cb])],
            fence,
        )
        .unwrap();
        d.wait_for_fences(&[fence], true, u64::MAX).unwrap();
        d.destroy_fence(fence, None);
        d.destroy_command_pool(pool, None);
    }
}

fn memory_type(g: &Gpu, bits: u32, want: vk::MemoryPropertyFlags) -> u32 {
    let m = g.memory();
    (0..m.memory_type_count)
        .find(|&i| bits & (1 << i) != 0 && m.memory_types[i as usize].property_flags.contains(want))
        .unwrap()
}

/// A sampled image of `format` holding `bytes` (tightly packed rows), in GENERAL layout, with its view.
struct Plane {
    image: vk::Image,
    view: vk::ImageView,
    memory: vk::DeviceMemory,
}

fn plane(g: &Gpu, format: vk::Format, [w, h]: [u32; 2], bytes: &[u8]) -> Plane {
    let d = &g.device;
    unsafe {
        let image = d
            .create_image(
                &vk::ImageCreateInfo::default()
                    .image_type(vk::ImageType::TYPE_2D)
                    .format(format)
                    .extent(vk::Extent3D {
                        width: w,
                        height: h,
                        depth: 1,
                    })
                    .mip_levels(1)
                    .array_layers(1)
                    .samples(vk::SampleCountFlags::TYPE_1)
                    .usage(vk::ImageUsageFlags::SAMPLED | vk::ImageUsageFlags::TRANSFER_DST),
                None,
            )
            .unwrap();
        let req = d.get_image_memory_requirements(image);
        let memory = d
            .allocate_memory(
                &vk::MemoryAllocateInfo::default()
                    .allocation_size(req.size)
                    .memory_type_index(memory_type(
                        g,
                        req.memory_type_bits,
                        vk::MemoryPropertyFlags::empty(),
                    )),
                None,
            )
            .unwrap();
        d.bind_image_memory(image, memory, 0).unwrap();
        let staging = d
            .create_buffer(
                &vk::BufferCreateInfo::default()
                    .size(bytes.len() as u64)
                    .usage(vk::BufferUsageFlags::TRANSFER_SRC),
                None,
            )
            .unwrap();
        let req = d.get_buffer_memory_requirements(staging);
        let host = vk::MemoryPropertyFlags::HOST_VISIBLE | vk::MemoryPropertyFlags::HOST_COHERENT;
        let staged = d
            .allocate_memory(
                &vk::MemoryAllocateInfo::default()
                    .allocation_size(req.size)
                    .memory_type_index(memory_type(g, req.memory_type_bits, host)),
                None,
            )
            .unwrap();
        d.bind_buffer_memory(staging, staged, 0).unwrap();
        let ptr = d
            .map_memory(staged, 0, req.size, vk::MemoryMapFlags::empty())
            .unwrap()
            .cast::<u8>();
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr, bytes.len());
        d.unmap_memory(staged);
        let range = vk::ImageSubresourceRange::default()
            .aspect_mask(vk::ImageAspectFlags::COLOR)
            .level_count(1)
            .layer_count(1);
        let to = |old, new, src, dst| {
            [vk::ImageMemoryBarrier::default()
                .src_access_mask(src)
                .dst_access_mask(dst)
                .old_layout(old)
                .new_layout(new)
                .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                .image(image)
                .subresource_range(range)]
        };
        let all = vk::PipelineStageFlags::ALL_COMMANDS;
        run(g, |cb| {
            let b = to(
                vk::ImageLayout::UNDEFINED,
                vk::ImageLayout::GENERAL,
                vk::AccessFlags::empty(),
                vk::AccessFlags::TRANSFER_WRITE,
            );
            d.cmd_pipeline_barrier(cb, all, all, vk::DependencyFlags::empty(), &[], &[], &b);
            d.cmd_copy_buffer_to_image(
                cb,
                staging,
                image,
                vk::ImageLayout::GENERAL,
                &[vk::BufferImageCopy::default()
                    .image_subresource(
                        vk::ImageSubresourceLayers::default()
                            .aspect_mask(vk::ImageAspectFlags::COLOR)
                            .layer_count(1),
                    )
                    .image_extent(vk::Extent3D {
                        width: w,
                        height: h,
                        depth: 1,
                    })],
            );
            let b = to(
                vk::ImageLayout::GENERAL,
                vk::ImageLayout::GENERAL,
                vk::AccessFlags::TRANSFER_WRITE,
                vk::AccessFlags::SHADER_READ,
            );
            d.cmd_pipeline_barrier(cb, all, all, vk::DependencyFlags::empty(), &[], &[], &b);
        });
        d.destroy_buffer(staging, None);
        d.free_memory(staged, None);
        let view = d
            .create_image_view(
                &vk::ImageViewCreateInfo::default()
                    .image(image)
                    .view_type(vk::ImageViewType::TYPE_2D)
                    .format(format)
                    .subresource_range(range),
                None,
            )
            .unwrap();
        Plane {
            image,
            view,
            memory,
        }
    }
}

fn drop_plane(g: &Gpu, p: Plane) {
    unsafe {
        g.device.destroy_image_view(p.view, None);
        g.device.destroy_image(p.image, None);
        g.device.free_memory(p.memory, None);
    }
}

/// Runs input then output pass on a `coded` frame, the picture `size` at `crop`; checks rule 1 (input form
/// within 1e-4 of the CPU reference) and the round trip (luma exact, chroma within 1 code). Returns the mean and
/// maximum chroma difference, the maximum on edge samples, and the ms of each pass (0 without timestamps).
fn round_trip(ten: bool, coded: [u32; 2], crop: [u32; 2], size: [u32; 2]) -> [f64; 5] {
    let g = open_gpu().unwrap();
    let pic = picture(coded, ten);
    let shift = if ten { 6 } else { 0 };
    let sample = |v: u16| -> Vec<u8> {
        if ten {
            (v << shift).to_le_bytes().to_vec()
        } else {
            vec![v as u8]
        }
    };
    let luma_bytes: Vec<u8> = pic.luma.iter().flat_map(|&v| sample(v)).collect();
    let chroma_bytes: Vec<u8> = pic
        .chroma
        .iter()
        .flat_map(|c| c.iter().flat_map(|&v| sample(v)))
        .collect();
    let (lf, cf) = if ten {
        (vk::Format::R16_UNORM, vk::Format::R16G16_UNORM)
    } else {
        (vk::Format::R8_UNORM, vk::Format::R8G8_UNORM)
    };
    let cw = coded[0].div_ceil(2);
    let luma = plane(&g, lf, coded, &luma_bytes);
    let chroma = plane(&g, cf, [cw, coded[1].div_ceil(2)], &chroma_bytes);
    let owner: std::sync::Arc<dyn DeviceOwner> = g.clone();
    let mut input = FrameIn::new(owner.clone(), size).unwrap();
    let mut output = FrameOut::new(owner, size, input.buffer()).unwrap();
    let d = &g.device;
    let queries = unsafe {
        d.create_query_pool(
            &vk::QueryPoolCreateInfo::default()
                .query_type(vk::QueryType::TIMESTAMP)
                .query_count(3),
            None,
        )
    }
    .unwrap();
    // Three runs: the last is timed on a warm device.
    let mut ms = [0.0; 2];
    for _ in 0..3 {
        run(&g, |cb| unsafe {
            d.cmd_reset_query_pool(cb, queries, 0, 3);
            d.cmd_write_timestamp(cb, vk::PipelineStageFlags::TOP_OF_PIPE, queries, 0);
            input
                .record(
                    cb,
                    luma.view,
                    chroma.view,
                    coded,
                    vk::ImageLayout::GENERAL,
                    ten,
                    crop,
                )
                .unwrap();
            d.cmd_write_timestamp(cb, vk::PipelineStageFlags::BOTTOM_OF_PIPE, queries, 1);
            output.record(cb, ten).unwrap();
            d.cmd_write_timestamp(cb, vk::PipelineStageFlags::BOTTOM_OF_PIPE, queries, 2);
        });
        if g.timestamps {
            let mut t = [0u64; 3];
            unsafe {
                d.get_query_pool_results(
                    queries,
                    0,
                    &mut t,
                    vk::QueryResultFlags::TYPE_64 | vk::QueryResultFlags::WAIT,
                )
            }
            .unwrap();
            let tick = |a: u64, b: u64| (b.wrapping_sub(a) & g.tick_mask) as f64 * g.ms_per_tick;
            ms = [tick(t[0], t[1]), tick(t[1], t[2])];
        }
    }
    let [w, h] = size;
    let (n, (q, f)) = ((w * h) as usize, (input.buffer(), output.buffer()));
    let form: Vec<f32> = download(&*g, g.queue, g.family, q.0, q.1)
        .unwrap()
        .as_chunks::<4>()
        .0
        .iter()
        .map(|b| f32::from_le_bytes(*b))
        .collect();
    let (uv, total) = FrameOut::layout(size, ten);
    let out = download(&*g, g.queue, g.family, f.0, total).unwrap();
    let div = if ten { 1020.0 } else { 255.0 };
    let code_at = |offset: usize, i: usize| -> u16 {
        if ten {
            u16::from_le_bytes([out[offset + 2 * i], out[offset + 2 * i + 1]]) >> shift
        } else {
            u16::from(out[offset + i])
        }
    };
    let mut worst_form = 0f64;
    for y in 0..h {
        for x in 0..w {
            let i = (y * w + x) as usize;
            let l = pic.luma[((crop[1] + y) * coded[0] + crop[0] + x) as usize];
            let c = pic.chroma[((crop[1] / 2 + y / 2) * cw + crop[0] / 2 + x / 2) as usize];
            let want = [
                f64::from(l) / div,
                f64::from(c[0]) / div,
                f64::from(c[1]) / div,
                0.0,
            ];
            for k in 0..4 {
                worst_form = worst_form.max((f64::from(form[4 * i + k]) - want[k]).abs());
            }
            assert_eq!(code_at(0, i), l, "luma at {x},{y}");
        }
    }
    assert!(worst_form <= 1e-4, "input form off by {worst_form}");
    let (ow, oh) = (w.div_ceil(2), h.div_ceil(2));
    let (mut sum, mut max, mut edge_max, mut count) = (0f64, 0u16, 0u16, 0usize);
    for cy in 0..oh {
        for cx in 0..ow {
            let j = (cy * ow + cx) as usize;
            let at = ((crop[1] / 2 + cy) * cw + crop[0] / 2 + cx) as usize;
            for k in 0..2 {
                let diff = code_at(uv as usize, 2 * j + k).abs_diff(pic.chroma[at][k]);
                sum += f64::from(diff);
                count += 1;
                max = max.max(diff);
                if pic.edge[at] {
                    edge_max = edge_max.max(diff);
                }
            }
        }
    }
    assert!(max <= 1, "chroma off by {max} codes");
    assert_eq!(n * 16, form.len() * 4);
    unsafe { d.destroy_query_pool(queries, None) };
    drop((input, output));
    drop_plane(&g, luma);
    drop_plane(&g, chroma);
    assert_eq!(FINDINGS.load(Ordering::Relaxed), 0, "validation findings");
    let r = [
        sum / count as f64,
        f64::from(max),
        f64::from(edge_max),
        ms[0],
        ms[1],
    ];
    eprintln!(
        "frame pass ten={ten} coded={coded:?} crop={crop:?} size={size:?} on {}: chroma diff mean {:.6} max {} edge max {}; ms in {:.4} out {:.4}",
        g.name, r[0], r[1], r[2], r[3], r[4]
    );
    r
}

#[test]
#[ignore = "needs a Vulkan device: lavapipe (VK_DRIVER_FILES) or the card through the screen guard"]
fn frame_in_form_and_round_trip_8_bit() {
    round_trip(false, [1920, 1080], [0, 0], [1920, 1080]);
}

#[test]
#[ignore = "needs a Vulkan device: lavapipe (VK_DRIVER_FILES) or the card through the screen guard"]
fn frame_in_form_and_round_trip_10_bit() {
    round_trip(true, [1920, 1080], [0, 0], [1920, 1080]);
}

#[test]
#[ignore = "needs a Vulkan device: lavapipe (VK_DRIVER_FILES) or the card through the screen guard"]
fn frame_round_trip_of_1088_coded_frames_with_crop() {
    for ten in [false, true] {
        round_trip(ten, [1920, 1088], [0, 0], [1920, 1080]);
        round_trip(ten, [1920, 1088], [0, 8], [1920, 1080]);
    }
}

#[test]
#[ignore = "needs a Vulkan device and installed rife426.json; run via phase7-offscreen-guard.py"]
fn rife_color_matrix_range_and_hold_bounds_4320p_and_8x8() {
    use rpv_nn::{ColorMatrix, NN_BUDGET, Rife, sha256, upload};
    FINDINGS.store(0, Ordering::Relaxed);
    let home = std::env::var_os("HOME").expect("HOME");
    let manifest = std::path::PathBuf::from(home).join(".local/share/rpv/models/rife426.json");
    let msha = sha256(&std::fs::read(&manifest).expect("installed rife426.json"));
    let g = open_gpu().unwrap();
    let d = g.device();
    let make_src = |size: [u32; 2]| -> (vk::Buffer, vk::DeviceMemory, u64) {
        let bytes = u64::from(size[0]) * u64::from(size[1]) * 16;
        let buf = unsafe {
            d.create_buffer(
                &vk::BufferCreateInfo::default().size(bytes).usage(
                    vk::BufferUsageFlags::STORAGE_BUFFER
                        | vk::BufferUsageFlags::TRANSFER_SRC
                        | vk::BufferUsageFlags::TRANSFER_DST,
                ),
                None,
            )
            .unwrap()
        };
        let req = unsafe { d.get_buffer_memory_requirements(buf) };
        let mem_props = g.memory();
        let ty = (0..mem_props.memory_type_count)
            .find(|&i| {
                req.memory_type_bits & (1 << i) != 0
                    && mem_props.memory_types[i as usize]
                        .property_flags
                        .contains(vk::MemoryPropertyFlags::DEVICE_LOCAL)
            })
            .unwrap();
        let mem = unsafe {
            d.allocate_memory(
                &vk::MemoryAllocateInfo::default()
                    .allocation_size(req.size)
                    .memory_type_index(ty),
                None,
            )
            .unwrap()
        };
        unsafe { d.bind_buffer_memory(buf, mem, 0).unwrap() };
        (buf, mem, bytes)
    };
    let run_flat = |size: [u32; 2], matrix: ColorMatrix, full: bool, ycc: [f32; 3]| {
        let (buf, mem, bytes) = make_src(size);
        let n = (size[0] * size[1]) as usize;
        let mut data = Vec::with_capacity(n * 16);
        for _ in 0..n {
            for f in [ycc[0], ycc[1], ycc[2], 0.0f32] {
                data.extend_from_slice(&f.to_le_bytes());
            }
        }
        upload(&*g, g.queue, g.family, buf, &data).unwrap();
        let mut r = Rife::new_with_hold(
            g.clone(),
            &manifest,
            &msha,
            size,
            (buf, bytes),
            NN_BUDGET,
            true,
        )
        .unwrap();
        r.set_color(matrix, full);
        let (g0, s0) = r.push(true);
        r.run(g.queue, g.family, g0, s0).unwrap();
        r.confirm(g0);
        let (g1, s1) = r.push(false);
        r.run(g.queue, g.family, g1, s1).unwrap();
        r.confirm(g1);
        let (out_buf, out_bytes) = r.output();
        let out_raw = download(&*g, g.queue, g.family, out_buf, out_bytes).unwrap();
        let out: Vec<f32> = out_raw
            .as_chunks::<4>()
            .0
            .iter()
            .map(|c| f32::from_le_bytes(*c))
            .collect();
        assert!(
            out.iter().all(|v| v.is_finite()),
            "NaN/Inf in RIFE output for {size:?}"
        );
        let mid = ((size[1] / 2) * size[0] + size[0] / 2) as usize * 4;
        for c in 0..3 {
            let diff = (out[mid + c] - ycc[c]).abs();
            assert!(
                diff <= 2e-3,
                "size={size:?} matrix={matrix:?} full={full} ch={c}: got {} expected {} diff={diff}",
                out[mid + c],
                ycc[c]
            );
        }
        drop(r);
        unsafe {
            d.destroy_buffer(buf, None);
            d.free_memory(mem, None);
        }
    };
    // 1. Color matrix & full/limited range roundtrip on saturated Y'CbCr.
    run_flat(
        [64, 64],
        ColorMatrix::Bt601,
        false,
        [140.0 / 255.0, 96.0 / 255.0, 176.0 / 255.0],
    );
    run_flat(
        [64, 64],
        ColorMatrix::Bt601,
        true,
        [140.0 / 255.0, 96.0 / 255.0, 176.0 / 255.0],
    );
    run_flat(
        [64, 64],
        ColorMatrix::Bt709,
        false,
        [140.0 / 255.0, 96.0 / 255.0, 176.0 / 255.0],
    );
    // 2. Tiny <=16px picture (mw == 0, mh == 0): no division-by-zero NaN in hold pass.
    run_flat(
        [8, 8],
        ColorMatrix::Bt709,
        false,
        [128.0 / 255.0, 128.0 / 255.0, 128.0 / 255.0],
    );
    // 3. >4096p height (mh == 135 > 128): no workgroup array OOB in hold pass.
    run_flat(
        [64, 4320],
        ColorMatrix::Bt709,
        false,
        [128.0 / 255.0, 128.0 / 255.0, 128.0 / 255.0],
    );
    assert_eq!(FINDINGS.load(Ordering::Relaxed), 0, "validation findings");
}

/// The close pass (FORMAT, "Close pass", R = 4) against a plain CPU closing, on a hold map uploaded between the
/// hold pass and it: sparse specks, bands with holes, the picture's edges, and padded texels at 1 that must not be
/// read nor written.
#[test]
#[ignore = "needs a Vulkan device and installed rife426.json; run via phase7-offscreen-guard.py"]
fn rife_close_pass_fills_holes_like_the_cpu() {
    use rpv_nn::{NN_BUDGET, Rife, sha256, upload};
    const R: isize = 4;
    FINDINGS.store(0, Ordering::Relaxed);
    let home = std::env::var_os("HOME").expect("HOME");
    let manifest = std::path::PathBuf::from(home).join(".local/share/rpv/models/rife426.json");
    let msha = sha256(&std::fs::read(&manifest).expect("installed rife426.json"));
    let g = open_gpu().unwrap();
    for size in [[1930u32, 1090], [8, 8]] {
        let [w, h] = size;
        let bytes = u64::from(w * h) * 16;
        let src = super::source_buffer(&g, bytes).unwrap();
        let mut r = Rife::new_with_hold(
            g.clone(),
            &manifest,
            &msha,
            size,
            (src.1, bytes),
            NN_BUDGET,
            true,
        )
        .unwrap();
        let close = r.step_names().iter().position(|n| n == "close").unwrap();
        let (g0, s0) = r.push(true);
        r.run(g.queue, g.family, g0, s0).unwrap();
        r.confirm(g0);
        let (g1, s1) = r.push(false);
        r.run(g.queue, g.family, g1, s1.start..close).unwrap();
        let hw = (w.div_ceil(64) * 2) as usize;
        let hh = (h.div_ceil(64) * 2) as usize;
        let (tw, th) = (w.div_ceil(32) as isize, h.div_ceil(32) as isize);
        let inside = |x: isize, y: isize| x >= 0 && y >= 0 && x < tw && y < th;
        let raw = |x: isize, y: isize, c: usize| -> f32 {
            if !inside(x, y) {
                return 1.0;
            }
            let k = (x * 7 + y * 13 + c as isize * 5) as usize;
            if (x / 10 + y / 7) % 3 == 0
                && !(x % 10 >= 3 && x % 10 < 6 + 2 * c as isize && y % 7 == 3)
            {
                1.0
            } else if k.wrapping_mul(2_654_435_761) % 100 < 6 {
                (k % 9) as f32 / 8.0
            } else {
                0.0
            }
        };
        let mut texels = Vec::with_capacity(hw * hh * 16);
        for y in 0..hh as isize {
            for x in 0..hw as isize {
                for v in [raw(x, y, 0), raw(x, y, 1), -7.0, -7.0] {
                    texels.extend_from_slice(&f32::to_le_bytes(v));
                }
            }
        }
        let (hold, len) = r.buffer("hold").unwrap();
        assert_eq!(len as usize, texels.len());
        upload(&*g, g.queue, g.family, hold, &texels).unwrap();
        r.run(g.queue, g.family, g1, close..s1.end).unwrap();
        r.confirm(g1);
        let got: Vec<f32> = download(&*g, g.queue, g.family, hold, len)
            .unwrap()
            .as_chunks::<4>()
            .0
            .iter()
            .map(|c| f32::from_le_bytes(*c))
            .collect();
        let dil = |x: isize, y: isize, c: usize| -> f32 {
            if !inside(x, y) {
                return 1.0;
            }
            let mut m = 0f32;
            for dy in -R..=R {
                for dx in -R..=R {
                    if inside(x + dx, y + dy) {
                        m = m.max(raw(x + dx, y + dy, c));
                    }
                }
            }
            m
        };
        let (mut filled, mut wrong) = (0, 0);
        for y in 0..hh as isize {
            for x in 0..hw as isize {
                let at = (y as usize * hw + x as usize) * 4;
                for c in 0..2 {
                    let want = if inside(x, y) {
                        let mut m = 1f32;
                        for dy in -R..=R {
                            for dx in -R..=R {
                                m = m.min(dil(x + dx, y + dy, c));
                            }
                        }
                        filled += usize::from(m > raw(x, y, c));
                        m
                    } else {
                        -7.0
                    };
                    let v = got[at + 2 + c];
                    if v != want {
                        wrong += 1;
                        if wrong <= 5 {
                            eprintln!(
                                "{size:?} texel ({x}, {y}) channel {c}: got {v}, want {want}"
                            );
                        }
                    }
                }
            }
        }
        eprintln!("close {size:?}: {filled} texel channels filled, {wrong} wrong");
        assert_eq!(wrong, 0, "{size:?}");
        if w > 64 {
            assert!(filled > 50, "{size:?}: the map exercises the fill");
        }
        drop(r);
        drop(src);
    }
    assert_eq!(FINDINGS.load(Ordering::Relaxed), 0, "validation findings");
}

#[test]
#[ignore = "needs a Vulkan device and installed rife426.json; run via phase7-offscreen-guard.py"]
fn rife_shared_pipeline_bank_and_pipeline_cache_validation() {
    use rpv_nn::{NN_BUDGET, Rife, sha256};
    FINDINGS.store(0, Ordering::Relaxed);
    let home = std::env::var_os("HOME").expect("HOME");
    let manifest = std::path::PathBuf::from(home).join(".local/share/rpv/models/rife426.json");
    let msha = sha256(&std::fs::read(&manifest).expect("installed rife426.json"));
    let g = open_gpu().unwrap();
    let d = g.device();
    let bytes = 64u64 * 64 * 16;
    let src = super::source_buffer(&g, bytes).unwrap();
    let r = Rife::new_with_hold(
        g.clone(),
        &manifest,
        &msha,
        [64, 64],
        (src.1, bytes),
        NN_BUDGET,
        true,
    )
    .unwrap();
    let unique = r.shared_plan_pipeline_count();
    eprintln!("rife shared PipelineBank unique pipelines across 6 plans: {unique}");
    // Without sharing/lazy base shaders, 6 plans compiled >= 48 base pipelines + duplicate variants (~60+).
    assert!(
        unique > 0 && unique <= 24,
        "expected shared PipelineBank to deduplicate across head+5 blocks, got {unique}"
    );
    let total_bytes = r.allocated_bytes();
    eprintln!("rife total allocated_bytes (head + 5 blocks + 12 RIFE buffers): {total_bytes}");
    assert!(total_bytes > 0);
    drop(r);
    // Tight budget (1 byte below total_bytes) must be rejected cleanly with Error::TooLarge.
    let too_tight = Rife::new_with_hold(
        g.clone(),
        &manifest,
        &msha,
        [64, 64],
        (src.1, bytes),
        total_bytes - 1,
        true,
    );
    assert!(
        matches!(too_tight, Err(rpv_nn::Error::TooLarge { needed, budget }) if needed == total_bytes && budget == total_bytes - 1),
        "expected TooLarge for budget {}, got {:?}",
        total_bytes - 1,
        too_tight.err()
    );
    drop(src);
    let cache = *g.pipeline_cache.read().unwrap();
    assert_ne!(cache, vk::PipelineCache::null());
    let data = unsafe { d.get_pipeline_cache_data(cache) }.unwrap();
    assert!(
        !data.is_empty(),
        "driver pipeline cache blob must be populated"
    );
    eprintln!("pipeline cache blob size: {} bytes", data.len());
    assert_eq!(FINDINGS.load(Ordering::Relaxed), 0, "validation findings");
}

#[test]
#[ignore = "needs a Vulkan device and installed rife426.json; run via phase7-offscreen-guard.py"]
fn rife_timestep_moves_a_square_through_the_pair() {
    use rpv_nn::{NN_BUDGET, Rife, RifeOptions, sha256};
    FINDINGS.store(0, Ordering::Relaxed);
    let home = std::env::var_os("HOME").expect("HOME");
    let manifest = std::path::PathBuf::from(home).join(".local/share/rpv/models/rife426.json");
    let msha = sha256(&std::fs::read(&manifest).expect("installed rife426.json"));
    let g = open_gpu().unwrap();
    let owner: std::sync::Arc<dyn DeviceOwner> = g.clone();
    let (q, f) = (g.queue, g.family);
    let size = [1920u32, 1080];
    let (w, h) = (size[0] as usize, size[1] as usize);
    // A 64 px checkered square on a flat ground, 24 px further right in the second picture.
    let (y0, side, ground) = (500usize, 64usize, 40u8);
    let luma = |x0: usize| -> Vec<u8> {
        (0..h)
            .flat_map(|y| {
                (0..w).map(move |x| {
                    if (x0..x0 + side).contains(&x) && (y0..y0 + side).contains(&y) {
                        if ((x - x0) / 8 + (y - y0) / 8).is_multiple_of(2) {
                            230
                        } else {
                            170
                        }
                    } else {
                        ground
                    }
                })
            })
            .collect()
    };
    let centroid = |l: &[u8]| -> f64 {
        let (mut sum, mut wsum) = (0.0, 0.0);
        for y in y0..y0 + side {
            for x in 700..1000 {
                let wt = f64::from(l[y * w + x].saturating_sub(ground + 8));
                sum += wt * x as f64;
                wsum += wt;
            }
        }
        sum / wsum
    };
    let (l0, l1) = (luma(800), luma(824));
    let (c0, c1) = (centroid(&l0), centroid(&l1));
    let chroma = vec![128u8; w * h / 2];
    let planes: Vec<(Plane, Plane)> = [&l0, &l1]
        .iter()
        .map(|l| {
            (
                plane(&g, vk::Format::R8_UNORM, size, l),
                plane(
                    &g,
                    vk::Format::R8G8_UNORM,
                    [size[0] / 2, size[1] / 2],
                    &chroma,
                ),
            )
        })
        .collect();
    let mut r = Rife::new_with_options(
        owner.clone(),
        &manifest,
        &msha,
        size,
        None,
        NN_BUDGET,
        RifeOptions {
            hold: true,
            keep_block4_feat: false,
            fused_frame_in: true,
            fused_frame_out: true,
            ..RifeOptions::default()
        },
    )
    .unwrap();
    assert!(r.fused_frame_out());
    r.set_output_ten(false);
    let mut generation = 0;
    for (i, p) in planes.iter().enumerate() {
        r.set_frame_in(
            p.0.view,
            p.1.view,
            size,
            vk::ImageLayout::GENERAL,
            false,
            [0, 0],
        )
        .unwrap();
        let steps;
        (generation, steps) = r.push(i == 0);
        r.run(q, f, generation, steps).unwrap();
    }
    let read = |r: &Rife| {
        let (buf, len) = r.output();
        download(&*owner, q, f, buf, len).unwrap()
    };
    let half = read(&r);
    assert!(r.set_timestep(0).is_err() && r.set_timestep(8).is_err());
    for eighths in [2u32, 6, 4] {
        r.set_timestep(eighths).unwrap();
        r.run(q, f, generation, r.pair_steps()).unwrap();
        let out = read(&r);
        let t = f64::from(eighths) / 8.0;
        let (got, want) = (centroid(&out[..w * h]), c0 + t * (c1 - c0));
        eprintln!("t = {t}: centroid {got:.2}, pictures {c0:.2} .. {c1:.2}, expected {want:.2}");
        assert!(
            (got - want).abs() <= 1.5,
            "t = {t}: centroid {got:.2}, expected {want:.2}"
        );
        if eighths == 4 {
            assert!(
                out == half,
                "a replay at 1/2 differs from the pair's own run"
            );
        }
    }
    assert_eq!(FINDINGS.load(Ordering::Relaxed), 0, "validation findings");
    drop(r);
    for p in planes {
        drop_plane(&g, p.0);
        drop_plane(&g, p.1);
    }
}

#[test]
#[ignore = "needs a Vulkan device and installed rife426.json; run via phase7-offscreen-guard.py"]
fn rife_fused_frame_in_out_and_pruned_block4_match_unfused_zero_ulp() {
    use rpv_nn::{NN_BUDGET, Rife, RifeOptions, sha256};
    FINDINGS.store(0, Ordering::Relaxed);
    let home = std::env::var_os("HOME").expect("HOME");
    let manifest = std::path::PathBuf::from(home).join(".local/share/rpv/models/rife426.json");
    let msha = sha256(&std::fs::read(&manifest).expect("installed rife426.json"));
    let g = open_gpu().unwrap();
    let owner: std::sync::Arc<dyn DeviceOwner> = g.clone();
    let (q, f) = (g.queue, g.family);

    let make_planes = |coded: [u32; 2], ten: bool, seed_flip: bool| -> (Plane, Plane) {
        let mut pic = picture(coded, ten);
        if seed_flip {
            pic.luma.reverse();
            pic.chroma.reverse();
        }
        let shift = if ten { 6 } else { 0 };
        let sample = |v: u16| -> Vec<u8> {
            if ten {
                (v << shift).to_le_bytes().to_vec()
            } else {
                vec![v as u8]
            }
        };
        let lb: Vec<u8> = pic.luma.iter().flat_map(|&v| sample(v)).collect();
        let cb: Vec<u8> = pic
            .chroma
            .iter()
            .flat_map(|c| c.iter().flat_map(|&v| sample(v)))
            .collect();
        let (lf, cf) = if ten {
            (vk::Format::R16_UNORM, vk::Format::R16G16_UNORM)
        } else {
            (vk::Format::R8_UNORM, vk::Format::R8G8_UNORM)
        };
        (
            plane(&g, lf, coded, &lb),
            plane(&g, cf, [coded[0].div_ceil(2), coded[1].div_ceil(2)], &cb),
        )
    };

    for (size, coded, crop, ten, expect_fused_out) in [
        ([1920, 1080], [1920, 1080], [0, 0], false, true),
        ([1920, 1080], [1920, 1088], [0, 8], true, true),
        ([1918, 1080], [1920, 1088], [2, 8], true, false),
        ([854, 480], [854, 480], [0, 0], false, false),
    ] {
        let p0 = make_planes(coded, ten, false);
        let p1 = make_planes(coded, ten, true);

        let mut frame_in = FrameIn::new(owner.clone(), size).unwrap();
        let mut r_unfused = Rife::new_with_options(
            owner.clone(),
            &manifest,
            &msha,
            size,
            Some(frame_in.buffer()),
            NN_BUDGET,
            RifeOptions {
                hold: true,
                keep_block4_feat: true,
                fused_frame_in: false,
                fused_frame_out: false,
                ..RifeOptions::default()
            },
        )
        .unwrap();
        let unfused_has_head0 = r_unfused.step_names().iter().any(|s| s == "head.0");
        assert!(!r_unfused.fused_frame_in());
        assert!(!r_unfused.fused_frame_out());
        let mut frame_out = FrameOut::new(owner.clone(), size, r_unfused.output()).unwrap();
        let unfused_bytes =
            r_unfused.allocated_bytes() + frame_in.buffer().1 + frame_out.buffer().1;

        for (i, p) in [&p0, &p1].iter().enumerate() {
            run(&g, |cb| unsafe {
                frame_in
                    .record(
                        cb,
                        p.0.view,
                        p.1.view,
                        coded,
                        vk::ImageLayout::GENERAL,
                        ten,
                        crop,
                    )
                    .unwrap();
            });
            let (generation, steps) = r_unfused.push(i == 0);
            r_unfused.run(q, f, generation, steps).unwrap();
        }
        run(&g, |cb| unsafe {
            frame_out.record(cb, ten).unwrap();
        });
        let total = FrameOut::layout(size, ten).1;
        let expected = download(&*owner, q, f, frame_out.buffer().0, total).unwrap();
        drop(frame_out);
        drop(r_unfused);
        drop(frame_in);

        let mut r_fused = Rife::new_with_options(
            owner.clone(),
            &manifest,
            &msha,
            size,
            None,
            NN_BUDGET,
            RifeOptions {
                hold: true,
                keep_block4_feat: false,
                fused_frame_in: true,
                fused_frame_out: true,
                ..RifeOptions::default()
            },
        )
        .unwrap();
        assert!(r_fused.fused_frame_in());
        if unfused_has_head0 {
            assert!(
                !r_fused.step_names().iter().any(|s| s == "head.0"),
                "expected colour_yuv_head0 to fuse head.0"
            );
        }
        assert_eq!(r_fused.fused_frame_out(), expect_fused_out);
        let mut fallback_out = if r_fused.fused_frame_out() {
            None
        } else {
            Some(FrameOut::new(owner.clone(), size, r_fused.output()).unwrap())
        };
        let fused_total_bytes =
            r_fused.allocated_bytes() + fallback_out.as_ref().map_or(0, |f| f.buffer().1);
        eprintln!(
            "rife {size:?} ten={ten}: allocated_bytes fused={fused_total_bytes} unfused={unfused_bytes}"
        );
        assert!(
            fused_total_bytes < unfused_bytes,
            "expected ScratchPool + fused I/O to reduce VRAM ({fused_total_bytes} vs {unfused_bytes})"
        );

        for (i, p) in [&p0, &p1].iter().enumerate() {
            r_fused
                .set_frame_in(
                    p.0.view,
                    p.1.view,
                    coded,
                    vk::ImageLayout::GENERAL,
                    ten,
                    crop,
                )
                .unwrap();
            let (generation, steps) = r_fused.push(i == 0);
            r_fused.run(q, f, generation, steps).unwrap();
        }
        let got_buf = if let Some(fo) = fallback_out.as_mut() {
            run(&g, |cb| unsafe { fo.record(cb, ten).unwrap() });
            fo.buffer().0
        } else {
            r_fused.set_output_ten(ten);
            let (buf, len) = r_fused.output();
            assert_eq!(len, total);
            buf
        };
        let got = download(&*owner, q, f, got_buf, total).unwrap();
        let differ = got.iter().zip(&expected).filter(|(a, b)| a != b).count();
        assert_eq!(
            differ, 0,
            "byte difference for {size:?} ten={ten} crop={crop:?}"
        );
        drop(fallback_out);
        drop(r_fused);
        drop_plane(&g, p0.0);
        drop_plane(&g, p0.1);
        drop_plane(&g, p1.0);
        drop_plane(&g, p1.1);
    }
    assert_eq!(FINDINGS.load(Ordering::Relaxed), 0, "validation findings");
}
