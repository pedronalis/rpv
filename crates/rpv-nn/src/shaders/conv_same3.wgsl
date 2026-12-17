fn input_quad(pix: u32, quad: u32) -> vec4<f32> {
    let x = src[pix + quad];
    if (p.in_scale > 0.0) {
        let scale = vec4<f32>(p.in_scale);
        return clamp(round(x / scale), vec4<f32>(-127.0), vec4<f32>(127.0)) * scale;
    }
    return x;
}

fn weight_quad(wi: u32) -> vec4<f32> {
    return vec4<f32>(wts[wi], wts[wi + 1u], wts[wi + 2u], wts[wi + 3u]);
}

fn same3_interior(id: vec3<u32>) -> vec4<f32> {
    let row = p.in_w * p.in_q;
    let center = (id.y * p.in_w + id.x) * p.in_q;
    let top = center - row;
    let bottom = center + row;
    let channel_stride = p.out_q * 4u;
    let tap_stride = p.cinpg * channel_stride;
    var acc = vec4<f32>();
    for (var q = 0u; q < p.in_q; q++) {
        let v0 = input_quad(top - p.in_q, q);
        let v1 = input_quad(top, q);
        let v2 = input_quad(top + p.in_q, q);
        let v3 = input_quad(center - p.in_q, q);
        let v4 = input_quad(center, q);
        let v5 = input_quad(center + p.in_q, q);
        let v6 = input_quad(bottom - p.in_q, q);
        let v7 = input_quad(bottom, q);
        let v8 = input_quad(bottom + p.in_q, q);
        // Contribute one input channel across all nine taps before advancing to the next channel.
        let w0 = p.w_off + ((q * 4u) * p.out_q + id.z) * 4u;
        acc = fma(weight_quad(w0), vec4<f32>(v0.x), acc);
        acc = fma(weight_quad(w0 + 1u * tap_stride), vec4<f32>(v1.x), acc);
        acc = fma(weight_quad(w0 + 2u * tap_stride), vec4<f32>(v2.x), acc);
        acc = fma(weight_quad(w0 + 3u * tap_stride), vec4<f32>(v3.x), acc);
        acc = fma(weight_quad(w0 + 4u * tap_stride), vec4<f32>(v4.x), acc);
        acc = fma(weight_quad(w0 + 5u * tap_stride), vec4<f32>(v5.x), acc);
        acc = fma(weight_quad(w0 + 6u * tap_stride), vec4<f32>(v6.x), acc);
        acc = fma(weight_quad(w0 + 7u * tap_stride), vec4<f32>(v7.x), acc);
        acc = fma(weight_quad(w0 + 8u * tap_stride), vec4<f32>(v8.x), acc);
        let w1 = w0 + channel_stride;
        acc = fma(weight_quad(w1), vec4<f32>(v0.y), acc);
        acc = fma(weight_quad(w1 + 1u * tap_stride), vec4<f32>(v1.y), acc);
        acc = fma(weight_quad(w1 + 2u * tap_stride), vec4<f32>(v2.y), acc);
        acc = fma(weight_quad(w1 + 3u * tap_stride), vec4<f32>(v3.y), acc);
        acc = fma(weight_quad(w1 + 4u * tap_stride), vec4<f32>(v4.y), acc);
        acc = fma(weight_quad(w1 + 5u * tap_stride), vec4<f32>(v5.y), acc);
        acc = fma(weight_quad(w1 + 6u * tap_stride), vec4<f32>(v6.y), acc);
        acc = fma(weight_quad(w1 + 7u * tap_stride), vec4<f32>(v7.y), acc);
        acc = fma(weight_quad(w1 + 8u * tap_stride), vec4<f32>(v8.y), acc);
        let w2 = w1 + channel_stride;
        acc = fma(weight_quad(w2), vec4<f32>(v0.z), acc);
        acc = fma(weight_quad(w2 + 1u * tap_stride), vec4<f32>(v1.z), acc);
        acc = fma(weight_quad(w2 + 2u * tap_stride), vec4<f32>(v2.z), acc);
        acc = fma(weight_quad(w2 + 3u * tap_stride), vec4<f32>(v3.z), acc);
        acc = fma(weight_quad(w2 + 4u * tap_stride), vec4<f32>(v4.z), acc);
        acc = fma(weight_quad(w2 + 5u * tap_stride), vec4<f32>(v5.z), acc);
        acc = fma(weight_quad(w2 + 6u * tap_stride), vec4<f32>(v6.z), acc);
        acc = fma(weight_quad(w2 + 7u * tap_stride), vec4<f32>(v7.z), acc);
        acc = fma(weight_quad(w2 + 8u * tap_stride), vec4<f32>(v8.z), acc);
        let w3 = w2 + channel_stride;
        acc = fma(weight_quad(w3), vec4<f32>(v0.w), acc);
        acc = fma(weight_quad(w3 + 1u * tap_stride), vec4<f32>(v1.w), acc);
        acc = fma(weight_quad(w3 + 2u * tap_stride), vec4<f32>(v2.w), acc);
        acc = fma(weight_quad(w3 + 3u * tap_stride), vec4<f32>(v3.w), acc);
        acc = fma(weight_quad(w3 + 4u * tap_stride), vec4<f32>(v4.w), acc);
        acc = fma(weight_quad(w3 + 5u * tap_stride), vec4<f32>(v5.w), acc);
        acc = fma(weight_quad(w3 + 6u * tap_stride), vec4<f32>(v6.w), acc);
        acc = fma(weight_quad(w3 + 7u * tap_stride), vec4<f32>(v7.w), acc);
        acc = fma(weight_quad(w3 + 8u * tap_stride), vec4<f32>(v8.w), acc);
    }
    return acc;
}

fn write_same3_interior(id: vec3<u32>) -> bool {
    if (id.x == 0u || id.x + 1u >= p.in_w || id.y == 0u || id.y + 1u >= p.in_h) {
        return false;
    }
    let result = same3_interior(id) + weight_quad(p.b_off + id.z * 4u);
    dst[(id.y * p.out_w + id.x) * p.out_q + id.z] = result;
    return true;
}
