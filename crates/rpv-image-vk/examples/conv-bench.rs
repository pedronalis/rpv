//! Layer-cost bench for docs/plans/2026-11-15-restauro-nivel-2.md, step 1. Throwaway: the
//! `rpv-nn` engine replaces it. Run only through the main checkout's screen guard:
//!   phase3-screen-guard.py env nice -n 19 <bin> <report.json>
//! Times every convolution of the four pilot networks as one WGSL compute pass each, in fp32
//! (`mat4x4 * vec4`) and packed int8 (`dot4I8Packed`), with a timestamp after every layer.
//! `RPV_CONV_BENCH_VALIDATE=1` loads the validation layer for a short untimed pass; the layer
//! prints its findings, the caller greps for them.
#![allow(
    clippy::too_many_arguments,
    clippy::manual_is_multiple_of,
    clippy::manual_checked_ops
)]
use ash::vk;
use ash::vk::TaggedStructure;

const WARMUP: usize = 50;
const RUNS: usize = 200;

#[derive(Clone, Copy)]
struct Layer {
    cin: u32,
    cout: u32,
    k: u32,
    /// SPABV2 attention: `(x + out3) * tanh(conv1x1(out3))` fused into the 1x1 pass.
    att: bool,
    /// Output grid of this pass when it is not the net's (RIFE runs each block on its own grid).
    grid: Option<[u32; 2]>,
    /// Bilinear sample pass instead of a convolution, reading this fp32 source grid:
    /// `cin == cout` = four times the channel quads, `k` unused.
    sample: Option<[u32; 2]>,
    /// Report group (`head`, `block0`, `samples`, ...); empty for the restoration nets.
    tag: &'static str,
    /// Fused sample pass `(f, second source grid)`: `f` bilinear fetches of one quad each, from
    /// `sample` (first half) and the second grid (second half); `cin` = 16, `cout` = 4q.
    fused: Option<(u32, [u32; 2])>,
}
struct Net {
    name: &'static str,
    grid: [u32; 2],
    layers: Vec<Layer>,
}
fn conv(cin: u32, cout: u32, k: u32) -> Layer {
    Layer {
        cin,
        cout,
        k,
        att: false,
        grid: None,
        sample: None,
        tag: "",
        fused: None,
    }
}
/// traiNNer-redux `spanf3` after `switch_to_deploy`, on the unshuffled grid.
fn span(name: &'static str, grid: [u32; 2], cin: u32, f: u32, blocks: usize) -> Net {
    let mut layers = vec![conv(cin, f, 3)];
    for _ in 0..blocks {
        layers.extend([conv(f, f, 3); 3]);
        layers.push(Layer {
            att: true,
            ..conv(f, f, 1)
        });
    }
    layers.extend([conv(4 * f, f, 1), conv(f, 48, 3)]);
    Net { name, grid, layers }
}
/// traiNNer-redux `compact` (SRVGGNetCompact); RGB padded to four channels.
fn compact(name: &'static str, grid: [u32; 2], f: u32, convs: usize, cout: u32) -> Net {
    let mut layers = vec![conv(4, f, 3)];
    layers.extend(vec![conv(f, f, 3); convs]);
    layers.push(conv(f, cout, 3));
    Net { name, grid, layers }
}
/// A sample pass of `q` channel quads from grid `src` to grid `dst`.
fn sample(q: u32, src: [u32; 2], dst: [u32; 2]) -> Layer {
    Layer {
        grid: Some(dst),
        sample: Some(src),
        tag: "samples",
        ..conv(4 * q, 4 * q, 0)
    }
}
/// RIFE 4.26 (`IFNet_HDv3_v4_26`) for one frame pair on the padded grid `[w, h]`, cost shape
/// only: a stride-2 convolution is a 3x3 on its output grid; `ConvTranspose2d(cin, cout, 4, 2,
/// 1)` is a conv cin -> 4*cout on its input grid, 3x3 (`k = 3`, what the exporter emits today)
/// or 2x2 (`k = 2`, a dedicated operation). The other frame's head features are reused.
fn rife(name: &'static str, [w, h]: [u32; 2], k: u32) -> Net {
    const BLOCKS: [(&str, u32, u32); 5] = [
        ("block0", 192, 16),
        ("block1", 128, 8),
        ("block2", 96, 4),
        ("block3", 64, 2),
        ("block4", 32, 1),
    ];
    let at = |l: Layer, grid, tag| Layer {
        grid: Some(grid),
        tag,
        ..l
    };
    let full = [w, h];
    let half = [w / 2, h / 2];
    let mut layers = vec![
        at(conv(4, 16, 3), half, "head"),
        at(conv(16, 16, 3), half, "head"),
        at(conv(16, 16, 3), half, "head"),
        at(conv(16, 16, k), half, "head"),
    ];
    for (i, (tag, c, s)) in BLOCKS.into_iter().enumerate() {
        let scaled = [w / s, h / s];
        if i == 0 {
            layers.push(sample(4, full, scaled));
        } else {
            layers.extend([sample(1, full, full); 2]);
            layers.push(sample(7, full, scaled));
        }
        let outer = [w / (2 * s), h / (2 * s)];
        let inner = [w / (4 * s), h / (4 * s)];
        let cin = if i == 0 { 16 } else { 28 };
        layers.push(at(conv(cin, c / 2, 3), outer, tag));
        layers.push(at(conv(c / 2, c, 3), inner, tag));
        layers.extend([at(conv(c, c, 3), inner, tag); 8]);
        layers.push(at(conv(c, 208, k), inner, tag));
        if s != 1 {
            layers.push(sample(4, scaled, full));
        }
        layers.extend([sample(1, full, full); 2]);
    }
    layers.push(sample(1, full, full));
    Net {
        name,
        grid: full,
        layers,
    }
}
/// Round two (`rife2`): the per-block convolutions of `rife`, with one fused sample pass per
/// block input instead of the separate warps and resizes. `blocks`: (tag, c, s); `inputs`:
/// (f, q, whether half the fetches read the previous block's input grid); `last`: f of the
/// final warp and blend on the full grid.
fn rife2(
    name: &'static str,
    [w, h]: [u32; 2],
    k: u32,
    blocks: [(&'static str, u32, u32); 5],
    inputs: [(u32, u32, bool); 5],
    last: u32,
) -> Net {
    let at = |l: Layer, grid, tag| Layer {
        grid: Some(grid),
        tag,
        ..l
    };
    let fused = |f, q, previous, grid| Layer {
        grid: Some(grid),
        sample: Some([w, h]),
        fused: Some((f, previous)),
        tag: "samples",
        ..conv(16, 4 * q, 0)
    };
    let full = [w, h];
    let half = [w / 2, h / 2];
    let mut layers = vec![
        at(conv(4, 16, 3), half, "head"),
        at(conv(16, 16, 3), half, "head"),
        at(conv(16, 16, 3), half, "head"),
        at(conv(16, 16, k), half, "head"),
    ];
    let mut previous = full;
    for (i, ((tag, c, s), (f, q, reads_previous))) in blocks.into_iter().zip(inputs).enumerate() {
        let input = [w / s, h / s];
        layers.push(fused(
            f,
            q,
            if reads_previous { previous } else { full },
            input,
        ));
        previous = input;
        let outer = [w / (2 * s), h / (2 * s)];
        let inner = [w / (4 * s), h / (4 * s)];
        let cin = if i == 0 { 16 } else { 28 };
        layers.push(at(conv(cin, c / 2, 3), outer, tag));
        layers.push(at(conv(c / 2, c, 3), inner, tag));
        layers.extend([at(conv(c, c, 3), inner, tag); 8]);
        layers.push(at(conv(c, 208, k), inner, tag));
    }
    layers.push(fused(last, 1, full, full));
    Net {
        name,
        grid: full,
        layers,
    }
}
/// Fused sample pass: `f` bilinear fetches of one quad each (sources hold four quads per
/// pixel, both at the start of the source buffer), summed into `q` output quads.
fn fused_wgsl(f: u32, q: u32, a: [u32; 2], b: [u32; 2], [w, h]: [u32; 2]) -> String {
    let mut s = format!(
        "@group(0) @binding(0) var<storage, read> src: array<vec4<f32>>;
@group(0) @binding(1) var<storage, read_write> dst: array<vec4<f32>>;
@group(0) @binding(2) var<storage, read> offsets: array<vec2<f32>>;
fn tap(p: vec2<f32>, sw: u32, sh: u32, c: u32) -> vec4<f32> {{
let f = floor(p);
let t = p - f;
let x0 = u32(clamp(i32(f.x), 0, i32(sw) - 1));
let x1 = u32(clamp(i32(f.x) + 1, 0, i32(sw) - 1));
let r0 = u32(clamp(i32(f.y), 0, i32(sh) - 1)) * sw;
let r1 = u32(clamp(i32(f.y) + 1, 0, i32(sh) - 1)) * sw;
let u = mix(src[(r0 + x0) * 4u + c], src[(r0 + x1) * 4u + c], t.x);
let v = mix(src[(r1 + x0) * 4u + c], src[(r1 + x1) * 4u + c], t.x);
return mix(u, v, t.y);
}}
@compute @workgroup_size(8, 8)
fn main(@builtin(global_invocation_id) id: vec3<u32>) {{
if (id.x >= {w}u || id.y >= {h}u) {{ return; }}
let d = offsets[id.y * {w}u + id.x];
let c = vec2<f32>(id.xy) + 0.5;
"
    );
    for j in 0..q {
        s += &format!("var a{j} = vec4<f32>();\n");
    }
    let first = if a == b { f } else { f.div_ceil(2) };
    for n in 0..f {
        let [sw, sh] = if n < first { a } else { b };
        // Each fetch at its own nearby point, as warps with different flows would read.
        s += &format!(
            "a{} += tap(c * vec2<f32>({:?}, {:?}) - 0.5 + d + vec2<f32>({:?}, 0.0), {sw}u, {sh}u, {}u);\n",
            n % q,
            sw as f32 / w as f32,
            sh as f32 / h as f32,
            n as f32 * 0.0625,
            n % 4
        );
    }
    s += &format!("let o = (id.y * {w}u + id.x) * {q}u;\n");
    for j in 0..q {
        s += &format!("dst[o + {j}u] = a{j};\n");
    }
    s + "}\n"
}
/// One pixel per invocation and `split` output quads per invocation, dispatch z = the
/// output quad groups: more invocations on the small grids of the deep blocks.
fn wgsl_split(l: Layer, [w, h]: [u32; 2], int8: bool, split: u32) -> String {
    assert!(!l.att && (l.cout / 4) % split == 0);
    let (cq, oq, k, p) = (l.cin / 4, l.cout / 4, l.k, l.k / 2);
    let (ty, acc, wty) = if int8 {
        ("u32", "vec4<i32>", "u32")
    } else {
        ("vec4<f32>", "vec4<f32>", "mat4x4<f32>")
    };
    let mut s = format!(
        "@group(0) @binding(0) var<storage, read> src: array<{ty}>;
@group(0) @binding(1) var<storage, read_write> dst: array<{ty}>;
@group(0) @binding(2) var<storage, read> wts: array<{wty}>;
@compute @workgroup_size(8, 8)
fn main(@builtin(global_invocation_id) id: vec3<u32>) {{
if (id.x >= {w}u || id.y >= {h}u) {{ return; }}
let g = id.z * {split}u;
"
    );
    for j in 0..split {
        s += &format!("var a{j} = {acc}();\n");
    }
    s += &format!(
        "var wi = 0u;
for (var ky = 0; ky < {k}; ky++) {{
let y = clamp(i32(id.y) + ky - {p}, 0, {});
for (var kx = 0; kx < {k}; kx++) {{
let b = u32(y * {w} + clamp(i32(id.x) + kx - {p}, 0, {})) * {cq}u;
for (var q = 0u; q < {cq}u; q++) {{
let v = src[b + q];
",
        h - 1,
        w - 1
    );
    for j in 0..split {
        s += &if int8 {
            format!(
                "let r{j} = wi + (g + {j}u) * 4u;
a{j} += vec4<i32>(dot4I8Packed(wts[r{j}], v), dot4I8Packed(wts[r{j} + 1u], v), dot4I8Packed(wts[r{j} + 2u], v), dot4I8Packed(wts[r{j} + 3u], v));
"
            )
        } else {
            format!("a{j} += wts[wi + g + {j}u] * v;\n")
        };
    }
    s += &format!(
        "wi += {}u;\n}}\n}}\n}}\nlet o = (id.y * {w}u + id.x) * {oq}u + g;\n",
        if int8 { l.cout } else { oq }
    );
    for j in 0..split {
        s += &if int8 {
            format!("dst[o + {j}u] = pack4xI8Clamp(max(a{j} >> vec4<u32>(7u), vec4<i32>()));\n")
        } else {
            format!("dst[o + {j}u] = max(a{j}, vec4<f32>());\n")
        };
    }
    s + "}\n"
}
/// Per output pixel: a 2-channel offset, four bilinear taps of `q` quads from the source grid.
fn sample_wgsl(q: u32, [sw, sh]: [u32; 2], [w, h]: [u32; 2]) -> String {
    let (sx, sy) = (sw as f32 / w as f32, sh as f32 / h as f32);
    format!(
        "@group(0) @binding(0) var<storage, read> src: array<vec4<f32>>;
@group(0) @binding(1) var<storage, read_write> dst: array<vec4<f32>>;
@group(0) @binding(2) var<storage, read> offsets: array<vec2<f32>>;
@compute @workgroup_size(8, 8)
fn main(@builtin(global_invocation_id) id: vec3<u32>) {{
if (id.x >= {w}u || id.y >= {h}u) {{ return; }}
let p = (vec2<f32>(id.xy) + 0.5) * vec2<f32>({sx:?}, {sy:?}) - 0.5 + offsets[id.y * {w}u + id.x];
let f = floor(p);
let t = p - f;
let x0 = u32(clamp(i32(f.x), 0, {mx}));
let x1 = u32(clamp(i32(f.x) + 1, 0, {mx}));
let r0 = u32(clamp(i32(f.y), 0, {my})) * {sw}u;
let r1 = u32(clamp(i32(f.y) + 1, 0, {my})) * {sw}u;
let o = (id.y * {w}u + id.x) * {q}u;
for (var c = 0u; c < {q}u; c++) {{
let a = mix(src[(r0 + x0) * {q}u + c], src[(r0 + x1) * {q}u + c], t.x);
let b = mix(src[(r1 + x0) * {q}u + c], src[(r1 + x1) * {q}u + c], t.x);
dst[o + c] = mix(a, b, t.y);
}}
}}
",
        mx = sw - 1,
        my = sh - 1,
    )
}

/// `px` output pixels along x per invocation: each weight is loaded once and used `px` times.
fn wgsl(l: Layer, [w, h]: [u32; 2], int8: bool, px: u32) -> String {
    let (cq, oq, k, p) = (l.cin / 4, l.cout / 4, l.k, l.k / 2);
    let (ty, acc, wty) = if int8 {
        ("u32", "vec4<i32>", "u32")
    } else {
        ("vec4<f32>", "vec4<f32>", "mat4x4<f32>")
    };
    let mut s = format!(
        "@group(0) @binding(0) var<storage, read> src: array<{ty}>;
@group(0) @binding(1) var<storage, read_write> dst: array<{ty}>;
@group(0) @binding(2) var<storage, read> wts: array<{wty}>;
@compute @workgroup_size(8, 8)
fn main(@builtin(global_invocation_id) id: vec3<u32>) {{
if (id.x * {px}u >= {w}u || id.y >= {h}u) {{ return; }}
"
    );
    for j in 0..oq {
        for n in 0..px {
            s += &format!("var a{j}_{n} = {acc}();\n");
        }
    }
    s += &format!(
        "var wi = 0u;
for (var ky = 0; ky < {k}; ky++) {{
let y = clamp(i32(id.y) + ky - {p}, 0, {});
for (var kx = 0; kx < {k}; kx++) {{
",
        h - 1
    );
    for n in 0..px {
        s += &format!(
            "let b{n} = u32(y * {w} + clamp(i32(id.x * {px}u) + {n} + kx - {p}, 0, {})) * {cq}u;\n",
            w - 1
        );
    }
    s += &format!("for (var q = 0u; q < {cq}u; q++) {{\n");
    for n in 0..px {
        s += &format!("let v{n} = src[b{n} + q];\n");
    }
    for j in 0..oq {
        if int8 {
            for i in 0..4 {
                s += &format!("let w{j}_{i} = wts[wi + {}u];\n", 4 * j + i);
            }
            for n in 0..px {
                let dot = |i| format!("dot4I8Packed(w{j}_{i}, v{n})");
                s += &format!(
                    "a{j}_{n} += vec4<i32>({}, {}, {}, {});\n",
                    dot(0),
                    dot(1),
                    dot(2),
                    dot(3)
                );
            }
        } else {
            s += &format!("let m{j} = wts[wi + {j}u];\n");
            for n in 0..px {
                s += &format!("a{j}_{n} += m{j} * v{n};\n");
            }
        }
    }
    s += &format!(
        "wi += {}u;\n}}\n}}\n}}\nlet o = (id.y * {w}u + id.x * {px}u) * {oq}u;\n",
        if int8 { l.cout } else { oq }
    );
    for j in 0..oq {
        for n in 0..px {
            let at = format!("o + {}u", n * oq + j);
            s += &if int8 {
                // No tanh here: an int8 engine would use a table; the cost is the convolution.
                format!("dst[{at}] = pack4xI8Clamp(max(a{j}_{n} >> vec4<u32>(7u), vec4<i32>()));\n")
            } else if l.att {
                format!("dst[{at}] = (src[{at}] + src[{at}]) * tanh(a{j}_{n});\n")
            } else {
                format!("dst[{at}] = max(a{j}_{n}, vec4<f32>());\n")
            };
        }
    }
    s + "}\n"
}
fn spirv(source: &str) -> Vec<u32> {
    let module = naga::front::wgsl::parse_str(source).unwrap();
    let info = naga::valid::Validator::new(
        naga::valid::ValidationFlags::all(),
        naga::valid::Capabilities::all(),
    )
    .validate(&module)
    .unwrap();
    naga::back::spv::write_vec(
        &module,
        &info,
        &naga::back::spv::Options {
            // SPIR-V 1.6 is what makes naga emit OpSDot instead of its polyfill.
            lang_version: (1, 6),
            force_loop_bounding: false,
            ..Default::default()
        },
        Some(&naga::back::spv::PipelineOptions {
            shader_stage: naga::ShaderStage::Compute,
            entry_point: "main".into(),
        }),
    )
    .unwrap()
}

unsafe fn compute_pipeline(
    d: &ash::Device,
    layout: vk::PipelineLayout,
    source: &str,
) -> vk::Pipeline {
    unsafe {
        let module = d
            .create_shader_module(
                &vk::ShaderModuleCreateInfo::default().code(&spirv(source)),
                None,
            )
            .unwrap();
        let pipeline = d
            .create_compute_pipelines(
                vk::PipelineCache::null(),
                &[vk::ComputePipelineCreateInfo::default()
                    .layout(layout)
                    .stage(
                        vk::PipelineShaderStageCreateInfo::default()
                            .stage(vk::ShaderStageFlags::COMPUTE)
                            .module(module)
                            .name(c"main"),
                    )],
                None,
            )
            .unwrap()[0];
        d.destroy_shader_module(module, None);
        pipeline
    }
}
unsafe fn bind(d: &ash::Device, set: vk::DescriptorSet, buffers: [vk::Buffer; 3]) {
    let infos = buffers.map(|buffer| {
        vk::DescriptorBufferInfo::default()
            .buffer(buffer)
            .range(vk::WHOLE_SIZE)
    });
    let writes: Vec<_> = infos
        .iter()
        .enumerate()
        .map(|(binding, info)| {
            vk::WriteDescriptorSet::default()
                .dst_set(set)
                .dst_binding(binding as u32)
                .descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
                .buffer_info(std::slice::from_ref(info))
        })
        .collect();
    unsafe { d.update_descriptor_sets(&writes, &[]) };
}

struct Gpu {
    device: ash::Device,
    queue: vk::Queue,
    memory: vk::PhysicalDeviceMemoryProperties,
    pool: vk::CommandPool,
    fence: vk::Fence,
}
impl Gpu {
    fn buffer(&self, size: u64, host: bool) -> (vk::Buffer, vk::DeviceMemory) {
        let flags = if host {
            vk::MemoryPropertyFlags::HOST_VISIBLE | vk::MemoryPropertyFlags::HOST_COHERENT
        } else {
            vk::MemoryPropertyFlags::DEVICE_LOCAL
        };
        unsafe {
            let d = &self.device;
            let handle = d
                .create_buffer(
                    &vk::BufferCreateInfo::default().size(size).usage(
                        vk::BufferUsageFlags::STORAGE_BUFFER
                            | vk::BufferUsageFlags::TRANSFER_SRC
                            | vk::BufferUsageFlags::TRANSFER_DST,
                    ),
                    None,
                )
                .unwrap();
            let req = d.get_buffer_memory_requirements(handle);
            let index = (0..self.memory.memory_type_count)
                .find(|i| {
                    req.memory_type_bits & (1 << i) != 0
                        && self.memory.memory_types[*i as usize]
                            .property_flags
                            .contains(flags)
                })
                .unwrap();
            let memory = d
                .allocate_memory(
                    &vk::MemoryAllocateInfo::default()
                        .allocation_size(req.size)
                        .memory_type_index(index),
                    None,
                )
                .unwrap();
            d.bind_buffer_memory(handle, memory, 0).unwrap();
            (handle, memory)
        }
    }
    fn commands(&self) -> vk::CommandBuffer {
        unsafe {
            let cb = self
                .device
                .allocate_command_buffers(
                    &vk::CommandBufferAllocateInfo::default()
                        .command_pool(self.pool)
                        .level(vk::CommandBufferLevel::PRIMARY)
                        .command_buffer_count(1),
                )
                .unwrap()[0];
            self.device
                .begin_command_buffer(cb, &vk::CommandBufferBeginInfo::default())
                .unwrap();
            cb
        }
    }
    fn submit(&self, cb: vk::CommandBuffer) {
        unsafe {
            let d = &self.device;
            d.queue_submit(
                self.queue,
                &[vk::SubmitInfo::default().command_buffers(&[cb])],
                self.fence,
            )
            .unwrap();
            d.wait_for_fences(&[self.fence], true, u64::MAX).unwrap();
            d.reset_fences(&[self.fence]).unwrap();
        }
    }
    /// Everything written so far is visible to the next compute pass or copy.
    fn barrier(&self, cb: vk::CommandBuffer) {
        let stages = vk::PipelineStageFlags::COMPUTE_SHADER | vk::PipelineStageFlags::TRANSFER;
        unsafe {
            self.device.cmd_pipeline_barrier(
                cb,
                stages,
                stages,
                vk::DependencyFlags::empty(),
                &[vk::MemoryBarrier::default()
                    .src_access_mask(
                        vk::AccessFlags::SHADER_WRITE | vk::AccessFlags::TRANSFER_WRITE,
                    )
                    .dst_access_mask(
                        vk::AccessFlags::SHADER_READ
                            | vk::AccessFlags::SHADER_WRITE
                            | vk::AccessFlags::TRANSFER_READ,
                    )],
                &[],
                &[],
            );
        }
    }
}

struct Timing {
    total: [f64; 3],
    after_idle: f64,
    layers: Vec<f64>,
}
fn stats(mut v: Vec<f64>) -> [f64; 3] {
    v.sort_by(f64::total_cmp);
    [v[v.len() / 2], v[v.len() * 95 / 100], v[v.len() - 1]]
}

fn bench(
    gpu: &Gpu,
    net: &Net,
    int8: bool,
    px: u32,
    split: u32,
    ms_per_tick: f64,
    mask: u64,
    short: bool,
) -> Timing {
    let d = &gpu.device;
    let w = net.grid[0];
    assert_eq!(w % px, 0);
    let quad = if int8 { 4 } else { 16 };
    let grid = |l: &Layer| l.grid.unwrap_or(net.grid);
    let convs = || net.layers.iter().filter(|l| l.sample.is_none());
    // Every convolution's output fits, plus the overrun of the last invocation of a row when
    // the grid width is not a multiple of `px`.
    let feature_bytes = convs()
        .map(|l| {
            let [lw, lh] = grid(l);
            let quads = u64::from(l.cin.max(l.cout) / 4);
            (u64::from(lw * lh) + u64::from(if lw % px == 0 { 0 } else { px })) * quads
        })
        .max()
        .unwrap()
        * u64::from(quad);
    // Sample passes run in fp32 in both precisions, on buffers of their own.
    let samples: Vec<_> = net.layers.iter().filter(|l| l.sample.is_some()).collect();
    let sample_bytes = |area: fn(&Layer) -> [u32; 2], quads: fn(&Layer) -> u32| {
        samples
            .iter()
            .map(|l| {
                let [sw, sh] = area(l);
                u64::from(sw * sh) * u64::from(quads(l)) * 16
            })
            .max()
    };
    let count = net.layers.len() as u32;
    unsafe {
        let features = [
            gpu.buffer(feature_bytes, false),
            gpu.buffer(feature_bytes, false),
        ];
        let readback = gpu.buffer(16, true);
        let sample_buffers = sample_bytes(|l| l.sample.unwrap(), |l| l.cin / 4).map(|src| {
            let dst = sample_bytes(|l| l.grid.unwrap(), |l| l.cout / 4).unwrap();
            let offsets = samples
                .iter()
                .map(|l| u64::from(l.grid.unwrap()[0] * l.grid.unwrap()[1]) * 8)
                .max()
                .unwrap();
            [
                gpu.buffer(src, false),
                gpu.buffer(dst, false),
                gpu.buffer(offsets, false),
            ]
        });
        let bindings: Vec<_> = (0..3)
            .map(|i| {
                vk::DescriptorSetLayoutBinding::default()
                    .binding(i)
                    .descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
                    .descriptor_count(1)
                    .stage_flags(vk::ShaderStageFlags::COMPUTE)
            })
            .collect();
        let set_layout = d
            .create_descriptor_set_layout(
                &vk::DescriptorSetLayoutCreateInfo::default().bindings(&bindings),
                None,
            )
            .unwrap();
        let layout = d
            .create_pipeline_layout(
                &vk::PipelineLayoutCreateInfo::default().set_layouts(&[set_layout]),
                None,
            )
            .unwrap();
        let sets_pool = d
            .create_descriptor_pool(
                &vk::DescriptorPoolCreateInfo::default()
                    .max_sets(count)
                    .pool_sizes(&[vk::DescriptorPoolSize::default()
                        .ty(vk::DescriptorType::STORAGE_BUFFER)
                        .descriptor_count(3 * count)]),
                None,
            )
            .unwrap();
        let queries = d
            .create_query_pool(
                &vk::QueryPoolCreateInfo::default()
                    .query_type(vk::QueryType::TIMESTAMP)
                    .query_count(count + 1),
                None,
            )
            .unwrap();

        let init = gpu.commands();
        let feature_fill = if int8 { 0x1010_1010 } else { 0.5f32.to_bits() };
        for (buffer, _) in features {
            d.cmd_fill_buffer(init, buffer, 0, vk::WHOLE_SIZE, feature_fill);
        }
        if let Some([src, dst, offsets]) = sample_buffers {
            d.cmd_fill_buffer(init, src.0, 0, vk::WHOLE_SIZE, 0.5f32.to_bits());
            d.cmd_fill_buffer(init, dst.0, 0, vk::WHOLE_SIZE, 0);
            // A fractional offset, so every tap of the bilinear filter is a real one.
            d.cmd_fill_buffer(init, offsets.0, 0, vk::WHOLE_SIZE, 0.37f32.to_bits());
        }
        let mut passes = Vec::new();
        for (i, l) in net.layers.iter().enumerate() {
            let [lw, lh] = grid(l);
            if let Some(source) = l.sample {
                let [src, dst, offsets] = sample_buffers.unwrap();
                let pipeline = compute_pipeline(
                    d,
                    layout,
                    &if let Some((f, other)) = l.fused {
                        fused_wgsl(f, l.cout / 4, source, other, [lw, lh])
                    } else {
                        sample_wgsl(l.cin / 4, source, [lw, lh])
                    },
                );
                let set = d
                    .allocate_descriptor_sets(
                        &vk::DescriptorSetAllocateInfo::default()
                            .descriptor_pool(sets_pool)
                            .set_layouts(&[set_layout]),
                    )
                    .unwrap()[0];
                bind(d, set, [src.0, dst.0, offsets.0]);
                // No weights; a small buffer keeps the teardown uniform.
                let dummy = gpu.buffer(16, false);
                passes.push((pipeline, set, dummy, [lw.div_ceil(8), lh.div_ceil(8), 1]));
                continue;
            }
            let taps = l.k * l.k * l.cin / 4;
            // fp32: one mat4x4 per (tap, input quad, output quad), every weight 1/fan-in so the
            // chain stays finite. int8: one packed word per (tap, input quad, output channel).
            let (bytes, fill) = if int8 {
                (taps * l.cout * 4, 0x0101_0101)
            } else {
                (
                    taps * (l.cout / 4) * 64,
                    (1.0 / (l.cin * l.k * l.k) as f32).to_bits(),
                )
            };
            let weights = gpu.buffer(u64::from(bytes), false);
            d.cmd_fill_buffer(init, weights.0, 0, vk::WHOLE_SIZE, fill);
            let pipeline = compute_pipeline(
                d,
                layout,
                &if split > 0 {
                    wgsl_split(*l, [lw, lh], int8, split)
                } else {
                    wgsl(*l, [lw, lh], int8, px)
                },
            );
            let set = d
                .allocate_descriptor_sets(
                    &vk::DescriptorSetAllocateInfo::default()
                        .descriptor_pool(sets_pool)
                        .set_layouts(&[set_layout]),
                )
                .unwrap()[0];
            bind(
                d,
                set,
                [features[i % 2].0, features[(i + 1) % 2].0, weights.0],
            );
            passes.push((
                pipeline,
                set,
                weights,
                if split > 0 {
                    [lw.div_ceil(8), lh.div_ceil(8), l.cout / 4 / split]
                } else {
                    [lw.div_ceil(8 * px), lh.div_ceil(8), 1]
                },
            ));
        }
        type Pass = (
            vk::Pipeline,
            vk::DescriptorSet,
            (vk::Buffer, vk::DeviceMemory),
            [u32; 3],
        );
        let dispatch = |cb, (pipeline, set, _, [gx, gy, gz]): &Pass| {
            d.cmd_bind_pipeline(cb, vk::PipelineBindPoint::COMPUTE, *pipeline);
            d.cmd_bind_descriptor_sets(cb, vk::PipelineBindPoint::COMPUTE, layout, 0, &[*set], &[]);
            d.cmd_dispatch(cb, *gx, *gy, *gz);
            gpu.barrier(cb);
        };

        // Self-check: with constant inputs the first layer has a closed-form interior value,
        // which a skipped tap or input quad would miss.
        gpu.barrier(init);
        dispatch(init, &passes[0]);
        let first = net.layers[0];
        let [fw, fh] = grid(&first);
        let pixel = u64::from((fh / 2) * fw + fw / 2);
        d.cmd_copy_buffer(
            init,
            features[1].0,
            readback.0,
            &[vk::BufferCopy::default()
                .src_offset(pixel * u64::from(first.cout / 4 * quad))
                .size(16)],
        );
        d.end_command_buffer(init).unwrap();
        gpu.submit(init);
        let mapped = d
            .map_memory(readback.1, 0, 16, vk::MemoryMapFlags::empty())
            .unwrap()
            .cast::<[u8; 4]>();
        let word = mapped.read();
        d.unmap_memory(readback.1);
        if int8 {
            let code = ((first.cin * first.k * first.k * 16) >> 7).min(127) as u8;
            assert_eq!(word, [code; 4], "{} int8 first layer", net.name);
        } else {
            let value = f32::from_le_bytes(word);
            assert!(
                (value - 0.5).abs() < 1e-3,
                "{} fp32 first layer: {value}",
                net.name
            );
        }

        let cb = gpu.commands();
        d.cmd_reset_query_pool(cb, queries, 0, count + 1);
        let stamp = |query| {
            d.cmd_write_timestamp2(cb, vk::PipelineStageFlags2::ALL_COMMANDS, queries, query)
        };
        stamp(0);
        for (i, pass) in passes.iter().enumerate() {
            dispatch(cb, pass);
            stamp(i as u32 + 1);
        }
        d.end_command_buffer(cb).unwrap();
        let mut ticks = vec![0u64; passes.len() + 1];
        let mut run = || -> Vec<f64> {
            gpu.submit(cb);
            d.get_query_pool_results(
                queries,
                0,
                &mut ticks[..],
                vk::QueryResultFlags::TYPE_64 | vk::QueryResultFlags::WAIT,
            )
            .unwrap();
            ticks
                .windows(2)
                .map(|t| (t[1].wrapping_sub(t[0]) & mask) as f64 * ms_per_tick)
                .collect()
        };
        let (warmup, runs) = if short { (2, 3) } else { (WARMUP, RUNS) };
        for _ in 0..warmup {
            run();
        }
        let samples: Vec<Vec<f64>> = (0..runs).map(|_| run()).collect();
        // The card drops to a low power state when idle; the first frame after pays for it.
        std::thread::sleep(std::time::Duration::from_secs(if short { 0 } else { 2 }));
        let after_idle: f64 = run().iter().sum();

        d.destroy_query_pool(queries, None);
        d.destroy_descriptor_pool(sets_pool, None);
        d.destroy_pipeline_layout(layout, None);
        d.destroy_descriptor_set_layout(set_layout, None);
        d.reset_command_pool(gpu.pool, vk::CommandPoolResetFlags::empty())
            .unwrap();
        let weights = passes.iter().map(|(pipeline, _, weights, _)| {
            d.destroy_pipeline(*pipeline, None);
            *weights
        });
        let sample_buffers = sample_buffers.into_iter().flatten();
        for (buffer, memory) in weights
            .chain(features)
            .chain([readback])
            .chain(sample_buffers)
        {
            d.destroy_buffer(buffer, None);
            d.free_memory(memory, None);
        }
        Timing {
            total: stats(samples.iter().map(|s| s.iter().sum()).collect()),
            after_idle,
            layers: (0..passes.len())
                .map(|i| stats(samples.iter().map(|s| s[i]).collect())[0])
                .collect(),
        }
    }
}

/// Whether the device exposes cooperative matrices, and the KHR shapes and types it lists.
unsafe fn cooperative_matrix_probe(
    entry: &ash::Entry,
    instance: &ash::Instance,
    physical: vk::PhysicalDevice,
) -> serde_json::Value {
    unsafe {
        let extensions = instance
            .enumerate_device_extension_properties(physical)
            .unwrap();
        let has = |name: &std::ffi::CStr| {
            extensions
                .iter()
                .any(|e| e.extension_name_as_c_str().is_ok_and(|n| n == name))
        };
        let khr = has(ash::khr::cooperative_matrix::NAME);
        let nv = has(c"VK_NV_cooperative_matrix");
        let mut shapes = Vec::new();
        if khr {
            let cm = ash::khr::cooperative_matrix::Instance::load(entry, instance);
            let n = cm
                .get_physical_device_cooperative_matrix_properties_len(physical)
                .unwrap();
            let mut props = vec![vk::CooperativeMatrixPropertiesKHR::default(); n];
            cm.get_physical_device_cooperative_matrix_properties(physical, &mut props)
                .unwrap();
            shapes = props
                .iter()
                .map(|p| {
                    format!(
                        "{}x{}x{} A {:?} B {:?} C {:?} result {:?} saturating {} scope {:?}",
                        p.m_size,
                        p.n_size,
                        p.k_size,
                        p.a_type,
                        p.b_type,
                        p.c_type,
                        p.result_type,
                        p.saturating_accumulation,
                        p.scope
                    )
                })
                .collect();
        }
        serde_json::json!({"VK_KHR_cooperative_matrix": khr, "VK_NV_cooperative_matrix": nv,
            "khr_properties": shapes})
    }
}

fn main() {
    let report = std::env::args_os().nth(1).expect("report path");
    let validate = std::env::var_os("RPV_CONV_BENCH_VALIDATE").is_some();
    // `rife`: docs/plans/2026-11-17-completa-anime.md step 3, the RIFE 4.26 cost shape in both
    // padded cases and both transposed-convolution forms, then the restoration nets again.
    let rife_run = std::env::args().nth(2).as_deref() == Some("rife");
    // `rife2`: round two, the full list and the network's own scale 0.5, fused block inputs,
    // and the convolutions also with output channels split across invocations.
    let rife2_run = std::env::args().nth(2).as_deref() == Some("rife2");
    const FULL: [(&str, u32, u32); 5] = [
        ("block0", 192, 16),
        ("block1", 128, 8),
        ("block2", 96, 4),
        ("block3", 64, 2),
        ("block4", 32, 1),
    ];
    const HALF: [(&str, u32, u32); 5] = [
        ("block0", 192, 32),
        ("block1", 128, 16),
        ("block2", 96, 8),
        ("block3", 64, 4),
        ("block4", 32, 2),
    ];
    let full_inputs = [
        (16, 4, false),
        (28, 7, true),
        (28, 7, true),
        (28, 7, true),
        (7, 8, false),
    ];
    let half_inputs = [
        (16, 4, false),
        (28, 7, true),
        (28, 7, true),
        (28, 7, true),
        (28, 7, true),
    ];
    let rife2_nets = [
        rife2(
            "RIFE2 full 1920x1088 k3",
            [1920, 1088],
            3,
            FULL,
            full_inputs,
            3,
        ),
        rife2(
            "RIFE2 full 1920x1088 k2",
            [1920, 1088],
            2,
            FULL,
            full_inputs,
            3,
        ),
        rife2(
            "RIFE2 half 1920x1152 k3",
            [1920, 1152],
            3,
            HALF,
            half_inputs,
            7,
        ),
        rife2(
            "RIFE2 half 1920x1152 k2",
            [1920, 1152],
            2,
            HALF,
            half_inputs,
            7,
        ),
    ];
    let rife_nets = [
        rife("RIFE 4.26 1920x1088 k3", [1920, 1088], 3),
        rife("RIFE 4.26 1920x1088 k2", [1920, 1088], 2),
        rife("RIFE 4.26 1280x768 k3", [1280, 768], 3),
        rife("RIFE 4.26 1280x768 k2", [1280, 768], 2),
    ];
    let restore_nets = [
        span(
            "A spanf3 2x f48 b5 (1280x720 source)",
            [640, 360],
            12,
            48,
            5,
        ),
        span(
            "A40 spanf3 2x f40 b5 (1280x720 source)",
            [640, 360],
            12,
            40,
            5,
        ),
        compact(
            "D compact 2x f32 c8 (1280x720 source)",
            [1280, 720],
            32,
            8,
            12,
        ),
        span(
            "B spanf3 1x f32 b4 (1920x1080 source)",
            [480, 270],
            48,
            32,
            4,
        ),
        compact(
            "C compact 1x f16 c6 (1920x1080 source)",
            [1920, 1080],
            16,
            6,
            4,
        ),
    ];
    let nets: Vec<&Net> = if rife_run {
        rife_nets.iter().chain(&restore_nets).collect()
    } else if rife2_run {
        rife2_nets.iter().chain(&restore_nets).collect()
    } else {
        restore_nets.iter().collect()
    };
    unsafe {
        let entry = ash::Entry::load().unwrap();
        let layers = [c"VK_LAYER_KHRONOS_validation".as_ptr()];
        let instance = entry
            .create_instance(
                &vk::InstanceCreateInfo::default()
                    .application_info(
                        &vk::ApplicationInfo::default().api_version(vk::API_VERSION_1_3),
                    )
                    .enabled_layer_names(if validate { &layers[..] } else { &[] }),
                None,
            )
            .unwrap();
        let physical = instance
            .enumerate_physical_devices()
            .unwrap()
            .into_iter()
            .find(|p| {
                instance.get_physical_device_properties(*p).device_type
                    == vk::PhysicalDeviceType::DISCRETE_GPU
            })
            .unwrap();
        let properties = instance.get_physical_device_properties(physical);
        let probe = cooperative_matrix_probe(&entry, &instance, physical);
        if rife2_run {
            eprintln!("cooperative matrix: {probe}");
        }
        let families = instance.get_physical_device_queue_family_properties(physical);
        let family = families
            .iter()
            .position(|q| {
                q.queue_flags.contains(vk::QueueFlags::COMPUTE) && q.timestamp_valid_bits > 0
            })
            .unwrap();
        let mut features = vk::PhysicalDeviceVulkan13Features::default()
            .synchronization2(true)
            .shader_integer_dot_product(true);
        // naga declares the Int8 capability for the packed dot product.
        let mut int8_feature = vk::PhysicalDeviceVulkan12Features::default().shader_int8(true);
        let device = instance
            .create_device(
                physical,
                &vk::DeviceCreateInfo::default()
                    .queue_create_infos(&[vk::DeviceQueueCreateInfo::default()
                        .queue_family_index(family as u32)
                        .queue_priorities(&[1.0])])
                    .push(&mut features)
                    .push(&mut int8_feature),
                None,
            )
            .unwrap();
        let gpu = Gpu {
            queue: device.get_device_queue(family as u32, 0),
            memory: instance.get_physical_device_memory_properties(physical),
            pool: device
                .create_command_pool(
                    &vk::CommandPoolCreateInfo::default().queue_family_index(family as u32),
                    None,
                )
                .unwrap(),
            fence: device
                .create_fence(&vk::FenceCreateInfo::default(), None)
                .unwrap(),
            device,
        };
        let ms_per_tick = f64::from(properties.limits.timestamp_period) / 1e6;
        let mask = u64::MAX >> (64 - families[family].timestamp_valid_bits);

        let mut rows = Vec::new();
        // Best median of network A per precision, over the pixels-per-invocation variants.
        let mut a_best = [f64::INFINITY; 2];
        for net in nets {
            let variants: &[(bool, u32, u32)] = if net.name.starts_with("RIFE2") {
                &[
                    (false, 1, 0),
                    (false, 1, 1),
                    (false, 1, 4),
                    (true, 1, 0),
                    (true, 1, 1),
                    (true, 1, 4),
                ]
            } else {
                &[(false, 1, 0), (false, 4, 0), (true, 1, 0), (true, 4, 0)]
            };
            for &(int8, px, split) in variants {
                // RIFE at four pixels per invocation spills registers (~0.8 s per pass in the
                // validation run, 10-20x the one-pixel figure): measured short, never the best.
                let short = validate || (net.name.starts_with("RIFE") && px == 4);
                let t = bench(&gpu, net, int8, px, split, ms_per_tick, mask, short);
                let form = if split > 0 {
                    format!(" split{split}")
                } else {
                    String::new()
                };
                let precision = if int8 { "int8" } else { "fp32" };
                eprintln!(
                    "{} {precision} x{px}{form}: median {:.3} ms, p95 {:.3}, max {:.3}, after 2 s idle {:.3}",
                    net.name, t.total[0], t.total[1], t.total[2], t.after_idle
                );
                if net.name.starts_with("A ") {
                    let best = &mut a_best[usize::from(int8)];
                    *best = best.min(t.total[0]);
                }
                let layers: Vec<_> = net
                    .layers
                    .iter()
                    .zip(&t.layers)
                    .map(|(l, ms)| {
                        let mut row = serde_json::json!({"cin": l.cin, "cout": l.cout, "k": l.k,
                            "attention": l.att, "median_ms": ms});
                        if !l.tag.is_empty() {
                            row["group"] = l.tag.into();
                            row["grid"] = l.grid.unwrap_or(net.grid).into();
                            if let Some(source) = l.sample {
                                row["sample_from"] = source.into();
                            }
                        }
                        row
                    })
                    .collect();
                let mut row = serde_json::json!({
                    "net": net.name, "grid": net.grid, "precision": precision,
                    "pixels_per_invocation": px,
                    "convolutions": net.layers.len(),
                    "total_ms": {"median": t.total[0], "p95": t.total[1], "max": t.total[2]},
                    "after_2s_idle_ms": t.after_idle, "layers": layers,
                });
                if split > 0 {
                    row["output_quads_per_invocation"] = split.into();
                }
                if short && !validate {
                    row["warmup"] = 2.into();
                    row["runs"] = 3.into();
                    row["after_2s_idle_ms"] = serde_json::Value::Null;
                }
                rows.push(row);
            }
        }
        let [a_fp32, a_int8] = a_best;
        let decision = match a_fp32 {
            ms if ms <= 10.0 => "fp32",
            ms if ms <= 14.0 => "int8 path required before enabling",
            _ => "cooperative matrix, or feature_channels 40",
        };
        let mut json = serde_json::json!({
            "device": properties.device_name_as_c_str().unwrap().to_string_lossy(),
            "driver_version_raw": properties.driver_version,
            "validation_layer": validate,
            "warmup": if validate { 2 } else { WARMUP },
            "runs": if validate { 3 } else { RUNS },
            "not_measured": if rife2_run {
                "RIFE2: as rife, and the fused sample passes are a cost model of a block input \
                 computed only where the block reads it (not proven equal to the network)"
            } else if rife_run {
                "RIFE: biases, leaky_relu, the ResConv beta and add, sigmoid, pixel shuffle, \
                 channel concats (except the 28-channel copy at s = 1), the input conversion; \
                 samples use one constant fractional offset; restoration nets as before"
            } else {
                "pixel (un)shuffle and the block's add; int8 attention has no tanh"
            },
            "rule": {"a_fp32_median_ms": a_fp32, "a_int8_median_ms": a_int8, "decision": decision},
            "nets": rows,
        });
        if rife2_run {
            json["cooperative_matrix"] = probe;
        }
        std::fs::write(report, serde_json::to_string_pretty(&json).unwrap()).unwrap();

        gpu.device.destroy_fence(gpu.fence, None);
        gpu.device.destroy_command_pool(gpu.pool, None);
        gpu.device.destroy_device(None);
        instance.destroy_instance(None);
    }
}
