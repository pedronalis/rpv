// PixelUnshuffle with a reflection pad (edge not repeated) on the right and bottom: output channel
// c*r*r + i*r + j takes input (c, y*r + i, x*r + j).
struct P { in_w: u32, in_h: u32, in_q: u32, out_w: u32, out_h: u32, out_q: u32, out_c: u32, r: u32 }
@group(0) @binding(0) var<storage, read> src: array<vec4<f32>>;
@group(0) @binding(4) var<storage, read_write> dst: array<vec4<f32>>;
var<immediate> p: P;

fn tap(oc: u32, ox: u32, oy: u32) -> f32 {
    if (oc >= p.out_c) { return 0.0; }
    let rr = p.r * p.r;
    let c = oc / rr;
    let rem = oc % rr;
    var y = oy * p.r + rem / p.r;
    var x = ox * p.r + rem % p.r;
    if (y >= p.in_h) { y = 2u * (p.in_h - 1u) - y; }
    if (x >= p.in_w) { x = 2u * (p.in_w - 1u) - x; }
    return src[(y * p.in_w + x) * p.in_q + c / 4u][c % 4u];
}

@compute @workgroup_size(8, 8, 1)
fn main(@builtin(global_invocation_id) id: vec3<u32>) {
    if (id.x >= p.out_w || id.y >= p.out_h) { return; }
    let oq = id.z;
    let first = oq * 4u;
    let v = vec4<f32>(
        tap(first, id.x, id.y), tap(first + 1u, id.x, id.y),
        tap(first + 2u, id.x, id.y), tap(first + 3u, id.x, id.y));
    dst[(id.y * p.out_w + id.x) * p.out_q + oq] = v;
}
