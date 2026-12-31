struct Params { width: u32, height: u32, cw: u32, ch: u32, depth: u32, full: u32, matrix: u32, packed: u32, crop_x: u32, crop_y: u32, top: u32, rotation: u32, out_w: u32, out_h: u32, shift_x: f32, shift_y: f32, transfer: u32, primaries: u32, peak_nits: f32, _pad: u32 }
var<immediate> p: Params;
@group(0) @binding(0) var y_plane: texture_2d<f32>;
@group(0) @binding(1) var u_plane: texture_2d<f32>;
@group(0) @binding(2) var v_plane: texture_2d<f32>;
@group(0) @binding(3) var<storage, read_write> pixels: array<u32>;
@group(0) @binding(4) var<storage, read_write> scaled_pixels: array<u32>;
@group(0) @binding(5) var<storage, read> prev_pixels: array<u32>;
fn pq_eotf(v: vec3<f32>) -> vec3<f32> {
    let m1 = 0.1593017578125;
    let m2 = 78.84375;
    let c1 = 0.8359375;
    let c2 = 18.8515625;
    let c3 = 18.6875;
    let x = pow(clamp(v, vec3(0.0), vec3(1.0)), vec3(1.0 / m2));
    let num = max(x - c1, vec3(0.0));
    let den = max(c2 - c3 * x, vec3(1e-6));
    return pow(num / den, vec3(1.0 / m1)) * 10000.0;
}
fn hlg_eotf(e: vec3<f32>, peak: f32) -> vec3<f32> {
    let a = 0.17883277;
    let b = 0.28466892;
    let c = 0.55991073;
    let s = clamp(e, vec3(0.0), vec3(1.0));
    let lo = (s * s) / 3.0;
    let hi = (exp((s - c) / a) + b) / 12.0;
    let scene = select(hi, lo, s <= vec3(0.5));
    let ys = max(dot(scene, vec3(0.2627, 0.6780, 0.0593)), 1e-6);
    let gamma = 1.2 + 0.42 * log2(max(peak, 203.0) / 1000.0) / log2(10.0);
    return scene * pow(ys, max(gamma - 1.0, 0.0)) * max(peak, 203.0);
}
fn soft_gamut_compress(rgb: vec3<f32>, luma_w: vec3<f32>, black: f32, white: f32) -> vec3<f32> {
    if !(all(rgb == rgb) && all(abs(rgb) < vec3(3.4e38)) && white > black) {
        return clamp(select(vec3(black), rgb, rgb == rgb), vec3(black), vec3(white));
    }
    let knee = 0.85;
    let width = 0.15;
    let span = white - black;
    let c = (rgb - vec3(black)) / span;
    let y = dot(c, luma_w);
    if y <= 1e-6 {
        return vec3(black);
    }
    let d = c - vec3(y);
    let neg = max(-d, vec3(0.0));
    let r_lo = max(max(neg.x, neg.y), neg.z) / y;
    var c1 = c;
    if r_lo > knee {
        let u = (r_lo - knee) / width;
        let scale = (knee + width * (u / (1.0 + u))) / r_lo;
        c1 = vec3(y) + d * scale;
    }
    c1 = max(c1, vec3(0.0));
    let lo = min(min(c1.x, c1.y), c1.z);
    let hi = max(max(c1.x, c1.y), c1.z);
    let a = min(lo, 1.0);
    let avail = 1.0 - a;
    if avail <= 1e-6 {
        return vec3(white);
    }
    let r_hi = (hi - a) / avail;
    var out = c1;
    if r_hi > knee {
        let u = (r_hi - knee) / width;
        let scale = (knee + width * (u / (1.0 + u))) / r_hi;
        out = vec3(a) + (c1 - vec3(a)) * scale;
    }
    return clamp(vec3(black) + clamp(out, vec3(0.0), vec3(1.0)) * span, vec3(black), vec3(white));
}
fn hdr_to_sdr(rgb_encoded: vec3<f32>) -> vec3<f32> {
    let peak = max(p.peak_nits, 203.0);
    var lin = select(
        hlg_eotf(rgb_encoded, peak),
        pq_eotf(rgb_encoded),
        p.transfer == 16u,
    );
    if p.primaries == 9u {
        // BT.2020 -> BT.709
        lin = mat3x3(
            vec3(1.6604910, -0.1245505, -0.0181508),
            vec3(-0.5876411, 1.1328999, -0.1005789),
            vec3(-0.0728499, -0.0083494, 1.1187297),
        ) * lin;
    } else if p.primaries == 12u {
        // Display-P3 -> BT.709
        lin = mat3x3(
            vec3(1.2249402, -0.0420569, -0.0196376),
            vec3(-0.2249402, 1.0420569, -0.0786361),
            vec3(0.0, 0.0, 1.0982737),
        ) * lin;
    }
    lin = lin / 203.0;
    let luma_w = vec3(0.2126, 0.7152, 0.0722);
    let luma = max(dot(lin, luma_w), 0.0);
    var sdr_lin = vec3(0.0);
    if luma > 1e-6 {
        let wp = max(peak / 203.0, 1.0);
        let mapped = luma * (1.0 + luma / (wp * wp)) / (1.0 + luma);
        let scaled = lin * (mapped / luma);
        if p.primaries == 9u || p.primaries == 12u {
            sdr_lin = soft_gamut_compress(scaled, luma_w, 0.0, 1.0);
        } else {
            sdr_lin = clamp(scaled, vec3(0.0), vec3(1.0));
        }
    }
    return select(
        1.055 * pow(sdr_lin, vec3(1.0 / 2.4)) - 0.055,
        12.92 * sdr_lin,
        sdr_lin <= vec3(0.0031308),
    );
}
fn chroma(pos: vec2<u32>) -> vec2<f32> {
    let at = min(pos * vec2(p.cw,p.ch) / vec2(p.width,p.height),vec2(p.cw-1u,p.ch-1u)) + vec2(p.crop_x/2u,p.crop_y/2u);
    let scale = select(65535.0,255.0,p.depth==8u);
    var uv: vec2<f32>;
    if p.packed != 0u {
        uv = textureLoad(u_plane, vec2<i32>(at), 0).rg;
    } else {
        uv = vec2(textureLoad(u_plane, vec2<i32>(at), 0).r, textureLoad(v_plane, vec2<i32>(at), 0).r);
    }
    return round(uv*scale)/select(1.0,64.0,p.depth==10u && p.top!=0u);
}
@compute @workgroup_size(8, 8)
fn main(@builtin(global_invocation_id) id: vec3<u32>) {
    if id.x >= p.width || id.y >= p.height { return; }
    var at = id.y * p.width + id.x;
    if p.rotation == 90u {
        at = id.x * p.height + (p.height - 1u - id.y);
    } else if p.rotation == 180u {
        at = (p.height - 1u - id.y) * p.width + (p.width - 1u - id.x);
    } else if p.rotation == 270u {
        at = (p.width - 1u - id.x) * p.height + id.y;
    }
    let scale = f32(1u << (p.depth - 8u));
    let sample_scale=select(65535.0,255.0,p.depth==8u);
    var y=round(textureLoad(y_plane,vec2<i32>(id.xy+vec2(p.crop_x,p.crop_y)),0).r*sample_scale)/select(1.0,64.0,p.depth==10u && p.top!=0u);
    let uv=chroma(id.xy);
    var rgb: vec3<f32>;
    if p.matrix == 0u {
        let raw = vec3(y, uv.x, uv.y);
        if p.full == 0u {
            rgb = (raw - vec3(16.0 * scale)) / (219.0 * scale);
        } else {
            rgb = raw / f32((1u << p.depth) - 1u);
        }
    } else {
        var u=uv.x-128.0*scale;
        var v=uv.y-128.0*scale;
        if p.full == 0u { y = (y - 16.0*scale) / (219.0*scale); u /= 224.0*scale; v /= 224.0*scale; }
        else { let maximum = f32((1u << p.depth) - 1u); y /= maximum; u /= maximum; v /= maximum; }
        if p.matrix == 8u {
            let tmp = y - u;
            rgb = vec3(tmp + v, y + u, tmp - v);
        } else {
            var kr = 0.2126; var kb = 0.0722;
            if p.matrix == 4u { kr = 0.30; kb = 0.11; }
            else if p.matrix == 5u || p.matrix == 6u || (p.matrix == 2u && p.height <= 576u) { kr = 0.299; kb = 0.114; }
            else if p.matrix == 7u { kr = 0.212; kb = 0.087; }
            else if p.matrix == 9u || p.matrix == 10u { kr = 0.2627; kb = 0.0593; }
            let kg = 1.0 - kr - kb;
            rgb = vec3(y + 2.0*(1.0-kr)*v, y - 2.0*kb*(1.0-kb)/kg*u - 2.0*kr*(1.0-kr)/kg*v, y + 2.0*(1.0-kb)*u);
        }
    }
    if p.transfer == 16u || p.transfer == 18u {
        rgb = hdr_to_sdr(rgb);
    } else {
        rgb = clamp(rgb, vec3(0.0), vec3(1.0));
    }
    let c = vec3<u32>(round(rgb * 255.0));
    pixels[at] = c.b | (c.g << 8u) | (c.r << 16u) | 0xff000000u;
}
fn rot_width() -> u32 { return select(p.width, p.height, p.rotation == 90u || p.rotation == 270u); }
fn rot_height() -> u32 { return select(p.height, p.width, p.rotation == 90u || p.rotation == 270u); }
fn texel(at: vec2<i32>) -> vec4<f32> { return unpack4x8unorm(pixels[u32(at.y) * rot_width() + u32(at.x)]); }
// The picture at the display rectangle `out`, sampled `shift` source pixels away (the camera
// lock): the blit's bilinear filter, edges repeated.
@compute @workgroup_size(8, 8)
fn scaled(@builtin(global_invocation_id) id: vec3<u32>) {
    if id.x >= p.out_w || id.y >= p.out_h { return; }
    let rw = rot_width();
    let rh = rot_height();
    let size = vec2(f32(rw), f32(rh));
    var rot_shift = vec2(p.shift_x, p.shift_y);
    if p.rotation == 90u {
        rot_shift = vec2(-p.shift_y, p.shift_x);
    } else if p.rotation == 180u {
        rot_shift = vec2(-p.shift_x, -p.shift_y);
    } else if p.rotation == 270u {
        rot_shift = vec2(p.shift_y, -p.shift_x);
    }
    let at = (vec2<f32>(id.xy) + 0.5) * size / vec2(f32(p.out_w), f32(p.out_h)) - 0.5 + rot_shift;
    let base = floor(at);
    let f = at - base;
    let last = vec2<i32>(i32(rw) - 1, i32(rh) - 1);
    let a = clamp(vec2<i32>(base), vec2(0), last);
    let b = clamp(vec2<i32>(base) + 1, vec2(0), last);
    let top = mix(texel(a), texel(vec2(b.x, a.y)), f.x);
    let bottom = mix(texel(vec2(a.x, b.y)), texel(b), f.x);
    scaled_pixels[id.y * p.out_w + id.x] = pack4x8unorm(mix(top, bottom, f.y));
}
fn srgb_to_linear3(c: vec3<f32>) -> vec3<f32> {
    let x = clamp(c, vec3(0.0), vec3(1.0));
    return select(pow((x + 0.055) / 1.055, vec3(2.4)), x / 12.92, x <= vec3(0.04045));
}
fn linear_to_srgb3(c: vec3<f32>) -> vec3<f32> {
    let x = clamp(c, vec3(0.0), vec3(1.0));
    return select(1.055 * pow(x, vec3(1.0 / 2.4)) - 0.055, x * 12.92, x <= vec3(0.0031308));
}
fn texel_prev(at: vec2<i32>) -> vec4<f32> { return unpack4x8unorm(prev_pixels[u32(at.y) * rot_width() + u32(at.x)]); }
fn sample_at(at: vec2<f32>, last: vec2<i32>, prev: bool) -> vec3<f32> {
    let base = floor(at);
    let f = at - base;
    let a = clamp(vec2<i32>(base), vec2(0), last);
    let b = clamp(vec2<i32>(base) + 1, vec2(0), last);
    if prev {
        let top = mix(texel_prev(a), texel_prev(vec2(b.x, a.y)), f.x);
        let bottom = mix(texel_prev(vec2(a.x, b.y)), texel_prev(b), f.x);
        return mix(top, bottom, f.y).rgb;
    }
    let top = mix(texel(a), texel(vec2(b.x, a.y)), f.x);
    let bottom = mix(texel(vec2(a.x, b.y)), texel(b), f.x);
    return mix(top, bottom, f.y).rgb;
}
// Linear-light temporal oversample blend between `prev_pixels` (A) and `pixels` (B) with
// rotated display shift (`p.shift_x/y`) and blend weight `bitcast<f32>(p._pad)`.
@compute @workgroup_size(8, 8)
fn steady_blend(@builtin(global_invocation_id) id: vec3<u32>) {
    if id.x >= p.out_w || id.y >= p.out_h { return; }
    let rw = rot_width();
    let rh = rot_height();
    let size = vec2(f32(rw), f32(rh));
    var rot_shift = vec2(p.shift_x, p.shift_y);
    if p.rotation == 90u {
        rot_shift = vec2(-p.shift_y, p.shift_x);
    } else if p.rotation == 180u {
        rot_shift = vec2(-p.shift_x, -p.shift_y);
    } else if p.rotation == 270u {
        rot_shift = vec2(p.shift_y, -p.shift_x);
    }
    let at = (vec2<f32>(id.xy) + 0.5) * size / vec2(f32(p.out_w), f32(p.out_h)) - 0.5 + rot_shift;
    let last = vec2<i32>(i32(rw) - 1, i32(rh) - 1);
    let w_b = clamp(bitcast<f32>(p._pad), 0.0, 1.0);
    let lin_a = srgb_to_linear3(sample_at(at, last, true));
    let lin_b = srgb_to_linear3(sample_at(at, last, false));
    let rgb = linear_to_srgb3(mix(lin_a, lin_b, w_b));
    scaled_pixels[id.y * p.out_w + id.x] = pack4x8unorm(vec4(rgb, 1.0));
}
