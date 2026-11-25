// PixelShuffle: input channel c*r*r + i*r + j goes to output (c, y*r + i, x*r + j). With `add`, the sum of the
// shuffles of `src` and `src_b` (same shape): `Add(PixelShuffle(a), PixelShuffle(b))` in one pass, same floats.
// With `conv`, `src_b` is the input of a 1x1 convolution (`cin` channels, `b_q` quads, `conv_q` output quads)
// whose output is the second source, computed here as `conv.wgsl` does: fma over the input channels, then bias.
struct P {
    in_w: u32, in_q: u32, out_w: u32, out_h: u32, out_q: u32, out_c: u32, r: u32, add: u32,
    conv: u32, cin: u32, b_q: u32, conv_q: u32, w_off: u32, b_off: u32,
}
@group(0) @binding(0) var<storage, read> src: array<vec4<f32>>;
@group(0) @binding(1) var<storage, read> src_b: array<vec4<f32>>;
@group(0) @binding(4) var<storage, read_write> dst: array<vec4<f32>>;
@group(0) @binding(5) var<storage, read> wts: array<f32>;
var<immediate> p: P;

// Output channel `ch` of the 1x1 convolution at the input pixel starting at quad `pix`.
fn conv1(pix: u32, ch: u32) -> f32 {
    var acc = 0.0;
    let wi = p.w_off + (ch / 4u) * 4u + ch % 4u;
    for (var ci = 0u; ci < p.cin; ci++) {
        acc = fma(wts[wi + ci * p.conv_q * 4u], src_b[pix + ci / 4u][ci % 4u], acc);
    }
    return acc + wts[p.b_off + ch];
}

@compute @workgroup_size(8, 8, 1)
fn main(@builtin(global_invocation_id) id: vec3<u32>) {
    if (id.x >= p.out_w || id.y >= p.out_h) { return; }
    let oq = id.z;
    let first = oq * 4u;
    let o = vec4<u32>(first, first + 1u, first + 2u, first + 3u);
    let valid = o < vec4<u32>(p.out_c);
    let sub = (id.y % p.r) * p.r + id.x % p.r;
    let ch = select(vec4<u32>(), o * vec4<u32>(p.r * p.r) + vec4<u32>(sub), valid);
    let at = (id.y / p.r) * p.in_w + id.x / p.r;
    let pix = at * p.in_q;
    var v = vec4<f32>(
        src[pix + ch.x / 4u][ch.x % 4u], src[pix + ch.y / 4u][ch.y % 4u],
        src[pix + ch.z / 4u][ch.z % 4u], src[pix + ch.w / 4u][ch.w % 4u]);
    if (p.conv == 1u) {
        let bp = at * p.b_q;
        v += vec4<f32>(conv1(bp, ch.x), conv1(bp, ch.y), conv1(bp, ch.z), conv1(bp, ch.w));
    } else if (p.add == 1u) {
        v += vec4<f32>(
            src_b[pix + ch.x / 4u][ch.x % 4u], src_b[pix + ch.y / 4u][ch.y % 4u],
            src_b[pix + ch.z / 4u][ch.z % 4u], src_b[pix + ch.w / 4u][ch.w % 4u]);
    }
    dst[(id.y * p.out_w + id.x) * p.out_q + oq] = select(vec4<f32>(), v, valid);
}
