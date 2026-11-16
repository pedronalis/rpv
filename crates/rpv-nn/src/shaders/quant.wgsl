// Float form to packed int8 form: one word per quad, `clamp(roundeven(x / scale), -127, 127)` per lane.
struct P { n: u32, scale: f32 }
@group(0) @binding(0) var<storage, read> src: array<vec4<f32>>;
@group(0) @binding(1) var<storage, read_write> pdst: array<u32>;
var<immediate> p: P;

@compute @workgroup_size(64, 1, 1)
fn main(@builtin(global_invocation_id) id: vec3<u32>) {
    let i = id.x + id.y * 65535u * 64u;
    if (i >= p.n) { return; }
    let q = clamp(round(src[i] / p.scale), vec4<f32>(-127.0), vec4<f32>(127.0));
    pdst[i] = pack4xI8(vec4<i32>(q));
}
