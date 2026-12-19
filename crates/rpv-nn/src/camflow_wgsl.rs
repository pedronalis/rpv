//! WGSL compute passes between the files of the `CamFlow v1` bundle (`camflow-v1.json`;
//! reference `lab/nn/camflow/camflow_ref.py`): `colour`, `colour_yuv`, `pack_feat`, `input0..3`
//! (packed INT8 codes and FP32 fallback using `rgba16f` sampled textures), `pack_half`,
//! `prev_flow_down`, `pack_flow`, and `pack_meta`.

/// Block grids: block `i` operates at stride `SCALES[i]` (`16, 8, 4, 2`).
pub const SCALES: [u32; 4] = [16, 8, 4, 2];

/// Block 0's input channel kinds (20 channels = 5 quads).
pub const KINDS0: [&str; 20] = [
    "img0",
    "img0",
    "img0",
    "has_prev",
    "img1",
    "img1",
    "img1",
    "half",
    "f0",
    "f0",
    "f0",
    "f0",
    "f1",
    "f1",
    "f1",
    "f1",
    "prev_flow",
    "prev_flow",
    "prev_flow",
    "prev_flow",
];

/// Blocks 1..3 input channel kinds (28 channels = 7 quads).
pub const KINDS: [&str; 28] = [
    "img0", "img0", "img0", "rig", "img1", "img1", "img1", "mask", "wf0", "wf0", "wf0", "wf0",
    "wf1", "wf1", "wf1", "wf1", "feat", "feat", "feat", "feat", "feat", "feat", "feat", "rig_copy",
    "flow", "flow", "flow", "flow",
];

/// Baked channel order of CamFlow block `i`'s input.
pub fn kinds(i: usize) -> &'static [&'static str] {
    if i == 0 { &KINDS0 } else { &KINDS }
}

const HEADER: &str = "struct P {
 w: u32, h: u32, pw: u32, ph: u32,
 zero: u32, has_prev: u32, matrix: u32, full: u32,
 cx: u32, cy: u32, scale: f32, unit: f32,
 cam_scale: u32, out_w: u32, out_h: u32, has_cam: u32,
}
var<immediate> p: P;
fn mix1(a: f32, b: f32, t: f32) -> f32 { return mix(a, b, t); }
fn mix4(a: vec4<f32>, b: vec4<f32>, t: f32) -> vec4<f32> { return mix(a, b, t); }
";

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

fn bil4(name: &str, fetch: &str, cx: &str, cy: &str, w: &str, h: &str) -> String {
    format!(
        "fn {name}(px: f32, py: f32) -> vec4<f32> {{
{}return mix4(mix4({fetch}(x0, y0), {fetch}(x1, y0), tx), mix4({fetch}(x0, y1), {fetch}(x1, y1), tx), ty);
}}
",
        corners(cx, cy, w, h)
    )
}

/// Decoded block `j` (`0..=2` have 13 channels/phase = 52 quads/texel; `j==3` has 6 channels/phase = 24 quads/texel).
fn block_planes(j: usize, full: bool, shared: bool) -> String {
    let s = SCALES[j];
    let (w, h) = (format!("(p.pw / {s}u)"), format!("(p.ph / {s}u)"));
    let (cx, cy) = (
        format!("(px + 0.5) / {s}.0 - 0.5"),
        format!("(py + 0.5) / {s}.0 - 0.5"),
    );
    let st = if j == 3 { 24u32 } else { 52u32 };
    let ps = if j == 3 { 6u32 } else { 13u32 };
    let mut out = format!(
        "fn at{j}(x: u32, y: u32) -> vec2<u32> {{
let a = (y >> 1u) & 1u;
let b = (x >> 1u) & 1u;
let base = (((y >> 2u) + a) * ({w} / 4u + 1u) + (x >> 2u) + b) * {st}u + {ps}u * (2u * a + b);
return vec2<u32>(base, 2u * (y & 1u) + (x & 1u));
}}
fn gflow{j}(x: u32, y: u32) -> vec4<f32> {{ let q = at{j}(x, y); return tmp{j}[q.x + q.y]; }}
"
    );
    if shared {
        out += &format!(
            "var<workgroup> sm_flow{j}: array<vec4<f32>, 36>;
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
            "struct M{j} {{ m: f32, r: f32, fa: vec4<f32>, fb: vec4<f32> }}
fn gmf{j}(x: u32, y: u32) -> M{j} {{
let q = at{j}(x, y);
let base = q.x;
let sub = q.y;
let m = tmp{j}[base + 4u][sub];
let r = tmp{j}[base + 5u][sub];
let d0 = 24u + 7u * sub;
let fa = vec4<f32>(
 tmp{j}[base + (d0 >> 2u)][d0 & 3u],
 tmp{j}[base + ((d0 + 1u) >> 2u)][(d0 + 1u) & 3u],
 tmp{j}[base + ((d0 + 2u) >> 2u)][(d0 + 2u) & 3u],
 tmp{j}[base + ((d0 + 3u) >> 2u)][(d0 + 3u) & 3u]
);
let fb = vec4<f32>(
 tmp{j}[base + ((d0 + 4u) >> 2u)][(d0 + 4u) & 3u],
 tmp{j}[base + ((d0 + 5u) >> 2u)][(d0 + 5u) & 3u],
 tmp{j}[base + ((d0 + 6u) >> 2u)][(d0 + 6u) & 3u],
 0.0
);
return M{j}(m, r, fa, fb);
}}
"
        );
        if shared {
            out += &format!(
                "var<workgroup> sm_m{j}: array<f32, 36>;
var<workgroup> sm_r{j}: array<f32, 36>;
var<workgroup> sm_fa{j}: array<vec4<f32>, 36>;
var<workgroup> sm_fb{j}: array<vec4<f32>, 36>;
fn mf{j}(x: u32, y: u32) -> M{j} {{
let k = (y - sm_box{j}.y) * sm_box{j}.z + (x - sm_box{j}.x);
return M{j}(sm_m{j}[k], sm_r{j}[k], sm_fa{j}[k], sm_fb{j}[k]);
}}
"
            );
        } else {
            out += &format!("fn mf{j}(x: u32, y: u32) -> M{j} {{ return gmf{j}(x, y); }}\n");
        }
        out += &format!(
            "fn upm{j}(px: f32, py: f32) -> M{j} {{
{}let v00 = mf{j}(x0, y0);
let v01 = mf{j}(x1, y0);
let v10 = mf{j}(x0, y1);
let v11 = mf{j}(x1, y1);
return M{j}(
  mix1(mix1(v00.m, v01.m, tx), mix1(v10.m, v11.m, tx), ty),
  mix1(mix1(v00.r, v01.r, tx), mix1(v10.r, v11.r, tx), ty),
  mix4(mix4(v00.fa, v01.fa, tx), mix4(v10.fa, v11.fa, tx), ty),
  mix4(mix4(v00.fb, v01.fb, tx), mix4(v10.fb, v11.fb, tx), ty)
);
}}
",
            corners(&cx, &cy, &w, &h)
        );
    }
    out
}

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
 sm_r{j}[li] = mv.r;
 sm_fa{j}[li] = mv.fa;
 sm_fb{j}[li] = mv.fb;
"
        );
    }
    s_out + "}\n}\n"
}

fn input_bindings(i: usize, dst: &str) -> String {
    let mut s = String::from(
        "@group(0) @binding(0) var pic0_tex: texture_2d<f32>;
@group(0) @binding(1) var pic1_tex: texture_2d<f32>;
@group(0) @binding(2) var feat0_tex: texture_2d<f32>;
@group(0) @binding(3) var feat1_tex: texture_2d<f32>;
",
    );
    for j in 0..i {
        s += &format!(
            "@group(0) @binding({}) var<storage, read> tmp{j}: array<vec4<f32>>;\n",
            4 + j
        );
    }
    if i == 0 {
        s += "@group(0) @binding(7) var<storage, read> prev_flows: array<vec4<f32>>;\n";
    } else {
        s += "@group(0) @binding(8) var lin_samp: sampler;\n";
    }
    s += &format!(
        "@group(0) @binding(9) var<storage, read> prm: array<vec4<f32>>;
@group(0) @binding(10) var<storage, read_write> dst: array<{dst}>;
"
    );
    s
}

fn ycc_to_rgb_expr() -> &'static str {
    "var y: f32;
var cb: f32;
var cr: f32;
if (p.full == 0u) {
y = (c.x * 255.0 - 16.0) / 219.0;
cb = (c.y * 255.0 - 128.0) / 224.0;
cr = (c.z * 255.0 - 128.0) / 224.0;
} else {
y = c.x;
cb = (c.y * 255.0 - 128.0) / 255.0;
cr = (c.z * 255.0 - 128.0) / 255.0;
}
var r: f32;
var g: f32;
var b: f32;
if (p.matrix == 0u) {
r = y + 1.5748 * cr;
g = y - 0.187324 * cb - 0.468124 * cr;
b = y + 1.8556 * cb;
} else if (p.matrix == 1u) {
r = y + 1.402 * cr;
g = y - 0.344136286 * cb - 0.714136286 * cr;
b = y + 1.772 * cb;
} else if (p.matrix == 2u) {
r = y + 1.4746 * cr;
g = y - 0.164553127 * cb - 0.571353127 * cr;
b = y + 1.8814 * cb;
} else if (p.matrix == 3u) {
r = y + 1.576 * cr;
g = y - 0.226621969 * cb - 0.476621969 * cr;
b = y + 1.826 * cb;
} else {
r = y + 1.40 * cr;
g = y - 0.331864407 * cb - 0.711864407 * cr;
b = y + 1.78 * cb;
}
let rgb = clamp(vec3<f32>(r, g, b), vec3<f32>(0.0), vec3<f32>(1.0));
let luma_v = 0.25 * rgb.x + 0.5 * rgb.y + 0.25 * rgb.z;"
}

/// Colour pass from YCbCr float buffer (`@binding(0)` -> `dst_rgb` `@binding(1)` + `rgba8unorm` `pic_out` `@binding(2)`).
pub fn colour_wgsl() -> String {
    format!(
        "{HEADER}@group(0) @binding(0) var<storage, read> src: array<vec4<f32>>;
@group(0) @binding(1) var<storage, read_write> dst_rgb: array<vec4<f32>>;
@group(0) @binding(2) var pic_out: texture_storage_2d<rgba8unorm, write>;
@compute @workgroup_size(16, 16, 1)
fn main(@builtin(global_invocation_id) id: vec3<u32>) {{
if (id.x >= p.pw || id.y >= p.ph) {{ return; }}
let sx = min(id.x, p.w - 1u);
let sy = min(id.y, p.h - 1u);
var c: vec4<f32>;
if (p.cam_scale == 2u) {{
 let x0 = min(2u * sx, p.out_w - 1u);
 let x1 = min(2u * sx + 1u, p.out_w - 1u);
 let y0 = min(2u * sy, p.out_h - 1u);
 let y1 = min(2u * sy + 1u, p.out_h - 1u);
 c = 0.25 * (src[y0 * p.out_w + x0] + src[y0 * p.out_w + x1] + src[y1 * p.out_w + x0] + src[y1 * p.out_w + x1]);
}} else {{
 c = src[sy * p.w + sx];
}}
{}
dst_rgb[id.y * p.pw + id.x] = vec4<f32>(rgb, 0.0);
textureStore(pic_out, vec2<i32>(id.xy), vec4<f32>(rgb, luma_v));
}}
",
        ycc_to_rgb_expr()
    )
}

/// Fused Y/UV decoded image read + Colour conversion into `TMP_RGB` (`@binding(2)`) and optimal-tiled `rgba8unorm` `pic_out` (`@binding(3)`).
pub fn colour_yuv_wgsl() -> String {
    format!(
        "{HEADER}@group(0) @binding(0) var luma: texture_2d<f32>;
@group(0) @binding(1) var chroma: texture_2d<f32>;
@group(0) @binding(2) var<storage, read_write> dst_rgb: array<vec4<f32>>;
@group(0) @binding(3) var pic_out: texture_storage_2d<rgba8unorm, write>;
@compute @workgroup_size(16, 16, 1)
fn main(@builtin(global_invocation_id) id: vec3<u32>) {{
if (id.x >= p.pw || id.y >= p.ph) {{ return; }}
let sx = min(id.x, p.w - 1u);
let sy = min(id.y, p.h - 1u);
var ly: f32;
var lc: vec2<f32>;
if (p.cam_scale == 2u) {{
 let x0 = min(2u * sx, p.out_w - 1u);
 let x1 = min(2u * sx + 1u, p.out_w - 1u);
 let y0 = min(2u * sy, p.out_h - 1u);
 let y1 = min(2u * sy + 1u, p.out_h - 1u);
 ly = 0.25 * (
  textureLoad(luma, vec2<u32>(p.cx + x0, p.cy + y0), 0).x +
  textureLoad(luma, vec2<u32>(p.cx + x1, p.cy + y0), 0).x +
  textureLoad(luma, vec2<u32>(p.cx + x0, p.cy + y1), 0).x +
  textureLoad(luma, vec2<u32>(p.cx + x1, p.cy + y1), 0).x
 );
 let cx0 = min(sx, (p.out_w + 1u) / 2u - 1u);
 let cy0 = min(sy, (p.out_h + 1u) / 2u - 1u);
 lc = textureLoad(chroma, vec2<u32>(p.cx / 2u + cx0, p.cy / 2u + cy0), 0).xy;
}} else {{
 ly = textureLoad(luma, vec2<u32>(p.cx + sx, p.cy + sy), 0).x;
 lc = textureLoad(chroma, vec2<u32>(p.cx / 2u + sx / 2u, p.cy / 2u + sy / 2u), 0).xy;
}}
let c = vec4<f32>(round(vec3<f32>(ly, lc.x, lc.y) * p.scale) / p.unit, 0.0);
{}
dst_rgb[id.y * p.pw + id.x] = vec4<f32>(rgb, 0.0);
textureStore(pic_out, vec2<i32>(id.xy), vec4<f32>(rgb, luma_v));
}}
",
        ycc_to_rgb_expr()
    )
}

/// Fused Y/UV decoded image read + colour conversion + `head.cnn0` (`3->16, k=3, s=2, lrelu`)
/// writing both optimal-tiled `rgba8unorm` `pic_out` and packed INT8 `head.cnn0.a` codes.
pub fn colour_yuv_head0_wgsl() -> String {
    let mut s = format!(
        "struct PHead0 {{
 w: u32, h: u32, pw: u32, ph: u32,
 zero: u32, has_prev: u32, matrix: u32, full: u32,
 cx: u32, cy: u32, scale: f32, unit: f32,
 cam_scale: u32, out_w: u32, out_h: u32, has_cam: u32,
 w_off: u32, b_off: u32, out_scale: f32, slope: u32,
}}
var<immediate> p: PHead0;
@group(0) @binding(0) var luma: texture_2d<f32>;
@group(0) @binding(1) var chroma: texture_2d<f32>;
@group(0) @binding(2) var<storage, read> wts: array<vec4<f32>>;
@group(0) @binding(3) var<storage, read_write> pdst: array<u32>;
@group(0) @binding(4) var pic_out: texture_storage_2d<rgba8unorm, write>;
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
   var ly: f32;
   var lc: vec2<f32>;
   if (p.cam_scale == 2u) {{
    let x0 = min(2u * sx, p.out_w - 1u);
    let x1 = min(2u * sx + 1u, p.out_w - 1u);
    let y0 = min(2u * sy, p.out_h - 1u);
    let y1 = min(2u * sy + 1u, p.out_h - 1u);
    ly = 0.25 * (
     textureLoad(luma, vec2<u32>(p.cx + x0, p.cy + y0), 0).x +
     textureLoad(luma, vec2<u32>(p.cx + x1, p.cy + y0), 0).x +
     textureLoad(luma, vec2<u32>(p.cx + x0, p.cy + y1), 0).x +
     textureLoad(luma, vec2<u32>(p.cx + x1, p.cy + y1), 0).x
    );
    let cx0 = min(sx, (p.out_w + 1u) / 2u - 1u);
    let cy0 = min(sy, (p.out_h + 1u) / 2u - 1u);
    lc = textureLoad(chroma, vec2<u32>(p.cx / 2u + cx0, p.cy / 2u + cy0), 0).xy;
   }} else {{
    ly = textureLoad(luma, vec2<u32>(p.cx + sx, p.cy + sy), 0).x;
    lc = textureLoad(chroma, vec2<u32>(p.cx / 2u + sx / 2u, p.cy / 2u + sy / 2u), 0).xy;
   }}
   let c = vec4<f32>(round(vec3<f32>(ly, lc.x, lc.y) * p.scale) / p.unit, 0.0);
   {}
   sm_v = vec4<f32>(rgb, 0.0);
   if (tx >= 1u && tx <= 32u && ty >= 1u && ty <= 16u) {{
    textureStore(pic_out, vec2<i32>(gx, gy), vec4<f32>(rgb, luma_v));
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

/// Unscrambles `head` k2 storage buffer into optimal-tiled `rgba16f` 2D image for hardware TMU sampling.
pub fn pack_feat_wgsl() -> String {
    format!(
        "{HEADER}@group(0) @binding(0) var<storage, read> feat_in: array<vec4<f32>>;
@group(0) @binding(1) var feat_out: texture_storage_2d<rgba16float, write>;
@compute @workgroup_size(16, 16, 1)
fn main(@builtin(global_invocation_id) id: vec3<u32>) {{
if (id.x >= p.pw || id.y >= p.ph) {{ return; }}
let idx = (((id.y >> 1u) + (id.y & 1u)) * (p.pw / 2u + 1u) + (id.x >> 1u) + (id.x & 1u)) * 4u + 2u * (id.y & 1u) + (id.x & 1u);
textureStore(feat_out, vec2<i32>(id.xy), feat_in[idx]);
}}
"
    )
}

/// Block `i` input pass (`0..=3`), reading `rgba16f` optimal-tiled textures via hardware bilinear sampler (`i > 0`)
/// or `textureLoad` (`i == 0`), evaluating `upm` & `flow` once at cell center `(cx, cy)`.
/// When `pad32` is true (`!fp32`), packs `8 u32` (`2 vec4<u32>`) per pixel with zero-padded tail words for `LDG.E.128`.
#[allow(clippy::needless_range_loop)]
pub fn input_wgsl(i: usize, fp32: bool, pad32: bool) -> String {
    assert!(!(fp32 && pad32));
    let s = SCALES[i];
    let dst_ty = if pad32 || fp32 { "vec4<u32>" } else { "u32" };
    let dst_ty = if fp32 { "vec4<f32>" } else { dst_ty };
    let mut out = String::from(HEADER) + &input_bindings(i, dst_ty);
    if i == 0 {
        out += "fn pf_at(x: u32, y: u32) -> vec4<f32> { return prev_flows[y * (p.pw / 16u) + x] / 16.0; }\n";
        out += &bil4(
            "bil_pf",
            "pf_at",
            "px",
            "py",
            "(p.pw / 16u)",
            "(p.ph / 16u)",
        );
    } else {
        for j in 0..i {
            out += &block_planes(j, j + 1 == i, true);
        }
    }
    if fp32 {
        out += "fn pk(v: vec4<f32>, q: u32) -> vec4<f32> {
return (v * prm[2u * q]) / prm[2u * q + 1u];
}
";
    } else {
        out += "fn pk(v: vec4<f32>, q: u32) -> u32 {
return pack4xI8(vec4<i32>(clamp(round((v * prm[2u * q]) / prm[2u * q + 1u]), vec4<f32>(-127.0), vec4<f32>(127.0))));
}
";
    }
    out += "@compute @workgroup_size(8, 8, 1)
fn main(
 @builtin(global_invocation_id) id: vec3<u32>,
 @builtin(workgroup_id) wg_id: vec3<u32>,
 @builtin(local_invocation_index) li: u32,
) {
";
    let base = s / 2 - 1;
    let diag = i >= 2;
    let pts: &[(u32, u32)] = if diag {
        &[(0, 0), (1, 1)]
    } else {
        &[(0, 0), (0, 1), (1, 0), (1, 1)]
    };
    let wt = if diag { "0.5" } else { "0.25" };
    if i > 0 {
        let px_lo = format!("(wg_id.x * 8u * {s}u + {base}u)");
        let py_lo = format!("(wg_id.y * 8u * {s}u + {base}u)");
        let px_hi = format!("((wg_id.x * 8u + 7u) * {s}u + {base}u + 1u)");
        let py_hi = format!("((wg_id.y * 8u + 7u) * {s}u + {base}u + 1u)");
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
"
    );
    if i > 0 {
        out += &format!(
            "let inv_size = vec2<f32>(1.0 / f32(p.pw), 1.0 / f32(p.ph));
let cx = f32(id.x * {s}u + {base}u) + 0.5;
let cy = f32(id.y * {s}u + {base}u) + 0.5;
let mc = upm{}(cx, cy);
let mask = mc.m;
let rig = mc.r;
let fa = mc.fa;
let fb = mc.fb;
",
            i - 1
        );
    }
    for (n, &(oy, ox)) in pts.iter().enumerate() {
        out += &format!(
            "let x{n} = id.x * {s}u + {}u;\nlet y{n} = id.y * {s}u + {}u;\n",
            base + ox,
            base + oy
        );
        if i == 0 {
            out += &format!(
                "let uv{n} = vec2<i32>(i32(x{n}), i32(y{n}));
img0 = img0 + {wt} * textureLoad(pic0_tex, uv{n}, 0);
img1 = img1 + {wt} * textureLoad(pic1_tex, uv{n}, 0);
wf0 = wf0 + {wt} * textureLoad(feat0_tex, uv{n}, 0);
wf1 = wf1 + {wt} * textureLoad(feat1_tex, uv{n}, 0);
"
            );
            continue;
        }
        out += &format!(
            "let px{n} = f32(x{n});\nlet py{n} = f32(y{n});\nvar fl{n} = vec4<f32>(0.0);\n"
        );
        for (j, &sc) in SCALES[..i].iter().enumerate() {
            out += &format!("fl{n} = fl{n} + upflow{j}(px{n}, py{n}) * {sc}.0;\n");
        }
        out += &format!(
            "let uv_a{n} = (vec2<f32>(px{n} + fl{n}.x, py{n} + fl{n}.y) + 0.5) * inv_size;
let uv_b{n} = (vec2<f32>(px{n} + fl{n}.z, py{n} + fl{n}.w) + 0.5) * inv_size;
"
        );
    }
    if i > 0 {
        let fl_sum = if diag {
            "fl0 + fl1"
        } else {
            "fl0 + fl1 + fl2 + fl3"
        };
        out += &format!("let flow = {wt} * ({fl_sum}) / {s}.0;\n");
        for n in 0..pts.len() {
            out += &format!(
                "img0 = img0 + {wt} * textureSampleLevel(pic0_tex, lin_samp, uv_a{n}, 0.0);\n"
            );
        }
        for n in 0..pts.len() {
            out += &format!(
                "img1 = img1 + {wt} * textureSampleLevel(pic1_tex, lin_samp, uv_b{n}, 0.0);\n"
            );
        }
        for n in 0..pts.len() {
            out += &format!(
                "wf0 = wf0 + {wt} * textureSampleLevel(feat0_tex, lin_samp, uv_a{n}, 0.0);\n"
            );
        }
        for n in 0..pts.len() {
            out += &format!(
                "wf1 = wf1 + {wt} * textureSampleLevel(feat1_tex, lin_samp, uv_b{n}, 0.0);\n"
            );
        }
    }
    if i == 0 {
        out += "var prev_flow = vec4<f32>(0.0);
var has_prev_f = 0.0;
if (p.has_prev != 0u) {
 let pf = pf_at(id.x, id.y);
 prev_flow = bil_pf(f32(id.x) - (pf.z - pf.x), f32(id.y) - (pf.w - pf.y));
 has_prev_f = 1.0;
} else if (p.has_cam != 0u) {
 let cx0 = f32(id.x * 16u + 7u);
 let cy0 = f32(id.y * 16u + 7u);
 let lim_i = vec2<i32>(i32(p.w) - 1, i32(p.h) - 1);
 let cv0 = vec2<f32>(-0.5 * p.scale, -0.5 * p.unit);
 let cv1 = vec2<f32>(0.5 * p.scale, 0.5 * p.unit);
 var e_still = 0.0;
 var e_cam = 0.0;
 for (var k = 0u; k < 2u; k++) {
  let off = select(vec2<f32>(-3.0, -3.0), vec2<f32>(4.0, 4.0), k == 1u);
  let q = vec2<f32>(cx0, cy0) + off;
  let qs = clamp(vec2<i32>(round(q)), vec2<i32>(0), lim_i);
  e_still += 0.5 * dot(abs(textureLoad(pic0_tex, qs, 0).xyz - textureLoad(pic1_tex, qs, 0).xyz), vec3<f32>(0.33333334));
  let q0 = clamp(vec2<i32>(round(q + cv0)), vec2<i32>(0), lim_i);
  let q1 = clamp(vec2<i32>(round(q + cv1)), vec2<i32>(0), lim_i);
  e_cam += 0.5 * dot(abs(textureLoad(pic0_tex, q0, 0).xyz - textureLoad(pic1_tex, q1, 0).xyz), vec3<f32>(0.33333334));
 }
 let w_still = clamp((e_cam - e_still - 0.008) / 0.020, 0.0, 1.0) * clamp((0.050 - e_still) / 0.025, 0.0, 1.0);
 let w_seed = 1.0 - w_still;
 prev_flow = vec4<f32>(cv0 * w_seed, cv1 * w_seed) / 16.0;
 has_prev_f = 1.0;
}
";
    }
    let k_list = kinds(i);
    let mut seen = std::collections::HashMap::new();
    let values: Vec<String> = k_list
        .iter()
        .map(|&k| {
            let j: usize = *seen.entry(k).and_modify(|j| *j += 1).or_insert(0);
            let c = ["x", "y", "z", "w"];
            match k {
                "img0" | "img1" | "wf0" | "wf1" | "flow" => format!("{k}.{}", c[j]),
                "f0" => format!("wf0.{}", c[j]),
                "f1" => format!("wf1.{}", c[j]),
                "prev_flow" => format!("prev_flow.{}", c[j]),
                "has_prev" => "has_prev_f".into(),
                "half" => "0.5".into(),
                "mask" => "mask".into(),
                "rig" | "rig_copy" => "rig".into(),
                "feat" if j < 4 => format!("fa.{}", c[j]),
                "feat" => format!("fb.{}", c[j - 4]),
                _ => unreachable!("unknown kind {k}"),
            }
        })
        .collect();
    let quads = k_list.len().div_ceil(4);
    if pad32 {
        out += "let o = (id.y * gw + id.x) * 2u;\n";
        let mut ws: [String; 8] = std::array::from_fn(|_| String::from("0u"));
        for q in 0..quads {
            ws[q] = format!(
                "pk(vec4<f32>({}), {q}u)",
                values[4 * q..4 * q + 4].join(", ")
            );
        }
        out += &format!(
            "dst[o] = vec4<u32>({}, {}, {}, {});\ndst[o + 1u] = vec4<u32>({}, {}, {}, {});\n",
            ws[0], ws[1], ws[2], ws[3], ws[4], ws[5], ws[6], ws[7]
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

/// Evaluates `flow_half`, `m_logit`, and `r_logit` on `(pw / 2, ph / 2)` for reference parity (`run_ycc_bufs`).
pub fn pack_half_wgsl() -> String {
    let mut out = String::from(HEADER)
        + "@group(0) @binding(4) var<storage, read> tmp0: array<vec4<f32>>;
@group(0) @binding(5) var<storage, read> tmp1: array<vec4<f32>>;
@group(0) @binding(6) var<storage, read> tmp2: array<vec4<f32>>;
@group(0) @binding(7) var<storage, read> tmp3: array<vec4<f32>>;
@group(0) @binding(8) var<storage, read_write> out_m: array<f32>;
@group(0) @binding(9) var<storage, read_write> out_r: array<f32>;
@group(0) @binding(10) var<storage, read_write> out_flow: array<vec4<f32>>;
";
    for j in 0..3 {
        out += &block_planes(j, false, true);
    }
    out += &block_planes(3, false, false);
    out += "@compute @workgroup_size(8, 8, 1)
fn main(
 @builtin(global_invocation_id) id: vec3<u32>,
 @builtin(workgroup_id) wg_id: vec3<u32>,
 @builtin(local_invocation_index) li: u32,
) {
let px_lo = f32(wg_id.x * 16u) + 0.5;
let py_lo = f32(wg_id.y * 16u) + 0.5;
let px_hi = f32(wg_id.x * 16u + 14u) + 0.5;
let py_hi = f32(wg_id.y * 16u + 14u) + 0.5;
";
    for j in 0..3 {
        out += &preload_block(j, false, "px_lo", "px_hi", "py_lo", "py_hi");
    }
    out += "workgroupBarrier();
let hw = p.pw / 2u;
let hh = p.ph / 2u;
if (id.x >= hw || id.y >= hh) { return; }
let px = f32(id.x * 2u) + 0.5;
let py = f32(id.y * 2u) + 0.5;
let fl = upflow0(px, py) * 16.0 + upflow1(px, py) * 8.0 + upflow2(px, py) * 4.0 + flow3(id.x, id.y) * 2.0;
let q3 = at3(id.x, id.y);
let idx = id.y * hw + id.x;
out_flow[idx] = fl;
out_m[idx] = tmp3[q3.x + 4u][q3.y];
out_r[idx] = tmp3[q3.x + 5u][q3.y];
}
";
    out
}

/// Evaluates `prev_flow_s16` `(pw/16, ph/16)` directly from `tmp0..3` at the exact 2x2 center cells `(8*gx + 3 + ox, 8*gy + 3 + oy)`.
pub fn prev_flow_down_wgsl() -> String {
    let mut out = String::from(HEADER)
        + "@group(0) @binding(4) var<storage, read> tmp0: array<vec4<f32>>;
@group(0) @binding(5) var<storage, read> tmp1: array<vec4<f32>>;
@group(0) @binding(6) var<storage, read> tmp2: array<vec4<f32>>;
@group(0) @binding(7) var<storage, read> tmp3: array<vec4<f32>>;
@group(0) @binding(11) var<storage, read_write> next_prev: array<vec4<f32>>;
";
    for j in 0..4 {
        out += &block_planes(j, false, false);
    }
    out += "@compute @workgroup_size(8, 8, 1)
fn main(@builtin(global_invocation_id) id: vec3<u32>) {
let gw = p.pw / 16u;
let gh = p.ph / 16u;
if (id.x >= gw || id.y >= gh) { return; }
let bx = id.x * 8u + 3u;
let by = id.y * 8u + 3u;
var acc = vec4<f32>(0.0);
for (var oy = 0u; oy < 2u; oy++) {
 for (var ox = 0u; ox < 2u; ox++) {
  let hx = bx + ox;
  let hy = by + oy;
  let px = f32(hx * 2u) + 0.5;
  let py = f32(hy * 2u) + 0.5;
  acc += upflow0(px, py) * 16.0 + upflow1(px, py) * 8.0 + upflow2(px, py) * 4.0 + flow3(hx, hy) * 2.0;
 }
}
next_prev[id.y * gw + id.x] = 0.25 * acc;
}
";
    out
}

/// Half-res flow decode + camera residual clamp + non-rigid attenuation (`8x8` workgroup):
/// - `cam_flow_img` (`rgba16f`, size `(w+1)/2 x (h+1)/2`): scaled full-pixel `(v0.xy, v1.xy)` directly from `tmp0..3`
/// - `nr_buf` (`f32`, size `(w+1)/2 * (h+1)/2`): per-half-res-pixel non-rigid attenuation factor for `pack_meta`.
pub fn pack_flow_wgsl() -> String {
    let mut out = String::from(HEADER)
        + "@group(0) @binding(0) var pic0_tex: texture_2d<f32>;
@group(0) @binding(1) var pic1_tex: texture_2d<f32>;
@group(0) @binding(4) var<storage, read> tmp0: array<vec4<f32>>;
@group(0) @binding(5) var<storage, read> tmp1: array<vec4<f32>>;
@group(0) @binding(6) var<storage, read> tmp2: array<vec4<f32>>;
@group(0) @binding(7) var<storage, read> tmp3: array<vec4<f32>>;
@group(0) @binding(8) var cam_flow_img: texture_storage_2d<rgba16float, write>;
@group(0) @binding(9) var<storage, read_write> nr_buf: array<f32>;
@group(0) @binding(10) var lin_samp: sampler;
";
    for j in 0..3 {
        out += &block_planes(j, false, true);
    }
    out += &block_planes(3, false, false);
    out += "@compute @workgroup_size(8, 8, 1)
fn main(
 @builtin(global_invocation_id) id: vec3<u32>,
 @builtin(workgroup_id) wg: vec3<u32>,
 @builtin(local_invocation_index) li: u32,
) {
let px_lo = f32(wg.x * 16u) + 0.5;
let py_lo = f32(wg.y * 16u) + 0.5;
let px_hi = f32(wg.x * 16u + 14u) + 0.5;
let py_hi = f32(wg.y * 16u + 14u) + 0.5;
";
    for j in 0..3 {
        out += &preload_block(j, false, "px_lo", "px_hi", "py_lo", "py_hi");
    }
    out += "workgroupBarrier();
let hx = id.x;
let hy = id.y;
let flow_w = (p.w + 1u) / 2u;
let flow_h = (p.h + 1u) / 2u;
if (hx >= flow_w || hy >= flow_h) { return; }
let px = f32(hx * 2u) + 0.5;
let py = f32(hy * 2u) + 0.5;
var fl = upflow0(px, py) * 16.0 + upflow1(px, py) * 8.0 + upflow2(px, py) * 4.0 + flow3(hx, hy) * 2.0;
var nr_scale = 1.0;
if (p.has_cam != 0u) {
 let cam_v0 = vec2<f32>(-0.5 * p.scale, -0.5 * p.unit);
 let cam_v1 = vec2<f32>(0.5 * p.scale, 0.5 * p.unit);
 let inv_sz = vec2<f32>(1.0 / f32(p.pw), 1.0 / f32(p.ph));
 let lim = vec2<f32>(f32(p.w - 1u), f32(p.h - 1u));
 let base_q = vec2<f32>(px, py);
 let q0 = base_q;
 let c0_center = textureSampleLevel(pic0_tex, lin_samp, (clamp(q0 + cam_v0, vec2<f32>(0.0), lim) + 0.5) * inv_sz, 0.0);
 let c1_center = textureSampleLevel(pic1_tex, lin_samp, (clamp(q0 + cam_v1, vec2<f32>(0.0), lim) + 0.5) * inv_sz, 0.0);
 var err_cam = dot(abs(c0_center - c1_center), vec4<f32>(0.25));
 var err_fl = dot(abs(textureSampleLevel(pic0_tex, lin_samp, (clamp(q0 + fl.xy, vec2<f32>(0.0), lim) + 0.5) * inv_sz, 0.0) - textureSampleLevel(pic1_tex, lin_samp, (clamp(q0 + fl.zw, vec2<f32>(0.0), lim) + 0.5) * inv_sz, 0.0)), vec4<f32>(0.25));
 let offs = array<vec2<f32>, 4>(
  vec2<f32>(-3.0, 0.0),
  vec2<f32>(3.0, 0.0),
  vec2<f32>(0.0, -3.0),
  vec2<f32>(0.0, 3.0)
 );
 for (var s = 0u; s < 4u; s++) {
  let q = base_q + offs[s];
  err_cam += dot(abs(textureSampleLevel(pic0_tex, lin_samp, (clamp(q + cam_v0, vec2<f32>(0.0), lim) + 0.5) * inv_sz, 0.0) - textureSampleLevel(pic1_tex, lin_samp, (clamp(q + cam_v1, vec2<f32>(0.0), lim) + 0.5) * inv_sz, 0.0)), vec4<f32>(0.25));
  err_fl += dot(abs(textureSampleLevel(pic0_tex, lin_samp, (clamp(q + fl.xy, vec2<f32>(0.0), lim) + 0.5) * inv_sz, 0.0) - textureSampleLevel(pic1_tex, lin_samp, (clamp(q + fl.zw, vec2<f32>(0.0), lim) + 0.5) * inv_sz, 0.0)), vec4<f32>(0.25));
 }
 err_cam *= 0.2;
 err_fl *= 0.2;
 let d0 = length(fl.xy - cam_v0);
 let d1 = length(fl.zw - cam_v1);
 let d_cam = max(d0, d1);
 let w_match = clamp((0.055 - err_cam) / 0.025, 0.0, 1.0);
 let w_beat = clamp(((err_fl - err_cam) - 0.002) / 0.012, 0.0, 1.0);
 let w_close = clamp((2.6 - d_cam) / 0.8, 0.0, 1.0) * clamp(((err_fl - err_cam) + 0.012) / 0.010, 0.0, 1.0);
 let w_cam = w_match * max(w_beat, w_close);
 fl = mix(fl, vec4<f32>(cam_v0, cam_v1), w_cam);
 let q3 = at3(hx, hy);
 let m_h = 1.0 / (1.0 + exp(-tmp3[q3.x + 4u][q3.y]));
 if (abs(m_h - 0.5) > 0.28) {
  let uc0_c = (clamp(base_q + cam_v0, vec2<f32>(0.0), lim) + 0.5) * inv_sz;
  let uc1_c = (clamp(base_q + cam_v1, vec2<f32>(0.0), lim) + 0.5) * inv_sz;
  let sa = textureLoad(pic0_tex, vec2<i32>(i32(hx * 2u), i32(hy * 2u)), 0).xyz;
  let sb = textureLoad(pic1_tex, vec2<i32>(i32(hx * 2u), i32(hy * 2u)), 0).xyz;
  let sd3 = abs(sa - sb);
  let sdf = max(sd3.x, max(sd3.y, sd3.z));
  let not_on_still = 1.0 - clamp((0.028 - sdf) / 0.014, 0.0, 1.0);
  let occ_b_still = dot(abs(textureSampleLevel(pic0_tex, lin_samp, uc1_c, 0.0) - c1_center), vec4<f32>(0.25));
  let occ_a_still = dot(abs(c0_center - textureSampleLevel(pic1_tex, lin_samp, uc0_c, 0.0)), vec4<f32>(0.25));
  let w_occ_a = clamp((m_h - 0.78) / 0.10, 0.0, 1.0) * clamp((0.035 - occ_b_still) / 0.020, 0.0, 1.0) * not_on_still;
  let w_occ_b = clamp((0.22 - m_h) / 0.10, 0.0, 1.0) * clamp((0.035 - occ_a_still) / 0.020, 0.0, 1.0) * not_on_still;
  fl = vec4<f32>(mix(fl.xy, cam_v0, w_occ_a), mix(fl.zw, cam_v1, w_occ_b));
 }
 let err_post = mix(err_fl, err_cam, w_cam);
 let pol = clamp((abs(m_h - 0.5) - 0.28) / 0.12, 0.0, 1.0);
 let non_rigid = clamp((err_post - 0.060) / 0.055, 0.0, 1.0) * (1.0 - pol);
 nr_scale = 1.0 - non_rigid;
}
textureStore(cam_flow_img, vec2<i32>(i32(hx), i32(hy)), fl * f32(p.cam_scale));
nr_buf[hy * flow_w + hx] = nr_scale;
}
";
    out
}

/// Full-res mask, residual, and fixed-stroke pack (`16x16` workgroup covering `32x16` pixels):
/// - `cam_meta_img` (`rgba8unorm`, size `w x h`): `(sigmoid(m), sigmoid(r) * nr, fb_trust=1.0, fixed_stroke)`
///   reading `pic0_tex.w` / `pic1_tex.w` precomputed luma, `tmp3` logits, and `nr_buf` from `pack_flow`.
pub fn pack_meta_wgsl() -> String {
    let cx = "(f32(px_x) + 0.5) * 0.5 - 0.5";
    let cy = "(f32(py_y) + 0.5) * 0.5 - 0.5";
    format!(
        "{HEADER}@group(0) @binding(0) var pic0_tex: texture_2d<f32>;
@group(0) @binding(1) var pic1_tex: texture_2d<f32>;
@group(0) @binding(7) var<storage, read> tmp3: array<vec4<f32>>;
@group(0) @binding(8) var<storage, read> nr_buf: array<f32>;
@group(0) @binding(9) var cam_meta_img: texture_storage_2d<rgba8unorm, write>;
@group(0) @binding(10) var lin_samp: sampler;
var<workgroup> sm_luma0: array<f32, 960>;
var<workgroup> sm_luma1: array<f32, 960>;
var<workgroup> sm_still_w: array<f32, 960>;
var<workgroup> sm_m: array<f32, 180>;
var<workgroup> sm_r: array<f32, 180>;
var<workgroup> sm_ev: array<f32, 612>;
// A thin stroke can change colour enough to lose the pack's RGB support.
// Keep it only where both projections miss the ink but correctly transport
// the background on each side. Bits 0 and 1 follow the two ridge normals.
fn stationary_ridge(x: vec2<i32>, step: vec2<i32>, a: f32, b: f32) -> u32 {{
 let reach = abs(step) + vec2<i32>(3);
 if (any(x < reach) || any(x + reach >= vec2<i32>(i32(p.w), i32(p.h)))) {{ return 0u; }}
 let f = a - textureLoad(pic1_tex, x + step, 0).w;
 let r = b - textureLoad(pic0_tex, x - step, 0).w;
 let sign_ink = sign(f);
 if (min(abs(f), sign_ink * r) <= 20.0 / 219.0) {{ return 0u; }}
 var bits = 0u;
 for (var axis = 0u; axis < 2u; axis++) {{
  let normal = select(vec2<i32>(0, 3), vec2<i32>(3, 0), axis == 1u);
  var fits = true;
  for (var side = -1; side <= 1; side += 2) {{
   let u = x + normal * side;
   let la = textureLoad(pic0_tex, u, 0).w;
   let lb = textureLoad(pic1_tex, u, 0).w;
   if (min(sign_ink * (a - la), sign_ink * (b - lb)) <= 12.0 / 219.0) {{
    fits = false;
    break;
   }}
   let df = la - textureLoad(pic1_tex, u + step, 0).w;
   let dr = lb - textureLoad(pic0_tex, u - step, 0).w;
   if (max(abs(df), abs(dr)) >= 12.0 / 219.0) {{
    fits = false;
    break;
   }}
  }}
  if (fits) {{ bits |= 1u << axis; }}
 }}
 return bits;
}}
fn on_run(i: u32, d: u32, axis: u32) -> bool {{
 let m = u32(sm_luma0[i]) & axis;
 let left = m & u32(sm_luma0[i - d]);
 let right = m & u32(sm_luma0[i + d]);
 return ((left & right) | (left & u32(sm_luma0[i - 2u * d])) | (right & u32(sm_luma0[i + 2u * d]))) != 0u;
}}
fn at3(x: u32, y: u32) -> vec2<u32> {{
let a = (y >> 1u) & 1u;
let b = (x >> 1u) & 1u;
let base = (((y >> 2u) + a) * ((p.pw / 2u) / 4u + 1u) + (x >> 2u) + b) * 24u + 6u * (2u * a + b);
return vec2<u32>(base, 2u * (y & 1u) + (x & 1u));
}}
@compute @workgroup_size(16, 16, 1)
fn main(
 @builtin(local_invocation_id) lid: vec3<u32>,
 @builtin(workgroup_id) wg: vec3<u32>,
 @builtin(local_invocation_index) li: u32,
) {{
let hw = p.pw / 2u;
let hh = p.ph / 2u;
let base_hx = i32(wg.x * 16u) - 1;
let base_hy = i32(wg.y * 8u) - 1;
if (li < 180u) {{
 let hx = u32(clamp(base_hx + i32(li % 18u), 0, i32(hw) - 1));
 let hy = u32(clamp(base_hy + i32(li / 18u), 0, i32(hh) - 1));
 let q3 = at3(hx, hy);
 sm_m[li] = tmp3[q3.x + 4u][q3.y];
 sm_r[li] = tmp3[q3.x + 5u][q3.y];
}}
for (var k = li; k < 960u; k += 256u) {{
 let lx = i32(k % 40u) - 4;
 let ly = i32(k / 40u) - 4;
 let sx = clamp(i32(wg.x * 32u) + lx, 0, i32(p.w) - 1);
 let sy = clamp(i32(wg.y * 16u) + ly, 0, i32(p.h) - 1);
 let a = textureLoad(pic0_tex, vec2<i32>(sx, sy), 0);
 let b = textureLoad(pic1_tex, vec2<i32>(sx, sy), 0);
 let d3 = abs(a.xyz - b.xyz);
 let df = max(d3.x, max(d3.y, d3.z));
 sm_luma0[k] = a.w;
 sm_luma1[k] = b.w;
 sm_still_w[k] = clamp((0.028 - df) / 0.014, 0.0, 1.0);
}}
workgroupBarrier();
for (var k = li; k < 612u; k += 256u) {{
 let tx = k % 34u + 3u;
 let ty = k / 34u + 3u;
 let idx = ty * 40u + tx;
 var cnt = 0.0;
 for (var oy = 0u; oy < 3u; oy++) {{
  for (var ox = 0u; ox < 3u; ox++) {{
   cnt += select(0.0, 1.0, sm_still_w[(ty + oy - 1u) * 40u + (tx + ox - 1u)] > 0.2142857);
  }}
 }}
 let conn = clamp((cnt - 2.5) / 1.5, 0.0, 1.0);
 let la = sm_luma0[idx];
 let lb = sm_luma1[idx];
 let va = la - 0.5 * (sm_luma0[(ty - 3u) * 40u + tx] + sm_luma0[(ty + 3u) * 40u + tx]);
 let vb = lb - 0.5 * (sm_luma1[(ty - 3u) * 40u + tx] + sm_luma1[(ty + 3u) * 40u + tx]);
 let ha = la - 0.5 * (sm_luma0[idx - 3u] + sm_luma0[idx + 3u]);
 let hb = lb - 0.5 * (sm_luma1[idx - 3u] + sm_luma1[idx + 3u]);
 let sv = select(0.0, min(abs(va), abs(vb)), va * vb > 0.0);
 let sh = select(0.0, min(abs(ha), abs(hb)), ha * hb > 0.0);
 let hp = clamp((max(sv, sh) - 0.08) / 0.05, 0.0, 1.0);
 sm_ev[k] = sm_still_w[idx] * conn * hp;
}}
workgroupBarrier();
// Every luma neighbourhood has been read. Reuse that tile for the run
// directions to keep the workgroup below 16 KiB, including on mobile GPUs.
let step = vec2<i32>(round(vec2<f32>(p.scale, p.unit)));
for (var k = li; k < 960u; k += 256u) {{
 let a = sm_luma0[k];
 let b = sm_luma1[k];
 var ridge = 0u;
 if (p.has_cam != 0u && any(step != vec2<i32>(0)) && abs(a - b) < 12.0 / 219.0) {{
  let x = vec2<i32>(wg.xy * vec2<u32>(32, 16) + vec2<u32>(k % 40u, k / 40u)) - 4;
  ridge = stationary_ridge(x, step, a, b);
 }}
 sm_luma0[k] = f32(ridge);
}}
workgroupBarrier();
let py_y = wg.y * 16u + lid.y;
if (py_y >= p.h) {{ return; }}
let flow_w = (p.w + 1u) / 2u;
let inv_sz = vec2<f32>(1.0 / f32(p.pw), 1.0 / f32(p.ph));
let lim = vec2<f32>(f32(p.w - 1u), f32(p.h - 1u));
let cam_step = vec2<f32>(p.scale, p.unit);
for (var col = 0u; col < 2u; col++) {{
 let lx_p = lid.x + col * 16u;
 let px_x = wg.x * 32u + lx_p;
 if (px_x >= p.w) {{ continue; }}
 var ev_max = 0.0;
 for (var oy = 0u; oy < 3u; oy++) {{
  for (var ox = 0u; ox < 3u; ox++) {{
   ev_max = max(ev_max, sm_ev[(lid.y + oy) * 34u + (lx_p + ox)]);
  }}
 }}
 let still_c = sm_still_w[(lid.y + 4u) * 40u + (lx_p + 4u)];
 var fixed_stroke = ev_max * still_c;
 if (p.has_cam != 0u && ev_max > 1e-3) {{
  let pf = vec2<f32>(f32(px_x), f32(py_y));
  let a0 = textureLoad(pic0_tex, vec2<i32>(i32(px_x), i32(py_y)), 0).xyz;
  let b0 = textureLoad(pic1_tex, vec2<i32>(i32(px_x), i32(py_y)), 0).xyz;
  let uf = (clamp(pf + cam_step, vec2<f32>(0.0), lim) + 0.5) * inv_sz;
  let ub = (clamp(pf - cam_step, vec2<f32>(0.0), lim) + 0.5) * inv_sz;
  let df_v = abs(a0 - textureSampleLevel(pic1_tex, lin_samp, uf, 0.0).xyz);
  let db_v = abs(b0 - textureSampleLevel(pic0_tex, lin_samp, ub, 0.0).xyz);
  // A clipped sample beyond the visible picture is not evidence of a fixed stroke.
  let valid_fwd = all(pf + cam_step >= vec2<f32>(0.0)) && all(pf + cam_step <= lim);
  let valid_bwd = all(pf - cam_step >= vec2<f32>(0.0)) && all(pf - cam_step <= lim);
  let e_fwd = select(0.0, max(df_v.x, max(df_v.y, df_v.z)), valid_fwd);
  let e_bwd = select(0.0, max(db_v.x, max(db_v.y, db_v.z)), valid_bwd);
  // Either direction the camera fails to explain marks the stroke: inside a stroke wider than the
  // step one of the two lands on the same stroke, so `min` missed 5-8 px credits.
  let e_move = max(e_fwd, e_bwd);
  // Stillness is judged against what the camera would cost: white credits shimmer 6-10 levels
  // with compression, past the fixed 7-level ramp, while the pan misses them by 150 and more.
  let d_c = abs(a0 - b0);
  let still_rel = clamp((0.25 * e_move - max(d_c.x, max(d_c.y, d_c.z))) / (0.125 * e_move + 1e-6), 0.0, 1.0);
  fixed_stroke = ev_max * max(still_c, still_rel) * clamp((e_move - 0.030) / 0.030, 0.0, 1.0);
 }}
 let centre = (lid.y + 4u) * 40u + lx_p + 4u;
 if (sm_luma0[centre] != 0.0 && (on_run(centre, 1u, 1u) || on_run(centre, 40u, 2u)
     || on_run(centre, 39u, 3u) || on_run(centre, 41u, 3u))) {{
  fixed_stroke = 1.0;
 }}
 {corners_str}let lx0 = u32(i32(x0) - base_hx);
 let lx1 = u32(i32(x1) - base_hx);
 let ly0 = u32(i32(y0) - base_hy);
 let ly1 = u32(i32(y1) - base_hy);
 let i00 = ly0 * 18u + lx0;
 let i01 = ly0 * 18u + lx1;
 let i10 = ly1 * 18u + lx0;
 let i11 = ly1 * 18u + lx1;
 let ml = mix(mix(sm_m[i00], sm_m[i01], tx), mix(sm_m[i10], sm_m[i11], tx), ty);
 let rl = mix(mix(sm_r[i00], sm_r[i01], tx), mix(sm_r[i10], sm_r[i11], tx), ty);
 let m_sig = 1.0 / (1.0 + exp(-ml));
 let r_sig = 1.0 / (1.0 + exp(-rl));
 let r_out = r_sig * nr_buf[(py_y / 2u) * flow_w + (px_x / 2u)];
 textureStore(cam_meta_img, vec2<i32>(i32(px_x), i32(py_y)), vec4<f32>(m_sig, r_out, 1.0, fixed_stroke));
}}
}}
",
        corners_str = corners(cx, cy, "(p.pw / 2u)", "(p.ph / 2u)")
    )
}

/// Fused `head.cnn3` (`16->16, k=2, s=1, pad=1`) + `pack_feat`, reading packed INT8 `head.cnn2.a`
/// and writing directly to optimal-tiled `rgba16float` `feat_out`.
pub fn head_cnn3_img_wgsl() -> String {
    let mut s = format!(
        "{HEADER}@group(0) @binding(0) var<storage, read> src: array<vec4<u32>>;
@group(0) @binding(1) var<storage, read> wts: array<u32>;
@group(0) @binding(2) var feat_out: texture_storage_2d<rgba16float, write>;
var<workgroup> sm_in: array<vec4<u32>, 153>;
var<workgroup> sm_wt: array<u32, 288>;
@compute @workgroup_size(16, 8, 1)
fn main(
 @builtin(global_invocation_id) id: vec3<u32>,
 @builtin(workgroup_id) wg: vec3<u32>,
 @builtin(local_invocation_id) l: vec3<u32>,
 @builtin(local_invocation_index) li: u32,
) {{
 let iw = p.pw / 2u;
 let ih = p.ph / 2u;
 for (var i = li; i < 288u; i += 128u) {{
  sm_wt[i] = wts[i];
 }}
 let tx0 = i32(wg.x * 16u) - 1;
 let ty0 = i32(wg.y * 8u) - 1;
 for (var i = li; i < 153u; i += 128u) {{
  let lx = i % 17u;
  let ly = i / 17u;
  let gx = tx0 + i32(lx);
  let gy = ty0 + i32(ly);
  let inside = gx >= 0 && gx < i32(iw) && gy >= 0 && gy < i32(ih);
  sm_in[i] = select(vec4<u32>(0u), src[select(0u, u32(gy) * iw + u32(gx), inside)], inside);
 }}
 workgroupBarrier();
 let ow = iw + 1u;
 let oh = ih + 1u;
 if (id.x >= ow || id.y >= oh) {{ return; }}
 var a0 = vec4<i32>(0);
 var a1 = vec4<i32>(0);
 var a2 = vec4<i32>(0);
 var a3 = vec4<i32>(0);
"
    );
    for ky in 0..2u32 {
        for kx in 0..2u32 {
            let tap = ky * 2 + kx;
            let w_tap = tap * 64;
            s += &format!(" {{\n  let v = sm_in[(l.y + {ky}u) * 17u + (l.x + {kx}u)];\n");
            for (q, comp) in ["x", "y", "z", "w"].iter().enumerate() {
                let wi = w_tap + (q as u32) * 16;
                s += &format!("  let v{q} = v.{comp};\n");
                for j in 0..4u32 {
                    let b0 = wi + 4 * j;
                    s += &format!(
                        "  a{j} += vec4<i32>(dot4I8Packed(sm_wt[{b0}u], v{q}), dot4I8Packed(sm_wt[{b1}u], v{q}), dot4I8Packed(sm_wt[{b2}u], v{q}), dot4I8Packed(sm_wt[{b3}u], v{q}));\n",
                        b1 = b0 + 1,
                        b2 = b0 + 2,
                        b3 = b0 + 3,
                    );
                }
            }
            s += " }\n";
        }
    }
    for j in 0..4u32 {
        let m_off = 256 + 4 * j;
        let b_off = 272 + 4 * j;
        s += &format!(
            " let mult{j} = vec4<f32>(bitcast<f32>(sm_wt[{m0}u]), bitcast<f32>(sm_wt[{m1}u]), bitcast<f32>(sm_wt[{m2}u]), bitcast<f32>(sm_wt[{m3}u]));
 let bias{j} = vec4<f32>(bitcast<f32>(sm_wt[{b0}u]), bitcast<f32>(sm_wt[{b1}u]), bitcast<f32>(sm_wt[{b2}u]), bitcast<f32>(sm_wt[{b3}u]));
 let y{j} = vec4<f32>(a{j}) * mult{j} + bias{j};\n",
            m0 = m_off,
            m1 = m_off + 1,
            m2 = m_off + 2,
            m3 = m_off + 3,
            b0 = b_off,
            b1 = b_off + 1,
            b2 = b_off + 2,
            b3 = b_off + 3,
        );
    }
    s += " let px2 = id.x * 2u;
 let py2 = id.y * 2u;
 if (px2 < p.pw && py2 < p.ph) {
  textureStore(feat_out, vec2<i32>(i32(px2), i32(py2)), y0);
 }
 if (id.x > 0u && px2 - 1u < p.pw && py2 < p.ph) {
  textureStore(feat_out, vec2<i32>(i32(px2 - 1u), i32(py2)), y1);
 }
 if (px2 < p.pw && id.y > 0u && py2 - 1u < p.ph) {
  textureStore(feat_out, vec2<i32>(i32(px2), i32(py2 - 1u)), y2);
 }
 if (id.x > 0u && px2 - 1u < p.pw && id.y > 0u && py2 - 1u < p.ph) {
  textureStore(feat_out, vec2<i32>(i32(px2 - 1u), i32(py2 - 1u)), y3);
 }
}
";
    s
}

/// The twenty-one CamFlow passes: colour, input0..3 (int8), input0..3_fp32, pack_half, prev_flow_down, pack_flow, pack_meta, colour_yuv, pack_feat, colour_yuv_head0, head_cnn3_img, input0..3_p32.
pub fn passes() -> [(String, String); 21] {
    let mut v = vec![("colour".to_owned(), colour_wgsl())];
    v.extend((0..4).map(|i| (format!("input{i}"), input_wgsl(i, false, false))));
    v.extend((0..4).map(|i| (format!("input{i}_fp32"), input_wgsl(i, true, false))));
    v.push(("pack_half".into(), pack_half_wgsl()));
    v.push(("prev_flow_down".into(), prev_flow_down_wgsl()));
    v.push(("pack_flow".into(), pack_flow_wgsl()));
    v.push(("pack_meta".into(), pack_meta_wgsl()));
    v.push(("colour_yuv".into(), colour_yuv_wgsl()));
    v.push(("pack_feat".into(), pack_feat_wgsl()));
    v.push(("colour_yuv_head0".into(), colour_yuv_head0_wgsl()));
    v.push(("head_cnn3_img".into(), head_cnn3_img_wgsl()));
    v.extend((0..4).map(|i| (format!("input{i}_p32"), input_wgsl(i, false, true))));
    v.try_into().unwrap()
}
