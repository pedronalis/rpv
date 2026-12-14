//! WGSL compute passes between the files of the `CamFlow v1` bundle (`camflow-v1.json`;
//! reference `lab/nn/camflow/camflow_ref.py`): `colour`, `colour_yuv`, `input0..3` (packed INT8 codes
//! and FP32 fallback), `pack_half`, `prev_flow_down`, and `pack_img`.

/// Block grids: block `i` operates at stride `SCALES[i]` (`16, 8, 4, 2`).
pub const SCALES: [u32; 4] = [16, 8, 4, 2];

/// Block 0's input channel kinds (20 channels = 5 quads).
pub const KINDS0: [&str; 20] = [
    "img0", "img0", "img0", "has_prev", "img1", "img1", "img1", "half", "f0", "f0", "f0", "f0",
    "f1", "f1", "f1", "f1", "prev_flow", "prev_flow", "prev_flow", "prev_flow",
];

/// Blocks 1..3 input channel kinds (28 channels = 7 quads).
pub const KINDS: [&str; 28] = [
    "img0", "img0", "img0", "rig", "img1", "img1", "img1", "mask", "wf0", "wf0", "wf0", "wf0",
    "wf1", "wf1", "wf1", "wf1", "feat", "feat", "feat", "feat", "feat", "feat", "feat",
    "rig_copy", "flow", "flow", "flow", "flow",
];

/// Baked channel order of CamFlow block `i`'s input.
pub fn kinds(i: usize) -> &'static [&'static str] {
    if i == 0 { &KINDS0 } else { &KINDS }
}

const HEADER: &str = "struct P {
 w: u32, h: u32, pw: u32, ph: u32,
 zero: u32, has_prev: u32, matrix: u32, full: u32,
 cx: u32, cy: u32, scale: f32, unit: f32,
 cam_scale: u32, out_w: u32, out_h: u32, _pad: u32,
}
var<immediate> p: P;
fn nc(x: f32) -> f32 { return bitcast<f32>(bitcast<u32>(x) ^ p.zero); }
fn nc4(x: vec4<f32>) -> vec4<f32> { return bitcast<vec4<f32>>(bitcast<vec4<u32>>(x) ^ vec4<u32>(p.zero)); }
fn mix1(a: f32, b: f32, t: f32) -> f32 { return nc(a * (1.0 - t)) + nc(b * t); }
fn mix4(a: vec4<f32>, b: vec4<f32>, t: f32) -> vec4<f32> { return nc4(a * (1.0 - t)) + nc4(b * t); }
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
    s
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
        // Channel map in camflow_export.py (`out_ch=13`, 52 channels per phase, 13 vec4s per phase):
        // ch0..3 -> sub = q.y (`vec4` at q.x + sub)
        // ch4 (mask) -> tmp[q.x + 4][q.y]
        // ch5 (rig) -> tmp[q.x + 5][q.y]
        // ch6..12 (feat[0..7]) -> d = 24 + 7*sub + c -> tmp[q.x + (d >> 2)][d & 3]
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

fn preload_block(j: usize, full: bool, px_lo: &str, px_hi: &str, py_lo: &str, py_hi: &str) -> String {
    let s = SCALES[j];
    let (w, h) = (format!("(p.pw / {s}u)"), format!("(p.ph / {s}u)"));
    let mut s_out = format!(
        "{{
let lx = u32(clamp(i32(floor((f32({px_lo}) + 0.5) / {s}.0 - 0.5)), 0, i32({w} - 1u)));
let ly = u32(clamp(i32(floor((f32({py_lo}) + 0.5) / {s}.0 - 0.5)), 0, i32({h} - 1u)));
let hx = u32(min(max(i32(floor((f32({px_hi}) + 0.5) / {s}.0 - 0.5)) + 1, 0), i32({w} - 1u)));
let hy = u32(min(max(i32(floor((f32({py_hi}) + 0.5) / {s}.0 - 0.5)) + 1, 0), i32({h} - 1u)));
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

/// Colour pass from YCbCr float buffer (binding 11 -> binding 10), edge-replicated to `(pw, ph)`.
pub fn colour_wgsl() -> String {
    format!(
        "{HEADER}@group(0) @binding(11) var<storage, read> src: array<vec4<f32>>;
@group(0) @binding(10) var<storage, read_write> dst: array<vec4<f32>>;
@compute @workgroup_size(8, 8, 1)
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
dst[id.y * p.pw + id.x] = o;
}}
",
        ycc_to_rgb_expr()
    )
}

/// Fused Y/UV decoded image read + Colour conversion into `RGB[k]` (supports `cam_scale == 2` /2 downscale).
pub fn colour_yuv_wgsl() -> String {
    format!(
        "{HEADER}@group(0) @binding(0) var luma: texture_2d<f32>;
@group(0) @binding(1) var chroma: texture_2d<f32>;
@group(0) @binding(2) var<storage, read_write> dst: array<vec4<f32>>;
@compute @workgroup_size(8, 8, 1)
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
dst[id.y * p.pw + id.x] = o;
}}
",
        ycc_to_rgb_expr()
    )
}

/// Block `i` input pass (`0..=3`), optionally outputting packed INT8 codes (`!fp32`) or unquantised floats (`fp32`).
#[allow(clippy::needless_range_loop)]
pub fn input_wgsl(i: usize, fp32: bool) -> String {
    let s = SCALES[i];
    let dst_ty = if fp32 { "vec4<f32>" } else { "u32" };
    let mut out = String::from(HEADER) + &bindings(i, dst_ty);
    out += "@group(0) @binding(9) var<storage, read> prm: array<vec4<f32>>;
@group(0) @binding(2) var<storage, read> feat0s: array<vec4<f32>>;
@group(0) @binding(3) var<storage, read> feat1s: array<vec4<f32>>;
";
    if i == 0 {
        out += "@group(0) @binding(7) var<storage, read> prev_flows: array<vec4<f32>>;\n";
    }
    out += &planes(true);
    if i == 0 {
        out += "fn pf_at(x: u32, y: u32) -> vec4<f32> { return prev_flows[y * (p.pw / 16u) + x] / 16.0; }\n";
        out += &bil4("bil_pf", "pf_at", "px", "py", "(p.pw / 16u)", "(p.ph / 16u)");
    } else {
        for j in 0..i {
            out += &block_planes(j, j + 1 == i, true);
        }
    }
    if fp32 {
        out += "fn pk(v: vec4<f32>, q: u32) -> vec4<f32> {
return nc4((nc4(v * prm[2u * q])) / prm[2u * q + 1u]);
}
";
    } else {
        out += "fn pk(v: vec4<f32>, q: u32) -> u32 {
let c = vec4<i32>(clamp(round((v * prm[2u * q]) / prm[2u * q + 1u]), vec4<f32>(-127.0), vec4<f32>(127.0)));
return (bitcast<u32>(c.x) & 0xffu) | ((bitcast<u32>(c.y) & 0xffu) << 8u) | ((bitcast<u32>(c.z) & 0xffu) << 16u)
  | (bitcast<u32>(c.w) << 24u);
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
    let wt = "0.25";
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
var mask = 0.0;
var rig = 0.0;
var fa = vec4<f32>(0.0);
var fb = vec4<f32>(0.0);
var flow = vec4<f32>(0.0);
"
    );
    for (n, (oy, ox)) in [(0u32, 0u32), (0, 1), (1, 0), (1, 1)].into_iter().enumerate() {
        out += &format!(
            "let x{n} = id.x * {s}u + {}u;\nlet y{n} = id.y * {s}u + {}u;\n",
            base + ox,
            base + oy
        );
        if i == 0 {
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
        for j in 0..i {
            out += &format!(
                "fl{n} = fl{n} + upflow{j}(px{n}, py{n}) * {}.0;\n",
                SCALES[j]
            );
        }
        out += &format!(
            "let m{n} = upm{}(px{n}, py{n});
let ax{n} = px{n} + fl{n}.x;
let ay{n} = py{n} + fl{n}.y;
let bx{n} = px{n} + fl{n}.z;
let by{n} = py{n} + fl{n}.w;
img0 = img0 + {wt} * bil_pic0(ax{n}, ay{n});
img1 = img1 + {wt} * bil_pic1(bx{n}, by{n});
wf0 = wf0 + {wt} * bil_feat0(ax{n}, ay{n});
wf1 = wf1 + {wt} * bil_feat1(bx{n}, by{n});
mask = mask + {wt} * m{n}.m;
rig = rig + {wt} * m{n}.r;
fa = fa + {wt} * m{n}.fa;
fb = fb + {wt} * m{n}.fb;
flow = flow + {wt} * (fl{n} / {s}.0);
",
            i - 1
        );
    }
    if i == 0 {
        out += "var prev_flow = vec4<f32>(0.0);
var has_prev_f = 0.0;
if (p.has_prev != 0u) {
 let pf = pf_at(id.x, id.y);
 prev_flow = bil_pf(f32(id.x) - (pf.z - pf.x), f32(id.y) - (pf.w - pf.y));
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
    out += &format!("let o = (id.y * gw + id.x) * {quads}u;\n");
    for q in 0..quads {
        out += &format!(
            "dst[o + {q}u] = pk(vec4<f32>({}), {q}u);\n",
            values[4 * q..4 * q + 4].join(", ")
        );
    }
    out + "}\n"
}

/// Evaluates `flow_half`, `m_logit`, and `r_logit` on `(pw / 2, ph / 2)` at full-res centers `(2x + 0.5, 2y + 0.5)`.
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
let fl = nc4(upflow0(px, py) * 16.0) + nc4(upflow1(px, py) * 8.0) + nc4(upflow2(px, py) * 4.0) + nc4(flow3(id.x, id.y) * 2.0);
let q3 = at3(id.x, id.y);
let idx = id.y * hw + id.x;
out_flow[idx] = fl;
out_m[idx] = tmp3[q3.x + 4u][q3.y];
out_r[idx] = tmp3[q3.x + 5u][q3.y];
}
";
    out
}

/// Downsamples half-res `flow_half` `(pw/2, ph/2)` -> `prev_flow_s16` `(pw/16, ph/16)` by averaging
/// the exact 2x2 center cells `(8*gx + 3 + ox, 8*gy + 3 + oy)` (matches `F.interpolate(..., align_corners=False)`).
pub fn prev_flow_down_wgsl() -> String {
    format!(
        "{HEADER}@group(0) @binding(10) var<storage, read> flow_half: array<vec4<f32>>;
@group(0) @binding(11) var<storage, read_write> next_prev: array<vec4<f32>>;
@compute @workgroup_size(8, 8, 1)
fn main(@builtin(global_invocation_id) id: vec3<u32>) {{
let gw = p.pw / 16u;
let gh = p.ph / 16u;
if (id.x >= gw || id.y >= gh) {{ return; }}
let hw = p.pw / 2u;
let bx = id.x * 8u + 3u;
let by = id.y * 8u + 3u;
let v = 0.25 * (
  flow_half[by * hw + bx] + flow_half[by * hw + bx + 1u] +
  flow_half[(by + 1u) * hw + bx] + flow_half[(by + 1u) * hw + bx + 1u]
);
next_prev[id.y * gw + id.x] = v;
}}
"
    )
}

/// Packs GPU textures consumed by 165 Hz `motion.wgsl`:
/// - `cam_flow_img` (`rgba16f`, size `(w+1)/2 x (h+1)/2`): scaled full-pixel `(v0.xy, v1.xy)`
/// - `cam_meta_img` (`rgba8unorm`, size `w x h`): `(sigmoid(m), sigmoid(r), fb_trust=1.0, fixed_stroke)`
///   using 16x16 workgroup SMEM for radius-3 4-tap contrast + 3x3 connected stillness `fixed_stroke`.
pub fn pack_img_wgsl() -> String {
    let mut out = String::from(HEADER)
        + "@group(0) @binding(0) var<storage, read> pic0s: array<vec4<f32>>;
@group(0) @binding(1) var<storage, read> pic1s: array<vec4<f32>>;
@group(0) @binding(2) var<storage, read> in_m: array<f32>;
@group(0) @binding(3) var<storage, read> in_r: array<f32>;
@group(0) @binding(4) var<storage, read> in_flow: array<vec4<f32>>;
@group(0) @binding(5) var cam_flow_img: texture_storage_2d<rgba16float, write>;
@group(0) @binding(6) var cam_meta_img: texture_storage_2d<rgba8unorm, write>;
var<workgroup> sm_luma0: array<f32, 256>;
var<workgroup> sm_luma1: array<f32, 256>;
var<workgroup> sm_still: array<f32, 256>;
var<workgroup> sm_still_w: array<f32, 256>;
var<workgroup> sm_ev: array<f32, 100>;
";
    out += "fn m_at(x: u32, y: u32) -> f32 { return in_m[y * (p.pw / 2u) + x]; }
fn r_at(x: u32, y: u32) -> f32 { return in_r[y * (p.pw / 2u) + x]; }
";
    let cx = "(f32(id.x) + 0.5) * 0.5 - 0.5";
    let cy = "(f32(id.y) + 0.5) * 0.5 - 0.5";
    out += &format!(
        "@compute @workgroup_size(8, 8, 1)
fn main(
 @builtin(global_invocation_id) id: vec3<u32>,
 @builtin(local_invocation_id) lid: vec3<u32>,
 @builtin(workgroup_id) wg: vec3<u32>,
 @builtin(local_invocation_index) li: u32,
) {{
// Preload 16x16 luma + stillness tile with halo of 4 pixels around this 8x8 workgroup
for (var k = li; k < 256u; k += 64u) {{
 let lx = i32(k % 16u) - 4;
 let ly = i32(k / 16u) - 4;
 let sx = u32(clamp(i32(wg.x * 8u) + lx, 0, i32(p.w) - 1));
 let sy = u32(clamp(i32(wg.y * 8u) + ly, 0, i32(p.h) - 1));
 let a = clamp(pic0s[sy * p.pw + sx].xyz, vec3<f32>(0.0), vec3<f32>(1.0));
 let b = clamp(pic1s[sy * p.pw + sx].xyz, vec3<f32>(0.0), vec3<f32>(1.0));
 let df = max(abs(a.x - b.x), max(abs(a.y - b.y), abs(a.z - b.z)));
 sm_luma0[k] = 0.25 * a.x + 0.5 * a.y + 0.25 * a.z;
 sm_luma1[k] = 0.25 * b.x + 0.5 * b.y + 0.25 * b.z;
 sm_still[k] = select(0.0, 1.0, df < 0.025);
 sm_still_w[k] = clamp((0.028 - df) / 0.014, 0.0, 1.0);
}}
workgroupBarrier();
// Compute raw edge contrast ev across inner 10x10 region (halo 1 around 8x8 for 3x3 dilation)
for (var k = li; k < 100u; k += 64u) {{
 let tx = k % 10u + 3u;
 let ty = k / 10u + 3u;
 let idx = ty * 16u + tx;
 var cnt = 0.0;
 for (var oy = 0u; oy < 3u; oy++) {{
  for (var ox = 0u; ox < 3u; ox++) {{
   cnt += sm_still[(ty + oy - 1u) * 16u + (tx + ox - 1u)];
  }}
 }}
 let conn = clamp((cnt - 2.5) / 1.5, 0.0, 1.0);
 let la = sm_luma0[idx];
 let lb = sm_luma1[idx];
 let va = la - 0.5 * (sm_luma0[(ty - 3u) * 16u + tx] + sm_luma0[(ty + 3u) * 16u + tx]);
 let vb = lb - 0.5 * (sm_luma1[(ty - 3u) * 16u + tx] + sm_luma1[(ty + 3u) * 16u + tx]);
 let ha = la - 0.5 * (sm_luma0[idx - 3u] + sm_luma0[idx + 3u]);
 let hb = lb - 0.5 * (sm_luma1[idx - 3u] + sm_luma1[idx + 3u]);
 let sv = select(0.0, min(abs(va), abs(vb)), va * vb > 0.0);
 let sh = select(0.0, min(abs(ha), abs(hb)), ha * hb > 0.0);
 let hp = clamp((max(sv, sh) - 0.08) / 0.05, 0.0, 1.0);
 sm_ev[k] = sm_still_w[idx] * conn * hp;
}}
workgroupBarrier();
if (id.x >= p.w || id.y >= p.h) {{ return; }}
var ev_max = 0.0;
for (var oy = 0u; oy < 3u; oy++) {{
 for (var ox = 0u; ox < 3u; ox++) {{
  ev_max = max(ev_max, sm_ev[(lid.y + oy) * 10u + (lid.x + ox)]);
 }}
}}
let still_c = sm_still_w[(lid.y + 4u) * 16u + (lid.x + 4u)];
let fixed_stroke = ev_max * still_c;

{}let m00 = m_at(x0, y0); let m01 = m_at(x1, y0); let m10 = m_at(x0, y1); let m11 = m_at(x1, y1);
let ml = (m00 * (1.0 - tx) + m01 * tx) * (1.0 - ty) + (m10 * (1.0 - tx) + m11 * tx) * ty;
let r00 = r_at(x0, y0); let r01 = r_at(x1, y0); let r10 = r_at(x0, y1); let r11 = r_at(x1, y1);
let rl = (r00 * (1.0 - tx) + r01 * tx) * (1.0 - ty) + (r10 * (1.0 - tx) + r11 * tx) * ty;
let m_sig = 1.0 / (1.0 + exp(-ml));
let r_sig = 1.0 / (1.0 + exp(-rl));
textureStore(cam_meta_img, vec2<i32>(id.xy), vec4<f32>(m_sig, r_sig, 1.0, fixed_stroke));

let flow_w = (p.w + 1u) / 2u;
let flow_h = (p.h + 1u) / 2u;
if (id.x < flow_w && id.y < flow_h) {{
 let f_out = in_flow[id.y * (p.pw / 2u) + id.x] * f32(p.cam_scale);
 textureStore(cam_flow_img, vec2<i32>(id.xy), f_out);
}}
}}
",
        corners(cx, cy, "(p.pw / 2u)", "(p.ph / 2u)")
    );
    out
}

/// The thirteen CamFlow passes: colour, input0..3 (int8), input0..3_fp32, pack_half, prev_flow_down, pack_img, colour_yuv.
pub fn passes() -> [(String, String); 13] {
    let mut v = vec![("colour".to_owned(), colour_wgsl())];
    v.extend((0..4).map(|i| (format!("input{i}"), input_wgsl(i, false))));
    v.extend((0..4).map(|i| (format!("input{i}_fp32"), input_wgsl(i, true))));
    v.push(("pack_half".into(), pack_half_wgsl()));
    v.push(("prev_flow_down".into(), prev_flow_down_wgsl()));
    v.push(("pack_img".into(), pack_img_wgsl()));
    v.push(("colour_yuv".into(), colour_yuv_wgsl()));
    v.try_into().unwrap()
}
