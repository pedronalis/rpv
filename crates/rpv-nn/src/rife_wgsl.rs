//! WGSL of the passes between the files of the RIFE bundle (`lab/nn/FORMAT.md`, "RIFE bundle"; reference
//! `lab/nn/rife/rife_ref.py`): the colour pass, the five block input passes and the final pass. Shared by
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
//! destination, 11 the colour pass's source (the restored picture, one quad per pixel, `w` x `h`), and the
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

const HEADER: &str = "struct P { w: u32, h: u32, pw: u32, ph: u32, zero: u32 }
var<immediate> p: P;
fn nc(x: f32) -> f32 { return bitcast<f32>(bitcast<u32>(x) ^ p.zero); }
fn nc4(x: vec4<f32>) -> vec4<f32> { return bitcast<vec4<f32>>(bitcast<vec4<u32>>(x) ^ vec4<u32>(p.zero)); }
fn mix1(a: f32, b: f32, t: f32) -> f32 { return nc(a * (1.0 - t)) + nc(b * t); }
fn mix4(a: vec4<f32>, b: vec4<f32>, t: f32) -> vec4<f32> { return nc4(a * (1.0 - t)) + nc4(b * t); }
";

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
    s
}

/// Block j's decoded values on its grid and their upsampling `up_j(p) = bil(values, (p + 0.5) / s_j - 0.5)`:
/// `upflow{j}` (the 4 flow channels), with `full` also `upm{j}` (mask and the 8 features).
fn block_planes(j: usize, full: bool) -> String {
    let s = SCALES[j];
    let (w, h) = (format!("(p.pw / {s}u)"), format!("(p.ph / {s}u)"));
    let (cx, cy) = (
        format!("(px + 0.5) / {s}.0 - 0.5"),
        format!("(py + 0.5) / {s}.0 - 0.5"),
    );
    // Grid pixel (y, x): i = y & 1, a = (y >> 1) & 1, row (y >> 2) + a (columns alike), P = 2 a + b,
    // sub = 2 i + j; flow quad 13 P + sub, mask quad 13 P + 4 (component sub), features 13 P + 5 + 2 sub, + 1.
    let mut out = format!(
        "fn at{j}(x: u32, y: u32) -> vec2<u32> {{
let a = (y >> 1u) & 1u;
let b = (x >> 1u) & 1u;
let base = (((y >> 2u) + a) * ({w} / 4u + 1u) + (x >> 2u) + b) * 52u + 13u * (2u * a + b);
return vec2<u32>(base, 2u * (y & 1u) + (x & 1u));
}}
fn flow{j}(x: u32, y: u32) -> vec4<f32> {{ let q = at{j}(x, y); return tmp{j}[q.x + q.y]; }}
"
    );
    out += &bil4(&format!("upflow{j}"), &format!("flow{j}"), &cx, &cy, &w, &h);
    if full {
        out += &format!(
            "struct M{j} {{ m: f32, fa: vec4<f32>, fb: vec4<f32> }}
fn mf{j}(x: u32, y: u32) -> M{j} {{
let q = at{j}(x, y);
return M{j}(tmp{j}[q.x + 4u][q.y], tmp{j}[q.x + 5u + 2u * q.y], tmp{j}[q.x + 6u + 2u * q.y]);
}}
fn upm{j}(px: f32, py: f32) -> M{j} {{
{}let v00 = mf{j}(x0, y0);
let v01 = mf{j}(x1, y0);
let v10 = mf{j}(x0, y1);
let v11 = mf{j}(x1, y1);
return M{j}(mix1(mix1(v00.m, v01.m, tx), mix1(v10.m, v11.m, tx), ty),
  mix4(mix4(v00.fa, v01.fa, tx), mix4(v10.fa, v11.fa, tx), ty),
  mix4(mix4(v00.fb, v01.fb, tx), mix4(v10.fb, v11.fb, tx), ty));
}}
",
            corners(&cx, &cy, &w, &h)
        );
    }
    out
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

/// Colour pass: the restored picture (Y'CbCr coded / 255, unclamped) to RGB clamped to [0, 1] at the padded size;
/// outside the `w` x `h` picture the last row and column repeat (each padded texel reads source texel
/// `(min(x, w - 1), min(y, h - 1))`, the corner from the corner pixel; zeros there darkened the invented picture's
/// bottom rows). Written to bindings 10 (kept by the runner) and 9 (the head's input).
pub fn colour_wgsl() -> String {
    String::from(HEADER)
        + "@group(0) @binding(11) var<storage, read> src: array<vec4<f32>>;
@group(0) @binding(10) var<storage, read_write> dst: array<vec4<f32>>;
@group(0) @binding(9) var<storage, read_write> head: array<vec4<f32>>;
@compute @workgroup_size(8, 8, 1)
fn main(@builtin(global_invocation_id) id: vec3<u32>) {
if (id.x >= p.pw || id.y >= p.ph) { return; }
let c = src[min(id.y, p.h - 1u) * p.w + min(id.x, p.w - 1u)];
let y = (nc(c.x * 255.0) - 16.0) / 219.0;
let cb = (nc(c.y * 255.0) - 128.0) / 224.0;
let cr = (nc(c.z * 255.0) - 128.0) / 224.0;
let r = y + nc(1.5748 * cr);
let g = (y - nc(0.187324 * cb)) - nc(0.468124 * cr);
let b = y + nc(1.8556 * cb);
let o = clamp(vec4<f32>(r, g, b, 0.0), vec4<f32>(0.0), vec4<f32>(1.0));
let k = id.y * p.pw + id.x;
dst[k] = o;
head[k] = o;
}
"
}

/// Block `i`'s input pass: per block-grid pixel the average of its full-size points (one at s = 1), the
/// channels in the order of `kinds(i)`, as int8 codes `clamp(roundeven(x gain / s_quad), -127, 127)`, packed four
/// per word (the first channel in the lowest byte), `ceil(cin / 4)` words per pixel.
#[allow(clippy::needless_range_loop)]
pub fn input_wgsl(i: usize) -> String {
    let s = SCALES[i];
    let mut out = String::from(HEADER) + &bindings(i, "u32");
    out += "@group(0) @binding(9) var<storage, read> prm: array<vec4<f32>>;
@group(0) @binding(2) var<storage, read> feat0s: array<vec4<f32>>;
@group(0) @binding(3) var<storage, read> feat1s: array<vec4<f32>>;
";
    out += &planes(true);
    for j in 0..i {
        out += &block_planes(j, j + 1 == i);
    }
    out += "fn pk(v: vec4<f32>, q: u32) -> u32 {
let c = vec4<i32>(clamp(round((v * prm[2u * q]) / prm[2u * q + 1u]), vec4<f32>(-127.0), vec4<f32>(127.0)));
return (bitcast<u32>(c.x) & 0xffu) | ((bitcast<u32>(c.y) & 0xffu) << 8u) | ((bitcast<u32>(c.z) & 0xffu) << 16u)
  | (bitcast<u32>(c.w) << 24u);
}
@compute @workgroup_size(8, 8, 1)
fn main(@builtin(global_invocation_id) id: vec3<u32>) {
";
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
    let (base, wt) = if s == 1 {
        (0, "1.0")
    } else {
        (s / 2 - 1, "0.25")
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
fa = fa + {wt} * m{n}.fa;
fb = fb + {wt} * m{n}.fb;
flow = flow + {wt} * (fl{n} / {s}.0);
",
            i - 1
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
                "timestep" => "0.5".into(),
                "zero" => "0.0".into(),
                _ => unreachable!("unknown kind {k}"),
            }
        })
        .collect();
    let quads = kinds.len().div_ceil(4);
    out += &format!("let o = (id.y * gw + id.x) * {quads}u;\n");
    for q in 0..quads {
        out += &format!(
            "dst[o + {q}u] = pk(vec4<f32>({}), {q}u);\n",
            values[4 * q..4 * q + 4].join(", ")
        );
    }
    out + "}\n"
}

/// Final pass at full size (`w` x `h`): flow and mask from the five blocks, the two warps, the blend, the static
/// guard on the colour-pass pictures (3x3 maximum clipped at the picture edge) released where the flow moves
/// (weight times `1 - s(m)`, `m` the longer of the two flow vectors at the pixel in pixels, `s` the 1..3 cubic
/// step), the structure lock that no flow releases (FORMAT, "Final pass": strong 5x5 high-pass equal in both
/// pictures, counted over 7x7 and gated by its balance against unmatched structure over 13x13), and the
/// conversion back to Y'CbCr coded / 255 (unclamped), one quad per pixel (`w` lane 0).
///
/// The workgroup shares one 24x24 tile of the two pictures (its 8x8 pixels and a margin of 8): the level
/// difference, the two grays, their horizontal 5-sums, the 20x20 evidence and balance and their horizontal
/// sums. Every value of the lock is an integer or a multiple of 2^-21 below 2^8, exact in float32 in any order.
pub fn final_wgsl() -> String {
    let mut out = String::from(HEADER) + &bindings(5, "vec4<f32>") + &planes(false);
    for j in 0..5 {
        out += &block_planes(j, false);
    }
    // Mask of block 4 (s = 1) alone.
    out += "fn mask4(x: u32, y: u32) -> f32 { let q = at4(x, y); return tmp4[q.x + 4u][q.y]; }
fn level(v: vec4<f32>) -> vec4<f32> { return round(clamp(v, vec4<f32>(0.0), vec4<f32>(1.0)) * 255.0); }
var<workgroup> diff_tile: array<f32, 576>;
var<workgroup> gray0: array<f32, 576>;
var<workgroup> gray1: array<f32, 576>;
var<workgroup> row0: array<f32, 480>;
var<workgroup> row1: array<f32, 480>;
var<workgroup> ev_tile: array<f32, 400>;
var<workgroup> bal_tile: array<f32, 400>;
var<workgroup> ev_row: array<f32, 160>;
var<workgroup> bal_row: array<f32, 160>;
@compute @workgroup_size(8, 8, 1)
fn main(
 @builtin(global_invocation_id) id: vec3<u32>,
 @builtin(workgroup_id) wg_id: vec3<u32>,
 @builtin(local_invocation_id) l: vec3<u32>,
 @builtin(local_invocation_index) li: u32
) {
for (var i = li; i < 576u; i += 64u) {
let gx = i32(wg_id.x * 8u + i % 24u) - 8;
let gy = i32(wg_id.y * 8u + i / 24u) - 8;
let cx = u32(clamp(gx, 0, i32(p.w) - 1));
let cy = u32(clamp(gy, 0, i32(p.h) - 1));
let la = level(pic0(cx, cy));
let lb = level(pic1(cx, cy));
let e = abs(la - lb);
var em = 0.0;
if (gx >= 0 && gy >= 0 && gx < i32(p.w) && gy < i32(p.h)) { em = max(e.x, max(e.y, e.z)); }
diff_tile[i] = em;
gray0[i] = la.x + 2.0 * la.y + la.z;
gray1[i] = lb.x + 2.0 * lb.y + lb.z;
}
workgroupBarrier();
for (var i = li; i < 480u; i += 64u) {
let o = (i / 20u) * 24u + i % 20u;
row0[i] = gray0[o] + gray0[o + 1u] + gray0[o + 2u] + gray0[o + 3u] + gray0[o + 4u];
row1[i] = gray1[o] + gray1[o + 1u] + gray1[o + 2u] + gray1[o + 3u] + gray1[o + 4u];
}
workgroupBarrier();
for (var i = li; i < 400u; i += 64u) {
let gx = i32(wg_id.x * 8u + i % 20u) - 6;
let gy = i32(wg_id.y * 8u + i / 20u) - 6;
var ev = 0.0;
var bal = 0.0;
if (gx >= 0 && gy >= 0 && gx < i32(p.w) && gy < i32(p.h)) {
let c = (i / 20u + 2u) * 24u + i % 20u + 2u;
let h0 = 25.0 * gray0[c] - (row0[i] + row0[i + 20u] + row0[i + 40u] + row0[i + 60u] + row0[i + 80u]);
let h1 = 25.0 * gray1[c] - (row1[i] + row1[i + 20u] + row1[i + 40u] + row1[i + 60u] + row1[i + 80u]);
if (h0 * h1 > 0.0) {
let s = min(abs(h0), abs(h1));
ev = floor(256.0 * clamp((s - 400.0) / 512.0, 0.0, 1.0)
  * (1.0 - clamp((abs(h0 - h1) - 0.25 * s - 400.0) / 512.0, 0.0, 1.0))) / 256.0;
}
bal = 2.0 * ev - clamp((max(abs(h0), abs(h1)) - 400.0) / 512.0, 0.0, 1.0);
}
ev_tile[i] = ev;
bal_tile[i] = bal;
}
workgroupBarrier();
for (var i = li; i < 160u; i += 64u) {
let o = (i / 8u) * 20u + i % 8u;
var se = 0.0;
var sb = 0.0;
for (var k = 0u; k < 13u; k++) {
sb += bal_tile[o + k];
if (k >= 3u && k < 10u) { se += ev_tile[o + k]; }
}
ev_row[i] = se;
bal_row[i] = sb;
}
workgroupBarrier();
if (id.x >= p.w || id.y >= p.h) { return; }
let px = f32(id.x);
let py = f32(id.y);
var fl = vec4<f32>(0.0);
";
    for (j, s) in SCALES[..4].iter().enumerate() {
        out += &format!("fl = fl + upflow{j}(px, py) * {s}.0;\n");
    }
    out += "fl = fl + flow4(id.x, id.y);
let mk = mask4(id.x, id.y);
let w0 = bil_pic0(px + fl.x, py + fl.y);
let w1 = bil_pic1(px + fl.z, py + fl.w);
let m = 1.0 / (1.0 + exp(-mk));
let rife = nc4(w0 * m) + nc4(w1 * (1.0 - m));
var wg = 0.0;
let mv = sqrt(max(nc(fl.x * fl.x) + nc(fl.y * fl.y), nc(fl.z * fl.z) + nc(fl.w * fl.w)));
let u = clamp((mv - 1.0) / 2.0, 0.0, 1.0);
if (u < 1.0) {
var d = 0.0;
for (var dy = 7u; dy < 10u; dy++) {
let row = (l.y + dy) * 24u + l.x + 7u;
d = max(d, max(diff_tile[row], max(diff_tile[row + 1u], diff_tile[row + 2u])));
}
let t = clamp((d - 1.0) / 2.0, 0.0, 1.0);
wg = nc((1.0 - nc(nc(t * t) * (3.0 - 2.0 * t))) * (1.0 - nc(nc(u * u) * (3.0 - 2.0 * u))));
}
var n = 0.0;
var g = 0.0;
for (var dy = 0u; dy < 13u; dy++) {
let k = (l.y + dy) * 8u + l.x;
g += bal_row[k];
if (dy >= 3u && dy < 10u) { n += ev_row[k]; }
}
wg = max(wg, clamp((n - 1.0) / 2.0, 0.0, 1.0) * clamp(g / 8.0, 0.0, 1.0));
var o = rife;
if (wg > 0.0) {
let a = pic0(id.x, id.y);
let b = pic1(id.x, id.y);
o = nc4(rife * (1.0 - wg)) + nc4((0.5 * (a + b)) * wg);
}
let yv = (nc(0.2126 * o.x) + nc(0.7152 * o.y)) + nc(0.0722 * o.z);
dst[id.y * p.w + id.x] = vec4<f32>((16.0 + nc(219.0 * yv)) / 255.0,
  (128.0 + nc(224.0 * (o.z - yv)) / 1.8556) / 255.0, (128.0 + nc(224.0 * (o.x - yv)) / 1.5748) / 255.0, 0.0);
}
";
    out
}

/// The seven passes in the runner's pipeline order: colour, input 0..=4, final.
pub fn passes() -> [(String, String); 7] {
    let mut v = vec![("colour".to_owned(), colour_wgsl())];
    v.extend((0..5).map(|i| (format!("input{i}"), input_wgsl(i))));
    v.push(("final".into(), final_wgsl()));
    v.try_into().unwrap()
}
