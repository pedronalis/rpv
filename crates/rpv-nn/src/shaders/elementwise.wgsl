// Act (relu, tanh), Add and Mul (two activations, or an activation and a constant of [C] or [1]).
// mode: 0 relu, 1 tanh, 2 add, 3 mul, 4 add constant, 5 mul constant.
struct P { in_w: u32, out_w: u32, out_h: u32, out_q: u32, out_c: u32, mode: u32, scalar: u32, c_off: u32 }
@group(0) @binding(0) var<storage, read> a_buf: array<vec4<f32>>;
@group(0) @binding(1) var<storage, read> b_buf: array<vec4<f32>>;
@group(0) @binding(4) var<storage, read_write> dst: array<vec4<f32>>;
@group(0) @binding(5) var<storage, read> wts: array<f32>;
var<immediate> p: P;

@compute @workgroup_size(8, 8, 1)
fn main(@builtin(global_invocation_id) id: vec3<u32>) {
    if (id.x >= p.out_w || id.y >= p.out_h) { return; }
    let oq = id.z;
    let first = oq * 4u;
    let o = vec4<u32>(first, first + 1u, first + 2u, first + 3u);
    let valid = o < vec4<u32>(p.out_c);
    let at = (id.y * p.in_w + id.x) * p.out_q + oq;
    let a = a_buf[at];
    var r = vec4<f32>();
    switch p.mode {
        case 0u: { r = max(a, vec4<f32>()); }
        case 1u: { r = tanh(a); }
        case 2u: { r = a + b_buf[at]; }
        case 3u: { r = a * b_buf[at]; }
        default: {
            let ci = select(vec4<u32>(), o, valid & vec4<bool>(p.scalar == 0u));
            let c = vec4<f32>(
                wts[p.c_off + ci.x], wts[p.c_off + ci.y], wts[p.c_off + ci.z], wts[p.c_off + ci.w]);
            if (p.mode == 4u) { r = a + c; } else { r = a * c; }
        }
    }
    dst[(id.y * p.out_w + id.x) * p.out_q + oq] = select(vec4<f32>(), r, valid);
}
