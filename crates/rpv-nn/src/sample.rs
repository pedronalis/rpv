//! WGSL of the fused block-input pass of RIFE in the int8 path, as a timing stand-in (step 4a of the Completa
//! anime plan): the fetches and writes of the real pass, not its values. Per pixel of the block grid it makes `f`
//! bilinear fetches of one channel quad each (4 texels), each at its own point near the pixel's centre moved by
//! a per-pixel offset (the flow), from a full-size source of four quads per pixel; with `previous` the second
//! half of the fetches reads the previous block's input grid instead (the same buffer, at its start). The sums
//! go to `q` output quads, written packed with the reader's scale (`packed`) or as float. Shared by `build.rs`.

/// `(f, q, previous, packed)` of one compiled pass.
pub type SampleKey = (u32, u32, bool, bool);

/// Immediates (words): grid width and height, source width and height, previous grid width and height, scale
/// of the packed output (f32 bits).
#[allow(dead_code)]
pub fn sample_wgsl((f, q, previous, packed): SampleKey) -> String {
    match f {
        0 => return convert_wgsl(),
        900.. => return final_wgsl(f - 900),
        _ => {}
    }
    let mut s = String::from(
        "struct P { w: u32, h: u32, sw: u32, sh: u32, pw: u32, ph: u32, out_scale: f32 }
var<immediate> p: P;
@group(0) @binding(0) var<storage, read> src: array<vec4<f32>>;
@group(0) @binding(2) var<storage, read> offsets: array<vec2<f32>>;
",
    );
    s += if packed {
        "@group(0) @binding(4) var<storage, read_write> dst: array<u32>;\n"
    } else {
        "@group(0) @binding(4) var<storage, read_write> dst: array<vec4<f32>>;\n"
    };
    s += "fn tap(at: vec2<f32>, sw: u32, sh: u32, c: u32) -> vec4<f32> {
let f = floor(at);
let t = at - f;
let x0 = u32(clamp(i32(f.x), 0, i32(sw) - 1));
let x1 = u32(clamp(i32(f.x) + 1, 0, i32(sw) - 1));
let r0 = u32(clamp(i32(f.y), 0, i32(sh) - 1)) * sw;
let r1 = u32(clamp(i32(f.y) + 1, 0, i32(sh) - 1)) * sw;
let u = mix(src[(r0 + x0) * 4u + c], src[(r0 + x1) * 4u + c], t.x);
let v = mix(src[(r1 + x0) * 4u + c], src[(r1 + x1) * 4u + c], t.x);
return mix(u, v, t.y);
}
@compute @workgroup_size(8, 8, 1)
fn main(@builtin(global_invocation_id) id: vec3<u32>) {
if (id.x >= p.w || id.y >= p.h) { return; }
let d = offsets[id.y * p.w + id.x];
let c = vec2<f32>(id.xy) + 0.5;
let full = vec2<f32>(f32(p.sw) / f32(p.w), f32(p.sh) / f32(p.h));
let prev = vec2<f32>(f32(p.pw) / f32(p.w), f32(p.ph) / f32(p.h));
";
    for j in 0..q {
        s += &format!("var a{j} = vec4<f32>();\n");
    }
    let first = if previous { f.div_ceil(2) } else { f };
    for n in 0..f {
        let (scale, w, h) = if n < first {
            ("full", "p.sw", "p.sh")
        } else {
            ("prev", "p.pw", "p.ph")
        };
        s += &format!(
            "a{} += tap(c * {scale} - 0.5 + d + vec2<f32>({:?}, 0.0), {w}, {h}, {}u);\n",
            n % q,
            n as f32 * 0.0625,
            n % 4
        );
    }
    s += &format!("let o = (id.y * p.w + id.x) * {q}u;\n");
    for j in 0..q {
        s += &if packed {
            format!(
                "dst[o + {j}u] = pack4xI8(vec4<i32>(clamp(round(a{j} / p.out_scale), vec4<f32>(-127.0), vec4<f32>(127.0))));\n"
            )
        } else {
            format!("dst[o + {j}u] = a{j};\n")
        };
    }
    s + "}\n"
}

/// The colour conversion of one restored picture (BT.709 Y'CbCr, one float quad per pixel) to the network's RGB,
/// one float quad per pixel. Bindings 0 (source) and 4 (destination); immediates as the block pass (w, h).
#[allow(dead_code)]
fn convert_wgsl() -> String {
    "struct P { w: u32, h: u32 }
var<immediate> p: P;
@group(0) @binding(0) var<storage, read> src: array<vec4<f32>>;
@group(0) @binding(4) var<storage, read_write> dst: array<vec4<f32>>;
@compute @workgroup_size(8, 8, 1)
fn main(@builtin(global_invocation_id) id: vec3<u32>) {
if (id.x >= p.w || id.y >= p.h) { return; }
let i = id.y * p.w + id.x;
let c = src[i];
let y = c.x;
let b = c.y - 0.5;
let r = c.z - 0.5;
dst[i] = vec4<f32>(y + 1.5748 * r, y - 0.1873 * b - 0.4681 * r, y + 1.8556 * b, 0.0);
}
"
    .into()
}

/// The final pass of RIFE at full size (timing stand-in): per pixel, the flow (4) and the mask (1) as the sum of
/// the five blocks' coarse outputs, each a bilinear fetch of 2 quads from its k2-form output (13 quads per texel
/// of the shuffled grid, `w >> (4 - b)` wide); the two pictures at point + flow (bilinear); the static guard, the
/// 3x3 max of max-channel |a - b| over `n / 2` picture pairs; the blend; the conversion back to Y'CbCr; 3 channels
/// written (one float quad). A smooth synthetic flow of up to 8 px is added so the picture fetches scatter as
/// real warps do. Bindings 0 (coarse outputs), 2 (`n` pictures, one float quad per pixel), 4 (destination).
#[allow(dead_code)]
fn final_wgsl(n: u32) -> String {
    let mut s = String::from(
        "struct P { w: u32, h: u32 }
var<immediate> p: P;
@group(0) @binding(0) var<storage, read> coarse: array<vec4<f32>>;
@group(0) @binding(2) var<storage, read> pics: array<vec4<f32>>;
@group(0) @binding(4) var<storage, read_write> dst: array<vec4<f32>>;
fn pic(k: u32, x: i32, y: i32) -> vec4<f32> {
let cx = u32(clamp(x, 0, i32(p.w) - 1));
let cy = u32(clamp(y, 0, i32(p.h) - 1));
return pics[k * p.w * p.h + cy * p.w + cx];
}
fn warp(k: u32, at: vec2<f32>) -> vec4<f32> {
let f = floor(at);
let t = at - f;
let x = i32(f.x);
let y = i32(f.y);
return mix(mix(pic(k, x, y), pic(k, x + 1, y), t.x), mix(pic(k, x, y + 1), pic(k, x + 1, y + 1), t.x), t.y);
}
fn texel(off: u32, gw: u32, gh: u32, x: i32, y: i32, q: u32) -> vec4<f32> {
let cx = u32(clamp(x, 0, i32(gw) - 1));
let cy = u32(clamp(y, 0, i32(gh) - 1));
return coarse[off + (cy * gw + cx) * 13u + q];
}
@compute @workgroup_size(8, 8, 1)
fn main(@builtin(global_invocation_id) id: vec3<u32>) {
if (id.x >= p.w || id.y >= p.h) { return; }
let c = vec2<f32>(id.xy) + 0.5;
let u = c / vec2<f32>(f32(p.w), f32(p.h));
let tau = 6.2831855;
var flow = vec4<f32>(8.0 * sin(tau * (1.5 * u.x + 0.7 * u.y)), 6.0 * cos(tau * (1.1 * u.x - 0.9 * u.y)), 0.0, 0.0);
flow = vec4<f32>(flow.xy, -flow.xy);
var mask = 0.0;
var off = 0u;
for (var b = 0u; b < 5u; b++) {
let gw = p.w >> (4u - b);
let gh = p.h >> (4u - b);
let at = c * vec2<f32>(f32(gw) / f32(p.w), f32(gh) / f32(p.h)) - 0.5;
let f = floor(at);
let t = at - f;
let x = i32(f.x);
let y = i32(f.y);
for (var q = 0u; q < 2u; q++) {
let v = mix(mix(texel(off, gw, gh, x, y, q), texel(off, gw, gh, x + 1, y, q), t.x),
  mix(texel(off, gw, gh, x, y + 1, q), texel(off, gw, gh, x + 1, y + 1, q), t.x), t.y);
if (q == 0u) { flow += v; } else { mask += v.x; }
}
off += gw * gh * 13u;
}
let a = warp(0u, c - 0.5 + flow.xy);
let bb = warp(1u, c - 0.5 + flow.zw);
let m = 1.0 / (1.0 + exp(-mask));
let rife = mix(bb, a, m);
var d = 0.0;
for (var dy = -1; dy <= 1; dy++) {
for (var dx = -1; dx <= 1; dx++) {
let x = i32(id.x) + dx;
let y = i32(id.y) + dy;
",
    );
    for k in (0..n).step_by(2) {
        s += &format!(
            "let e{k} = abs(pic({k}u, x, y) - pic({}u, x, y));
d = max(d, max(e{k}.x, max(e{k}.y, e{k}.z)));
",
            k + 1
        );
    }
    s += "}
}
let w = 1.0 - smoothstep(1.0 / 255.0, 3.0 / 255.0, d);
let o = mix(rife, (pic(0u, i32(id.x), i32(id.y)) + pic(1u, i32(id.x), i32(id.y))) * 0.5, w);
let y = dot(o.xyz, vec3<f32>(0.2126, 0.7152, 0.0722));
dst[id.y * p.w + id.x] = vec4<f32>(y, (o.z - y) / 1.8556 + 0.5, (o.x - y) / 1.5748 + 0.5, 0.0);
}
";
    s
}
