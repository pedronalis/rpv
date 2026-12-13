// Concat on the channel axis straight to the packed int8 form, for up to four inputs whose channel counts are
// multiples of four: one invocation per output quad, which belongs to exactly one input.
// s_i / n_i: first output quad and quad count of input i (n_i = 0: unused). The quantiser is `quant.wgsl`'s.
struct P {
    out_w: u32, out_h: u32, out_q: u32, scale: f32,
    s0: u32, n0: u32, s1: u32, n1: u32, s2: u32, n2: u32, s3: u32, n3: u32,
}
@group(0) @binding(0) var<storage, read> src0: array<vec4<f32>>;
@group(0) @binding(1) var<storage, read> src1: array<vec4<f32>>;
@group(0) @binding(2) var<storage, read> src2: array<vec4<f32>>;
@group(0) @binding(3) var<storage, read> src3: array<vec4<f32>>;
@group(0) @binding(4) var<storage, read_write> pdst: array<u32>;
var<immediate> p: P;

@compute @workgroup_size(32, 2, 1)
fn main(@builtin(global_invocation_id) id: vec3<u32>) {
    if (id.x >= p.out_w || id.y >= p.out_h) { return; }
    let oq = id.z;
    let xy = id.y * p.out_w + id.x;
    var v = vec4<f32>();
    if (oq >= p.s0 && oq - p.s0 < p.n0) { v = src0[xy * p.n0 + oq - p.s0]; }
    if (oq >= p.s1 && oq - p.s1 < p.n1) { v = src1[xy * p.n1 + oq - p.s1]; }
    if (oq >= p.s2 && oq - p.s2 < p.n2) { v = src2[xy * p.n2 + oq - p.s2]; }
    if (oq >= p.s3 && oq - p.s3 < p.n3) { v = src3[xy * p.n3 + oq - p.s3]; }
    let q = clamp(round(v / p.scale), vec4<f32>(-127.0), vec4<f32>(127.0));
    pdst[xy * p.out_q + oq] = pack4xI8(vec4<i32>(q));
}
