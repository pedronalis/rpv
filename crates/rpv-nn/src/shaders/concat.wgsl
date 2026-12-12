// Concat on the channel axis for up to four inputs per pass; an input list longer than four takes several
// passes. A pass writes the channels of its own inputs and keeps the others (written by another pass).
// s_i / n_i / q_i: first output channel, channel count and quad count of input i (n_i = 0: unused).
struct P {
    out_w: u32, out_h: u32, out_q: u32, out_c: u32, in_w: u32, pad: u32,
    s0: u32, n0: u32, q0: u32,
    s1: u32, n1: u32, q1: u32,
    s2: u32, n2: u32, q2: u32,
    s3: u32, n3: u32, q3: u32,
}
@group(0) @binding(0) var<storage, read> src0: array<vec4<f32>>;
@group(0) @binding(1) var<storage, read> src1: array<vec4<f32>>;
@group(0) @binding(2) var<storage, read> src2: array<vec4<f32>>;
@group(0) @binding(3) var<storage, read> src3: array<vec4<f32>>;
@group(0) @binding(4) var<storage, read_write> dst: array<vec4<f32>>;
var<immediate> p: P;

fn lane(ch: u32, xy: u32, old: f32) -> f32 {
    if (ch >= p.out_c) { return 0.0; }
    var r = old;
    if (ch >= p.s0 && ch - p.s0 < p.n0) {
        let c = ch - p.s0;
        r = src0[xy * p.q0 + c / 4u][c % 4u];
    }
    if (ch >= p.s1 && ch - p.s1 < p.n1) {
        let c = ch - p.s1;
        r = src1[xy * p.q1 + c / 4u][c % 4u];
    }
    if (ch >= p.s2 && ch - p.s2 < p.n2) {
        let c = ch - p.s2;
        r = src2[xy * p.q2 + c / 4u][c % 4u];
    }
    if (ch >= p.s3 && ch - p.s3 < p.n3) {
        let c = ch - p.s3;
        r = src3[xy * p.q3 + c / 4u][c % 4u];
    }
    return r;
}

@compute @workgroup_size(32, 2, 1)
fn main(@builtin(global_invocation_id) id: vec3<u32>) {
    if (id.x >= p.out_w || id.y >= p.out_h) { return; }
    let oq = id.z;
    let first = oq * 4u;
    let xy = id.y * p.in_w + id.x;
    let at = (id.y * p.out_w + id.x) * p.out_q + oq;
    let old = dst[at];
    dst[at] = vec4<f32>(
        lane(first, xy, old.x), lane(first + 1u, xy, old.y),
        lane(first + 2u, xy, old.z), lane(first + 3u, xy, old.w));
}
