// The generic ops of a bundle part (`lab/nn/FORMAT.md`, "RIFE bundle"), kept apart so the older shaders keep their
// SPIR-V. mode 0: leaky ReLU, `a > 0 ? a : a * f` (f = the slope); mode 1: the residual add with the int8 skip,
// `a + clamp(round(b / f), -127, 127) * f` (b = h, the convolution's input, f = that convolution's activation scale).
struct P { in_w: u32, out_w: u32, out_h: u32, out_q: u32, out_c: u32, mode: u32, f: f32 }
@group(0) @binding(0) var<storage, read> a_buf: array<vec4<f32>>;
@group(0) @binding(1) var<storage, read> b_buf: array<vec4<f32>>;
@group(0) @binding(4) var<storage, read_write> dst: array<vec4<f32>>;
var<immediate> p: P;

@compute @workgroup_size(8, 8, 1)
fn main(@builtin(global_invocation_id) id: vec3<u32>) {
    if (id.x >= p.out_w || id.y >= p.out_h) { return; }
    let oq = id.z;
    let first = oq * 4u;
    let valid = vec4<u32>(first, first + 1u, first + 2u, first + 3u) < vec4<u32>(p.out_c);
    let at = (id.y * p.in_w + id.x) * p.out_q + oq;
    let a = a_buf[at];
    var r = vec4<f32>();
    if (p.mode == 0u) {
        r = select(a * p.f, a, a > vec4<f32>());
    } else {
        r = a + clamp(round(b_buf[at] / p.f), vec4<f32>(-127.0), vec4<f32>(127.0)) * p.f;
    }
    dst[(id.y * p.out_w + id.x) * p.out_q + oq] = select(vec4<f32>(), r, valid);
}
