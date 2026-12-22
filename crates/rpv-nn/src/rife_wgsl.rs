//! WGSL of the passes between the files of the RIFE bundle (`lab/nn/FORMAT.md`, "RIFE bundle"; reference
//! `lab/nn/rife/rife_ref.py`): the colour pass, the five block input passes, the fit, hold and final passes. Shared by
//! `build.rs` (compiled once) and the runner (`rife.rs`), which checks the manifest against the channel order
//! baked here; gains and quad scales are runtime data (binding 9).
//!
//! Every value is float32 in the reference's order. FORMAT forbids fused multiply-adds: each rounded product is
//! passed through `nc` (an exclusive-or of its bits with the immediate `zero`, always 0), which the compiler
//! cannot see through, so it cannot fuse the product into the following add. Products that are exact (by a
//! power of two) are left bare.
//!
//! Bindings (storage buffers, one `vec4<f32>` per texel unless said): 0 and 1 the colour-pass pictures k and
//! k + 1 (padded size), 2 and 3 their head outputs (k2 form, 4 quads per texel), 4 + j block j's output (k2
//! form, 52 quads per texel), 9 the quad gains and scales of a block input pass (two `vec4` per quad), 10 the
//! destination (in the fit, hold and final passes 2 is the fit pass's cells and 3 the hold pass's texels), 11 the colour pass's source (the restored picture, one quad per pixel, `w` x `h`), and the
//! colour pass writes its picture to 10 and to 9 (the head's input).
//! Immediates: picture width and height, padded width and height, `zero`.

/// Block grids: block i reads full-size points spaced `SCALES[i]` apart.
pub const SCALES: [u32; 5] = [16, 8, 4, 2, 1];

/// Channel kinds of block 0's input, in the manifest's order (one entry per channel).
pub const KINDS0: [&str; 16] = [
    "img0", "img0", "img0", "timestep", "img1", "img1", "img1", "zero", "f0", "f0", "f0", "f0",
    "f1", "f1", "f1", "f1",
];

/// Channel kinds of blocks 1 to 4.
pub const KINDS: [&str; 28] = [
    "img0", "img0", "img0", "timestep", "img1", "img1", "img1", "mask", "wf0", "wf0", "wf0", "wf0",
    "wf1", "wf1", "wf1", "wf1", "feat", "feat", "feat", "feat", "feat", "feat", "feat", "feat",
    "flow", "flow", "flow", "flow",
];

/// The baked channel order of block `i`'s input.
pub fn kinds(i: usize) -> &'static [&'static str] {
    if i == 0 { &KINDS0 } else { &KINDS }
}

const HEADER: &str = "struct P { w: u32, h: u32, pw: u32, ph: u32, zero: u32, hold: u32, matrix: u32, full: u32 }
var<immediate> p: P;
fn nc(x: f32) -> f32 { return bitcast<f32>(bitcast<u32>(x) ^ p.zero); }
fn nc4(x: vec4<f32>) -> vec4<f32> { return bitcast<vec4<f32>>(bitcast<vec4<u32>>(x) ^ vec4<u32>(p.zero)); }
fn mix1(a: f32, b: f32, t: f32) -> f32 { return nc(a * (1.0 - t)) + nc(b * t); }
fn mix4(a: vec4<f32>, b: vec4<f32>, t: f32) -> vec4<f32> { return nc4(a * (1.0 - t)) + nc4(b * t); }
";

fn header_with_extra(extra: &str) -> String {
    format!(
        "struct P {{ w: u32, h: u32, pw: u32, ph: u32, zero: u32, hold: u32, matrix: u32, full: u32{extra} }}
var<immediate> p: P;
fn nc(x: f32) -> f32 {{ return bitcast<f32>(bitcast<u32>(x) ^ p.zero); }}
fn nc4(x: vec4<f32>) -> vec4<f32> {{ return bitcast<vec4<f32>>(bitcast<vec4<u32>>(x) ^ vec4<u32>(p.zero)); }}
fn mix1(a: f32, b: f32, t: f32) -> f32 {{ return nc(a * (1.0 - t)) + nc(b * t); }}
fn mix4(a: vec4<f32>, b: vec4<f32>, t: f32) -> vec4<f32> {{ return nc4(a * (1.0 - t)) + nc4(b * t); }}
"
    )
}

fn header_fast_with_extra(extra: &str) -> String {
    format!(
        "struct P {{ w: u32, h: u32, pw: u32, ph: u32, zero: u32, hold: u32, matrix: u32, full: u32{extra} }}
var<immediate> p: P;
fn mix1(a: f32, b: f32, t: f32) -> f32 {{ return a * (1.0 - t) + b * t; }}
fn mix4(a: vec4<f32>, b: vec4<f32>, t: f32) -> vec4<f32> {{ return a * (1.0 - t) + b * t; }}
"
    )
}

/// The corner arithmetic of `bil` (FORMAT, Sampling) on a `w` x `h` plane at (`cx`, `cy`).
fn corners(cx: &str, cy: &str, w: &str, h: &str) -> String {
    format!(
        "let x = clamp({cx}, 0.0, f32({w} - 1u));
let y = clamp({cy}, 0.0, f32({h} - 1u));
let fx = floor(x);
let fy = floor(y);
let tx = x - fx;
let ty = y - fy;
let x0 = u32(fx);
let y0 = u32(fy);
let x1 = min(x0 + 1u, {w} - 1u);
let y1 = min(y0 + 1u, {h} - 1u);
"
    )
}

/// `fn name(x: f32, y: f32) -> vec4<f32>`: `bil` of a plane read by `fetch(x, y)` (integer coordinates).
fn bil4(name: &str, fetch: &str, cx: &str, cy: &str, w: &str, h: &str) -> String {
    format!(
        "fn {name}(px: f32, py: f32) -> vec4<f32> {{
{}return mix4(mix4({fetch}(x0, y0), {fetch}(x1, y0), tx), mix4({fetch}(x0, y1), {fetch}(x1, y1), tx), ty);
}}
",
        corners(cx, cy, w, h)
    )
}

/// The picture and feature planes at the padded size, and their bilinear samples.
fn planes(features: bool) -> String {
    let mut s = String::new();
    for k in 0..2 {
        s += &format!(
            "fn pic{k}(x: u32, y: u32) -> vec4<f32> {{ return pic{k}s[y * p.pw + x]; }}\n"
        );
        s += &bil4(
            &format!("bil_pic{k}"),
            &format!("pic{k}"),
            "px",
            "py",
            "p.pw",
            "p.ph",
        );
        if features {
            // Head output: feature c at (y, x) is channel 4 P + c of texel ((y >> 1) + (y & 1), (x >> 1) + (x & 1)).
            s += &format!(
                "fn feat{k}(x: u32, y: u32) -> vec4<f32> {{
return feat{k}s[(((y >> 1u) + (y & 1u)) * (p.pw / 2u + 1u) + (x >> 1u) + (x & 1u)) * 4u + 2u * (y & 1u) + (x & 1u)];
}}
"
            );
            s += &bil4(
                &format!("bil_feat{k}"),
                &format!("feat{k}"),
                "px",
                "py",
                "p.pw",
                "p.ph",
            );
        }
    }
    if features {
        s += "struct Pf { pic: vec4<f32>, feat: vec4<f32> }\n";
        for k in 0..2 {
            s += &format!(
                "fn bil_pf{k}(px: f32, py: f32) -> Pf {{
{}return Pf(
  mix4(mix4(pic{k}(x0, y0), pic{k}(x1, y0), tx), mix4(pic{k}(x0, y1), pic{k}(x1, y1), tx), ty),
  mix4(mix4(feat{k}(x0, y0), feat{k}(x1, y0), tx), mix4(feat{k}(x0, y1), feat{k}(x1, y1), tx), ty)
);
}}
",
                corners("px", "py", "p.pw", "p.ph")
            );
        }
    }
    s
}

/// Block j's decoded values on its grid (`at{j}`), with `shared` reading SMEM preloaded 6x6 workgroup
/// bounding boxes instead of global memory (`upflow{j}`, and when `full`, `upm{j}`). Block 4 uses
/// stride 20 (`p.hold & 2 != 0`) when the dead feature channels are pruned, else 52.
fn block_planes_cap(j: usize, full: bool, shared: bool, sm_cap: usize) -> String {
    let s = SCALES[j];
    let (w, h) = (format!("(p.pw / {s}u)"), format!("(p.ph / {s}u)"));
    let (cx, cy) = (
        format!("(px + 0.5) / {s}.0 - 0.5"),
        format!("(py + 0.5) / {s}.0 - 0.5"),
    );
    let at_body = if j == 4 {
        format!(
            "let a = (y >> 1u) & 1u;
let b = (x >> 1u) & 1u;
let st = select(52u, 20u, (p.hold & 2u) != 0u);
let ps = select(13u, 5u, (p.hold & 2u) != 0u);
let base = (((y >> 2u) + a) * ({w} / 4u + 1u) + (x >> 2u) + b) * st + ps * (2u * a + b);
return vec2<u32>(base, 2u * (y & 1u) + (x & 1u));"
        )
    } else {
        format!(
            "let a = (y >> 1u) & 1u;
let b = (x >> 1u) & 1u;
let base = (((y >> 2u) + a) * ({w} / 4u + 1u) + (x >> 2u) + b) * 52u + 13u * (2u * a + b);
return vec2<u32>(base, 2u * (y & 1u) + (x & 1u));"
        )
    };
    let mut out = format!(
        "fn at{j}(x: u32, y: u32) -> vec2<u32> {{
{at_body}
}}
fn gflow{j}(x: u32, y: u32) -> vec4<f32> {{ let q = at{j}(x, y); return tmp{j}[q.x + q.y]; }}
"
    );
    if shared {
        out += &format!(
            "var<workgroup> sm_flow{j}: array<vec4<f32>, {sm_cap}>;
var<workgroup> sm_box{j}: vec3<u32>;
fn flow{j}(x: u32, y: u32) -> vec4<f32> {{
return sm_flow{j}[(y - sm_box{j}.y) * sm_box{j}.z + (x - sm_box{j}.x)];
}}
"
        );
    } else {
        out += &format!("fn flow{j}(x: u32, y: u32) -> vec4<f32> {{ return gflow{j}(x, y); }}\n");
    }
    out += &bil4(&format!("upflow{j}"), &format!("flow{j}"), &cx, &cy, &w, &h);
    if full {
        out += &format!(
            "struct M{j} {{ m: f32, fa: vec4<f32>, fb: vec4<f32> }}
fn gmf{j}(x: u32, y: u32) -> M{j} {{
let q = at{j}(x, y);
return M{j}(tmp{j}[q.x + 4u][q.y], tmp{j}[q.x + 5u + 2u * q.y], tmp{j}[q.x + 6u + 2u * q.y]);
}}
"
        );
        if shared {
            out += &format!(
                "var<workgroup> sm_m{j}: array<f32, {sm_cap}>;
var<workgroup> sm_fa{j}: array<vec4<f32>, {sm_cap}>;
var<workgroup> sm_fb{j}: array<vec4<f32>, {sm_cap}>;
fn mf{j}(x: u32, y: u32) -> M{j} {{
let k = (y - sm_box{j}.y) * sm_box{j}.z + (x - sm_box{j}.x);
return M{j}(sm_m{j}[k], sm_fa{j}[k], sm_fb{j}[k]);
}}
"
            );
        } else {
            out += &format!("fn mf{j}(x: u32, y: u32) -> M{j} {{ return gmf{j}(x, y); }}\n");
        }
        out += &format!(
            "struct FlowM{j} {{ flow: vec4<f32>, m: f32, fa: vec4<f32>, fb: vec4<f32> }}
fn upflow_m{j}(px: f32, py: f32) -> FlowM{j} {{
{}let f00 = flow{j}(x0, y0);
let f01 = flow{j}(x1, y0);
let f10 = flow{j}(x0, y1);
let f11 = flow{j}(x1, y1);
let v00 = mf{j}(x0, y0);
let v01 = mf{j}(x1, y0);
let v10 = mf{j}(x0, y1);
let v11 = mf{j}(x1, y1);
return FlowM{j}(
  mix4(mix4(f00, f01, tx), mix4(f10, f11, tx), ty),
  mix1(mix1(v00.m, v01.m, tx), mix1(v10.m, v11.m, tx), ty),
  mix4(mix4(v00.fa, v01.fa, tx), mix4(v10.fa, v11.fa, tx), ty),
  mix4(mix4(v00.fb, v01.fb, tx), mix4(v10.fb, v11.fb, tx), ty));
}}
",
            corners(&cx, &cy, &w, &h)
        );
    }
    out
}

fn block_planes(j: usize, full: bool, shared: bool) -> String {
    block_planes_cap(j, full, shared, 36)
}

/// WGSL block-coordinate preload into `sm_*` for `block j` across `[px_lo .. px_hi]`.
fn preload_block(
    j: usize,
    full: bool,
    px_lo: &str,
    px_hi: &str,
    py_lo: &str,
    py_hi: &str,
) -> String {
    let s = SCALES[j];
    let (w, h) = (format!("(p.pw / {s}u)"), format!("(p.ph / {s}u)"));
    let mut s_out = format!(
        "{{
let lx = u32(clamp(i32(floor((f32({px_lo}) + 0.5) / {s}.0 - 0.5)), 0, i32({w} - 1u)));
let ly = u32(clamp(i32(floor((f32({py_lo}) + 0.5) / {s}.0 - 0.5)), 0, i32({h} - 1u)));
let hx = u32(min(max(i32(floor((f32({px_hi}) + 0.5) / {s}.0 - 0.5)), 0) + 1, i32({w} - 1u)));
let hy = u32(min(max(i32(floor((f32({py_hi}) + 0.5) / {s}.0 - 0.5)), 0) + 1, i32({h} - 1u)));
let ew = hx - lx + 1u;
let cnt = ew * (hy - ly + 1u);
if (li == 0u) {{ sm_box{j} = vec3<u32>(lx, ly, ew); }}
if (li < cnt) {{
 let gx = lx + li % ew;
 let gy = ly + li / ew;
 sm_flow{j}[li] = gflow{j}(gx, gy);
"
    );
    if full {
        s_out += &format!(
            " let mv = gmf{j}(gx, gy);
 sm_m{j}[li] = mv.m;
 sm_fa{j}[li] = mv.fa;
 sm_fb{j}[li] = mv.fb;
"
        );
    }
    s_out + "}\n}\n"
}

fn bindings(blocks: usize, dst: &str) -> String {
    let mut s = String::from(
        "@group(0) @binding(0) var<storage, read> pic0s: array<vec4<f32>>;
@group(0) @binding(1) var<storage, read> pic1s: array<vec4<f32>>;
",
    );
    for j in 0..blocks {
        s += &format!(
            "@group(0) @binding({}) var<storage, read> tmp{j}: array<vec4<f32>>;\n",
            4 + j
        );
    }
    s + &format!("@group(0) @binding(10) var<storage, read_write> dst: array<{dst}>;\n")
}

fn ycc_to_rgb_expr() -> &'static str {
    "var y: f32;
var cb: f32;
var cr: f32;
if (p.full == 0u) {
y = (nc(c.x * 255.0) - 16.0) / 219.0;
cb = (nc(c.y * 255.0) - 128.0) / 224.0;
cr = (nc(c.z * 255.0) - 128.0) / 224.0;
} else {
y = c.x;
cb = (nc(c.y * 255.0) - 128.0) / 255.0;
cr = (nc(c.z * 255.0) - 128.0) / 255.0;
}
var r: f32;
var g: f32;
var b: f32;
if (p.matrix == 0u) {
r = y + nc(1.5748 * cr);
g = (y - nc(0.187324 * cb)) - nc(0.468124 * cr);
b = y + nc(1.8556 * cb);
} else if (p.matrix == 1u) {
r = y + nc(1.402 * cr);
g = (y - nc(0.344136286 * cb)) - nc(0.714136286 * cr);
b = y + nc(1.772 * cb);
} else if (p.matrix == 2u) {
r = y + nc(1.4746 * cr);
g = (y - nc(0.164553127 * cb)) - nc(0.571353127 * cr);
b = y + nc(1.8814 * cb);
} else if (p.matrix == 3u) {
r = y + nc(1.576 * cr);
g = (y - nc(0.226621969 * cb)) - nc(0.476621969 * cr);
b = y + nc(1.826 * cb);
} else {
r = y + nc(1.40 * cr);
g = (y - nc(0.331864407 * cb)) - nc(0.711864407 * cr);
b = y + nc(1.78 * cb);
}
let o = clamp(vec4<f32>(r, g, b, 0.0), vec4<f32>(0.0), vec4<f32>(1.0));"
}

/// Colour pass: the restored picture (Y'CbCr coded / 255, unclamped) to RGB clamped to [0, 1] at the padded size;
/// outside the `w` x `h` picture the last row and column repeat. Written once to binding 10 (`RGB[k]`), read by
/// both `head` and subsequent block/fit/final passes.
pub fn colour_wgsl() -> String {
    format!(
        "{HEADER}@group(0) @binding(11) var<storage, read> src: array<vec4<f32>>;
@group(0) @binding(10) var<storage, read_write> dst: array<vec4<f32>>;
@compute @workgroup_size(8, 8, 1)
fn main(@builtin(global_invocation_id) id: vec3<u32>) {{
if (id.x >= p.pw || id.y >= p.ph) {{ return; }}
let c = src[min(id.y, p.h - 1u) * p.w + min(id.x, p.w - 1u)];
{}
dst[id.y * p.pw + id.x] = o;
}}
",
        ycc_to_rgb_expr()
    )
}

/// Fused FrameIn + Colour pass: reads decoded Y/UV textures at (`cx`, `cy`), converts directly to clamped RGB at
/// padded size `pw x ph` into binding 10 (`RGB[k]`) without allocating or touching the intermediate float buffer.
pub fn colour_yuv_wgsl() -> String {
    format!(
        "{}@group(0) @binding(0) var luma: texture_2d<f32>;
@group(0) @binding(1) var chroma: texture_2d<f32>;
@group(0) @binding(10) var<storage, read_write> dst: array<vec4<f32>>;
@compute @workgroup_size(8, 8, 1)
fn main(@builtin(global_invocation_id) id: vec3<u32>) {{
if (id.x >= p.pw || id.y >= p.ph) {{ return; }}
let sx = min(id.x, p.w - 1u);
let sy = min(id.y, p.h - 1u);
let ly = textureLoad(luma, vec2<u32>(p.cx + sx, p.cy + sy), 0).x;
let lc = textureLoad(chroma, vec2<u32>(p.cx / 2u + sx / 2u, p.cy / 2u + sy / 2u), 0).xy;
let c = vec4<f32>(round(vec3<f32>(ly, lc.x, lc.y) * p.scale) / p.unit, 0.0);
{}
dst[id.y * p.pw + id.x] = o;
}}
",
        header_with_extra(", cx: u32, cy: u32, scale: f32, unit: f32"),
        ycc_to_rgb_expr()
    )
}

/// Fused colour_yuv + head.0 (cin=3, cout=16, k=3, stride=2, Lrelu + int8 quant) in 33x17 SMEM.
/// Writes `RGB[k]` to binding 10 and packed `head.0` output to binding 3 using exact `wgsl_first_s2` fma order.
pub fn colour_yuv_head0_wgsl() -> String {
    let mut s = format!(
        "{}@group(0) @binding(0) var luma: texture_2d<f32>;
@group(0) @binding(1) var chroma: texture_2d<f32>;
@group(0) @binding(2) var<storage, read> wts: array<vec4<f32>>;
@group(0) @binding(3) var<storage, read_write> pdst: array<u32>;
@group(0) @binding(10) var<storage, read_write> dst: array<vec4<f32>>;
var<workgroup> sm_wt: array<vec4<f32>, 108>;
var<workgroup> sm_b: array<vec4<f32>, 4>;
var<workgroup> sm_rgb: array<vec4<f32>, 561>;
@compute @workgroup_size(16, 8, 1)
fn main(
 @builtin(global_invocation_id) id: vec3<u32>,
 @builtin(workgroup_id) wg_id: vec3<u32>,
 @builtin(local_invocation_id) l: vec3<u32>,
 @builtin(local_invocation_index) li: u32,
) {{
 if (li < 108u) {{ sm_wt[li] = wts[p.w_off / 4u + li]; }}
 if (li < 4u) {{ sm_b[li] = wts[p.b_off / 4u + li]; }}
 let tile_x0 = i32(wg_id.x * 32u) - 1;
 let tile_y0 = i32(wg_id.y * 16u) - 1;
 for (var i = li; i < 561u; i += 128u) {{
  let tx = i % 33u;
  let ty = i / 33u;
  let gx = tile_x0 + i32(tx);
  let gy = tile_y0 + i32(ty);
  var sm_v = vec4<f32>(0.0);
  if (gx >= 0 && gx < i32(p.pw) && gy >= 0 && gy < i32(p.ph)) {{
   let sx = min(u32(gx), p.w - 1u);
   let sy = min(u32(gy), p.h - 1u);
   let ly = textureLoad(luma, vec2<u32>(p.cx + sx, p.cy + sy), 0).x;
   let lc = textureLoad(chroma, vec2<u32>(p.cx / 2u + sx / 2u, p.cy / 2u + sy / 2u), 0).xy;
   let c = vec4<f32>(round(vec3<f32>(ly, lc.x, lc.y) * p.scale) / p.unit, 0.0);
   {}
   sm_v = o;
   if (tx >= 1u && tx <= 32u && ty >= 1u && ty <= 16u) {{
    dst[u32(gy) * p.pw + u32(gx)] = o;
   }}
  }}
  sm_rgb[i] = sm_v;
 }}
 workgroupBarrier();
 let ow = p.pw / 2u;
 let oh = p.ph / 2u;
 if (id.x >= ow || id.y >= oh) {{ return; }}
 let bx = l.x * 2u;
 let by = l.y * 2u;
 var a0 = vec4<f32>(0.0);
 var a1 = vec4<f32>(0.0);
 var a2 = vec4<f32>(0.0);
 var a3 = vec4<f32>(0.0);
",
        header_with_extra(
            ", cx: u32, cy: u32, scale: f32, unit: f32, w_off: u32, b_off: u32, out_scale: f32, slope: u32"
        ),
        ycc_to_rgb_expr()
    );
    for (ci, lane) in ["x", "y", "z"].iter().enumerate() {
        for row in 0..3usize {
            for col in 0..3usize {
                let wi = ((row * 3 + col) * 3 + ci) * 4;
                s += &format!(
                    "{{\nlet v = vec4<f32>(sm_rgb[(by + {row}u) * 33u + (bx + {col}u)].{lane});
a0 = fma(v, sm_wt[{wi}u], a0);
a1 = fma(v, sm_wt[{}u], a1);
a2 = fma(v, sm_wt[{}u], a2);
a3 = fma(v, sm_wt[{}u], a3);
}}\n",
                    wi + 1,
                    wi + 2,
                    wi + 3,
                );
            }
        }
    }
    s += "let o = (id.y * ow + id.x) * 4u;\nlet slope = bitcast<f32>(p.slope);\n";
    for j in 0..4u32 {
        s += &format!(
            "{{
var y = a{j} + sm_b[{j}u];
y = select(y * slope, y, y > vec4<f32>());
pdst[o + {j}u] = pack4xI8(vec4<i32>(clamp(round(y / p.out_scale), vec4<f32>(-127.0), vec4<f32>(127.0))));
}}\n"
        );
    }
    s + "}\n"
}

/// Block `i`'s input pass: per block-grid pixel the average of its full-size points (one at s = 1), the
/// channels in the order of `kinds(i)`, as int8 codes `clamp(roundeven(x gain / s_quad), -127, 127)`, packed four
/// per word (the first channel in the lowest byte), `ceil(cin / 4)` words per pixel (or `2 vec4<u32>` when
/// `pad32` is true on blocks `1..=4`, and `1 vec4<u32>` on `i == 0` for `STG.E.128`).
pub fn input_wgsl(i: usize) -> String {
    input_wgsl_mode(i, false)
}

#[allow(clippy::needless_range_loop)]
pub fn input_wgsl_mode(i: usize, pad32: bool) -> String {
    assert!(!(i == 0 && pad32));
    let s = SCALES[i];
    let use_v4 = i == 0 || pad32;
    let dst_ty = if use_v4 { "vec4<u32>" } else { "u32" };
    let mut out = header_with_extra(", ten: u32, uv: u32, t: f32") + &bindings(i, dst_ty);
    out += "@group(0) @binding(9) var<storage, read> prm: array<vec4<f32>>;
@group(0) @binding(2) var<storage, read> feat0s: array<vec4<f32>>;
@group(0) @binding(3) var<storage, read> feat1s: array<vec4<f32>>;
";
    out += &planes(true);
    for j in 0..i {
        out += &block_planes(j, j + 1 == i, true);
    }
    out += "fn pk(v: vec4<f32>, q: u32) -> u32 {
let c = vec4<i32>(clamp(round((v * prm[2u * q]) / prm[2u * q + 1u]), vec4<f32>(-127.0), vec4<f32>(127.0)));
return (bitcast<u32>(c.x) & 0xffu) | ((bitcast<u32>(c.y) & 0xffu) << 8u) | ((bitcast<u32>(c.z) & 0xffu) << 16u)
  | (bitcast<u32>(c.w) << 24u);
}
@compute @workgroup_size(8, 8, 1)
fn main(
 @builtin(global_invocation_id) id: vec3<u32>,
 @builtin(workgroup_id) wg_id: vec3<u32>,
 @builtin(local_invocation_index) li: u32,
) {
";
    let (base, wt) = if s == 1 {
        (0, "1.0")
    } else {
        (s / 2 - 1, "0.25")
    };
    if i > 0 {
        let off_hi = if s == 1 { 0 } else { 1 };
        let px_lo = format!("(wg_id.x * 8u * {s}u + {base}u)");
        let py_lo = format!("(wg_id.y * 8u * {s}u + {base}u)");
        let px_hi = format!("((wg_id.x * 8u + 7u) * {s}u + {base}u + {off_hi}u)");
        let py_hi = format!("((wg_id.y * 8u + 7u) * {s}u + {base}u + {off_hi}u)");
        for j in 0..i {
            out += &preload_block(j, j + 1 == i, &px_lo, &px_hi, &py_lo, &py_hi);
        }
        out += "workgroupBarrier();\n";
    }
    out += &format!(
        "let gw = p.pw / {s}u;
let gh = p.ph / {s}u;
if (id.x >= gw || id.y >= gh) {{ return; }}
var img0 = vec4<f32>(0.0);
var img1 = vec4<f32>(0.0);
var wf0 = vec4<f32>(0.0);
var wf1 = vec4<f32>(0.0);
var mask = 0.0;
var fa = vec4<f32>(0.0);
var fb = vec4<f32>(0.0);
var flow = vec4<f32>(0.0);
"
    );
    // Points: s = 1 the pixel itself (weight 1); s >= 2 the four points (s X + s/2 - 1 + ox, ...), (oy, ox) in
    // the order (0,0), (0,1), (1,0), (1,1), weight 0.25. The accumulation starts from zero (0 + v = v).
    let points: Vec<(u32, u32)> = if s == 1 {
        vec![(0, 0)]
    } else {
        vec![(0, 0), (0, 1), (1, 0), (1, 1)]
    };
    for (n, (oy, ox)) in points.into_iter().enumerate() {
        out += &format!(
            "let x{n} = id.x * {s}u + {}u;\nlet y{n} = id.y * {s}u + {}u;\n",
            base + ox,
            base + oy
        );
        if i == 0 {
            // Block 0 reads the pictures and the features at the (integer) points directly.
            out += &format!(
                "img0 = img0 + {wt} * pic0(x{n}, y{n});
img1 = img1 + {wt} * pic1(x{n}, y{n});
wf0 = wf0 + {wt} * feat0(x{n}, y{n});
wf1 = wf1 + {wt} * feat1(x{n}, y{n});
"
            );
            continue;
        }
        out += &format!(
            "let px{n} = f32(x{n});\nlet py{n} = f32(y{n});\nvar fl{n} = vec4<f32>(0.0);\n"
        );
        for j in 0..i - 1 {
            out += &format!(
                "fl{n} = fl{n} + upflow{j}(px{n}, py{n}) * {}.0;\n",
                SCALES[j]
            );
        }
        out += &format!(
            "let fm{n} = upflow_m{}(px{n}, py{n});
fl{n} = fl{n} + fm{n}.flow * {}.0;
let ax{n} = px{n} + fl{n}.x;
let ay{n} = py{n} + fl{n}.y;
let bx{n} = px{n} + fl{n}.z;
let by{n} = py{n} + fl{n}.w;
let pf0_{n} = bil_pf0(ax{n}, ay{n});
let pf1_{n} = bil_pf1(bx{n}, by{n});
img0 = img0 + {wt} * pf0_{n}.pic;
img1 = img1 + {wt} * pf1_{n}.pic;
wf0 = wf0 + {wt} * pf0_{n}.feat;
wf1 = wf1 + {wt} * pf1_{n}.feat;
mask = mask + {wt} * fm{n}.m;
fa = fa + {wt} * fm{n}.fa;
fb = fb + {wt} * fm{n}.fb;
flow = flow + {wt} * (fl{n} / {s}.0);
",
            i - 1,
            SCALES[i - 1]
        );
    }
    // The channels by kind, the j-th channel of a kind taking that kind's j-th value.
    let kinds = kinds(i);
    let mut seen = std::collections::HashMap::new();
    let values: Vec<String> = kinds
        .iter()
        .map(|&k| {
            let j: usize = *seen.entry(k).and_modify(|j| *j += 1).or_insert(0);
            let c = ["x", "y", "z", "w"];
            match k {
                "img0" | "img1" | "wf0" | "wf1" | "flow" => format!("{k}.{}", c[j]),
                "f0" => format!("wf0.{}", c[j]),
                "f1" => format!("wf1.{}", c[j]),
                "mask" => "mask".into(),
                "feat" if j < 4 => format!("fa.{}", c[j]),
                "feat" => format!("fb.{}", c[j - 4]),
                "timestep" => "p.t".into(),
                "zero" => "0.0".into(),
                _ => unreachable!("unknown kind {k}"),
            }
        })
        .collect();
    let quads = kinds.len().div_ceil(4);
    if i == 0 {
        let words: Vec<String> = (0..4)
            .map(|q| {
                format!(
                    "pk(vec4<f32>({}), {q}u)",
                    values[4 * q..4 * q + 4].join(", ")
                )
            })
            .collect();
        out += &format!("dst[id.y * gw + id.x] = vec4<u32>({});\n", words.join(", "));
    } else if pad32 {
        out += "let o = (id.y * gw + id.x) * 2u;\n";
        let words: Vec<String> = (0..quads)
            .map(|q| {
                format!(
                    "pk(vec4<f32>({}), {q}u)",
                    values[4 * q..4 * q + 4].join(", ")
                )
            })
            .collect();
        out += &format!(
            "dst[o] = vec4<u32>({}, {}, {}, {});\n",
            words[0], words[1], words[2], words[3]
        );
        out += &format!(
            "dst[o + 1u] = vec4<u32>({}, {}, {}, 0u);\n",
            words[4], words[5], words[6]
        );
    } else {
        out += &format!("let o = (id.y * gw + id.x) * {quads}u;\n");
        for q in 0..quads {
            out += &format!(
                "dst[o + {q}u] = pk(vec4<f32>({}), {q}u);\n",
                values[4 * q..4 * q + 4].join(", ")
            );
        }
    }
    out + "}\n"
}

/// The flow, the mask and the two warps at integer pixel (`ix`, `iy`) of the padded size: `fl`, `mk`, `w0`,
/// `w1` and `m`.
fn warps(ix: &str, iy: &str) -> String {
    let mut out = format!("let px = f32({ix});\nlet py = f32({iy});\nvar fl = vec4<f32>(0.0);\n");
    for (j, s) in SCALES[..4].iter().enumerate() {
        out += &format!("fl = fl + upflow{j}(px, py) * {s}.0;\n");
    }
    out + &format!(
        "fl = fl + flow4({ix}, {iy});
let mk = mask4({ix}, {iy});
let w0 = bil_pic0(px + fl.x, py + fl.y);
let w1 = bil_pic1(px + fl.z, py + fl.w);
let m = 1.0 / (1.0 + exp(-mk));
"
    )
}

/// What the fit and the final pass share: the pictures, the five blocks' flows, block 4's mask (s = 1) and the
/// 8-bit levels.
fn warp_planes() -> String {
    let mut out = header_with_extra("") + &bindings(5, "vec4<f32>") + &planes(false);
    for j in 0..5 {
        out += &block_planes(j, false, j < 4);
    }
    out + "fn mask4(x: u32, y: u32) -> f32 { let q = at4(x, y); return tmp4[q.x + 4u][q.y]; }
fn level(v: vec4<f32>) -> vec4<f32> { return round(clamp(v, vec4<f32>(0.0), vec4<f32>(1.0)) * 255.0); }
"
}

fn warp_planes_extra(extra: &str, dst: &str, sm_cap: usize) -> String {
    let mut out = header_with_extra(extra) + &bindings(5, dst) + &planes(false);
    for j in 0..5 {
        out += &block_planes_cap(j, false, j < 4, sm_cap);
    }
    out + "fn mask4(x: u32, y: u32) -> f32 { let q = at4(x, y); return tmp4[q.x + 4u][q.y]; }
fn level(v: vec4<f32>) -> vec4<f32> { return round(clamp(v, vec4<f32>(0.0), vec4<f32>(1.0)) * 255.0); }
"
}

fn preload_warp_coarse_w(wg_w: u32) -> String {
    let hi = format!("(wg_id.x * {wg_w}u + {}u)", wg_w - 1);
    let lo = format!("(wg_id.x * {wg_w}u)");
    let mut s = String::new();
    for j in 0..4 {
        s += &preload_block(j, false, &lo, &hi, "(wg_id.y * 8u)", "(wg_id.y * 8u + 7u)");
    }
    s
}

fn preload_warp_coarse() -> String {
    preload_warp_coarse_w(8)
}

/// Fit pass (FORMAT, "Fit pass"): one workgroup per 8x8 pixel cell of the padded size, four quads per cell (the
/// last two: the cell's eight rows of per-pixel stroke weights, 0..3 in two bits a pixel, exact integers). The
/// first: the mean over 16 points (every second pixel) of `(w0 - w1) 255` per channel and of `4 m (1 - m)`. The
/// second: the summed deviation of those differences from their mean, the summed deviation of the warps' gray
/// from its mean, and the cell's sums of the structure lock's evidence and balance (strong 5x5 high-pass equal
/// in both pictures against unmatched), which are multiples of 2^-9, exact in any order.
///
/// The workgroup shares a 12x12 tile of the two grays (the cell and a margin of 2) and its horizontal 5-sums;
/// invocation 0 adds the cell up, in index order.
pub fn fit_wgsl() -> String {
    warp_planes()
        + "var<workgroup> gray0: array<f32, 144>;
var<workgroup> gray1: array<f32, 144>;
var<workgroup> row0: array<f32, 96>;
var<workgroup> row1: array<f32, 96>;
var<workgroup> ev_tile: array<f32, 64>;
var<workgroup> bal_tile: array<f32, 64>;
var<workgroup> stroke: array<f32, 64>;
var<workgroup> row_ev: array<f32, 8>;
var<workgroup> row_bal: array<f32, 8>;
var<workgroup> row_stroke: array<f32, 8>;
var<workgroup> diff: array<vec4<f32>, 16>;
var<workgroup> gray: array<f32, 16>;
@compute @workgroup_size(8, 8, 1)
fn main(
 @builtin(workgroup_id) wg_id: vec3<u32>,
 @builtin(local_invocation_id) l: vec3<u32>,
 @builtin(local_invocation_index) li: u32
) {
for (var i = li; i < 144u; i += 64u) {
let cx = u32(clamp(i32(wg_id.x * 8u + i % 12u) - 2, 0, i32(p.w) - 1));
let cy = u32(clamp(i32(wg_id.y * 8u + i / 12u) - 2, 0, i32(p.h) - 1));
let la = level(pic0(cx, cy));
let lb = level(pic1(cx, cy));
gray0[i] = la.x + 2.0 * la.y + la.z;
gray1[i] = lb.x + 2.0 * lb.y + lb.z;
}
"
        + &preload_warp_coarse()
        + "workgroupBarrier();
let gx = wg_id.x * 8u + l.x;
let gy = wg_id.y * 8u + l.y;
if (li < 16u) {
let wx = wg_id.x * 8u + (li & 3u) * 2u;
let wy = wg_id.y * 8u + (li >> 2u) * 2u;
"
        + &warps("wx", "wy")
        + "let d = nc4((w0 - w1) * 255.0);
let s = w0 + w1;
diff[li] = vec4<f32>(d.x, d.y, d.z, nc((4.0 * m) * (1.0 - m)));
gray[li] = nc(((s.x + s.y) + s.z) * 255.0);
}
for (var i = li; i < 96u; i += 64u) {
let o = (i / 8u) * 12u + i % 8u;
row0[i] = gray0[o] + gray0[o + 1u] + gray0[o + 2u] + gray0[o + 3u] + gray0[o + 4u];
row1[i] = gray1[o] + gray1[o + 1u] + gray1[o + 2u] + gray1[o + 3u] + gray1[o + 4u];
}
workgroupBarrier();
var ev = 0.0;
var bal = 0.0;
if (gx < p.w && gy < p.h) {
let c = (l.y + 2u) * 12u + l.x + 2u;
let h0 = 25.0 * gray0[c] - (row0[li] + row0[li + 8u] + row0[li + 16u] + row0[li + 24u] + row0[li + 32u]);
let h1 = 25.0 * gray1[c] - (row1[li] + row1[li + 8u] + row1[li + 16u] + row1[li + 24u] + row1[li + 32u]);
if (h0 * h1 > 0.0) {
let s = min(abs(h0), abs(h1));
ev = floor(256.0 * clamp((s - 400.0) / 512.0, 0.0, 1.0)
  * (1.0 - clamp((abs(h0 - h1) - 0.25 * s - 400.0) / 512.0, 0.0, 1.0))) / 256.0;
}
bal = 2.0 * ev - clamp((max(abs(h0), abs(h1)) - 400.0) / 512.0, 0.0, 1.0);
}
ev_tile[li] = ev;
bal_tile[li] = bal;
stroke[li] = floor(min(2.0 * ev, 1.0) * 3.0 + 0.5);
workgroupBarrier();
if (li < 8u) {
var se_r = 0.0;
var sb_r = 0.0;
for (var x = 0u; x < 8u; x++) {
let idx = li * 8u + x;
se_r += ev_tile[idx];
sb_r += bal_tile[idx];
}
row_ev[li] = se_r;
row_bal[li] = sb_r;
var r = 0.0;
for (var x = 8u; x > 0u; x--) { r = r * 4.0 + stroke[li * 8u + x - 1u]; }
row_stroke[li] = r;
}
workgroupBarrier();
if (li != 0u) { return; }
var sum = vec4<f32>(0.0);
var gsum = 0.0;
for (var k = 0u; k < 16u; k++) {
sum = sum + diff[k];
gsum = gsum + gray[k];
}
let mean = sum * 0.0625;
let gm = gsum * 0.0625;
var dev = 0.0;
var tex = 0.0;
for (var k = 0u; k < 16u; k++) {
let e = abs(diff[k] - mean);
dev = dev + ((e.x + e.y) + e.z);
tex = tex + abs(gray[k] - gm);
}
var se = 0.0;
var sb = 0.0;
for (var y = 0u; y < 8u; y++) {
se += row_ev[y];
sb += row_bal[y];
}
let o = (wg_id.y * (p.pw / 8u) + wg_id.x) * 4u;
dst[o] = mean;
dst[o + 1u] = vec4<f32>(dev, tex, se, sb);
dst[o + 2u] = vec4<f32>(row_stroke[0], row_stroke[1], row_stroke[2], row_stroke[3]);
dst[o + 3u] = vec4<f32>(row_stroke[4], row_stroke[5], row_stroke[6], row_stroke[7]);
}
"
}

/// Hold pass (FORMAT, "Hold pass"): one texel per 4x4 cells of the fit pass (binding 2). Over the 32x32 cells
/// around it (a 256 px window; only the cells that overlap the picture: a warp that leaves the picture misfits
/// along that edge, and the padded cells or repeated edge cells would hold the border of every pan), the share
/// whose warps differ by much more than the frame's mean difference (a flash moves the mean, not the share) and
/// the share whose warps differ in structure relative to their own texture. The frame's mean is taken over
/// every fourth cell of the picture: the invocations add one row of cells each (one invocation adding all of
/// them took 0.3 ms at 1080p), then the first adds the rows in order. The workgroup shares the row sums its 8x8
/// texels read (60 rows of cells, 8 texel columns), then each adds its 32 rows. `mean_rows` covers a padded
/// height of 4096.
pub fn hold_wgsl() -> String {
    header_with_extra(", ten: u32, uv: u32, t: f32, sigma_bg: f32")
        + "@group(0) @binding(2) var<storage, read> fit: array<vec4<f32>>;
@group(0) @binding(10) var<storage, read_write> dst: array<vec4<f32>>;
var<workgroup> mean: vec4<f32>;
var<workgroup> sigma_eff: f32;
var<workgroup> mean_part: array<vec4<f32>, 64>;
var<workgroup> hist_bin: array<atomic<u32>, 64>;
var<workgroup> rows: array<vec2<f32>, 480>;
var<workgroup> cell_strip: array<vec2<f32>, 480>;
@compute @workgroup_size(8, 8, 1)
fn main(
 @builtin(global_invocation_id) id: vec3<u32>,
 @builtin(workgroup_id) wg_id: vec3<u32>,
 @builtin(local_invocation_id) l: vec3<u32>,
 @builtin(local_invocation_index) li: u32
) {
let cw = p.pw / 8u;
let ch = p.ph / 8u;
let rw = (p.w + 7u) / 8u;
let rh = (p.h + 7u) / 8u;
let hw = cw / 4u;
let hh = ch / 4u;
let mw = (rw + 1u) / 4u;
let mh = (rh + 1u) / 4u;
atomicStore(&hist_bin[li], 0u);
workgroupBarrier();
var part = vec4<f32>(0.0);
let auto_sigma = p.sigma_bg < 0.0;
for (var y = li; y < mh; y += 64u) {
for (var x = 0u; x < mw; x++) {
let base = ((4u * y + 2u) * cw + 4u * x + 2u) * 4u;
part = part + fit[base];
if (auto_sigma) {
let dev = fit[base + 1u].x;
let bin = u32(clamp(floor(dev / 15.0), 0.0, 15.0));
atomicAdd(&hist_bin[bin], 1u);
}
}
}
mean_part[li] = part;
workgroupBarrier();
if (li == 0u) {
let count = mw * mh;
if (count == 0u) {
mean = vec4<f32>(0.0);
sigma_eff = 0.0;
} else {
var sum = vec4<f32>(0.0);
let n = min(mh, 64u);
for (var i = 0u; i < n; i++) { sum = sum + mean_part[i]; }
mean = sum / f32(count);
if (auto_sigma) {
let half_cnt = (count * 65u + 99u) / 100u;
var acc = 0u;
var med = 0u;
for (var b = 0u; b < 16u; b++) {
acc += atomicLoad(&hist_bin[b]);
if (acc >= half_cnt) { med = b; break; }
}
sigma_eff = f32(med) + 0.5;
} else {
sigma_eff = max(p.sigma_bg, 0.0);
}
}
}
workgroupBarrier();
let mu = mean;
let noise_dev = max(0.0, sigma_eff - 1.5) * 8.0;
let noise_tex = max(0.0, sigma_eff - 1.5) * 40.0;
let base_cx = 32u * wg_id.x - 14u;
for (var chunk = 0u; chunk < 8u; chunk++) {
 let r0 = chunk * 8u;
 for (var i = li; i < 480u; i += 64u) {
  let dr = i / 60u;
  let r = r0 + dr;
  let c = i % 60u;
  var sv = vec2<f32>(0.0);
  if (r < 60u) {
   let cy = 32u * wg_id.y + r - 14u;
   let cx = base_cx + c;
   if (cy < rh && cx < rw) {
    let v = fit[(cy * cw + cx) * 4u];
    let t = fit[(cy * cw + cx) * 4u + 1u];
    let e = abs(v - mu);
    sv = vec2<f32>(clamp((nc(v.w * ((e.x + e.y) + e.z)) - 18.0 - noise_dev) * 0.0625, 0.0, 1.0),
      clamp(nc(5.0 * max(t.x - noise_tex, 0.0)) / (t.y + 192.0 + noise_tex) - 1.0, 0.0, 1.0));
   }
  }
  cell_strip[i] = sv;
 }
 workgroupBarrier();
 let r = r0 + l.y;
 if (r < 60u) {
  var s = vec2<f32>(0.0);
  let row_off = l.y * 60u + 4u * l.x;
  for (var dx = 0u; dx < 32u; dx++) {
   s = s + cell_strip[row_off + dx];
  }
  rows[r * 8u + l.x] = s;
 }
 workgroupBarrier();
}
if (id.x >= hw || id.y >= hh) { return; }
var f = vec2<f32>(0.0);
for (var dy = 0u; dy < 32u; dy++) {
f = f + rows[(4u * l.y + dy) * 8u + l.x];
}
let nx = min(4 * i32(id.x) + 17, i32(rw) - 1) - max(4 * i32(id.x) - 14, 0) + 1;
let ny = min(4 * i32(id.y) + 17, i32(rh) - 1) - max(4 * i32(id.y) - 14, 0) + 1;
f = f / f32(max(max(nx, 0) * max(ny, 0), 1));
dst[id.y * hw + id.x] = vec4<f32>(f.x, f.y, 0.0, 0.0);
}
"
}

/// Radius, in hold texels, of [`close_wgsl`]: a held region's holes up to twice this wide fill in.
pub const CLOSE_R: u32 = 4;

/// Close pass (FORMAT, "Close pass"): the hold texels' `(Fa, Fr)` (binding 10, `.xy`) closed per channel, the
/// largest over the (2R+1)^2 texels around each then the smallest of those around it, over the picture's texels only
/// (`ceil(W / 32)` by `ceil(H / 32)`; outside ones are 0 to the first, 1 to the second), into `.zw`. A face whose
/// two warps fit each other inside a held body would otherwise show both pictures through the hole. Each 8x8
/// texels share the 24x24 around them; the reads (`.x`, `.y`) and writes (`.z`, `.w`) touch separate words.
/// shortcut: R is in texels, so a 4K source closes holes up to 128 px of a 1080p picture's 256: scale R with the
/// source height if 4K faces show the same doubling.
pub fn close_wgsl() -> String {
    let r = CLOSE_R;
    let t = 8 + 4 * r;
    let d = 8 + 2 * r;
    let k = 2 * r + 1;
    String::from(HEADER)
        + &format!(
            "@group(0) @binding(10) var<storage, read_write> dst: array<vec4<f32>>;
var<workgroup> raw: array<vec2<f32>, {raw}>;
var<workgroup> row_max: array<vec2<f32>, {row_max}>;
var<workgroup> dil: array<vec2<f32>, {dil}>;
var<workgroup> row_min: array<vec2<f32>, {row_min}>;
@compute @workgroup_size(8, 8, 1)
fn main(
 @builtin(workgroup_id) wg_id: vec3<u32>,
 @builtin(local_invocation_id) l: vec3<u32>,
 @builtin(local_invocation_index) li: u32
) {{
let hw = p.pw / 32u;
let tw = i32((p.w + 31u) / 32u);
let th = i32((p.h + 31u) / 32u);
let ox = i32(wg_id.x * 8u) - {r2};
let oy = i32(wg_id.y * 8u) - {r2};
for (var i = li; i < {raw}u; i += 64u) {{
 let x = ox + i32(i % {t}u);
 let y = oy + i32(i / {t}u);
 var v = vec2<f32>(0.0);
 if (x >= 0 && y >= 0 && x < tw && y < th) {{
  let at = u32(y) * hw + u32(x);
  v = vec2<f32>(dst[at].x, dst[at].y);
 }}
 raw[i] = v;
}}
workgroupBarrier();
for (var i = li; i < {row_max}u; i += 64u) {{
 let base = (i / {d}u) * {t}u + i % {d}u;
 var m = raw[base];
 for (var j = 1u; j < {k}u; j++) {{ m = max(m, raw[base + j]); }}
 row_max[i] = m;
}}
workgroupBarrier();
for (var i = li; i < {dil}u; i += 64u) {{
 let c = i % {d}u;
 let rr = i / {d}u;
 var m = row_max[i];
 for (var j = 1u; j < {k}u; j++) {{ m = max(m, row_max[i + j * {d}u]); }}
 let x = ox + {r} + i32(c);
 let y = oy + {r} + i32(rr);
 if (x < 0 || y < 0 || x >= tw || y >= th) {{ m = vec2<f32>(1.0); }}
 dil[i] = m;
}}
workgroupBarrier();
for (var i = li; i < {row_min}u; i += 64u) {{
 let base = (i / 8u) * {d}u + i % 8u;
 var m = dil[base];
 for (var j = 1u; j < {k}u; j++) {{ m = min(m, dil[base + j]); }}
 row_min[i] = m;
}}
workgroupBarrier();
var m = row_min[l.y * 8u + l.x];
for (var j = 1u; j < {k}u; j++) {{ m = min(m, row_min[(l.y + j) * 8u + l.x]); }}
let x = i32(wg_id.x * 8u + l.x);
let y = i32(wg_id.y * 8u + l.y);
if (x < tw && y < th) {{
 let at = u32(y) * hw + u32(x);
 dst[at].z = m.x;
 dst[at].w = m.y;
}}
}}
",
            raw = t * t,
            row_max = t * d,
            dil = d * d,
            row_min = d * 8,
            r2 = 2 * r,
        )
}

/// `fn name(px, py) -> vec2<f32>`: the quadratic B-spline of the plane read by `fetch(x, y)` (signed cell
/// coordinates, clamped by it), one value per `cell` pixels, rows first. The weights are multiples of
/// `2^-13` at most, exact in float32.
fn spline(name: &str, fetch: &str, cell: u32) -> String {
    let inv = 1.0 / f64::from(cell);
    format!(
        "fn {name}(px: f32, py: f32) -> vec2<f32> {{
let ux = (px + 0.5) * {inv:?} - 0.5;
let uy = (py + 0.5) * {inv:?} - 0.5;
let fx = floor(ux + 0.5);
let fy = floor(uy + 0.5);
let tx = ux - fx;
let ty = uy - fy;
let cx = i32(fx);
let cy = i32(fy);
let wx = vec3<f32>((0.5 - tx) * (0.5 - tx) * 0.5, 0.75 - tx * tx, (0.5 + tx) * (0.5 + tx) * 0.5);
let wy = vec3<f32>((0.5 - ty) * (0.5 - ty) * 0.5, 0.75 - ty * ty, (0.5 + ty) * (0.5 + ty) * 0.5);
var r: array<vec2<f32>, 3>;
for (var j = 0; j < 3; j++) {{
let y = cy + j - 1;
r[j] = (nc2({fetch}(cx - 1, y) * wx.x) + nc2({fetch}(cx, y) * wx.y)) + nc2({fetch}(cx + 1, y) * wx.z);
}}
return (nc2(r[0] * wy.x) + nc2(r[1] * wy.y)) + nc2(r[2] * wy.z);
}}
"
    )
}

/// Final pass at full size (`w` x `h`): flow and mask from the five blocks, the two warps, the blend, the static
/// guard on the colour-pass pictures (3x3 maximum clipped at the picture edge) released where the flow moves
/// (weight times `1 - s(m)`, `m` the longer of the two flow vectors at the pixel in pixels, `s` the 1..3 cubic
/// step), then the structure lock from the fit pass's cells (binding 2; FORMAT, "Final pass"), off where the
/// flow is still: the plain blend on static strokes and the 7x7 around them (the static guard's and the lock's
/// blend cross-fades the two pictures at the pair's instant `t`); then
/// picture k as it is through the bad-fit hold from the hold pass (binding 3); and the conversion back
/// to Y'CbCr coded / 255 (unclamped), one quad per pixel (`w` lane 0).
///
/// The workgroup shares the 10x10 tile of level differences its 3x3 maxima read.
fn final_impl(fused_420: bool) -> String {
    let (wg_w, sm_cap, diff_w, diff_len, border_cnt) = if fused_420 {
        (16u32, 64usize, 18u32, 180u32, 52u32)
    } else {
        (8u32, 36usize, 10u32, 100u32, 36u32)
    };
    let extra = ", ten: u32, uv: u32, t: f32";
    let dst_ty = if fused_420 { "u32" } else { "vec4<f32>" };
    let smem_420 = if fused_420 {
        "var<workgroup> out_y: array<f32, 128>;
var<workgroup> out_cb: array<f32, 128>;
var<workgroup> out_cr: array<f32, 128>;
fn pack_code(v: f32) -> u32 {
if (p.ten == 1u) { return u32(clamp(round(v * 1020.0), 0.0, 1023.0)) << 6u; }
return u32(clamp(round(v * 255.0), 0.0, 255.0));
}
"
    } else {
        ""
    };
    let tail = if fused_420 {
        "if (in_pic) {
out_y[li] = ycc.x;
out_cb[li] = ycc.y;
out_cr[li] = ycc.z;
}
workgroupBarrier();
if (!in_pic) { return; }
let base_li = l.y * 16u + l.x;
if (p.ten == 1u) {
 if ((l.x & 1u) == 0u) {
  let y0 = pack_code(out_y[base_li]);
  let y1 = pack_code(out_y[base_li + 1u]);
  dst[id.y * (p.w / 2u) + id.x / 2u] = y0 | (y1 << 16u);
  if ((l.y & 1u) == 0u) {
   var s = vec2<f32>(0.0);
   s += vec2<f32>(out_cb[base_li], out_cr[base_li]);
   s += vec2<f32>(out_cb[base_li + 1u], out_cr[base_li + 1u]);
   var n = 2.0;
   if (id.y + 1u < p.h) {
    s += vec2<f32>(out_cb[base_li + 16u], out_cr[base_li + 16u]);
    s += vec2<f32>(out_cb[base_li + 17u], out_cr[base_li + 17u]);
    n += 2.0;
   }
   s /= n;
   dst[p.uv + (id.y / 2u) * (p.w / 2u) + id.x / 2u] = pack_code(s.x) | (pack_code(s.y) << 16u);
  }
 }
} else {
 if ((l.x & 3u) == 0u) {
  let y0 = pack_code(out_y[base_li]);
  let y1 = pack_code(out_y[base_li + 1u]);
  let y2 = pack_code(out_y[base_li + 2u]);
  let y3 = pack_code(out_y[base_li + 3u]);
  dst[id.y * (p.w / 4u) + id.x / 4u] = y0 | (y1 << 8u) | (y2 << 16u) | (y3 << 24u);
  if ((l.y & 1u) == 0u) {
   var s0 = vec2<f32>(0.0);
   var s1 = vec2<f32>(0.0);
   s0 += vec2<f32>(out_cb[base_li], out_cr[base_li]);
   s0 += vec2<f32>(out_cb[base_li + 1u], out_cr[base_li + 1u]);
   s1 += vec2<f32>(out_cb[base_li + 2u], out_cr[base_li + 2u]);
   s1 += vec2<f32>(out_cb[base_li + 3u], out_cr[base_li + 3u]);
   var n = 2.0;
   if (id.y + 1u < p.h) {
    s0 += vec2<f32>(out_cb[base_li + 16u], out_cr[base_li + 16u]);
    s0 += vec2<f32>(out_cb[base_li + 17u], out_cr[base_li + 17u]);
    s1 += vec2<f32>(out_cb[base_li + 18u], out_cr[base_li + 18u]);
    s1 += vec2<f32>(out_cb[base_li + 19u], out_cr[base_li + 19u]);
    n += 2.0;
   }
   s0 /= n;
   s1 /= n;
   dst[p.uv + (id.y / 2u) * (p.w / 4u) + id.x / 4u] =
    pack_code(s0.x) | (pack_code(s0.y) << 8u) | (pack_code(s1.x) << 16u) | (pack_code(s1.y) << 24u);
  }
 }
}
}"
    } else {
        "dst[id.y * p.w + id.x] = vec4<f32>(ycc, 0.0);\n}"
    };
    let guard_px = if fused_420 {
        "let in_pic = id.x < p.w && id.y < p.h;
var ycc = vec3<f32>(0.0);
if (in_pic) {
"
    } else {
        "if (id.x >= p.w || id.y >= p.h) { return; }\n"
    };
    let close_guard = if fused_420 { "}\n" } else { "" };

    warp_planes_extra(extra, dst_ty, sm_cap)
        + "@group(0) @binding(2) var<storage, read> fit: array<vec4<f32>>;
@group(0) @binding(3) var<storage, read> hold: array<vec4<f32>>;
fn nc2(x: vec2<f32>) -> vec2<f32> { return bitcast<vec2<f32>>(bitcast<vec2<u32>>(x) ^ vec2<u32>(p.zero)); }
var<workgroup> sm_cell: array<vec2<f32>, 16>;
var<workgroup> sm_cell_box: vec3<i32>;
var<workgroup> sm_held: array<vec2<f32>, 16>;
var<workgroup> sm_held_box: vec3<i32>;
fn cell(x: i32, y: i32) -> vec2<f32> {
 let cx = clamp(x, 0, i32((p.w + 7u) / 8u) - 1);
 let cy = clamp(y, 0, i32((p.h + 7u) / 8u) - 1);
 return sm_cell[u32((cy - sm_cell_box.y) * sm_cell_box.z + (cx - sm_cell_box.x))];
}
fn held(x: i32, y: i32) -> vec2<f32> {
 let hx = clamp(x, 0, i32((p.w + 31u) / 32u) - 1);
 let hy = clamp(y, 0, i32((p.h + 31u) / 32u) - 1);
 return sm_held[u32((hy - sm_held_box.y) * sm_held_box.z + (hx - sm_held_box.x))];
}
"
        + &spline("cells", "cell", 8)
        + &spline("holds", "held", 32)
        + &format!("var<workgroup> diff_tile: array<f32, {diff_len}>;\n")
        + smem_420
        + &format!(
            "@compute @workgroup_size({wg_w}, 8, 1)
fn main(
 @builtin(global_invocation_id) id: vec3<u32>,
 @builtin(workgroup_id) wg_id: vec3<u32>,
 @builtin(local_invocation_id) l: vec3<u32>,
 @builtin(local_invocation_index) li: u32
) {{
var p0_self = vec4<f32>(0.0);
var p1_self = vec4<f32>(0.0);
var em_self = 0.0;
if (id.x < p.w && id.y < p.h) {{
 p0_self = pic0(id.x, id.y);
 p1_self = pic1(id.x, id.y);
 let e = abs(level(p0_self) - level(p1_self));
 em_self = max(e.x, max(e.y, e.z));
}}
diff_tile[(l.y + 1u) * {diff_w}u + (l.x + 1u)] = em_self;
if (li < {border_cnt}u) {{
 var tx: u32;
 var ty: u32;
 if (li < {diff_w}u) {{
  tx = li;
  ty = 0u;
 }} else if (li < {two_w}u) {{
  tx = li - {diff_w}u;
  ty = 9u;
 }} else if (li < {left_end}u) {{
  tx = 0u;
  ty = 1u + (li - {two_w}u);
 }} else {{
  tx = {last_col}u;
  ty = 1u + (li - {left_end}u);
 }}
 let gx = i32(wg_id.x * {wg_w}u + tx) - 1;
 let gy = i32(wg_id.y * 8u + ty) - 1;
 var em = 0.0;
 if (gx >= 0 && gy >= 0 && gx < i32(p.w) && gy < i32(p.h)) {{
  let e = abs(level(pic0(u32(gx), u32(gy))) - level(pic1(u32(gx), u32(gy))));
  em = max(e.x, max(e.y, e.z));
 }}
 diff_tile[ty * {diff_w}u + tx] = em;
}}
",
            two_w = 2 * diff_w,
            left_end = 2 * diff_w + 8,
            last_col = diff_w - 1,
        )
        + &preload_warp_coarse_w(wg_w)
        + &format!(
            "{{
let max_c = vec2<i32>(i32((p.w + 7u) / 8u) - 1, i32((p.h + 7u) / 8u) - 1);
let c_lo = clamp(vec2<i32>(floor((vec2<f32>(vec2<u32>(wg_id.x * {wg_w}u, wg_id.y * 8u)) + 0.5) * 0.125 - 0.5 + 0.5)) - 1, vec2<i32>(0), max_c);
let c_hi = clamp(vec2<i32>(floor((vec2<f32>(vec2<u32>(wg_id.x * {wg_w}u + {wg_w_m1}u, wg_id.y * 8u + 7u)) + 0.5) * 0.125 - 0.5 + 0.5)) + 1, vec2<i32>(0), max_c);
let cw_b = c_hi.x - c_lo.x + 1;
let cnt = u32(cw_b * (c_hi.y - c_lo.y + 1));
if (li == 0u) {{ sm_cell_box = vec3<i32>(c_lo.x, c_lo.y, cw_b); }}
if (li < cnt) {{
 let cx = c_lo.x + i32(li) % cw_b;
 let cy = c_lo.y + i32(li) / cw_b;
 sm_cell[li] = fit[u32(cy * i32(p.pw / 8u) + cx) * 4u + 1u].zw;
}}
}}
if ((p.hold & 1u) != 0u) {{
let max_h = vec2<i32>(i32((p.w + 31u) / 32u) - 1, i32((p.h + 31u) / 32u) - 1);
let h_lo = clamp(vec2<i32>(floor((vec2<f32>(vec2<u32>(wg_id.x * {wg_w}u, wg_id.y * 8u)) + 0.5) * 0.03125 - 0.5 + 0.5)) - 1, vec2<i32>(0), max_h);
let h_hi = clamp(vec2<i32>(floor((vec2<f32>(vec2<u32>(wg_id.x * {wg_w}u + {wg_w_m1}u, wg_id.y * 8u + 7u)) + 0.5) * 0.03125 - 0.5 + 0.5)) + 1, vec2<i32>(0), max_h);
let hw_b = h_hi.x - h_lo.x + 1;
let cnt = u32(hw_b * (h_hi.y - h_lo.y + 1));
if (li == 0u) {{ sm_held_box = vec3<i32>(h_lo.x, h_lo.y, hw_b); }}
if (li < cnt) {{
 let hx = h_lo.x + i32(li) % hw_b;
 let hy = h_lo.y + i32(li) / hw_b;
 sm_held[li] = hold[u32(hy * i32(p.pw / 32u) + hx)].zw;
}}
}}
workgroupBarrier();
",
            wg_w_m1 = wg_w - 1,
        )
        + guard_px
        + &warps("id.x", "id.y")
        + &format!(
            "let rife = nc4(w0 * m) + nc4(w1 * (1.0 - m));
var wg = 0.0;
let mv = sqrt(max(nc(fl.x * fl.x) + nc(fl.y * fl.y), nc(fl.z * fl.z) + nc(fl.w * fl.w)));
let u = clamp((mv - 1.0) / 2.0, 0.0, 1.0);
if (u < 1.0) {{
var d = 0.0;
for (var dy = 0u; dy < 3u; dy++) {{
let row = (l.y + dy) * {diff_w}u + l.x;
d = max(d, max(diff_tile[row], max(diff_tile[row + 1u], diff_tile[row + 2u])));
}}
let t = clamp((d - 1.0) / 2.0, 0.0, 1.0);
wg = nc((1.0 - nc(nc(t * t) * (3.0 - 2.0 * t))) * (1.0 - nc(nc(u * u) * (3.0 - 2.0 * u))));
}}
"
        )
        + "let a = p0_self;
var o = rife;
if (wg > 0.0) {
let b = p1_self;
o = nc4(rife * (1.0 - wg)) + nc4(mix4(a, b, p.t) * wg);
}
let eq = cells(px, py);
var hs = vec2<f32>(0.0);
if ((p.hold & 1u) != 0u) { hs = holds(px, py); }
let lock = nc(nc(clamp((eq.x - 1.0) * 0.5, 0.0, 1.0) * clamp(eq.y * 0.25, 0.0, 1.0))
  * clamp(8.0 * mv - 0.5, 0.0, 1.0));
if (lock > 0.0) {
let cw = p.pw / 8u;
let c1 = (id.x + 5u) / 8u;
let sh = 2u * ((id.x + 5u) % 8u);
var n = 0u;
for (var qo = (id.y + 1u) / 4u; qo <= (id.y + 7u) / 4u; qo++) {
if (qo == 0u || qo > p.ph / 4u) { continue; }
let at = (((qo - 1u) / 2u) * cw + c1) * 4u + 2u + (qo - 1u) % 2u;
var lo = vec4<f32>(0.0);
var hi = vec4<f32>(0.0);
if (c1 > 0u) { lo = fit[at - 4u]; }
if (c1 < cw) { hi = fit[at]; }
for (var k = 0u; k < 4u; k++) {
let yo = qo * 4u + k;
if (yo < id.y + 1u || yo > id.y + 7u) { continue; }
let win = ((u32(lo[k]) | (u32(hi[k]) << 16u)) >> sh) & 0x3fffu;
n += countOneBits(win & 0x1555u) + 2u * countOneBits(win & 0x2aaau);
}
}
let fr = nc(clamp((f32(n) - 6.0) / 12.0, 0.0, 1.0) * lock);
if (fr > 0.0) { o = nc4(o * (1.0 - fr)) + nc4(mix4(a, p1_self, p.t) * fr); }
}
let h = max(clamp(nc((hs.x - 0.34) * 10.0), 0.0, 1.0), clamp((hs.y - 0.32) * 8.0, 0.0, 1.0));
if (h > 0.0) { o = nc4(o * (1.0 - h)) + nc4(a * h); }
var yv: f32;
var kb2: f32;
var kr2: f32;
if (p.matrix == 0u) {
yv = (nc(0.2126 * o.x) + nc(0.7152 * o.y)) + nc(0.0722 * o.z);
kb2 = 1.8556;
kr2 = 1.5748;
} else if (p.matrix == 1u) {
yv = (nc(0.299 * o.x) + nc(0.587 * o.y)) + nc(0.114 * o.z);
kb2 = 1.772;
kr2 = 1.402;
} else if (p.matrix == 2u) {
yv = (nc(0.2627 * o.x) + nc(0.6780 * o.y)) + nc(0.0593 * o.z);
kb2 = 1.8814;
kr2 = 1.4746;
} else if (p.matrix == 3u) {
yv = (nc(0.212 * o.x) + nc(0.701 * o.y)) + nc(0.087 * o.z);
kb2 = 1.826;
kr2 = 1.576;
} else {
yv = (nc(0.30 * o.x) + nc(0.59 * o.y)) + nc(0.11 * o.z);
kb2 = 1.78;
kr2 = 1.40;
}
let out_ycc = select(
 vec3<f32>(yv, (128.0 + nc(255.0 * (o.z - yv)) / kb2) / 255.0, (128.0 + nc(255.0 * (o.x - yv)) / kr2) / 255.0),
 vec3<f32>((16.0 + nc(219.0 * yv)) / 255.0, (128.0 + nc(224.0 * (o.z - yv)) / kb2) / 255.0, (128.0 + nc(224.0 * (o.x - yv)) / kr2) / 255.0),
 p.full == 0u
);
"
        + if fused_420 { "ycc = out_ycc;\n" } else { "let ycc = out_ycc;\n" }
        + close_guard
        + tail
}

pub fn final_wgsl() -> String {
    final_impl(false)
}

pub fn final_420_wgsl() -> String {
    final_impl(true)
}

/// TMU colour pass: same as [`colour_wgsl`] plus mirrors RGB into `pic_tex` (`rgba8unorm`) for TMU sampling.
pub fn colour_tmu_wgsl() -> String {
    format!(
        "{HEADER}@group(0) @binding(11) var<storage, read> src: array<vec4<f32>>;
@group(0) @binding(10) var<storage, read_write> dst: array<vec4<f32>>;
@group(0) @binding(12) var pic_tex: texture_storage_2d<rgba8unorm, write>;
@compute @workgroup_size(8, 8, 1)
fn main(@builtin(global_invocation_id) id: vec3<u32>) {{
if (id.x >= p.pw || id.y >= p.ph) {{ return; }}
let c = src[min(id.y, p.h - 1u) * p.w + min(id.x, p.w - 1u)];
{}
dst[id.y * p.pw + id.x] = o;
textureStore(pic_tex, vec2<i32>(i32(id.x), i32(id.y)), o);
}}
",
        ycc_to_rgb_expr()
    )
}

/// Fused FrameIn + Colour pass mirroring RGB into `pic_tex` (`rgba8unorm`).
pub fn colour_yuv_tmu_wgsl() -> String {
    format!(
        "{}@group(0) @binding(0) var luma: texture_2d<f32>;
@group(0) @binding(1) var chroma: texture_2d<f32>;
@group(0) @binding(10) var<storage, read_write> dst: array<vec4<f32>>;
@group(0) @binding(12) var pic_tex: texture_storage_2d<rgba8unorm, write>;
@compute @workgroup_size(8, 8, 1)
fn main(@builtin(global_invocation_id) id: vec3<u32>) {{
if (id.x >= p.pw || id.y >= p.ph) {{ return; }}
let sx = min(id.x, p.w - 1u);
let sy = min(id.y, p.h - 1u);
let ly = textureLoad(luma, vec2<u32>(p.cx + sx, p.cy + sy), 0).x;
let lc = textureLoad(chroma, vec2<u32>(p.cx / 2u + sx / 2u, p.cy / 2u + sy / 2u), 0).xy;
let c = vec4<f32>(round(vec3<f32>(ly, lc.x, lc.y) * p.scale) / p.unit, 0.0);
{}
dst[id.y * p.pw + id.x] = o;
textureStore(pic_tex, vec2<i32>(i32(id.x), i32(id.y)), o);
}}
",
        header_with_extra(", cx: u32, cy: u32, scale: f32, unit: f32"),
        ycc_to_rgb_expr()
    )
}

/// Fused `colour_yuv + head.0` mirroring RGB into `pic_tex` (`rgba8unorm`).
pub fn colour_yuv_head0_tmu_wgsl() -> String {
    let mut s = format!(
        "{}@group(0) @binding(0) var luma: texture_2d<f32>;
@group(0) @binding(1) var chroma: texture_2d<f32>;
@group(0) @binding(2) var<storage, read> wts: array<vec4<f32>>;
@group(0) @binding(3) var<storage, read_write> pdst: array<u32>;
@group(0) @binding(10) var<storage, read_write> dst: array<vec4<f32>>;
@group(0) @binding(12) var pic_tex: texture_storage_2d<rgba8unorm, write>;
var<workgroup> sm_wt: array<vec4<f32>, 108>;
var<workgroup> sm_b: array<vec4<f32>, 4>;
var<workgroup> sm_rgb: array<vec4<f32>, 561>;
@compute @workgroup_size(16, 8, 1)
fn main(
 @builtin(global_invocation_id) id: vec3<u32>,
 @builtin(workgroup_id) wg_id: vec3<u32>,
 @builtin(local_invocation_id) l: vec3<u32>,
 @builtin(local_invocation_index) li: u32,
) {{
 if (li < 108u) {{ sm_wt[li] = wts[p.w_off / 4u + li]; }}
 if (li < 4u) {{ sm_b[li] = wts[p.b_off / 4u + li]; }}
 let tile_x0 = i32(wg_id.x * 32u) - 1;
 let tile_y0 = i32(wg_id.y * 16u) - 1;
 for (var i = li; i < 561u; i += 128u) {{
  let tx = i % 33u;
  let ty = i / 33u;
  let gx = tile_x0 + i32(tx);
  let gy = tile_y0 + i32(ty);
  var sm_v = vec4<f32>(0.0);
  if (gx >= 0 && gx < i32(p.pw) && gy >= 0 && gy < i32(p.ph)) {{
   let sx = min(u32(gx), p.w - 1u);
   let sy = min(u32(gy), p.h - 1u);
   let ly = textureLoad(luma, vec2<u32>(p.cx + sx, p.cy + sy), 0).x;
   let lc = textureLoad(chroma, vec2<u32>(p.cx / 2u + sx / 2u, p.cy / 2u + sy / 2u), 0).xy;
   let c = vec4<f32>(round(vec3<f32>(ly, lc.x, lc.y) * p.scale) / p.unit, 0.0);
   {}
   sm_v = o;
   if (tx >= 1u && tx <= 32u && ty >= 1u && ty <= 16u) {{
    dst[u32(gy) * p.pw + u32(gx)] = o;
    textureStore(pic_tex, vec2<i32>(gx, gy), o);
   }}
  }}
  sm_rgb[i] = sm_v;
 }}
 workgroupBarrier();
 let ow = p.pw / 2u;
 let oh = p.ph / 2u;
 if (id.x >= ow || id.y >= oh) {{ return; }}
 let bx = l.x * 2u;
 let by = l.y * 2u;
 var a0 = vec4<f32>(0.0);
 var a1 = vec4<f32>(0.0);
 var a2 = vec4<f32>(0.0);
 var a3 = vec4<f32>(0.0);
",
        header_with_extra(
            ", cx: u32, cy: u32, scale: f32, unit: f32, w_off: u32, b_off: u32, out_scale: f32, slope: u32"
        ),
        ycc_to_rgb_expr()
    );
    for (ci, lane) in ["x", "y", "z"].iter().enumerate() {
        for row in 0..3usize {
            for col in 0..3usize {
                let wi = ((row * 3 + col) * 3 + ci) * 4;
                s += &format!(
                    "{{\nlet v = vec4<f32>(sm_rgb[(by + {row}u) * 33u + (bx + {col}u)].{lane});
a0 = fma(v, sm_wt[{wi}u], a0);
a1 = fma(v, sm_wt[{}u], a1);
a2 = fma(v, sm_wt[{}u], a2);
a3 = fma(v, sm_wt[{}u], a3);
}}\n",
                    wi + 1,
                    wi + 2,
                    wi + 3,
                );
            }
        }
    }
    s += "let o = (id.y * ow + id.x) * 4u;\nlet slope = bitcast<f32>(p.slope);\n";
    for j in 0..4u32 {
        s += &format!(
            "{{
var y = a{j} + sm_b[{j}u];
y = select(y * slope, y, y > vec4<f32>());
pdst[o + {j}u] = pack4xI8(vec4<i32>(clamp(round(y / p.out_scale), vec4<f32>(-127.0), vec4<f32>(127.0))));
}}\n"
        );
    }
    s + "}\n"
}

/// Generalized colour pass supporting semiplanar/3-plane 4:2:0, 4:2:2, 4:4:0, 4:4:4, GBR,
/// 8/10/12-bit low- or high-aligned codes, SDR/PQ/HLG neural tone-map, and `internal_scale == 2`
/// 2x2 box averaging. When `tmu` is true, also stores the result into `pic_tex` (`rgba8unorm`).
pub fn colour_general_wgsl(tmu: bool) -> String {
    let tex_decl = if tmu {
        "@group(0) @binding(12) var pic_tex: texture_storage_2d<rgba8unorm, write>;\n"
    } else {
        ""
    };
    let tex_store = if tmu {
        "textureStore(pic_tex, vec2<i32>(i32(id.x), i32(id.y)), out_rgb);\n"
    } else {
        ""
    };
    let header = header_with_extra(
        ", cx: u32, cy: u32, scale: f32, unit: f32, layout_flags: u32, src_w: u32, src_h: u32, pad0: u32",
    );
    format!(
        "{header}@group(0) @binding(0) var plane0: texture_2d<f32>;
@group(0) @binding(1) var plane1: texture_2d<f32>;
@group(0) @binding(2) var plane2: texture_2d<f32>;
@group(0) @binding(10) var<storage, read_write> dst: array<vec4<f32>>;
{tex_decl}fn pq_eotf(e: f32) -> f32 {{
 let ep = pow(clamp(e, 0.0, 1.0), 1.0 / 78.84375);
 let num = max(ep - 0.8359375, 0.0);
 let den = max(18.8515625 - 18.6875 * ep, 1e-6);
 return pow(num / den, 1.0 / 0.1593017578125) * 10000.0;
}}
fn hlg_eotf_norm(e: f32) -> f32 {{
 let v = clamp(e, 0.0, 1.0);
 if (v <= 0.5) {{ return (v * v) / 3.0; }}
 return (exp((v - 0.55991073) / 0.17883277) + 0.28466892) / 12.0;
}}
fn tonemap_neural(rgb: vec3<f32>, transfer: u32) -> vec3<f32> {{
 if (transfer == 1u) {{
  let n = vec3<f32>(pq_eotf(rgb.x), pq_eotf(rgb.y), pq_eotf(rgb.z)) / 203.0;
  let m = n / (vec3<f32>(1.0) + n) * 1.2;
  return pow(clamp(m, vec3<f32>(0.0), vec3<f32>(1.0)), vec3<f32>(1.0 / 2.2));
 }} else if (transfer == 2u) {{
  let l = vec3<f32>(hlg_eotf_norm(rgb.x), hlg_eotf_norm(rgb.y), hlg_eotf_norm(rgb.z));
  return pow(clamp(l * 1.2, vec3<f32>(0.0), vec3<f32>(1.0)), vec3<f32>(1.0 / 2.2));
 }}
 return clamp(rgb, vec3<f32>(0.0), vec3<f32>(1.0));
}}
fn load_rgb_src(sx: u32, sy: u32, chroma_kind: u32, transfer: u32) -> vec3<f32> {{
 let fx = p.cx + sx;
 let fy = p.cy + sy;
 if (chroma_kind == 7u) {{
  let g = round(textureLoad(plane0, vec2<u32>(fx, fy), 0).x * p.scale) / p.unit;
  let b = round(textureLoad(plane1, vec2<u32>(fx, fy), 0).x * p.scale) / p.unit;
  let r = round(textureLoad(plane2, vec2<u32>(fx, fy), 0).x * p.scale) / p.unit;
  return tonemap_neural(vec3<f32>(r, g, b), transfer);
 }}
 let ly = textureLoad(plane0, vec2<u32>(fx, fy), 0).x;
 var cx_i = fx;
 var cy_i = fy;
 if (chroma_kind == 0u || chroma_kind == 1u) {{
  cx_i = p.cx / 2u + sx / 2u;
  cy_i = p.cy / 2u + sy / 2u;
 }} else if (chroma_kind == 2u || chroma_kind == 5u) {{
  cx_i = p.cx / 2u + sx / 2u;
 }} else if (chroma_kind == 3u) {{
  cy_i = p.cy / 2u + sy / 2u;
 }}
 var cb_raw: f32;
 var cr_raw: f32;
 if (chroma_kind == 0u || chroma_kind == 5u || chroma_kind == 6u) {{
  let lc = textureLoad(plane1, vec2<u32>(cx_i, cy_i), 0).xy;
  cb_raw = lc.x;
  cr_raw = lc.y;
 }} else {{
  cb_raw = textureLoad(plane1, vec2<u32>(cx_i, cy_i), 0).x;
  cr_raw = textureLoad(plane2, vec2<u32>(cx_i, cy_i), 0).x;
 }}
 let c = vec4<f32>(round(vec3<f32>(ly, cb_raw, cr_raw) * p.scale) / p.unit, 0.0);
 {}
 return tonemap_neural(o.xyz, transfer);
}}
@compute @workgroup_size(8, 8, 1)
fn main(@builtin(global_invocation_id) id: vec3<u32>) {{
 if (id.x >= p.pw || id.y >= p.ph) {{ return; }}
 let chroma_kind = p.layout_flags & 7u;
 let transfer = (p.layout_flags >> 4u) & 3u;
 let iscale = (p.layout_flags >> 7u) & 3u;
 var rgb = vec3<f32>(0.0);
 if (iscale == 2u) {{
  let bx = min(id.x, p.w - 1u) * 2u;
  let by = min(id.y, p.h - 1u) * 2u;
  let mx = p.src_w - 1u;
  let my = p.src_h - 1u;
  rgb = (load_rgb_src(min(bx, mx), min(by, my), chroma_kind, transfer)
       + load_rgb_src(min(bx + 1u, mx), min(by, my), chroma_kind, transfer)
       + load_rgb_src(min(bx, mx), min(by + 1u, my), chroma_kind, transfer)
       + load_rgb_src(min(bx + 1u, mx), min(by + 1u, my), chroma_kind, transfer)) * 0.25;
 }} else {{
  let sx = min(id.x, p.w - 1u);
  let sy = min(id.y, p.h - 1u);
  rgb = load_rgb_src(sx, sy, chroma_kind, transfer);
 }}
 let out_rgb = vec4<f32>(clamp(rgb, vec3<f32>(0.0), vec3<f32>(1.0)), 0.0);
 dst[id.y * p.pw + id.x] = out_rgb;
 {tex_store}}}
",
        ycc_to_rgb_expr()
    )
}

/// Repacks `head` output buffer (`k2` layout, 4 quads per `(pw/2+1)x(ph/2+1)` texel) into an
/// `rgba16float` image of size `pw x ph` for hardware bilinear TMU sampling in `input1..4_tmu`.
pub fn feat_to_tex_wgsl() -> String {
    format!(
        "{HEADER}@group(0) @binding(2) var<storage, read> feat_buf: array<vec4<f32>>;
@group(0) @binding(12) var feat_tex: texture_storage_2d<rgba16float, write>;
@compute @workgroup_size(8, 8, 1)
fn main(@builtin(global_invocation_id) id: vec3<u32>) {{
 if (id.x >= p.pw || id.y >= p.ph) {{ return; }}
 let x = id.x;
 let y = id.y;
 let idx = (((y >> 1u) + (y & 1u)) * (p.pw / 2u + 1u) + (x >> 1u) + (x & 1u)) * 4u + 2u * (y & 1u) + (x & 1u);
 textureStore(feat_tex, vec2<i32>(i32(x), i32(y)), feat_buf[idx]);
}}
"
    )
}

/// TMU variant of [`input_wgsl_mode`]: reads `pic0/1` and `feat0/1` from `rgba16float` textures
/// via hardware bilinear sampling (`textureSampleLevel` for `i >= 1`, exact `textureLoad` for `i == 0`).
#[allow(clippy::needless_range_loop)]
pub fn input_tmu_wgsl_mode(i: usize, pad32: bool) -> String {
    assert!(!(i == 0 && pad32));
    let s = SCALES[i];
    let use_v4 = i == 0 || pad32;
    let dst_ty = if use_v4 { "vec4<u32>" } else { "u32" };
    let kinds = kinds(i);
    let quads = kinds.len().div_ceil(4);
    let mut out = header_fast_with_extra(", ten: u32, uv: u32, t: f32");
    out += "@group(0) @binding(0) var pic0_tex: texture_2d<f32>;
@group(0) @binding(1) var pic1_tex: texture_2d<f32>;
@group(0) @binding(2) var feat0_tex: texture_2d<f32>;
@group(0) @binding(3) var feat1_tex: texture_2d<f32>;
";
    for j in 0..i {
        out += &format!(
            "@group(0) @binding({}) var<storage, read> tmp{j}: array<vec4<f32>>;\n",
            4 + j
        );
    }
    out += &format!(
        "@group(0) @binding(9) var<storage, read> prm: array<vec4<f32>>;
@group(0) @binding(10) var<storage, read_write> dst: array<{dst_ty}>;
@group(0) @binding(12) var tmu_samp: sampler;
"
    );
    for j in 0..i {
        let max_ew = (8 * s).div_ceil(SCALES[j]) + 2;
        out += &block_planes_cap(j, j + 1 == i, true, (max_ew * max_ew) as usize);
    }
    out += &format!(
        "var<workgroup> sm_mul: array<vec4<f32>, {quads}>;
fn uv_of(px: f32, py: f32) -> vec2<f32> {{
 let cx = clamp(px, 0.0, f32(p.pw - 1u));
 let cy = clamp(py, 0.0, f32(p.ph - 1u));
 return vec2<f32>((cx + 0.5) / f32(p.pw), (cy + 0.5) / f32(p.ph));
}}
fn pk(v: vec4<f32>, q: u32) -> u32 {{
 let c = vec4<i32>(clamp(round(v * sm_mul[q]), vec4<f32>(-127.0), vec4<f32>(127.0)));
 return pack4xI8(c);
}}
@compute @workgroup_size(8, 8, 1)
fn main(
 @builtin(global_invocation_id) id: vec3<u32>,
 @builtin(workgroup_id) wg_id: vec3<u32>,
 @builtin(local_invocation_index) li: u32,
) {{
if (li < {quads}u) {{ sm_mul[li] = prm[2u * li] / prm[2u * li + 1u]; }}
"
    );
    let base = if s == 1 { 0 } else { s / 2 - 1 };
    if i == 0 {
        out += "workgroupBarrier();\n";
    } else {
        let off_hi = if s == 1 { 0 } else { 1 };
        let px_lo = format!("(wg_id.x * 8u * {s}u + {base}u)");
        let py_lo = format!("(wg_id.y * 8u * {s}u + {base}u)");
        let px_hi = format!("((wg_id.x * 8u + 7u) * {s}u + {base}u + {off_hi}u)");
        let py_hi = format!("((wg_id.y * 8u + 7u) * {s}u + {base}u + {off_hi}u)");
        for j in 0..i {
            out += &preload_block(j, j + 1 == i, &px_lo, &px_hi, &py_lo, &py_hi);
        }
        out += "workgroupBarrier();\n";
    }
    out += &format!(
        "let gw = p.pw / {s}u;
let gh = p.ph / {s}u;
if (id.x >= gw || id.y >= gh) {{ return; }}
"
    );
    if i == 0 {
        out += "let uv = uv_of(f32(id.x * 16u + 7u) + 0.5, f32(id.y * 16u + 7u) + 0.5);
let img0 = textureSampleLevel(pic0_tex, tmu_samp, uv, 0.0);
let img1 = textureSampleLevel(pic1_tex, tmu_samp, uv, 0.0);
let wf0 = textureSampleLevel(feat0_tex, tmu_samp, uv, 0.0);
let wf1 = textureSampleLevel(feat1_tex, tmu_samp, uv, 0.0);
";
    } else if s > 1 {
        out += "var mask = 0.0;
var fa = vec4<f32>(0.0);
var fb = vec4<f32>(0.0);
var flow = vec4<f32>(0.0);
";
        for (n, (oy, ox)) in [(0u32, 0u32), (0, 1), (1, 0), (1, 1)].into_iter().enumerate() {
            out += &format!(
                "let px{n} = f32(id.x * {s}u + {}u);
let py{n} = f32(id.y * {s}u + {}u);
var fl{n} = vec4<f32>(0.0);
",
                base + ox,
                base + oy
            );
            for j in 0..i - 1 {
                out += &format!(
                    "fl{n} = fl{n} + upflow{j}(px{n}, py{n}) * {}.0;\n",
                    SCALES[j]
                );
            }
            out += &format!(
                "let fm{n} = upflow_m{}(px{n}, py{n});
fl{n} = fl{n} + fm{n}.flow * {}.0;
let uv0_{n} = uv_of(px{n} + fl{n}.x, py{n} + fl{n}.y);
let uv1_{n} = uv_of(px{n} + fl{n}.z, py{n} + fl{n}.w);
mask = mask + 0.25 * fm{n}.m;
fa = fa + 0.25 * fm{n}.fa;
fb = fb + 0.25 * fm{n}.fb;
flow = flow + 0.25 * (fl{n} / {s}.0);
",
                i - 1,
                SCALES[i - 1]
            );
        }
        out += "let img0 = 0.25 * (
 textureSampleLevel(pic0_tex, tmu_samp, uv0_0, 0.0) +
 textureSampleLevel(pic0_tex, tmu_samp, uv0_1, 0.0) +
 textureSampleLevel(pic0_tex, tmu_samp, uv0_2, 0.0) +
 textureSampleLevel(pic0_tex, tmu_samp, uv0_3, 0.0));
let img1 = 0.25 * (
 textureSampleLevel(pic1_tex, tmu_samp, uv1_0, 0.0) +
 textureSampleLevel(pic1_tex, tmu_samp, uv1_1, 0.0) +
 textureSampleLevel(pic1_tex, tmu_samp, uv1_2, 0.0) +
 textureSampleLevel(pic1_tex, tmu_samp, uv1_3, 0.0));
let wf0 = 0.25 * (
 textureSampleLevel(feat0_tex, tmu_samp, uv0_0, 0.0) +
 textureSampleLevel(feat0_tex, tmu_samp, uv0_1, 0.0) +
 textureSampleLevel(feat0_tex, tmu_samp, uv0_2, 0.0) +
 textureSampleLevel(feat0_tex, tmu_samp, uv0_3, 0.0));
let wf1 = 0.25 * (
 textureSampleLevel(feat1_tex, tmu_samp, uv1_0, 0.0) +
 textureSampleLevel(feat1_tex, tmu_samp, uv1_1, 0.0) +
 textureSampleLevel(feat1_tex, tmu_samp, uv1_2, 0.0) +
 textureSampleLevel(feat1_tex, tmu_samp, uv1_3, 0.0));
";
    } else {
        out += "let px = f32(id.x);\nlet py = f32(id.y);\nvar fl = vec4<f32>(0.0);\n";
        for j in 0..i - 1 {
            out += &format!("fl = fl + upflow{j}(px, py) * {}.0;\n", SCALES[j]);
        }
        out += &format!(
            "let fm = upflow_m{}(px, py);
fl = fl + fm.flow * {}.0;
let uv0 = uv_of(px + fl.x, py + fl.y);
let uv1 = uv_of(px + fl.z, py + fl.w);
let img0 = textureSampleLevel(pic0_tex, tmu_samp, uv0, 0.0);
let img1 = textureSampleLevel(pic1_tex, tmu_samp, uv1, 0.0);
let wf0 = textureSampleLevel(feat0_tex, tmu_samp, uv0, 0.0);
let wf1 = textureSampleLevel(feat1_tex, tmu_samp, uv1, 0.0);
let mask = fm.m;
let fa = fm.fa;
let fb = fm.fb;
let flow = fl;
",
            i - 1,
            SCALES[i - 1]
        );
    }
    let mut seen = std::collections::HashMap::new();
    let values: Vec<String> = kinds
        .iter()
        .map(|&k| {
            let j: usize = *seen.entry(k).and_modify(|j| *j += 1).or_insert(0);
            let c = ["x", "y", "z", "w"];
            match k {
                "img0" | "img1" | "wf0" | "wf1" | "flow" => format!("{k}.{}", c[j]),
                "f0" => format!("wf0.{}", c[j]),
                "f1" => format!("wf1.{}", c[j]),
                "mask" => "mask".into(),
                "feat" if j < 4 => format!("fa.{}", c[j]),
                "feat" => format!("fb.{}", c[j - 4]),
                "timestep" => "p.t".into(),
                "zero" => "0.0".into(),
                _ => unreachable!("unknown kind {k}"),
            }
        })
        .collect();
    if i == 0 {
        let words: Vec<String> = (0..4)
            .map(|q| {
                format!(
                    "pk(vec4<f32>({}), {q}u)",
                    values[4 * q..4 * q + 4].join(", ")
                )
            })
            .collect();
        out += &format!("dst[id.y * gw + id.x] = vec4<u32>({});\n", words.join(", "));
    } else if pad32 {
        out += "let o = (id.y * gw + id.x) * 2u;\n";
        let words: Vec<String> = (0..quads)
            .map(|q| {
                format!(
                    "pk(vec4<f32>({}), {q}u)",
                    values[4 * q..4 * q + 4].join(", ")
                )
            })
            .collect();
        out += &format!(
            "dst[o] = vec4<u32>({}, {}, {}, {});\n",
            words[0], words[1], words[2], words[3]
        );
        out += &format!(
            "dst[o + 1u] = vec4<u32>({}, {}, {}, 0u);\n",
            words[4], words[5], words[6]
        );
    } else {
        out += &format!("let o = (id.y * gw + id.x) * {quads}u;\n");
        for q in 0..quads {
            out += &format!(
                "dst[o + {q}u] = pk(vec4<f32>({}), {q}u);\n",
                values[4 * q..4 * q + 4].join(", ")
            );
        }
    }
    out + "}\n"
}

/// Maximum cell count emitted by [`extract_s8_flow_wgsl`] (keeps 1080p at `40x23 = 29 KB`,
/// fitting L1d cache and cutting PCIe readback 35× versus the full `240x136` grid).
pub const COARSE_FLOW_MAX_CELLS: u32 = 1100;

/// Deterministic stride on the `s = 8` grid (`(pw/8) x (ph/8)`) matching [`extract_s8_flow_wgsl`].
pub fn coarse_flow_step(pw: u32, ph: u32) -> u32 {
    let full_gw = pw / 8;
    let full_gh = ph / 8;
    let mut s = 1u32;
    while full_gw.div_ceil(s) * full_gh.div_ceil(s) > COARSE_FLOW_MAX_CELLS {
        s += 1;
    }
    s
}

/// Extracts combined `s=8` neural flow (`upflow0 * 16 + flow1 * 8`) plus per-cell texture energy,
/// frame-difference MAD, and bilinear warped-difference residual (for `sigma_bg`) for Wave 2's
/// 4-DOF/6-DOF pan detector, compacted by [`coarse_flow_step`] to at most
/// [`COARSE_FLOW_MAX_CELLS`] cells.
/// Output: 2 `vec4<f32>` per compacted cell: `[0]` = full-px flow `(fx0,fy0,fx1,fy1)`,
/// `[1]` = `(tex_energy, diff_mad, valid, warped_diff)`.
pub fn extract_s8_flow_wgsl() -> String {
    let mut out = String::from(HEADER);
    out += "@group(0) @binding(0) var<storage, read> pic0s: array<vec4<f32>>;
@group(0) @binding(1) var<storage, read> pic1s: array<vec4<f32>>;
@group(0) @binding(4) var<storage, read> tmp0: array<vec4<f32>>;
@group(0) @binding(5) var<storage, read> tmp1: array<vec4<f32>>;
@group(0) @binding(10) var<storage, read_write> dst: array<vec4<f32>>;
fn pic0(x: u32, y: u32) -> vec4<f32> { return pic0s[y * p.pw + x]; }
fn pic1(x: u32, y: u32) -> vec4<f32> { return pic1s[y * p.pw + x]; }
";
    out += &bil4("bil_pic0", "pic0", "px", "py", "p.w", "p.h");
    out += &bil4("bil_pic1", "pic1", "px", "py", "p.w", "p.h");
    out += &block_planes(0, false, false);
    out += &block_planes(1, false, false);
    out += "@compute @workgroup_size(8, 8, 1)
fn main(@builtin(global_invocation_id) id: vec3<u32>) {
 let full_gw = p.pw / 8u;
 let full_gh = p.ph / 8u;
 var step = 1u;
 loop {
  let cw = (full_gw + step - 1u) / step;
  let ch = (full_gh + step - 1u) / step;
  if (cw * ch <= 1100u) { break; }
  step += 1u;
 }
 let gw = (full_gw + step - 1u) / step;
 let gh = (full_gh + step - 1u) / step;
 if (id.x >= gw || id.y >= gh) { return; }
 let gx = id.x * step;
 let gy = id.y * step;
 let px = f32(gx * 8u) + 3.5;
 let py = f32(gy * 8u) + 3.5;
 let fl = upflow0(px, py) * 16.0 + flow1(gx, gy) * 8.0;
 let valid = select(0.0, 1.0, gx * 8u < p.w && gy * 8u < p.h);
 var tex = 0.0;
 var mad = 0.0;
 var wdiff = 0.0;
 if (valid > 0.0) {
  var cnt = 0.0;
  for (var dy = 0u; dy < 8u; dy += 2u) {
   for (var dx = 0u; dx < 8u; dx += 2u) {
    let x = min(gx * 8u + dx, p.w - 1u);
    let y = min(gy * 8u + dy, p.h - 1u);
    let x1 = min(x + 2u, p.w - 1u);
    let y1 = min(y + 2u, p.h - 1u);
    let a = pic0s[y * p.pw + x];
    let b = pic1s[y * p.pw + x];
    let ax = pic0s[y * p.pw + x1];
    let ay = pic0s[y1 * p.pw + x];
    let la = 0.299 * a.x + 0.587 * a.y + 0.114 * a.z;
    let lax = 0.299 * ax.x + 0.587 * ax.y + 0.114 * ax.z;
    let lay = 0.299 * ay.x + 0.587 * ay.y + 0.114 * ay.z;
    tex += abs(lax - la) + abs(lay - la);
    let d = abs(a - b);
    mad += (d.x + d.y + d.z) * (255.0 / 3.0);
    cnt += 1.0;
   }
  }
  tex /= max(cnt, 1.0);
  mad /= max(cnt, 1.0);
  for (var wy = 2u; wy <= 6u; wy += 4u) {
   for (var wx = 2u; wx <= 6u; wx += 4u) {
    let sx = min(f32(gx * 8u + wx), f32(p.w - 1u));
    let sy = min(f32(gy * 8u + wy), f32(p.h - 1u));
    let aw = bil_pic0(sx + fl.x, sy + fl.y);
    let bw = bil_pic1(sx + fl.z, sy + fl.w);
    let dw = abs(aw - bw);
    wdiff += (dw.x + dw.y + dw.z) * (255.0 / 3.0);
   }
  }
  wdiff *= 0.25;
 }
 let o = (id.y * gw + id.x) * 2u;
 dst[o] = fl;
 dst[o + 1u] = vec4<f32>(tex * 255.0, mad, valid, wdiff);
}
";
    out
}

/// Post-restoration linear `SavedCanvas` synthesis using RIFE's 5-block pyramid, Catmull-Rom 5-tap,
/// pan-aware `bad_fit` (`H_cam` glide + `sigma_bg`), perceptual guards (`wg`, `fr`, `h_pan`),
/// and Wave-0 winning `var_b` C1 continuous variance-preserving grain residual (gated by `flags & 4u`).
/// All threads stay alive across every `workgroupBarrier()` (letterbox pixels return only at the end).
pub fn final_canvas_wgsl(fp16: bool) -> String {
    let dst_fmt = if fp16 { "rgba16float" } else { "rgba32float" };
    let mut out = String::from(
        "struct P {
 iw: u32, ih: u32, pw: u32, ph: u32,
 cw: u32, ch: u32, ox: u32, oy: u32,
 ow: u32, oh: u32, flags: u32, t: f32,
 sigma_bg: f32, black_nits: f32, h0: f32, h1: f32,
 h2: f32, h3: f32, h4: f32, h5: f32,
 peak_nits: f32,
}
var<immediate> p: P;
fn nc(x: f32) -> f32 { return x; }
fn nc2(x: vec2<f32>) -> vec2<f32> { return x; }
fn nc4(x: vec4<f32>) -> vec4<f32> { return x; }
fn mix1(a: f32, b: f32, t: f32) -> f32 { return a * (1.0 - t) + b * t; }
fn mix4(a: vec4<f32>, b: vec4<f32>, t: f32) -> vec4<f32> { return a * (1.0 - t) + b * t; }
@group(0) @binding(0) var canvas0: texture_2d<f32>;
@group(0) @binding(1) var canvas1: texture_2d<f32>;
@group(0) @binding(2) var<storage, read> fit: array<vec4<f32>>;
@group(0) @binding(3) var<storage, read> hold: array<vec4<f32>>;
@group(0) @binding(4) var<storage, read> tmp0: array<vec4<f32>>;
@group(0) @binding(5) var<storage, read> tmp1: array<vec4<f32>>;
@group(0) @binding(6) var<storage, read> tmp2: array<vec4<f32>>;
@group(0) @binding(7) var<storage, read> tmp3: array<vec4<f32>>;
@group(0) @binding(8) var<storage, read> tmp4: array<vec4<f32>>;
@group(0) @binding(9) var<storage, read> pic0s: array<vec4<f32>>;
@group(0) @binding(10) var<storage, read> pic1s: array<vec4<f32>>;
@group(0) @binding(11) var target_rgb: texture_storage_2d<",
    );
    out += dst_fmt;
    out += ", write>;\n@group(0) @binding(12) var samp: sampler;\n";
    out += "fn pic0(x: u32, y: u32) -> vec4<f32> { return pic0s[y * p.pw + x]; }\n";
    out += "fn pic1(x: u32, y: u32) -> vec4<f32> { return pic1s[y * p.pw + x]; }\n";
    out += &bil4("bil_pic0", "pic0", "px", "py", "p.pw", "p.ph");
    out += &bil4("bil_pic1", "pic1", "px", "py", "p.pw", "p.ph");
    for j in 0..5 {
        out += &block_planes_cap(j, false, false, 36)
            .replace("p.pw", "p.pw")
            .replace("p.hold", "p.flags");
    }
    out += "fn mask4(x: u32, y: u32) -> f32 { let q = at4(x, y); return tmp4[q.x + 4u][q.y]; }\n";
    out += &bil4("upmask4_b", "mask4_v", "px", "py", "p.pw", "p.ph").replace(
        "fn upmask4_b",
        "fn mask4_v(x: u32, y: u32) -> vec4<f32> { return vec4<f32>(mask4(x, y), 0.0, 0.0, 0.0); }\nfn upmask4_b",
    );
    out += "fn level(v: vec4<f32>) -> vec4<f32> { return round(clamp(v, vec4<f32>(0.0), vec4<f32>(1.0)) * 255.0); }
fn cell(x: i32, y: i32) -> vec2<f32> {
 let cx = u32(clamp(x, 0, i32((p.iw + 7u) / 8u) - 1));
 let cy = u32(clamp(y, 0, i32((p.ih + 7u) / 8u) - 1));
 return fit[(cy * (p.pw / 8u) + cx) * 4u + 1u].zw;
}
fn held(x: i32, y: i32) -> vec2<f32> {
 let hx = u32(clamp(x, 0, i32((p.iw + 31u) / 32u) - 1));
 let hy = u32(clamp(y, 0, i32((p.ih + 31u) / 32u) - 1));
 return hold[hy * (p.pw / 32u) + hx].zw;
}
";
    out += &spline("cells", "cell", 8);
    out += &spline("holds", "held", 32);
    out += "fn canvas_uv(pos_out: vec2<f32>) -> vec2<f32> {
 let lo = vec2<f32>(f32(p.ox) + 0.5, f32(p.oy) + 0.5);
 let hi = vec2<f32>(f32(p.ox + p.ow) - 0.5, f32(p.oy + p.oh) - 0.5);
 let c = clamp(vec2<f32>(f32(p.ox), f32(p.oy)) + pos_out, lo, hi);
 return c / vec2<f32>(f32(p.cw), f32(p.ch));
}
fn catmull_rom_5tap(tex: texture_2d<f32>, pos_out: vec2<f32>) -> vec4<f32> {
 let csz = vec2<f32>(f32(p.cw), f32(p.ch));
 let lo = vec2<f32>(f32(p.ox) + 0.5, f32(p.oy) + 0.5);
 let hi = vec2<f32>(f32(p.ox + p.ow) - 0.5, f32(p.oy + p.oh) - 0.5);
 let sp = clamp(vec2<f32>(f32(p.ox), f32(p.oy)) + pos_out, lo, hi);
 let tp1 = floor(sp - 0.5) + 0.5;
 let f = sp - tp1;
 let w0 = f * (-0.5 + f * (1.0 - 0.5 * f));
 let w1 = 1.0 + f * f * (-2.5 + 1.5 * f);
 let w2 = f * (0.5 + f * (2.0 - 1.5 * f));
 let w3 = f * f * (-0.5 + 0.5 * f);
 let w12 = w1 + w2;
 let off12 = w2 / max(w12, vec2<f32>(1e-6));
 let p0 = clamp(tp1 - 1.0, lo, hi) / csz;
 let p3 = clamp(tp1 + 2.0, lo, hi) / csz;
 let p12 = clamp(tp1 + off12, lo, hi) / csz;
 let wa = w12.x * w0.y;
 let wb = w0.x * w12.y;
 let wc = w12.x * w12.y;
 let wd = w3.x * w12.y;
 let we = w12.x * w3.y;
 let wsum = wa + wb + wc + wd + we;
 let s0 = textureSampleLevel(tex, samp, vec2<f32>(p12.x, p0.y), 0.0);
 let s1 = textureSampleLevel(tex, samp, vec2<f32>(p0.x, p12.y), 0.0);
 let s2 = textureSampleLevel(tex, samp, vec2<f32>(p12.x, p12.y), 0.0);
 let s3 = textureSampleLevel(tex, samp, vec2<f32>(p3.x, p12.y), 0.0);
 let s4 = textureSampleLevel(tex, samp, vec2<f32>(p12.x, p3.y), 0.0);
 let lo5 = min(min(s0, s1), min(s2, min(s3, s4)));
 let hi5 = max(max(s0, s1), max(s2, max(s3, s4)));
 let v = (s0 * wa + s1 * wb + s2 * wc + s3 * wd + s4 * we) / max(wsum, 1e-6);
 return max(clamp(v, lo5, hi5), vec4<f32>(0.0));
}
fn sample_flow_at(sx: f32, sy: f32) -> vec4<f32> {
 let px = clamp(sx, 0.0, f32(p.iw - 1u));
 let py = clamp(sy, 0.0, f32(p.ih - 1u));
 return upflow0(px, py) * 16.0
      + upflow1(px, py) * 8.0
      + upflow2(px, py) * 4.0
      + upflow3(px, py) * 2.0
      + upflow4(px, py);
}
var<workgroup> sm_base: array<vec3<f32>, 100>;
@compute @workgroup_size(8, 8, 1)
fn main(
 @builtin(global_invocation_id) id: vec3<u32>,
 @builtin(workgroup_id) wg_id: vec3<u32>,
 @builtin(local_invocation_id) l: vec3<u32>,
 @builtin(local_invocation_index) li: u32
) {
 let in_canvas = id.x < p.cw && id.y < p.ch;
 let in_out = in_canvas && id.x >= p.ox && id.y >= p.oy && id.x < p.ox + p.ow && id.y < p.oy + p.oh;
 let has_b = (p.flags & 8u) != 0u;
 let do_grain = (p.flags & 4u) != 0u;
 let to_src = vec2<f32>(f32(p.iw) / f32(p.ow), f32(p.ih) / f32(p.oh));
 let to_out = vec2<f32>(f32(p.ow) / f32(p.iw), f32(p.oh) / f32(p.ih));
 var w0_c = vec3<f32>(0.0);
 var w1_c = vec3<f32>(0.0);
 var base_a = vec3<f32>(0.0);
 var fl = vec4<f32>(0.0);
 var m = 1.0;
 var sx = 0.0;
 var sy = 0.0;
 var ix = 0u;
 var iy = 0u;
 var pos_out = vec2<f32>(0.5);
 if (in_out && has_b) {
  let lx = f32(id.x - p.ox);
  let ly = f32(id.y - p.oy);
  pos_out = vec2<f32>(lx + 0.5, ly + 0.5);
  sx = pos_out.x * to_src.x - 0.5;
  sy = pos_out.y * to_src.y - 0.5;
  ix = u32(clamp(round(sx), 0.0, f32(p.iw - 1u)));
  iy = u32(clamp(round(sy), 0.0, f32(p.ih - 1u)));
  fl = sample_flow_at(sx, sy);
  let mk = upmask4_b(clamp(sx, 0.0, f32(p.iw - 1u)), clamp(sy, 0.0, f32(p.ih - 1u))).x;
  m = 1.0 / (1.0 + exp(-mk));
  w0_c = catmull_rom_5tap(canvas0, pos_out + fl.xy * to_out).xyz;
  w1_c = catmull_rom_5tap(canvas1, pos_out + fl.zw * to_out).xyz;
  base_a = w0_c * m + w1_c * (1.0 - m);
 } else if (in_out) {
  let lx = f32(id.x - p.ox);
  let ly = f32(id.y - p.oy);
  pos_out = vec2<f32>(lx + 0.5, ly + 0.5);
  base_a = textureSampleLevel(canvas0, samp, canvas_uv(pos_out), 0.0).xyz;
 }
 if (do_grain) {
  sm_base[(l.y + 1u) * 10u + (l.x + 1u)] = sqrt(max(base_a, vec3<f32>(0.0)));
  if (li < 36u) {
   var tx: u32;
   var ty: u32;
   if (li < 10u) { tx = li; ty = 0u; }
   else if (li < 20u) { tx = li - 10u; ty = 9u; }
   else if (li < 28u) { tx = 0u; ty = 1u + (li - 20u); }
   else { tx = 9u; ty = 1u + (li - 28u); }
   let gx = i32(wg_id.x * 8u + tx) - 1;
   let gy = i32(wg_id.y * 8u + ty) - 1;
   var hv = vec3<f32>(0.0);
   if (has_b && gx >= i32(p.ox) && gy >= i32(p.oy) && gx < i32(p.ox + p.ow) && gy < i32(p.oy + p.oh)) {
    let hpos = vec2<f32>(f32(gx - i32(p.ox)) + 0.5, f32(gy - i32(p.oy)) + 0.5);
    let hsx = hpos.x * to_src.x - 0.5;
    let hsy = hpos.y * to_src.y - 0.5;
    let hfl = sample_flow_at(hsx, hsy);
    let hmk = upmask4_b(clamp(hsx, 0.0, f32(p.iw - 1u)), clamp(hsy, 0.0, f32(p.ih - 1u))).x;
    let hm = 1.0 / (1.0 + exp(-hmk));
    let hc0 = catmull_rom_5tap(canvas0, hpos + hfl.xy * to_out).xyz;
    let hc1 = catmull_rom_5tap(canvas1, hpos + hfl.zw * to_out).xyz;
    hv = hc0 * hm + hc1 * (1.0 - hm);
   }
   sm_base[ty * 10u + tx] = sqrt(max(hv, vec3<f32>(0.0)));
  }
  workgroupBarrier();
 }
 if (!in_canvas) { return; }
 if (!in_out) {
  textureStore(target_rgb, vec2<i32>(id.xy), vec4<f32>(p.black_nits, p.black_nits, p.black_nits, 1.0));
  return;
 }
 if (!has_b) {
  textureStore(target_rgb, vec2<i32>(id.xy), vec4<f32>(max(base_a, vec3<f32>(0.0)), 1.0));
  return;
 }
 let raw0 = textureSampleLevel(canvas0, samp, canvas_uv(pos_out), 0.0).xyz;
 let raw1 = textureSampleLevel(canvas1, samp, canvas_uv(pos_out), 0.0).xyz;
 let plain_t = raw0 * (1.0 - p.t) + raw1 * p.t;
 var wg = 0.0;
 let mv = sqrt(max(fl.x * fl.x + fl.y * fl.y, fl.z * fl.z + fl.w * fl.w));
 let u_mv = clamp((mv - 1.0) / 2.0, 0.0, 1.0);
 if (u_mv < 1.0) {
  var d_max = 0.0;
  for (var dy = -1; dy <= 1; dy++) {
   for (var dx = -1; dx <= 1; dx++) {
    let qx = u32(clamp(i32(ix) + dx, 0, i32(p.iw) - 1));
    let qy = u32(clamp(i32(iy) + dy, 0, i32(p.ih) - 1));
    let e = abs(level(pic0(qx, qy)) - level(pic1(qx, qy)));
    d_max = max(d_max, max(e.x, max(e.y, e.z)));
   }
  }
  let td = clamp((d_max - 1.0) / 2.0, 0.0, 1.0);
  wg = (1.0 - td * td * (3.0 - 2.0 * td)) * (1.0 - u_mv * u_mv * (3.0 - 2.0 * u_mv));
 }
 var rgb = base_a * (1.0 - wg) + plain_t * wg;
 let eq = cells(sx, sy);
 var hs = vec2<f32>(0.0);
 if ((p.flags & 1u) != 0u) { hs = holds(sx, sy); }
 let lock = clamp((eq.x - 1.0) * 0.5, 0.0, 1.0) * clamp(eq.y * 0.25, 0.0, 1.0) * clamp(8.0 * mv - 0.5, 0.0, 1.0);
 var fr = 0.0;
 if (lock > 0.0) {
  let cw = p.pw / 8u;
  let c1 = (ix + 5u) / 8u;
  let sh = 2u * ((ix + 5u) % 8u);
  var n = 0u;
  for (var qo = (iy + 1u) / 4u; qo <= (iy + 7u) / 4u; qo++) {
   if (qo == 0u || qo > p.ph / 4u) { continue; }
   let at = (((qo - 1u) / 2u) * cw + c1) * 4u + 2u + (qo - 1u) % 2u;
   var lo = vec4<f32>(0.0);
   var hi = vec4<f32>(0.0);
   if (c1 > 0u) { lo = fit[at - 4u]; }
   if (c1 < cw) { hi = fit[at]; }
   for (var k = 0u; k < 4u; k++) {
    let yo = qo * 4u + k;
    if (yo < iy + 1u || yo > iy + 7u) { continue; }
    let win = ((u32(lo[k]) | (u32(hi[k]) << 16u)) >> sh) & 0x3fffu;
    n += countOneBits(win & 0x1555u) + 2u * countOneBits(win & 0x2aaau);
   }
  }
  fr = clamp((f32(n) - 6.0) / 12.0, 0.0, 1.0) * lock;
  if (fr > 0.0) { rgb = rgb * (1.0 - fr) + plain_t * fr; }
 }
 let h_pan = max(clamp((hs.x - 0.34) * 10.0, 0.0, 1.0), clamp((hs.y - 0.32) * 8.0, 0.0, 1.0));
 if (h_pan > 0.0) {
  let du_cam = p.h0 * sx + p.h1 * sy + p.h2;
  let dv_cam = p.h3 * sx + p.h4 * sy + p.h5;
  let a_pos = pos_out - p.t * vec2<f32>(du_cam, dv_cam) * to_out;
  let b_pos = pos_out + (1.0 - p.t) * vec2<f32>(du_cam, dv_cam) * to_out;
  let in_a = a_pos.x >= 0.0 && a_pos.y >= 0.0 && a_pos.x <= f32(p.ow) && a_pos.y <= f32(p.oh);
  let hold_src = select(
   catmull_rom_5tap(canvas1, b_pos).xyz,
   catmull_rom_5tap(canvas0, a_pos).xyz,
   in_a,
  );
  rgb = rgb * (1.0 - h_pan) + hold_src * h_pan;
 }
 if (do_grain) {
  let wp0 = bil_pic0(sx + fl.x, sy + fl.y);
  let wp1 = bil_pic1(sx + fl.z, sy + fl.w);
  let ad = abs(wp0 - wp1) * 255.0;
  let agree_diff = max(ad.x, max(ad.y, ad.z));
  let noise_ceil = max(6.0, 2.5 * max(p.sigma_bg, 0.0));
  var s_agree = clamp(1.0 - (agree_diff - 0.5 * noise_ceil) / (0.5 * noise_ceil), 0.0, 1.0);
  s_agree = s_agree * s_agree * (3.0 - 2.0 * s_agree) * (1.0 - wg) * (1.0 - fr) * (1.0 - h_pan);
  if (s_agree > 0.0) {
   var mean9 = vec3<f32>(0.0);
   var wsum9 = 0.0;
   let ox_lo = i32(p.ox);
   let oy_lo = i32(p.oy);
   let ox_hi = i32(p.ox + p.ow);
   let oy_hi = i32(p.oy + p.oh);
   for (var dy = 0u; dy < 3u; dy++) {
    let ry = i32(id.y) + i32(dy) - 1;
    if (ry < oy_lo || ry >= oy_hi) { continue; }
    let wy = select(1.0, 2.0, dy == 1u);
    let row = (l.y + dy) * 10u + l.x;
    for (var dx = 0u; dx < 3u; dx++) {
     let rx = i32(id.x) + i32(dx) - 1;
     if (rx < ox_lo || rx >= ox_hi) { continue; }
     let wxy = wy * select(1.0, 2.0, dx == 1u);
     mean9 += sm_base[row + dx] * wxy;
     wsum9 += wxy;
    }
   }
   let p_center = sm_base[(l.y + 1u) * 10u + (l.x + 1u)];
   let hp_p = p_center - mean9 / max(wsum9, 1.0);
   let hp_mag = max(abs(hp_p.x), max(abs(hp_p.y), abs(hp_p.z)));
   let tau = (clamp(0.85 * max(p.sigma_bg, 0.0), 3.5, 16.0) / 255.0) * sqrt(max(p.peak_nits, 1e-4));
   let r = hp_mag / max(tau, 1e-6);
   let r2 = r * r;
   let w_edge = 1.0 / (1.0 + r2 * r2);
   let denom = sqrt(max(m * m + (1.0 - m) * (1.0 - m), 0.5));
   let gain = (1.0 / denom - 1.0) * s_agree * w_edge;
   let p_rgb = sqrt(max(rgb, vec3<f32>(0.0)));
   let p_new = max(p_rgb + hp_p * gain, vec3<f32>(0.0));
   rgb = max(rgb + (p_new - p_rgb) * (p_new + p_rgb), vec3<f32>(0.0));
  }
 }
 textureStore(target_rgb, vec2<i32>(id.xy), vec4<f32>(max(rgb, vec3<f32>(0.0)), 1.0));
}
";
    out
}

/// Direct YUV-to-YUV warp for `Original` / rotated video: warps decoded Y/UV (or Y/U/V) directly
/// into `FrameOut::layout(src_size, dst_ten)` with zero RGB round-trip. Catmull-Rom 5-tap + `var_b`
/// grain residual on luma, fast bilinear on chroma.
pub fn final_yuv_wgsl() -> String {
    let mut out = String::from(
        "struct P {
 iw: u32, ih: u32, pw: u32, ph: u32,
 sw: u32, sh: u32, cx: u32, cy: u32,
 uv_off: u32, flags: u32, scale: f32, unit: f32,
 t: f32, sigma_bg: f32, h0: f32, h1: f32,
 h2: f32, h3: f32, h4: f32, h5: f32,
}
var<immediate> p: P;
fn nc(x: f32) -> f32 { return x; }
fn nc2(x: vec2<f32>) -> vec2<f32> { return x; }
fn nc4(x: vec4<f32>) -> vec4<f32> { return x; }
fn mix1(a: f32, b: f32, t: f32) -> f32 { return a * (1.0 - t) + b * t; }
fn mix4(a: vec4<f32>, b: vec4<f32>, t: f32) -> vec4<f32> { return a * (1.0 - t) + b * t; }
@group(0) @binding(0) var y0_tex: texture_2d<f32>;
@group(0) @binding(1) var u0_tex: texture_2d<f32>;
@group(0) @binding(2) var v0_tex: texture_2d<f32>;
@group(0) @binding(3) var y1_tex: texture_2d<f32>;
@group(0) @binding(4) var u1_tex: texture_2d<f32>;
@group(0) @binding(5) var v1_tex: texture_2d<f32>;
@group(0) @binding(6) var<storage, read> tmp0: array<vec4<f32>>;
@group(0) @binding(7) var<storage, read> tmp1: array<vec4<f32>>;
@group(0) @binding(8) var<storage, read> tmp2: array<vec4<f32>>;
@group(0) @binding(9) var<storage, read> tmp3: array<vec4<f32>>;
@group(0) @binding(10) var<storage, read> tmp4: array<vec4<f32>>;
@group(0) @binding(11) var<storage, read> fit: array<vec4<f32>>;
@group(0) @binding(12) var<storage, read> hold: array<vec4<f32>>;
@group(0) @binding(13) var<storage, read> pic0s: array<vec4<f32>>;
@group(0) @binding(14) var<storage, read> pic1s: array<vec4<f32>>;
@group(0) @binding(15) var<storage, read_write> dst: array<u32>;
@group(0) @binding(16) var samp: sampler;
",
    );
    out += "fn pic0(x: u32, y: u32) -> vec4<f32> { return pic0s[y * p.pw + x]; }\n";
    out += "fn pic1(x: u32, y: u32) -> vec4<f32> { return pic1s[y * p.pw + x]; }\n";
    out += &bil4("bil_pic0", "pic0", "px", "py", "p.pw", "p.ph");
    out += &bil4("bil_pic1", "pic1", "px", "py", "p.pw", "p.ph");
    for j in 0..5 {
        out += &block_planes_cap(j, false, false, 36).replace("p.hold", "p.flags");
    }
    out += "fn mask4(x: u32, y: u32) -> f32 { let q = at4(x, y); return tmp4[q.x + 4u][q.y]; }\n";
    out += &bil4("upmask4_b", "mask4_v", "px", "py", "p.pw", "p.ph").replace(
        "fn upmask4_b",
        "fn mask4_v(x: u32, y: u32) -> vec4<f32> { return vec4<f32>(mask4(x, y), 0.0, 0.0, 0.0); }\nfn upmask4_b",
    );
    out += "fn level(v: vec4<f32>) -> vec4<f32> { return round(clamp(v, vec4<f32>(0.0), vec4<f32>(1.0)) * 255.0); }
fn cell(x: i32, y: i32) -> vec2<f32> {
 let cx = u32(clamp(x, 0, i32((p.iw + 7u) / 8u) - 1));
 let cy = u32(clamp(y, 0, i32((p.ih + 7u) / 8u) - 1));
 return fit[(cy * (p.pw / 8u) + cx) * 4u + 1u].zw;
}
fn held(x: i32, y: i32) -> vec2<f32> {
 let hx = u32(clamp(x, 0, i32((p.iw + 31u) / 32u) - 1));
 let hy = u32(clamp(y, 0, i32((p.ih + 31u) / 32u) - 1));
 return hold[hy * (p.pw / 32u) + hx].zw;
}
";
    out += &spline("cells", "cell", 8);
    out += &spline("holds", "held", 32);
    out += "fn norm_code(v: f32) -> f32 { return round(v * p.scale) / p.unit; }
fn pack_code(v: f32, dst_ten: bool) -> u32 {
 if (dst_ten) { return u32(clamp(round(v * 1020.0), 0.0, 1023.0)) << 6u; }
 return u32(clamp(round(v * 255.0), 0.0, 255.0));
}
fn cr5_luma(tex: texture_2d<f32>, pos: vec2<f32>) -> f32 {
 let ts = vec2<f32>(textureDimensions(tex));
 let lo = vec2<f32>(f32(p.cx) + 0.5, f32(p.cy) + 0.5);
 let hi = vec2<f32>(f32(p.cx + p.sw) - 0.5, f32(p.cy + p.sh) - 0.5);
 let sp = clamp(vec2<f32>(f32(p.cx), f32(p.cy)) + pos, lo, hi);
 let tp1 = floor(sp - 0.5) + 0.5;
 let f = sp - tp1;
 let w0 = f * (-0.5 + f * (1.0 - 0.5 * f));
 let w1 = 1.0 + f * f * (-2.5 + 1.5 * f);
 let w2 = f * (0.5 + f * (2.0 - 1.5 * f));
 let w3 = f * f * (-0.5 + 0.5 * f);
 let w12 = w1 + w2;
 let off12 = w2 / max(w12, vec2<f32>(1e-6));
 let p0 = clamp(tp1 - 1.0, lo, hi) / ts;
 let p3 = clamp(tp1 + 2.0, lo, hi) / ts;
 let p12 = clamp(tp1 + off12, lo, hi) / ts;
 let wa = w12.x * w0.y;
 let wb = w0.x * w12.y;
 let wc = w12.x * w12.y;
 let wd = w3.x * w12.y;
 let we = w12.x * w3.y;
 let wsum = wa + wb + wc + wd + we;
 let s0 = textureSampleLevel(tex, samp, vec2<f32>(p12.x, p0.y), 0.0).x;
 let s1 = textureSampleLevel(tex, samp, vec2<f32>(p0.x, p12.y), 0.0).x;
 let s2 = textureSampleLevel(tex, samp, vec2<f32>(p12.x, p12.y), 0.0).x;
 let s3 = textureSampleLevel(tex, samp, vec2<f32>(p3.x, p12.y), 0.0).x;
 let s4 = textureSampleLevel(tex, samp, vec2<f32>(p12.x, p3.y), 0.0).x;
 let lo5 = min(min(s0, s1), min(s2, min(s3, s4)));
 let hi5 = max(max(s0, s1), max(s2, max(s3, s4)));
 let v = (s0 * wa + s1 * wb + s2 * wc + s3 * wd + s4 * we) / max(wsum, 1e-6);
 return norm_code(clamp(v, lo5, hi5));
}
fn sample_uv(u_tex: texture_2d<f32>, v_tex: texture_2d<f32>, pos_luma: vec2<f32>, semiplanar: bool, flags: u32) -> vec2<f32> {
 let csz = vec2<f32>(textureDimensions(u_tex));
 let cx_div = select(2u, 1u, (flags & 64u) != 0u);
 let cy_div = select(2u, 1u, (flags & 128u) != 0u);
 let sc = vec2<f32>(f32(cx_div), f32(cy_div));
 let base = vec2<f32>(f32(p.cx / cx_div), f32(p.cy / cy_div));
 let span = vec2<f32>(f32((p.sw + cx_div - 1u) / cx_div), f32((p.sh + cy_div - 1u) / cy_div));
 let lo = base + 0.5;
 let hi = base + span - 0.5;
 let uv = clamp(base + pos_luma / sc, lo, hi) / csz;
 if (semiplanar) {
  let c = textureSampleLevel(u_tex, samp, uv, 0.0).xy;
  return vec2<f32>(norm_code(c.x), norm_code(c.y));
 }
 return vec2<f32>(
  norm_code(textureSampleLevel(u_tex, samp, uv, 0.0).x),
  norm_code(textureSampleLevel(v_tex, samp, uv, 0.0).x),
 );
}
fn gbr_to_ycbcr709(g: f32, br: vec2<f32>) -> vec3<f32> {
 let r = br.y;
 let b = br.x;
 let y = clamp(0.2126 * r + 0.7152 * g + 0.0722 * b, 0.0, 1.0);
 let cb = clamp((b - y) / 1.8556 + 0.5, 0.0, 1.0);
 let cr = clamp((r - y) / 1.5748 + 0.5, 0.0, 1.0);
 return vec3<f32>(y, cb, cr);
}
fn load_yuv_at(
 y_tex: texture_2d<f32>,
 u_tex: texture_2d<f32>,
 v_tex: texture_2d<f32>,
 px: vec2<u32>,
 pos_luma: vec2<f32>,
 semiplanar: bool,
 is_gbr: bool,
 flags: u32,
) -> vec3<f32> {
 let y = norm_code(textureLoad(y_tex, vec2<u32>(p.cx + px.x, p.cy + px.y), 0).x);
 let uv = sample_uv(u_tex, v_tex, pos_luma, semiplanar, flags);
 if (is_gbr) {
  return gbr_to_ycbcr709(y, uv);
 }
 return vec3<f32>(y, uv.x, uv.y);
}
fn sample_yuv_warped(
 y_tex: texture_2d<f32>,
 u_tex: texture_2d<f32>,
 v_tex: texture_2d<f32>,
 pos_luma: vec2<f32>,
 semiplanar: bool,
 is_gbr: bool,
 flags: u32,
) -> vec3<f32> {
 let y = cr5_luma(y_tex, pos_luma);
 let uv = sample_uv(u_tex, v_tex, pos_luma, semiplanar, flags);
 if (is_gbr) {
  return gbr_to_ycbcr709(y, uv);
 }
 return vec3<f32>(y, uv.x, uv.y);
}
fn sample_flow_at(sx: f32, sy: f32) -> vec4<f32> {
 let px = clamp(sx, 0.0, f32(p.iw - 1u));
 let py = clamp(sy, 0.0, f32(p.ih - 1u));
 return upflow0(px, py) * 16.0
      + upflow1(px, py) * 8.0
      + upflow2(px, py) * 4.0
      + upflow3(px, py) * 2.0
      + upflow4(px, py);
}
var<workgroup> sm_y: array<f32, 180>;
var<workgroup> out_y: array<f32, 128>;
var<workgroup> out_cb: array<f32, 128>;
var<workgroup> out_cr: array<f32, 128>;
@compute @workgroup_size(16, 8, 1)
fn main(
 @builtin(global_invocation_id) id: vec3<u32>,
 @builtin(workgroup_id) wg_id: vec3<u32>,
 @builtin(local_invocation_id) l: vec3<u32>,
 @builtin(local_invocation_index) li: u32
) {
 let in_pic = id.x < p.sw && id.y < p.sh;
 let has_b = (p.flags & 8u) != 0u;
 let do_grain = (p.flags & 4u) != 0u;
 let semiplanar = (p.flags & 16u) != 0u;
 let dst_ten = (p.flags & 32u) != 0u;
 let is_gbr = (p.flags & 256u) != 0u;
 let to_src = vec2<f32>(f32(p.iw) / f32(p.sw), f32(p.ih) / f32(p.sh));
 let to_out = vec2<f32>(f32(p.sw) / f32(p.iw), f32(p.sh) / f32(p.ih));
 var pos = vec2<f32>(0.5);
 var sx = 0.0;
 var sy = 0.0;
 var ix = 0u;
 var iy = 0u;
 var fl = vec4<f32>(0.0);
 var m = 1.0;
 var y_base = 0.0;
 var uv_base = vec2<f32>(0.5);
 var y0_w = 0.0;
 var y1_w = 0.0;
 if (in_pic && has_b) {
  pos = vec2<f32>(f32(id.x) + 0.5, f32(id.y) + 0.5);
  sx = pos.x * to_src.x - 0.5;
  sy = pos.y * to_src.y - 0.5;
  ix = u32(clamp(round(sx), 0.0, f32(p.iw - 1u)));
  iy = u32(clamp(round(sy), 0.0, f32(p.ih - 1u)));
  fl = sample_flow_at(sx, sy);
  let mk = upmask4_b(clamp(sx, 0.0, f32(p.iw - 1u)), clamp(sy, 0.0, f32(p.ih - 1u))).x;
  m = 1.0 / (1.0 + exp(-mk));
  let s0 = sample_yuv_warped(y0_tex, u0_tex, v0_tex, pos + fl.xy * to_out, semiplanar, is_gbr, p.flags);
  let s1 = sample_yuv_warped(y1_tex, u1_tex, v1_tex, pos + fl.zw * to_out, semiplanar, is_gbr, p.flags);
  y0_w = s0.x;
  y1_w = s1.x;
  y_base = y0_w * m + y1_w * (1.0 - m);
  uv_base = s0.yz * m + s1.yz * (1.0 - m);
 } else if (in_pic) {
  pos = vec2<f32>(f32(id.x) + 0.5, f32(id.y) + 0.5);
  let s0 = load_yuv_at(y0_tex, u0_tex, v0_tex, id.xy, pos, semiplanar, is_gbr, p.flags);
  y_base = s0.x;
  uv_base = s0.yz;
 }
 if (do_grain) {
  sm_y[(l.y + 1u) * 18u + (l.x + 1u)] = y_base;
  if (li < 52u) {
   var tx: u32;
   var ty: u32;
   if (li < 18u) { tx = li; ty = 0u; }
   else if (li < 36u) { tx = li - 18u; ty = 9u; }
   else if (li < 44u) { tx = 0u; ty = 1u + (li - 36u); }
   else { tx = 17u; ty = 1u + (li - 44u); }
   let gx = i32(wg_id.x * 16u + tx) - 1;
   let gy = i32(wg_id.y * 8u + ty) - 1;
   var hy = 0.0;
   if (has_b && gx >= 0 && gy >= 0 && gx < i32(p.sw) && gy < i32(p.sh)) {
    let hpos = vec2<f32>(f32(gx) + 0.5, f32(gy) + 0.5);
    let hsx = hpos.x * to_src.x - 0.5;
    let hsy = hpos.y * to_src.y - 0.5;
    let hfl = sample_flow_at(hsx, hsy);
    let hmk = upmask4_b(clamp(hsx, 0.0, f32(p.iw - 1u)), clamp(hsy, 0.0, f32(p.ih - 1u))).x;
    let hm = 1.0 / (1.0 + exp(-hmk));
    if (is_gbr) {
     let hs0 = sample_yuv_warped(y0_tex, u0_tex, v0_tex, hpos + hfl.xy * to_out, semiplanar, true, p.flags);
     let hs1 = sample_yuv_warped(y1_tex, u1_tex, v1_tex, hpos + hfl.zw * to_out, semiplanar, true, p.flags);
     hy = hs0.x * hm + hs1.x * (1.0 - hm);
    } else {
     hy = cr5_luma(y0_tex, hpos + hfl.xy * to_out) * hm
        + cr5_luma(y1_tex, hpos + hfl.zw * to_out) * (1.0 - hm);
    }
   }
   sm_y[ty * 18u + tx] = hy;
  }
  workgroupBarrier();
 }
 var y_out = y_base;
 var uv_out = uv_base;
 if (in_pic && has_b) {
  let r0 = load_yuv_at(y0_tex, u0_tex, v0_tex, id.xy, pos, semiplanar, is_gbr, p.flags);
  let r1 = load_yuv_at(y1_tex, u1_tex, v1_tex, id.xy, pos, semiplanar, is_gbr, p.flags);
  let y_plain = r0.x * (1.0 - p.t) + r1.x * p.t;
  let uv_plain = r0.yz * (1.0 - p.t) + r1.yz * p.t;
  var wg = 0.0;
  let mv = sqrt(max(fl.x * fl.x + fl.y * fl.y, fl.z * fl.z + fl.w * fl.w));
  let u_mv = clamp((mv - 1.0) / 2.0, 0.0, 1.0);
  if (u_mv < 1.0) {
   var d_max = 0.0;
   for (var dy = -1; dy <= 1; dy++) {
    for (var dx = -1; dx <= 1; dx++) {
     let qx = u32(clamp(i32(ix) + dx, 0, i32(p.iw) - 1));
     let qy = u32(clamp(i32(iy) + dy, 0, i32(p.ih) - 1));
     let e = abs(level(pic0(qx, qy)) - level(pic1(qx, qy)));
     d_max = max(d_max, max(e.x, max(e.y, e.z)));
    }
   }
   let td = clamp((d_max - 1.0) / 2.0, 0.0, 1.0);
   wg = (1.0 - td * td * (3.0 - 2.0 * td)) * (1.0 - u_mv * u_mv * (3.0 - 2.0 * u_mv));
  }
  y_out = y_out * (1.0 - wg) + y_plain * wg;
  uv_out = uv_out * (1.0 - wg) + uv_plain * wg;
  let eq = cells(sx, sy);
  var hs = vec2<f32>(0.0);
  if ((p.flags & 1u) != 0u) { hs = holds(sx, sy); }
  let lock = clamp((eq.x - 1.0) * 0.5, 0.0, 1.0) * clamp(eq.y * 0.25, 0.0, 1.0) * clamp(8.0 * mv - 0.5, 0.0, 1.0);
  var fr = 0.0;
  if (lock > 0.0) {
   let cw = p.pw / 8u;
   let c1 = (ix + 5u) / 8u;
   let sh = 2u * ((ix + 5u) % 8u);
   var n = 0u;
   for (var qo = (iy + 1u) / 4u; qo <= (iy + 7u) / 4u; qo++) {
    if (qo == 0u || qo > p.ph / 4u) { continue; }
    let at = (((qo - 1u) / 2u) * cw + c1) * 4u + 2u + (qo - 1u) % 2u;
    var lo = vec4<f32>(0.0);
    var hi = vec4<f32>(0.0);
    if (c1 > 0u) { lo = fit[at - 4u]; }
    if (c1 < cw) { hi = fit[at]; }
    for (var k = 0u; k < 4u; k++) {
     let yo = qo * 4u + k;
     if (yo < iy + 1u || yo > iy + 7u) { continue; }
     let win = ((u32(lo[k]) | (u32(hi[k]) << 16u)) >> sh) & 0x3fffu;
     n += countOneBits(win & 0x1555u) + 2u * countOneBits(win & 0x2aaau);
    }
   }
   fr = clamp((f32(n) - 6.0) / 12.0, 0.0, 1.0) * lock;
   if (fr > 0.0) {
    y_out = y_out * (1.0 - fr) + y_plain * fr;
    uv_out = uv_out * (1.0 - fr) + uv_plain * fr;
   }
  }
  let h_pan = max(clamp((hs.x - 0.34) * 10.0, 0.0, 1.0), clamp((hs.y - 0.32) * 8.0, 0.0, 1.0));
  if (h_pan > 0.0) {
   let du_cam = p.h0 * sx + p.h1 * sy + p.h2;
   let dv_cam = p.h3 * sx + p.h4 * sy + p.h5;
   let a_pos = pos - p.t * vec2<f32>(du_cam, dv_cam) * to_out;
   let b_pos = pos + (1.0 - p.t) * vec2<f32>(du_cam, dv_cam) * to_out;
   let in_a = a_pos.x >= 0.0 && a_pos.y >= 0.0 && a_pos.x <= f32(p.sw) && a_pos.y <= f32(p.sh);
   let sh_yuv = select(
    sample_yuv_warped(y1_tex, u1_tex, v1_tex, b_pos, semiplanar, is_gbr, p.flags),
    sample_yuv_warped(y0_tex, u0_tex, v0_tex, a_pos, semiplanar, is_gbr, p.flags),
    in_a,
   );
   y_out = y_out * (1.0 - h_pan) + sh_yuv.x * h_pan;
   uv_out = uv_out * (1.0 - h_pan) + sh_yuv.yz * h_pan;
  }
  if (do_grain) {
   let wp0 = bil_pic0(sx + fl.x, sy + fl.y);
   let wp1 = bil_pic1(sx + fl.z, sy + fl.w);
   let ad = abs(wp0 - wp1) * 255.0;
   let agree_diff = max(ad.x, max(ad.y, ad.z));
   let noise_ceil = max(6.0, 2.5 * max(p.sigma_bg, 0.0));
   var s_agree = clamp(1.0 - (agree_diff - 0.5 * noise_ceil) / (0.5 * noise_ceil), 0.0, 1.0);
   s_agree = s_agree * s_agree * (3.0 - 2.0 * s_agree) * (1.0 - wg) * (1.0 - fr) * (1.0 - h_pan);
   if (s_agree > 0.0) {
    var mean9 = 0.0;
    var wsum9 = 0.0;
    for (var dy = 0u; dy < 3u; dy++) {
     let ry = i32(id.y) + i32(dy) - 1;
     if (ry < 0 || ry >= i32(p.sh)) { continue; }
     let wy = select(1.0, 2.0, dy == 1u);
     let row = (l.y + dy) * 18u + l.x;
     for (var dx = 0u; dx < 3u; dx++) {
      let rx = i32(id.x) + i32(dx) - 1;
      if (rx < 0 || rx >= i32(p.sw)) { continue; }
      let wxy = wy * select(1.0, 2.0, dx == 1u);
      mean9 += sm_y[row + dx] * wxy;
      wsum9 += wxy;
     }
    }
    let hp = y_base - mean9 / max(wsum9, 1.0);
    let tau = clamp(0.85 * max(p.sigma_bg, 0.0), 3.5, 16.0) / 255.0;
    let r = abs(hp) / tau;
    let r2 = r * r;
    let w_edge = 1.0 / (1.0 + r2 * r2);
    let denom = sqrt(max(m * m + (1.0 - m) * (1.0 - m), 0.5));
    y_out = clamp(y_out + hp * ((1.0 / denom - 1.0) * s_agree * w_edge), 0.0, 1.0);
   }
  }
 }
 out_y[li] = y_out;
 out_cb[li] = uv_out.x;
 out_cr[li] = uv_out.y;
 workgroupBarrier();
 if (!in_pic) { return; }
 let base_li = l.y * 16u + l.x;
 if (dst_ten) {
  if ((l.x & 1u) == 0u) {
   let y0 = pack_code(out_y[base_li], true);
   let y1 = pack_code(out_y[base_li + 1u], true);
   dst[id.y * (p.sw / 2u) + id.x / 2u] = y0 | (y1 << 16u);
   if ((l.y & 1u) == 0u) {
    var s = vec2<f32>(out_cb[base_li], out_cr[base_li]) + vec2<f32>(out_cb[base_li + 1u], out_cr[base_li + 1u]);
    var n = 2.0;
    if (id.y + 1u < p.sh) {
     s += vec2<f32>(out_cb[base_li + 16u], out_cr[base_li + 16u]) + vec2<f32>(out_cb[base_li + 17u], out_cr[base_li + 17u]);
     n += 2.0;
    }
    s /= n;
    dst[p.uv_off + (id.y / 2u) * (p.sw / 2u) + id.x / 2u] = pack_code(s.x, true) | (pack_code(s.y, true) << 16u);
   }
  }
 } else {
  if ((l.x & 3u) == 0u) {
   let y0 = pack_code(out_y[base_li], false);
   let y1 = pack_code(out_y[base_li + 1u], false);
   let y2 = pack_code(out_y[base_li + 2u], false);
   let y3 = pack_code(out_y[base_li + 3u], false);
   dst[id.y * (p.sw / 4u) + id.x / 4u] = y0 | (y1 << 8u) | (y2 << 16u) | (y3 << 24u);
   if ((l.y & 1u) == 0u) {
    var s0 = vec2<f32>(out_cb[base_li], out_cr[base_li]) + vec2<f32>(out_cb[base_li + 1u], out_cr[base_li + 1u]);
    var s1 = vec2<f32>(out_cb[base_li + 2u], out_cr[base_li + 2u]) + vec2<f32>(out_cb[base_li + 3u], out_cr[base_li + 3u]);
    var n = 2.0;
    if (id.y + 1u < p.sh) {
     s0 += vec2<f32>(out_cb[base_li + 16u], out_cr[base_li + 16u]) + vec2<f32>(out_cb[base_li + 17u], out_cr[base_li + 17u]);
     s1 += vec2<f32>(out_cb[base_li + 18u], out_cr[base_li + 18u]) + vec2<f32>(out_cb[base_li + 19u], out_cr[base_li + 19u]);
     n += 2.0;
    }
    s0 /= n;
    s1 /= n;
    dst[p.uv_off + (id.y / 2u) * (p.sw / 4u) + id.x / 4u] =
     pack_code(s0.x, false) | (pack_code(s0.y, false) << 8u) | (pack_code(s1.x, false) << 16u) | (pack_code(s1.y, false) << 24u);
   }
  }
 }
}
";
    out
}

/// All 36 compiled RIFE passes (`rife.rs` includes them by index/name).
pub fn passes() -> Vec<(String, String)> {
    let mut v = vec![("colour".to_owned(), colour_wgsl())];
    v.extend((0..5).map(|i| (format!("input{i}"), input_wgsl_mode(i, false))));
    v.push(("final".into(), final_wgsl()));
    v.push(("fit".into(), fit_wgsl()));
    v.push(("hold".into(), hold_wgsl()));
    v.push(("close".into(), close_wgsl()));
    v.push(("colour_yuv".into(), colour_yuv_wgsl()));
    v.push(("final_420".into(), final_420_wgsl()));
    v.extend((1..5).map(|i| (format!("input{i}_p32"), input_wgsl_mode(i, true))));
    v.push(("colour_yuv_head0".into(), colour_yuv_head0_wgsl()));
    v.push(("colour_tmu".into(), colour_tmu_wgsl()));
    v.push(("colour_yuv_tmu".into(), colour_yuv_tmu_wgsl()));
    v.push(("colour_yuv_head0_tmu".into(), colour_yuv_head0_tmu_wgsl()));
    v.push(("colour_general".into(), colour_general_wgsl(false)));
    v.push(("colour_general_tmu".into(), colour_general_wgsl(true)));
    v.push(("feat_to_tex".into(), feat_to_tex_wgsl()));
    v.extend((0..5).map(|i| (format!("input{i}_tmu"), input_tmu_wgsl_mode(i, false))));
    v.extend((1..5).map(|i| (format!("input{i}_tmu_p32"), input_tmu_wgsl_mode(i, true))));
    v.push(("extract_s8_flow".into(), extract_s8_flow_wgsl()));
    v.push(("final_canvas_fp32".into(), final_canvas_wgsl(false)));
    v.push(("final_canvas_fp16".into(), final_canvas_wgsl(true)));
    v.push(("final_yuv".into(), final_yuv_wgsl()));
    v
}

#[cfg(test)]
mod tests {
    use super::coarse_flow_step;

    #[test]
    fn coarse_flow_step_matches_expected_resolutions() {
        assert_eq!(coarse_flow_step(1920, 1088), 6);
        assert_eq!(coarse_flow_step(1280, 768), 4);
        assert_eq!(coarse_flow_step(896, 512), 3);
    }
}
