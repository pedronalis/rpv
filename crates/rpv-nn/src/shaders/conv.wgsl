// Conv2d, zero padding, any k / stride / pad / dilation / groups. One invocation per output pixel and
// output quad (4 channels). Weights are repacked by `pack::repack_conv`.
struct P {
    in_w: u32, in_h: u32, in_q: u32,
    out_w: u32, out_h: u32, out_q: u32,
    cout: u32, cinpg: u32, opg: u32,
    k: u32, stride: u32, pad: u32, dil: u32,
    w_off: u32, b_off: u32,
    // Int8 simulation: above 0, every input value is quantised and dequantised with this scale as it is read.
    in_scale: f32,
}
@group(0) @binding(0) var<storage, read> src: array<vec4<f32>>;
@group(0) @binding(4) var<storage, read_write> dst: array<vec4<f32>>;
@group(0) @binding(5) var<storage, read> wts: array<f32>;
var<immediate> p: P;

fn load(pix: u32, ch: u32) -> f32 {
    let x = src[pix + ch / 4u][ch % 4u];
    if (p.in_scale > 0.0) {
        return clamp(round(x / p.in_scale), -127.0, 127.0) * p.in_scale;
    }
    return x;
}

@compute @workgroup_size(8, 8, 1)
fn main(@builtin(global_invocation_id) id: vec3<u32>) {
    if (id.x >= p.out_w || id.y >= p.out_h) { return; }
    // Specialization entry.
    let oq = id.z;
    let first = oq * 4u;
    let o = vec4<u32>(first, first + 1u, first + 2u, first + 3u);
    let valid = o < vec4<u32>(p.cout);
    // First input channel of the group of each output lane (lanes past `cout` are padding).
    let base = select(vec4<u32>(), (o / vec4<u32>(p.opg)) * vec4<u32>(p.cinpg), valid);
    let bi = p.b_off + first;
    // The sum runs over (input channel, ky, kx) with one fused multiply-add per term and the bias added last: the
    // order of the reference convolution of the lab, so the float results match it to the bit.
    var acc = vec4<f32>();
    for (var ci = 0u; ci < p.cinpg; ci++) {
        for (var ky = 0u; ky < p.k; ky++) {
            let iy = i32(id.y * p.stride + ky * p.dil) - i32(p.pad);
            if (iy < 0 || iy >= i32(p.in_h)) { continue; }
            for (var kx = 0u; kx < p.k; kx++) {
                let ix = i32(id.x * p.stride + kx * p.dil) - i32(p.pad);
                if (ix < 0 || ix >= i32(p.in_w)) { continue; }
                let pix = (u32(iy) * p.in_w + u32(ix)) * p.in_q;
                let tap = ky * p.k + kx;
                let wi = p.w_off + ((tap * p.cinpg + ci) * p.out_q + oq) * 4u;
                let w = vec4<f32>(wts[wi], wts[wi + 1u], wts[wi + 2u], wts[wi + 3u]);
                // Grouped input load.
                let v = vec4<f32>(
                    load(pix, base.x + ci), load(pix, base.y + ci),
                    load(pix, base.z + ci), load(pix, base.w + ci));
                // Accumulate input lanes.
                acc = fma(w, v, acc);
            }
        }
    }
    acc += vec4<f32>(wts[bi], wts[bi + 1u], wts[bi + 2u], wts[bi + 3u]);
    dst[(id.y * p.out_w + id.x) * p.out_q + oq] = select(vec4<f32>(), acc, valid);
}
