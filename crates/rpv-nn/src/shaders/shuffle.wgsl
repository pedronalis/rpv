// PixelShuffle: input channel c*r*r + i*r + j goes to output (c, y*r + i, x*r + j). With `add`, the sum of the
// shuffles of `src` and `src_b` (same shape): `Add(PixelShuffle(a), PixelShuffle(b))` in one pass, same floats.
struct P { in_w: u32, in_q: u32, out_w: u32, out_h: u32, out_q: u32, out_c: u32, r: u32, add: u32 }
@group(0) @binding(0) var<storage, read> src: array<vec4<f32>>;
@group(0) @binding(1) var<storage, read> src_b: array<vec4<f32>>;
@group(0) @binding(4) var<storage, read_write> dst: array<vec4<f32>>;
var<immediate> p: P;

@compute @workgroup_size(8, 8, 1)
fn main(@builtin(global_invocation_id) id: vec3<u32>) {
    if (id.x >= p.out_w || id.y >= p.out_h) { return; }
    let oq = id.z;
    let first = oq * 4u;
    let o = vec4<u32>(first, first + 1u, first + 2u, first + 3u);
    let valid = o < vec4<u32>(p.out_c);
    let sub = (id.y % p.r) * p.r + id.x % p.r;
    let ch = select(vec4<u32>(), o * vec4<u32>(p.r * p.r) + vec4<u32>(sub), valid);
    let pix = ((id.y / p.r) * p.in_w + id.x / p.r) * p.in_q;
    var v = vec4<f32>(
        src[pix + ch.x / 4u][ch.x % 4u], src[pix + ch.y / 4u][ch.y % 4u],
        src[pix + ch.z / 4u][ch.z % 4u], src[pix + ch.w / 4u][ch.w % 4u]);
    if (p.add == 1u) {
        v += vec4<f32>(
            src_b[pix + ch.x / 4u][ch.x % 4u], src_b[pix + ch.y / 4u][ch.y % 4u],
            src_b[pix + ch.z / 4u][ch.z % 4u], src_b[pix + ch.w / 4u][ch.w % 4u]);
    }
    dst[(id.y * p.out_w + id.x) * p.out_q + oq] = select(vec4<f32>(), v, valid);
}
