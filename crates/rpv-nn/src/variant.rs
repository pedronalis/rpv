//! WGSL of the packed-int8 convolution variants. Shared by `build.rs` (which compiles them) and the library.
//! One variant per (cin, cout, kernel) and epilogue: the shapes are literals, the inner loop is the one of
//! `rpv-image-vk/examples/conv-bench.rs` (a `vec4<i32>` accumulator per output quad, `dot4I8Packed` per output
//! channel, one packed weight word per (tap, input quad, output channel)).

/// What a variant computes after the accumulation, in float32 and in the order of the separate ops it replaces:
/// `Relu` a ReLU; `Prelu` the exporter's five-op PReLU (`relu(y) + relu(y * c0) * c1`, per-channel or scalar
/// constants); `Attn` the SPAN attention tail (`(a + b) * tanh(y)`, `a` and `b` read as float tensors); `Res` a
/// residual tail `relu(y + h)` with `h` the convolution's own packed input (same shape, stride 1); `ResF` the same
/// with `h` read as a float tensor (binding 2). `Lrelu` a leaky ReLU `y > 0 ? y : y slope` (bundle parts; the slope's
/// bits in the immediate `c0`); `ResL` the residual tail of a bundle part with the int8 skip, `lrelu(y + q_h s_a)`.
/// `Add` the sum of a 1x model's output convolution and the model input (`y + sa`, a float tensor; lanes past the
/// last channel are zero, as the separate sum writes them).
/// New epilogues go last: the number is part of a variant's name.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Epi {
    None,
    Relu,
    Prelu,
    Attn,
    Res,
    ResF,
    Lrelu,
    ResL,
    Add,
    Shuffle2xAdd,
    AddY,
}

/// `fin`: the convolution reads its float input (the first one of the model: float input times the dequantised
/// weights) instead of the packed form. `fout` writes the float form (binding 4), `pout` writes the packed form
/// with the readers' scale (binding 1).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Key {
    pub cin: u32,
    pub cout: u32,
    pub k: u32,
    pub fin: bool,
    pub epi: Epi,
    pub fout: bool,
    pub pout: bool,
    /// 1 or 2; a stride-2 variant reads every other input pixel and writes its own output grid.
    pub stride: u32,
    /// Output quads per invocation with the dispatch z over the quad groups (the split-output form of the bench);
    /// 0: one invocation computes every output channel (the original form).
    pub split: u32,
    /// Output pixels along x per invocation of the original form (1: one pixel). Each weight word is loaded once
    /// for all of them, from workgroup memory (the layer's weights, loaded once per workgroup); the integer sums, and
    /// so the outputs, are the one-pixel ones.
    pub px: u32,
    /// The multi-pixel form reads its input tile from workgroup memory, loaded once per workgroup (pixels
    /// interleaved: invocation `lx` of a row takes columns `lx + 8 n`). Same integer sums, same outputs.
    pub tile: bool,
}

impl Key {
    /// The original form (stride 1, odd kernel, all outputs per invocation): its name, immediates and shader text
    /// are the ones every existing network was proven with.
    pub fn original(&self) -> bool {
        self.stride == 1
            && self.split == 0
            && self.k % 2 == 1
            && !matches!(self.epi, Epi::Res | Epi::ResF | Epi::ResL)
    }

    // Used by `build.rs`, which includes this file.
    #[allow(dead_code)]
    pub fn name(&self) -> String {
        format!(
            "q-{}-{}-{}-{}{}{}{}",
            self.cin,
            self.cout,
            self.k,
            u8::from(self.fin),
            self.epi as u8,
            u8::from(self.fout),
            u8::from(self.pout)
        ) + &if self.original() {
            String::new()
        } else {
            format!("-s{}x{}", self.stride, self.split)
        } + &if self.px > 1 {
            format!("-p{}", self.px)
        } else {
            String::new()
        } + if self.tile { "-t" } else { "" }
    }
}

/// The shader source; `build.rs` compiles it. Immediates (words): picture width and height, weight words offset,
/// multiplier offset, bias offset, scale of the packed output (f32 bits), then the word offset and the stride
/// (1 per channel, 0 scalar) of the two constants of a PReLU.
#[allow(dead_code)]
pub fn wgsl(key: Key) -> String {
    if !key.fin && key.stride == 1 && key.split == 0 && key.k % 2 == 1 && key.px > 1 {
        return wgsl_px(key);
    }
    if key.fin
        && key.stride == 2
        && key.split == 0
        && key.cin <= 4
        && key.cout.is_multiple_of(4)
        && matches!(key.epi, Epi::None | Epi::Relu | Epi::Lrelu | Epi::Prelu)
    {
        return wgsl_first_s2(key);
    }
    if !key.original() {
        return wgsl_general(key);
    }
    if key.fin && key.cin <= 4 {
        return wgsl_first(key);
    }
    if key.px > 1 {
        return wgsl_px(key);
    }
    let Key {
        cin,
        cout,
        k,
        fin,
        epi,
        fout,
        pout,
        ..
    } = key;
    let (cq, oq, coutp, pad) = (
        cin.div_ceil(4),
        cout.div_ceil(4),
        cout.div_ceil(4) * 4,
        k / 2,
    );
    let mut s = String::from(
        "struct P { w: u32, h: u32, w_off: u32, m_off: u32, b_off: u32, out_scale: f32, c0: u32, c0s: u32, c1: u32, c1s: u32 }\n",
    );
    if fin {
        s += "@group(0) @binding(0) var<storage, read> src: array<vec4<f32>>;
@group(0) @binding(5) var<storage, read> wts: array<vec4<f32>>;
fn wf(i: u32) -> f32 { return wts[i / 4u][i % 4u]; }
";
    } else {
        s += "@group(0) @binding(0) var<storage, read> src: array<u32>;
@group(0) @binding(5) var<storage, read> wts: array<u32>;
fn wf(i: u32) -> f32 { return bitcast<f32>(wts[i]); }
";
    }
    s += "var<immediate> p: P;\n";
    if pout {
        s += "@group(0) @binding(1) var<storage, read_write> pdst: array<u32>;\n";
    }
    if epi == Epi::Attn {
        s += "@group(0) @binding(2) var<storage, read> sa: array<vec4<f32>>;
@group(0) @binding(3) var<storage, read> sb: array<vec4<f32>>;
";
    }
    if epi == Epi::Add || epi == Epi::Shuffle2xAdd || epi == Epi::AddY {
        s += "@group(0) @binding(2) var<storage, read> sa: array<vec4<f32>>;\n";
    }
    if fout {
        s += "@group(0) @binding(4) var<storage, read_write> dst: array<vec4<f32>>;\n";
    }
    // The layer's weights, loaded once per workgroup: every invocation reads the same one at a time.
    let (nw, ty) = if fin {
        (k * k * cin * oq, "vec4<f32>")
    } else {
        (k * k * cq * coutp, "u32")
    };
    // Up to 32 KiB, the workgroup memory every Direct3D 11 class card has.
    // When a packed int8 layer exceeds 32 KiB (e.g. 64x64x3 = 36 KiB), tile along input-channel
    // quads (`cq_tile` dividing `cq`, e.g. 8 -> 18 KiB <= 32 KiB) so weights still live in fast
    // workgroup memory instead of hammering global VRAM per thread.
    let shared = nw * if fin { 16 } else { 4 } <= 32768;
    let cq_tile = if !shared && !fin && cq > 1 {
        (1..cq)
            .rev()
            .find(|&t| cq % t == 0 && k * k * t * coutp * 4 <= 32768)
            .unwrap_or(0)
    } else {
        0
    };
    let off = if fin { "p.w_off / 4u" } else { "p.w_off" };
    if shared {
        s += &format!(
            "var<workgroup> wt: array<{ty}, {nw}>;
@compute @workgroup_size(8, 8, 1)
fn main(@builtin(global_invocation_id) id: vec3<u32>, @builtin(local_invocation_index) li: u32) {{
for (var i = li; i < {nw}u; i += 64u) {{ wt[i] = wts[{off} + i]; }}
workgroupBarrier();
if (id.x >= p.w || id.y >= p.h) {{ return; }}
"
        );
    } else if cq_tile > 0 {
        let tile_nw = k * k * cq_tile * coutp;
        s += &format!(
            "var<workgroup> wt: array<u32, {tile_nw}>;
@compute @workgroup_size(8, 8, 1)
fn main(@builtin(global_invocation_id) id: vec3<u32>, @builtin(local_invocation_index) li: u32) {{
let in_bounds = id.x < p.w && id.y < p.h;
"
        );
    } else {
        s += "@compute @workgroup_size(8, 8, 1)
fn main(@builtin(global_invocation_id) id: vec3<u32>) {
if (id.x >= p.w || id.y >= p.h) { return; }
";
    }
    let (wt, wbase) = if shared {
        ("wt", "")
    } else {
        ("wts", if fin { "p.w_off / 4u + " } else { "p.w_off + " })
    };
    for j in 0..oq {
        s += &if fin {
            format!("var a{j} = vec4<f32>();\n")
        } else {
            format!("var a{j} = vec4<i32>();\n")
        };
    }
    if fin {
        // The order of the reference convolution: input channel, then tap, one fused multiply-add per term.
        s += &format!(
            "for (var ci = 0u; ci < {cin}u; ci++) {{
for (var ky = 0; ky < {k}; ky++) {{
let y = i32(id.y) + ky - {pad};
if (y < 0 || y >= i32(p.h)) {{ continue; }}
for (var kx = 0; kx < {k}; kx++) {{
let x = i32(id.x) + kx - {pad};
if (x < 0 || x >= i32(p.w)) {{ continue; }}
let v = vec4<f32>(src[(u32(y) * p.w + u32(x)) * {cq}u + ci / 4u][ci % 4u]);
let wi = {wbase}(u32(ky * {k} + kx) * {cin}u + ci) * {oq}u;
"
        );
        for j in 0..oq {
            s += &format!("a{j} = fma(v, {wt}[wi + {j}u], a{j});\n");
        }
        s += "}\n}\n}\n";
    } else if cq_tile > 0 {
        let tap_words = cq_tile * coutp;
        let taps = k * k;
        s += &format!(
            "for (var q0 = 0u; q0 < {cq}u; q0 += {cq_tile}u) {{
for (var tap = 0u; tap < {taps}u; tap++) {{
let dst_b = tap * {tap_words}u;
let src_b = p.w_off + (tap * {cq}u + q0) * {coutp}u;
for (var i = li; i < {tap_words}u; i += 64u) {{ wt[dst_b + i] = wts[src_b + i]; }}
}}
workgroupBarrier();
if (in_bounds) {{
for (var ky = 0; ky < {k}; ky++) {{
let y = i32(id.y) + ky - {pad};
if (y < 0 || y >= i32(p.h)) {{ continue; }}
for (var kx = 0; kx < {k}; kx++) {{
let x = i32(id.x) + kx - {pad};
if (x < 0 || x >= i32(p.w)) {{ continue; }}
let b = (u32(y) * p.w + u32(x)) * {cq}u + q0;
let tap = u32(ky * {k} + kx);
for (var dq = 0u; dq < {cq_tile}u; dq++) {{
let v = src[b + dq];
let wi = (tap * {cq_tile}u + dq) * {coutp}u;
"
        );
        for j in 0..oq {
            let dot = |i: u32| format!("dot4I8Packed(wt[wi + {}u], v)", 4 * j + i);
            s += &format!(
                "a{j} += vec4<i32>({}, {}, {}, {});\n",
                dot(0),
                dot(1),
                dot(2),
                dot(3)
            );
        }
        s += "}\n}\n}\n}\nworkgroupBarrier();\n}\nif (!in_bounds) { return; }\n";
    } else {
        s += &format!(
            "for (var ky = 0; ky < {k}; ky++) {{
let y = i32(id.y) + ky - {pad};
if (y < 0 || y >= i32(p.h)) {{ continue; }}
for (var kx = 0; kx < {k}; kx++) {{
let x = i32(id.x) + kx - {pad};
if (x < 0 || x >= i32(p.w)) {{ continue; }}
let b = (u32(y) * p.w + u32(x)) * {cq}u;
let tap = u32(ky * {k} + kx);
for (var q = 0u; q < {cq}u; q++) {{
let v = src[b + q];
let wi = {wbase}(tap * {cq}u + q) * {coutp}u;
"
        );
        for j in 0..oq {
            let dot = |i: u32| format!("dot4I8Packed({wt}[wi + {}u], v)", 4 * j + i);
            s += &format!(
                "a{j} += vec4<i32>({}, {}, {}, {});\n",
                dot(0),
                dot(1),
                dot(2),
                dot(3)
            );
        }
        s += "}\n}\n}\n";
    }
    s += &format!("let o = (id.y * p.w + id.x) * {oq}u;\n");
    for j in 0..oq {
        let vec4 = |at: &str, stride: &str| {
            let lane = |i: u32| format!("wf(p.{at} + {}u{stride})", 4 * j + i);
            format!(
                "vec4<f32>({}, {}, {}, {})",
                lane(0),
                lane(1),
                lane(2),
                lane(3)
            )
        };
        // The float result is `float32(acc) * (s_act * s_weight) + bias`; the multiplier is stored per channel.
        // The first convolution has float accumulators and no multiplier.
        if fin {
            s += &format!("var y{j} = a{j} + {};\n", vec4("b_off", ""));
        } else {
            s += &format!(
                "var y{j} = vec4<f32>(a{j}) * {} + {};\n",
                vec4("m_off", ""),
                vec4("b_off", "")
            );
        }
        match epi {
            Epi::None => {}
            Epi::Relu => s += &format!("y{j} = max(y{j}, vec4<f32>());\n"),
            Epi::Prelu => {
                s += &format!(
                    "let n{j} = max(y{j} * {}, vec4<f32>());
y{j} = max(y{j}, vec4<f32>()) + n{j} * {};\n",
                    vec4("c0", " * p.c0s"),
                    vec4("c1", " * p.c1s")
                );
            }
            Epi::Attn => s += &format!("y{j} = (sa[o + {j}u] + sb[o + {j}u]) * tanh(y{j});\n"),
            Epi::Lrelu => {
                s += &format!(
                    "y{j} = select(y{j} * bitcast<f32>(p.c0), y{j}, y{j} > vec4<f32>());\n"
                )
            }
            Epi::Add => {
                s += &format!("y{j} += sa[o + {j}u];\n");
                for i in cout.saturating_sub(4 * j)..4 {
                    s += &format!("y{j}[{i}] = 0.0;\n");
                }
            }
            Epi::Shuffle2xAdd | Epi::AddY => {}
            Epi::Res | Epi::ResF | Epi::ResL => unreachable!("residual tails use the other forms"),
        }
        if fout && !matches!(epi, Epi::Shuffle2xAdd | Epi::AddY) {
            s += &format!("dst[o + {j}u] = y{j};\n");
        }
        if pout {
            s += &format!(
                "pdst[o + {j}u] = pack4xI8(vec4<i32>(clamp(round(y{j} / p.out_scale), vec4<f32>(-127.0), vec4<f32>(127.0))));\n"
            );
        }
    }
    if epi == Epi::Shuffle2xAdd {
        assert_eq!(cout, 12, "{key:?}: Shuffle2xAdd expects cout == 12");
        s += "let in_px = sa[id.y * p.w + id.x];
let out_w2 = p.w * 2u;
for (var sy = 0u; sy < 2u; sy++) {
 for (var sx = 0u; sx < 2u; sx++) {
  let sub = sy * 2u + sx;
  var c0 = 0.0;
  var c1 = 0.0;
  var c2 = 0.0;
  for (var ci = 0u; ci < p.c1; ci++) {
   let iv = in_px[ci];
   let wi = p.c0 + ci * 12u + sub;
   c0 = fma(wf(wi), iv, c0);
   c1 = fma(wf(wi + 4u), iv, c1);
   c2 = fma(wf(wi + 8u), iv, c2);
  }
  let r0 = y0[sub] + (c0 + wf(p.c0s + sub));
  let r1 = y1[sub] + (c1 + wf(p.c0s + 4u + sub));
  let r2 = y2[sub] + (c2 + wf(p.c0s + 8u + sub));
  dst[(id.y * 2u + sy) * out_w2 + (id.x * 2u + sx)] = vec4<f32>(r0, r1, r2, 0.0);
 }
}
";
    }
    s + "}\n"
}

/// The first convolution of the original form: a float input of one quad per pixel, `px` output pixels along x per
/// invocation. Every input pixel is read once and the multiply-adds run in the original order (input channel, then
/// tap); a pixel outside the picture reads as zero, which the fused multiply-add leaves the sum at. Same floats.
#[allow(dead_code)]
fn wgsl_first(key: Key) -> String {
    let Key {
        cin,
        cout,
        k,
        epi,
        fout,
        pout,
        px,
        tile,
        ..
    } = key;
    assert!(
        cin <= 4 && cout.is_multiple_of(4) && matches!(epi, Epi::None | Epi::Relu | Epi::Prelu),
        "{key:?}: not a first convolution"
    );
    let (oq, pad) = (cout / 4, k / 2);
    let nw = k * k * cin * oq;
    let tw = 8 * px + k - 1;
    let th = 8 + k - 1;
    let tile_len = tw * th;
    let wg_w = 8 * px;
    let mut s = String::from(
        "struct P { w: u32, h: u32, w_off: u32, m_off: u32, b_off: u32, out_scale: f32, c0: u32, c0s: u32, c1: u32, c1s: u32 }
@group(0) @binding(0) var<storage, read> src: array<vec4<f32>>;
@group(0) @binding(5) var<storage, read> wts: array<vec4<f32>>;
var<immediate> p: P;
",
    );
    if pout {
        s += "@group(0) @binding(1) var<storage, read_write> pdst: array<u32>;\n";
    }
    if fout {
        s += "@group(0) @binding(4) var<storage, read_write> dst: array<vec4<f32>>;\n";
    }
    s += &format!(
        "var<workgroup> wt: array<vec4<f32>, {nw}>;
fn pixel(x: i32, y: i32) -> vec4<f32> {{
let inside = x >= 0 && x < i32(p.w) && y >= 0 && y < i32(p.h);
return select(vec4<f32>(), src[select(0u, u32(y) * p.w + u32(x), inside)], inside);
}}
// A PReLU constant of quad `j`: one per channel (stride 1) or one for all.
fn constant(at: u32, stride: u32, j: u32) -> vec4<f32> {{
let c = wts[at / 4u + j * stride];
return select(vec4<f32>(c.x), c, stride == 1u);
}}
"
    );
    if tile {
        s += &format!(
            "var<workgroup> tile_in: array<vec4<f32>, {tile_len}>;
@compute @workgroup_size(8, 8, 1)
fn main(
 @builtin(global_invocation_id) id: vec3<u32>,
 @builtin(workgroup_id) wg_id: vec3<u32>,
 @builtin(local_invocation_id) l: vec3<u32>,
 @builtin(local_invocation_index) li: u32,
) {{
for (var i = li; i < {nw}u; i += 64u) {{ wt[i] = wts[p.w_off / 4u + i]; }}
for (var i = li; i < {tile_len}u; i += 64u) {{
 let tx = i % {tw}u;
 let ty = i / {tw}u;
 tile_in[i] = pixel(i32(wg_id.x * {wg_w}u) + i32(tx) - {pad}, i32(wg_id.y * 8u) + i32(ty) - {pad});
}}
workgroupBarrier();
let x0 = id.x * {px}u;
if (x0 >= p.w || id.y >= p.h) {{ return; }}
"
        );
    } else {
        s += &format!(
            "@compute @workgroup_size(8, 8, 1)
fn main(@builtin(global_invocation_id) id: vec3<u32>, @builtin(local_invocation_index) li: u32) {{
for (var i = li; i < {nw}u; i += 64u) {{ wt[i] = wts[p.w_off / 4u + i]; }}
workgroupBarrier();
let x0 = id.x * {px}u;
if (x0 >= p.w || id.y >= p.h) {{ return; }}
"
        );
    }
    for row in 0..k {
        for col in 0..k + px - 1 {
            if tile {
                s += &format!(
                    "let i{row}_{col} = tile_in[(l.y + {row}u) * {tw}u + (l.x * {px}u + {col}u)];\n"
                );
            } else {
                s += &format!(
                    "let i{row}_{col} = pixel(i32(x0) + {col} - {pad}, i32(id.y) + {row} - {pad});\n"
                );
            }
        }
    }
    for j in 0..oq {
        for n in 0..px {
            s += &format!("var a{j}_{n} = vec4<f32>();\n");
        }
    }
    for ci in 0..cin {
        let lane = ["x", "y", "z", "w"][ci as usize];
        for row in 0..k {
            for col in 0..k {
                let wi = ((row * k + col) * cin + ci) * oq;
                s += "{\n";
                for n in 0..px {
                    s += &format!("let v{n} = vec4<f32>(i{row}_{}.{lane});\n", col + n);
                }
                for j in 0..oq {
                    s += &format!("let w{j} = wt[{}];\n", wi + j);
                    for n in 0..px {
                        s += &format!("a{j}_{n} = fma(v{n}, w{j}, a{j}_{n});\n");
                    }
                }
                s += "}\n";
            }
        }
    }
    for j in 0..oq {
        s += &format!("let b{j} = wts[p.b_off / 4u + {j}u];\n");
        if epi == Epi::Prelu {
            s += &format!(
                "let c{j} = constant(p.c0, p.c0s, {j}u);\nlet d{j} = constant(p.c1, p.c1s, {j}u);\n"
            );
        }
    }
    for n in 0..px {
        s += &format!("if (x0 + {n}u < p.w) {{\nlet o = (id.y * p.w + x0 + {n}u) * {oq}u;\n");
        for j in 0..oq {
            s += &format!("var y{j} = a{j}_{n} + b{j};\n");
            match epi {
                Epi::Relu => s += &format!("y{j} = max(y{j}, vec4<f32>());\n"),
                Epi::Prelu => {
                    s += &format!(
                        "let n{j} = max(y{j} * c{j}, vec4<f32>());\ny{j} = max(y{j}, vec4<f32>()) + n{j} * d{j};\n"
                    )
                }
                _ => {}
            }
            if fout {
                s += &format!("dst[o + {j}u] = y{j};\n");
            }
            if pout {
                s += &format!(
                    "pdst[o + {j}u] = pack4xI8(vec4<i32>(clamp(round(y{j} / p.out_scale), vec4<f32>(-127.0), vec4<f32>(127.0))));\n"
                );
            }
        }
        s += "}\n";
    }
    s + "}\n"
}

/// Stride-2 first convolution (`fin`, `cin <= 4`, `k` odd): loads weights and an `(14 + k) x (14 + k)` input
/// RGB tile once per `8x8` workgroup into workgroup memory while keeping exact `ci -> ky -> kx` `fma` order.
#[allow(dead_code)]
fn wgsl_first_s2(key: Key) -> String {
    let Key {
        cin,
        cout,
        k,
        epi,
        fout,
        pout,
        ..
    } = key;
    let (oq, pad) = (cout / 4, k / 2);
    let nw = k * k * cin * oq;
    let tw = 14 + k;
    let tile_len = tw * tw;
    let mut s = format!(
        "struct P {{ w: u32, h: u32, w_off: u32, m_off: u32, b_off: u32, out_scale: f32, c0: u32, c0s: u32, c1: u32, c1s: u32, ow: u32, oh: u32, in_scale: f32 }}
@group(0) @binding(0) var<storage, read> src: array<vec4<f32>>;
@group(0) @binding(5) var<storage, read> wts: array<vec4<f32>>;
var<immediate> p: P;
var<workgroup> wt: array<vec4<f32>, {nw}>;
var<workgroup> tile_in: array<vec4<f32>, {tile_len}>;
fn wf(i: u32) -> f32 {{ return wts[i / 4u][i % 4u]; }}
"
    );
    if pout {
        s += "@group(0) @binding(1) var<storage, read_write> pdst: array<u32>;\n";
    }
    if fout {
        s += "@group(0) @binding(4) var<storage, read_write> dst: array<vec4<f32>>;\n";
    }
    s += &format!(
        "@compute @workgroup_size(8, 8, 1)
fn main(
 @builtin(global_invocation_id) id: vec3<u32>,
 @builtin(workgroup_id) wg_id: vec3<u32>,
 @builtin(local_invocation_id) l: vec3<u32>,
 @builtin(local_invocation_index) li: u32,
) {{
 for (var i = li; i < {nw}u; i += 64u) {{ wt[i] = wts[p.w_off / 4u + i]; }}
 let tile_x0 = i32(wg_id.x * 8u) * 2 - {pad};
 let tile_y0 = i32(wg_id.y * 8u) * 2 - {pad};
 for (var i = li; i < {tile_len}u; i += 64u) {{
  let x = tile_x0 + i32(i % {tw}u);
  let y = tile_y0 + i32(i / {tw}u);
  let inside = x >= 0 && x < i32(p.w) && y >= 0 && y < i32(p.h);
  tile_in[i] = select(vec4<f32>(), src[select(0u, u32(y) * p.w + u32(x), inside)], inside);
 }}
 workgroupBarrier();
 if (id.x >= p.ow || id.y >= p.oh) {{ return; }}
"
    );
    for j in 0..oq {
        s += &format!("var a{j} = vec4<f32>();\n");
    }
    s += "let bx = l.x * 2u;\nlet by = l.y * 2u;\n";
    for ci in 0..cin {
        let lane = ["x", "y", "z", "w"][ci as usize];
        for row in 0..k {
            for col in 0..k {
                let wi = ((row * k + col) * cin + ci) * oq;
                s += &format!(
                    "{{\nlet v = vec4<f32>(tile_in[(by + {row}u) * {tw}u + (bx + {col}u)].{lane});\n"
                );
                for j in 0..oq {
                    s += &format!("a{j} = fma(v, wt[{}u], a{j});\n", wi + j);
                }
                s += "}\n";
            }
        }
    }
    s += &format!("let o = (id.y * p.ow + id.x) * {oq}u;\n");
    for j in 0..oq {
        let lane = |i: u32| format!("wf(p.b_off + {}u)", 4 * j + i);
        let bias = format!(
            "vec4<f32>({}, {}, {}, {})",
            lane(0),
            lane(1),
            lane(2),
            lane(3)
        );
        s += &format!("var y{j} = a{j} + {bias};\n");
        match epi {
            Epi::None => {}
            Epi::Relu => s += &format!("y{j} = max(y{j}, vec4<f32>());\n"),
            Epi::Lrelu => {
                s += &format!(
                    "y{j} = select(y{j} * bitcast<f32>(p.c0), y{j}, y{j} > vec4<f32>());\n"
                )
            }
            Epi::Prelu => {
                let c_vec4 = |at: &str, stride: &str| {
                    let l = |i: u32| format!("wf(p.{at} + ({}u){stride})", 4 * j + i);
                    format!("vec4<f32>({}, {}, {}, {})", l(0), l(1), l(2), l(3))
                };
                s += &format!(
                    "let n{j} = max(y{j} * {}, vec4<f32>());\ny{j} = max(y{j}, vec4<f32>()) + n{j} * {};\n",
                    c_vec4("c0", " * p.c0s"),
                    c_vec4("c1", " * p.c1s")
                );
            }
            _ => unreachable!(),
        }
        if fout {
            s += &format!("dst[o + {j}u] = y{j};\n");
        }
        if pout {
            s += &format!(
                "pdst[o + {j}u] = pack4xI8(vec4<i32>(clamp(round(y{j} / p.out_scale), vec4<f32>(-127.0), vec4<f32>(127.0))));\n"
            );
        }
    }
    s + "}\n"
}

/// The other forms (stride 2, even kernel, split output, residual tails, float input). Immediates as the original
/// form, then the output width and height (words 10 and 11) and the scale of the packed input (word 12, f32 bits;
/// read by `Res`); the output grid follows the convolution's own formula `(d + 2 pad - k) / stride + 1` with
/// `pad = k / 2`. Input pixel of output `o` and tap `t`: `o * stride + t - pad`. A float-input form (`fin`) keeps
/// the original one's order (input channel, then tap, one fused multiply-add per term) and float weights.
#[allow(dead_code)]
fn wgsl_general(key: Key) -> String {
    let Key {
        cin,
        cout,
        k,
        fin,
        epi,
        fout,
        pout,
        stride,
        split,
        px,
        tile,
    } = key;
    assert!(stride == 1 || stride == 2, "{key:?}: stride");
    if fin {
        assert!(
            px == 1 && !tile,
            "{key:?}: float-input general form expects px == 1 and no tile"
        );
    }
    if tile {
        assert_eq!(stride, 1, "{key:?}: tiled general form expects stride == 1");
    }
    let (cq, oq, pad) = (cin.div_ceil(4), cout.div_ceil(4), k / 2);
    if matches!(epi, Epi::Res | Epi::ResF | Epi::ResL) {
        assert!(
            stride == 1 && cin == cout && !fin,
            "{key:?}: a residual tail needs h's shape"
        );
    }
    let sq = if split == 0 { oq } else { split };
    assert!(
        oq % sq == 0,
        "{key:?}: output quads not divisible by the split"
    );
    let words_per_load = if !fin && cq.is_multiple_of(4) {
        4
    } else if !fin && cq.is_multiple_of(2) {
        2
    } else {
        1
    };
    let source_type = if words_per_load > 1 {
        format!("vec{words_per_load}<u32>")
    } else {
        "u32".into()
    };
    let src_vec_stride = cq / words_per_load;
    let nw4 = k * k * cq * sq;
    let cache_wt = !fin && !tile && nw4 * 16 <= 32768;
    let mut s = String::from(
        "struct P { w: u32, h: u32, w_off: u32, m_off: u32, b_off: u32, out_scale: f32, c0: u32, c0s: u32, c1: u32, c1s: u32, ow: u32, oh: u32, in_scale: f32 }
var<immediate> p: P;
",
    );
    s += &if fin {
        "@group(0) @binding(0) var<storage, read> src: array<vec4<f32>>;
@group(0) @binding(5) var<storage, read> wts: array<vec4<f32>>;
fn wf(i: u32) -> f32 { return wts[i / 4u][i % 4u]; }
"
        .to_owned()
    } else {
        let mut decls = format!(
            "@group(0) @binding(0) var<storage, read> src: array<{source_type}>;
@group(0) @binding(5) var<storage, read> wts: array<vec4<u32>>;
fn wv(at: u32, j: u32) -> vec4<f32> {{ return bitcast<vec4<f32>>(wts[(at >> 2u) + j]); }}
"
        );
        if epi == Epi::Prelu {
            decls += "fn constant(at: u32, stride: u32, j: u32) -> vec4<f32> {
 let c = bitcast<vec4<f32>>(wts[(at >> 2u) + j * stride]);
 return select(vec4<f32>(c.x), c, stride == 1u);
}
";
        }
        decls
    };
    if pout {
        s += "@group(0) @binding(1) var<storage, read_write> pdst: array<u32>;\n";
    }
    if epi == Epi::Attn {
        s += "@group(0) @binding(2) var<storage, read> sa: array<vec4<f32>>;
@group(0) @binding(3) var<storage, read> sb: array<vec4<f32>>;
";
    }
    if epi == Epi::ResF || epi == Epi::Add {
        s += "@group(0) @binding(2) var<storage, read> sa: array<vec4<f32>>;\n";
    }
    if epi == Epi::AddY {
        unreachable!("{key:?}: AddY runs in wgsl_px");
    }
    if fout {
        s += "@group(0) @binding(4) var<storage, read_write> dst: array<vec4<f32>>;\n";
    }
    let mut cq_tile = 0u32;
    let mut tw = 0u32;
    let mut th = 0u32;
    let mut tp = 0u32;
    if tile {
        tw = 8 * px + k - 1;
        th = 8 + k - 1;
        tp = (tw + 7) / 16 * 16 + 8;
        cq_tile = (1..=cq)
            .rev()
            .find(|&t| {
                cq % t == 0
                    && t % words_per_load == 0
                    && t * (th * tp * 4 + k * k * sq * 16) <= 32768
            })
            .unwrap_or_else(|| panic!("{key:?}: cq_tile does not fit in 32 KiB workgroup memory"));
        let wt_len = k * k * cq_tile * sq;
        let tile_len = cq_tile * th * tp;
        s += &format!(
            "var<workgroup> wt: array<vec4<u32>, {wt_len}>;
var<workgroup> tile: array<u32, {tile_len}>;
@compute @workgroup_size(8, 8, 1)
fn main(
 @builtin(workgroup_id) wg: vec3<u32>,
 @builtin(local_invocation_id) l: vec3<u32>,
 @builtin(local_invocation_index) li: u32,
) {{
let g = wg.z * {sq}u;
let xb = wg.x * {}u;
let y = wg.y * 8u + l.y;
",
            8 * px
        );
    } else if cache_wt {
        s += &format!(
            "var<workgroup> wt: array<vec4<u32>, {nw4}>;
@compute @workgroup_size(8, 8, 1)
fn main(@builtin(global_invocation_id) id: vec3<u32>, @builtin(local_invocation_index) li: u32) {{
let g = id.z * {sq}u;
for (var i = li; i < {nw4}u; i += 64u) {{
let tq = i / {sq}u;
let qj = i % {sq}u;
wt[i] = wts[(p.w_off >> 2u) + tq * {oq}u + g + qj];
}}
workgroupBarrier();
let x0 = id.x * {px}u;
if (x0 >= p.ow || id.y >= p.oh) {{ return; }}
"
        );
    } else {
        s += &format!(
            "@compute @workgroup_size(8, 8, 1)
fn main(@builtin(global_invocation_id) id: vec3<u32>) {{
let x0 = id.x * {px}u;
if (x0 >= p.ow || id.y >= p.oh) {{ return; }}
let g = id.z * {sq}u;
"
        );
    }
    let acc = if fin { "f32" } else { "i32" };
    for j in 0..sq {
        for n in 0..px {
            s += &format!("var a{j}_{n} = vec4<{acc}>();\n");
        }
    }
    let taps = |s: &mut String| {
        *s += &format!(
            "for (var ky = 0; ky < {k}; ky++) {{
let y = i32(id.y) * {stride} + ky - {pad};
if (y < 0 || y >= i32(p.h)) {{ continue; }}
for (var kx = 0; kx < {k}; kx++) {{
let tap = u32(ky * {k} + kx);
"
        );
        for n in 0..px {
            *s += &format!(
                "let xt{n} = i32(x0 + {n}u) * {stride} + kx - {pad};
let ok{n} = xt{n} >= 0 && xt{n} < i32(p.w);
let b{n} = (u32(y) * p.w + u32(select(0, xt{n}, ok{n}))) * {src_vec_stride}u;
"
            );
        }
    };
    if fin {
        s += &format!("for (var ci = 0u; ci < {cin}u; ci++) {{\n");
        taps(&mut s);
        s += &format!(
            "if (!ok0) {{ continue; }}
let v = vec4<f32>(src[b0 + ci / 4u][ci % 4u]);
let wi = p.w_off / 4u + (tap * {cin}u + ci) * {oq}u + g;
"
        );
        for j in 0..sq {
            s += &format!("a{j}_0 = fma(v, wts[wi + {j}u], a{j}_0);\n");
        }
        s += "}\n}\n}\n";
    } else if tile {
        let multi_chunk = cq_tile < cq;
        let q0_expr = if multi_chunk {
            s += &format!("for (var q0 = 0u; q0 < {cq}u; q0 += {cq_tile}u) {{\n");
            "q0"
        } else {
            "0u"
        };
        let q0_div_w = if multi_chunk {
            format!("q0 / {words_per_load}u")
        } else {
            "0u".into()
        };
        let wt_len = k * k * cq_tile * sq;
        let loads_per_px = cq_tile / words_per_load;
        s += &format!(
            "for (var i = li; i < {wt_len}u; i += 64u) {{
 let tq = i / {sq}u;
 let qj = i % {sq}u;
 let tap = tq / {cq_tile}u;
 let dq = tq % {cq_tile}u;
 wt[i] = wts[(p.w_off >> 2u) + (tap * {cq}u + {q0_expr} + dq) * {oq}u + g + qj];
}}
for (var t = li; t < {}u; t += 64u) {{
 let tx = t % {tw}u;
 let ty = t / {tw}u;
 let gx = i32(xb + tx) - {pad};
 let gy = i32(wg.y * 8u + ty) - {pad};
 let inside = gx >= 0 && gx < i32(p.w) && gy >= 0 && gy < i32(p.h);
 let at = (u32(gy) * p.w + u32(gx)) * {src_vec_stride}u + {q0_div_w};
 let grid = ty * {tp}u + tx;
",
            th * tw
        );
        for v in 0..loads_per_px {
            s += &format!(" var v{v} = {source_type}();\n");
        }
        s += " if (inside) {\n";
        for v in 0..loads_per_px {
            s += &format!("  v{v} = src[at + {v}u];\n");
        }
        s += " }\n";
        for v in 0..loads_per_px {
            for lane in 0..words_per_load {
                let offset = (v * words_per_load + lane) * th * tp;
                let expr = if words_per_load > 1 {
                    format!("v{v}[{lane}u]")
                } else {
                    format!("v{v}")
                };
                s += &format!(" tile[grid + {offset}u] = {expr};\n");
            }
        }
        s += &format!(
            "}}
workgroupBarrier();
for (var ky = 0u; ky < {k}u; ky++) {{
for (var kx = 0u; kx < {k}u; kx++) {{
let tap = ky * {k}u + kx;
for (var dq = 0u; dq < {cq_tile}u; dq++) {{
let wi = (tap * {cq_tile}u + dq) * {sq}u;
let tb = (dq * {th}u + l.y + ky) * {tp}u + l.x + kx;
"
        );
        for n in 0..px {
            s += &format!("let v{n} = tile[tb + {}u];\n", 8 * n);
        }
        for j in 0..sq {
            s += &format!("let w{j} = wt[wi + {j}u];\n");
            for n in 0..px {
                s += &format!(
                    "a{j}_{n} += vec4<i32>(dot4I8Packed(w{j}.x, v{n}), dot4I8Packed(w{j}.y, v{n}), dot4I8Packed(w{j}.z, v{n}), dot4I8Packed(w{j}.w, v{n}));\n"
                );
            }
        }
        s += "}\n}\n}\n";
        if multi_chunk {
            s += "workgroupBarrier();\n}\n";
        }
    } else if cache_wt {
        taps(&mut s);
        s += &format!(
            "for (var vq = 0u; vq < {src_vec_stride}u; vq++) {{
let w_base = (tap * {cq}u + vq * {words_per_load}u) * {sq}u;
"
        );
        for n in 0..px {
            s += &format!("let pv{n} = select({source_type}(), src[b{n} + vq], ok{n});\n");
        }
        for lane in 0..words_per_load {
            s += &format!("let wi_{lane} = w_base + {lane}u * {sq}u;\n");
            for j in 0..sq {
                s += &format!("let w{j}_{lane} = wt[wi_{lane} + {j}u];\n");
                for n in 0..px {
                    let v = if words_per_load > 1 {
                        format!("pv{n}[{lane}u]")
                    } else {
                        format!("pv{n}")
                    };
                    s += &format!(
                        "a{j}_{n} += vec4<i32>(dot4I8Packed(w{j}_{lane}.x, {v}), dot4I8Packed(w{j}_{lane}.y, {v}), dot4I8Packed(w{j}_{lane}.z, {v}), dot4I8Packed(w{j}_{lane}.w, {v}));\n"
                    );
                }
            }
        }
        s += "}\n}\n}\n";
    } else {
        taps(&mut s);
        s += &format!(
            "for (var vq = 0u; vq < {src_vec_stride}u; vq++) {{
let w_base = (p.w_off >> 2u) + (tap * {cq}u + vq * {words_per_load}u) * {oq}u + g;
"
        );
        for n in 0..px {
            s += &format!("let pv{n} = select({source_type}(), src[b{n} + vq], ok{n});\n");
        }
        for lane in 0..words_per_load {
            s += &format!("let wi_{lane} = w_base + {lane}u * {oq}u;\n");
            for j in 0..sq {
                s += &format!("let w{j}_{lane} = wts[wi_{lane} + {j}u];\n");
                for n in 0..px {
                    let v = if words_per_load > 1 {
                        format!("pv{n}[{lane}u]")
                    } else {
                        format!("pv{n}")
                    };
                    s += &format!(
                        "a{j}_{n} += vec4<i32>(dot4I8Packed(w{j}_{lane}.x, {v}), dot4I8Packed(w{j}_{lane}.y, {v}), dot4I8Packed(w{j}_{lane}.z, {v}), dot4I8Packed(w{j}_{lane}.w, {v}));\n"
                    );
                }
            }
        }
        s += "}\n}\n}\n";
    }
    if fin {
        let vec4 = |at: &str, j: u32, stride: &str| {
            let lane = |i: u32| format!("wf(p.{at} + ((g + {j}u) * 4u + {i}u){stride})");
            format!(
                "vec4<f32>({}, {}, {}, {})",
                lane(0),
                lane(1),
                lane(2),
                lane(3)
            )
        };
        for j in 0..sq {
            s += &format!("let b{j} = {};\n", vec4("b_off", j, ""));
            if epi == Epi::Prelu {
                s += &format!(
                    "let c{j} = {};\nlet d{j} = {};\n",
                    vec4("c0", j, " * p.c0s"),
                    vec4("c1", j, " * p.c1s")
                );
            }
        }
    } else {
        for j in 0..sq {
            s += &format!("let m{j} = wv(p.m_off, g + {j}u);\nlet b{j} = wv(p.b_off, g + {j}u);\n");
            if epi == Epi::Prelu {
                s += &format!(
                    "let c{j} = constant(p.c0, p.c0s, g + {j}u);\nlet d{j} = constant(p.c1, p.c1s, g + {j}u);\n"
                );
            }
        }
    }
    for n in 0..px {
        s += &if tile {
            format!(
                "if (xb + l.x + {}u < p.ow && y < p.oh) {{\nlet o = (y * p.ow + xb + l.x + {}u) * {oq}u + g;\n",
                8 * n,
                8 * n
            )
        } else {
            format!("if (x0 + {n}u < p.ow) {{\nlet o = (id.y * p.ow + x0 + {n}u) * {oq}u + g;\n")
        };
        for j in 0..sq {
            if fin {
                s += &format!("var y{j} = a{j}_{n} + b{j};\n");
            } else {
                s += &format!("var y{j} = vec4<f32>(a{j}_{n}) * m{j} + b{j};\n");
            }
            match epi {
                Epi::None => {}
                Epi::Relu => s += &format!("y{j} = max(y{j}, vec4<f32>());\n"),
                Epi::Prelu => {
                    s += &format!(
                        "let n{j} = max(y{j} * c{j}, vec4<f32>());
y{j} = max(y{j}, vec4<f32>()) + n{j} * d{j};\n"
                    );
                }
                Epi::Attn => s += &format!("y{j} = (sa[o + {j}u] + sb[o + {j}u]) * tanh(y{j});\n"),
                // Same pixel and quad as the output: `h` has the output's shape (stride 1, cin == cout).
                Epi::Res => {
                    let h = if words_per_load > 1 {
                        format!(
                            "src[(o + {j}u) / {words_per_load}u][(o + {j}u) % {words_per_load}u]"
                        )
                    } else {
                        format!("src[o + {j}u]")
                    };
                    s += &format!(
                        "y{j} = max(y{j} + vec4<f32>(unpack4xI8({h})) * p.in_scale, vec4<f32>());\n"
                    )
                }
                Epi::ResF => s += &format!("y{j} = max(y{j} + sa[o + {j}u], vec4<f32>());\n"),
                Epi::Lrelu => {
                    s += &format!(
                        "y{j} = select(y{j} * bitcast<f32>(p.c0), y{j}, y{j} > vec4<f32>());\n"
                    )
                }
                Epi::Add | Epi::Shuffle2xAdd | Epi::AddY => {
                    unreachable!("{key:?}: no such tail in general form")
                }
                // `z = y + q_h s_a` (the codes this convolution read, its activation scale), then the leaky ReLU.
                Epi::ResL => {
                    let h = if words_per_load > 1 {
                        format!(
                            "src[(o + {j}u) / {words_per_load}u][(o + {j}u) % {words_per_load}u]"
                        )
                    } else {
                        format!("src[o + {j}u]")
                    };
                    s += &format!(
                        "let z{j} = y{j} + vec4<f32>(unpack4xI8({h})) * p.in_scale;
y{j} = select(z{j} * bitcast<f32>(p.c0), z{j}, z{j} > vec4<f32>());\n"
                    )
                }
            }
            if fout {
                s += &format!("dst[o + {j}u] = y{j};\n");
            }
            if pout {
                s += &format!(
                    "pdst[o + {j}u] = pack4xI8(vec4<i32>(clamp(round(y{j} / p.out_scale), vec4<f32>(-127.0), vec4<f32>(127.0))));\n"
                );
            }
        }
        s += "}\n";
    }
    s + "}\n"
}

/// The original form with `px` output pixels along x per invocation (packed input only): the same immediates, one
/// invocation per `px` columns of the input-sized grid. A tap outside the picture adds the dot product of a zero word
/// (exactly the skipped term of the original form), and each pixel's epilogue is the original one's text.
#[allow(dead_code)]
fn wgsl_px(key: Key) -> String {
    let Key {
        cin,
        cout,
        k,
        fin,
        epi,
        fout,
        pout,
        px,
        tile,
        ..
    } = key;
    assert!(
        !fin && px > 1,
        "{key:?}: the multi-pixel form reads packed input"
    );
    if matches!(epi, Epi::Res | Epi::ResF | Epi::ResL) {
        assert!(
            key.stride == 1 && cin == cout && !fin,
            "{key:?}: a residual tail needs h's shape"
        );
    }
    let (cq, oq, coutp, pad) = (
        cin.div_ceil(4),
        cout.div_ceil(4),
        cout.div_ceil(4) * 4,
        k / 2,
    );
    // Tile: `tw` columns by `th` rows, a row padded to `tp` words (8 mod 16) for the subgroup's four rows.
    let (tw, th) = (8 * px + 2 * pad, 8 + 2 * pad);
    let tp = (tw + 7) / 16 * 16 + 8;
    // The layer's weights are loaded once per workgroup. AddY keeps the storage layout
    // of four words per input quad and tap, but stages only the first word (Y).
    let nw4 = k * k * cq * oq;
    let (wt_type, wt_words, wt_value) = if epi == Epi::AddY {
        assert_eq!(oq, 1, "{key:?}: AddY expects cout <= 4");
        ("u32", 1, "wts[g].x")
    } else {
        ("vec4<u32>", 4, "wts[g]")
    };
    // 32 KiB: the workgroup memory every Direct3D 11 class card has (Vulkan only promises 16 KiB).
    let shared = 4 * (nw4 * wt_words + if tile { cq * th * tp } else { 0 });
    assert!(
        shared <= 32768,
        "{key:?}: {shared} bytes of workgroup memory"
    );
    // Share a spatial bounds check among the packed words of a pixel.
    let words_per_load = if cq.is_multiple_of(4) {
        4
    } else if cq.is_multiple_of(2) {
        2
    } else {
        1
    };
    let pixel_load = tile && k == 3 && words_per_load > 1;
    let source_type = if pixel_load {
        format!("vec{words_per_load}<u32>")
    } else {
        "u32".into()
    };
    let p_fields = if key.original() {
        "struct P { w: u32, h: u32, w_off: u32, m_off: u32, b_off: u32, out_scale: f32, c0: u32, c0s: u32, c1: u32, c1s: u32 }"
    } else {
        "struct P { w: u32, h: u32, w_off: u32, m_off: u32, b_off: u32, out_scale: f32, c0: u32, c0s: u32, c1: u32, c1s: u32, ow: u32, oh: u32, in_scale: f32 }"
    };
    let mut s = format!(
        "{p_fields}
@group(0) @binding(0) var<storage, read> src: array<{source_type}>;
@group(0) @binding(5) var<storage, read> wts: array<vec4<u32>>;
fn wf(i: u32) -> f32 {{ return bitcast<f32>(wts[i >> 2u][i & 3u]); }}
var<immediate> p: P;
"
    );
    if epi != Epi::AddY {
        s += "fn wv(at: u32, j: u32) -> vec4<f32> { return bitcast<vec4<f32>>(wts[(at >> 2u) + j]); }\n";
    }
    if epi == Epi::Prelu {
        s += "fn constant(at: u32, stride: u32, j: u32) -> vec4<f32> {
 let c = bitcast<vec4<f32>>(wts[(at >> 2u) + j * stride]);
 return select(vec4<f32>(c.x), c, stride == 1u);
}
";
    }
    if pout {
        s += "@group(0) @binding(1) var<storage, read_write> pdst: array<u32>;\n";
    }
    if epi == Epi::Attn {
        s += "@group(0) @binding(2) var<storage, read> sa: array<vec4<f32>>;
@group(0) @binding(3) var<storage, read> sb: array<vec4<f32>>;
";
    }
    if epi == Epi::ResF || epi == Epi::Add || epi == Epi::AddY || epi == Epi::Shuffle2xAdd {
        s += "@group(0) @binding(2) var<storage, read> sa: array<vec4<f32>>;\n";
    }
    if fout {
        if epi == Epi::AddY {
            s += "@group(0) @binding(4) var<storage, read_write> dst: array<f32>;\n";
        } else {
            s += "@group(0) @binding(4) var<storage, read_write> dst: array<vec4<f32>>;\n";
        }
    }
    s += &format!("var<workgroup> wt: array<{wt_type}, {nw4}>;\n");
    let local_index = if tile { "l.y * 8u + l.x" } else { "li" };
    let wt_load = format!(
        "for (var i = {local_index}; i < {nw4}u; i += 64u) {{ let g = (p.w_off >> 2u) + i; wt[i] = {wt_value}; }}"
    );
    if tile {
        // The input tile: rows y0 - pad .. y0 + 8 + pad, columns x0 - pad .. x0 + 8 px + pad, one plane per input
        // quad. Outside the picture the tile holds zero words (the original form's skipped terms).
        let load = if pixel_load {
            let loads_per_pixel = cq / words_per_load;
            let mut stage = format!(
                "for (var t = l.y * 8u + l.x; t < {}u; t += 64u) {{
let tx = t % {tw}u;
let ty = t / {tw}u;
let gx = i32(xb + tx) - {pad};
let gy = i32(wg.y * 8u + ty) - {pad};
let inside = gx >= 0 && gx < i32(p.w) && gy >= 0 && gy < i32(p.h);
let at = (u32(gy) * p.w + u32(gx)) * {loads_per_pixel}u;
let grid = ty * {tp}u + tx;
",
                th * tw
            );
            for v in 0..loads_per_pixel {
                stage += &format!("var v{v} = {source_type}();\n");
            }
            stage += "if (inside) {\n";
            for v in 0..loads_per_pixel {
                stage += &format!("v{v} = src[at + {v}u];\n");
            }
            stage += "}\n";
            for v in 0..loads_per_pixel {
                for lane in 0..words_per_load {
                    let offset = (v * words_per_load + lane) * th * tp;
                    stage += &format!("tile[grid + {offset}u] = v{v}[{lane}u];\n");
                }
            }
            stage + "}\n"
        } else {
            format!(
                "for (var i = l.y * 8u + l.x; i < {}u; i += 64u) {{
let q = i % {cq}u;
let t = i / {cq}u;
let gx = i32(xb + t % {tw}u) - {pad};
let gy = i32(wg.y * 8u + t / {tw}u) - {pad};
var v = 0u;
if (gx >= 0 && gx < i32(p.w) && gy >= 0 && gy < i32(p.h)) {{ v = src[(u32(gy) * p.w + u32(gx)) * {cq}u + q]; }}
tile[(q * {th}u + t / {tw}u) * {tp}u + t % {tw}u] = v;
}}
",
                cq * th * tw
            )
        };
        s += &format!(
            "var<workgroup> tile: array<u32, {}>;
@compute @workgroup_size(8, 8, 1)
fn main(@builtin(workgroup_id) wg: vec3<u32>, @builtin(local_invocation_id) l: vec3<u32>) {{
let xb = wg.x * {}u;
let y = wg.y * 8u + l.y;
{load}{wt_load}
workgroupBarrier();
",
            cq * th * tp,
            8 * px,
        );
    } else {
        s += &format!(
            "@compute @workgroup_size(8, 8, 1)
fn main(@builtin(global_invocation_id) id: vec3<u32>, @builtin(local_invocation_index) li: u32) {{
{wt_load}
workgroupBarrier();
let x0 = id.x * {px}u;
if (x0 >= p.w || id.y >= p.h) {{ return; }}
"
        );
    }
    for j in 0..oq {
        for n in 0..px {
            s += &format!("var a{j}_{n} = vec4<i32>();\n");
        }
    }
    if tile {
        s += &format!(
            "for (var ky = 0u; ky < {k}u; ky++) {{
for (var kx = 0u; kx < {k}u; kx++) {{
let tap = ky * {k}u + kx;
for (var q = 0u; q < {cq}u; q++) {{
let wi = (tap * {cq}u + q) * {coutp}u;
let tb = (q * {th}u + l.y + ky) * {tp}u + l.x + kx;
"
        );
        for n in 0..px {
            s += &format!("let v{n} = tile[tb + {}u];\n", 8 * n);
        }
    } else {
        s += &format!(
            "for (var ky = 0; ky < {k}; ky++) {{
let y = i32(id.y) + ky - {pad};
if (y < 0 || y >= i32(p.h)) {{ continue; }}
for (var kx = 0; kx < {k}; kx++) {{
let tap = u32(ky * {k} + kx);
"
        );
        for n in 0..px {
            s += &format!(
                "let xt{n} = i32(x0) + {n} + kx - {pad};
let ok{n} = xt{n} >= 0 && xt{n} < i32(p.w);
let b{n} = (u32(y) * p.w + u32(select(0, xt{n}, ok{n}))) * {cq}u;
"
            );
        }
        s += &format!(
            "for (var q = 0u; q < {cq}u; q++) {{
let wi = (tap * {cq}u + q) * {coutp}u;
"
        );
        for n in 0..px {
            s += &format!("let v{n} = select(0u, src[b{n} + q], ok{n});\n");
        }
    }
    if epi == Epi::AddY {
        s += "let w0_0 = wt[(wi >> 2u)];\n";
        for n in 0..px {
            s += &format!("a0_{n}.x += dot4I8Packed(w0_0, v{n});\n");
        }
    } else {
        for j in 0..oq {
            for i in 0..4 {
                if i == 0 {
                    s += &format!("let w{j} = wt[(wi >> 2u) + {j}u];\n");
                }
                s += &format!(
                    "let w{j}_{i} = w{j}.{};\n",
                    ["x", "y", "z", "w"][i as usize]
                );
            }
            for n in 0..px {
                let dot = |i: u32| format!("dot4I8Packed(w{j}_{i}, v{n})");
                s += &format!(
                    "a{j}_{n} += vec4<i32>({}, {}, {}, {});\n",
                    dot(0),
                    dot(1),
                    dot(2),
                    dot(3)
                );
            }
        }
    }
    s += "}\n}\n}\n";
    if epi != Epi::AddY {
        for j in 0..oq {
            s += &format!("let m{j} = wv(p.m_off, {j}u);\nlet b{j} = wv(p.b_off, {j}u);\n");
            if epi == Epi::Prelu {
                s += &format!(
                    "let c{j} = constant(p.c0, p.c0s, {j}u);\nlet d{j} = constant(p.c1, p.c1s, {j}u);\n"
                );
            }
        }
    }
    for n in 0..px {
        let (px_x, px_y) = if tile {
            (format!("(xb + l.x + {}u)", 8 * n), "y".to_owned())
        } else {
            (format!("(x0 + {n}u)"), "id.y".to_owned())
        };
        s += &if tile {
            format!(
                "if (xb + l.x + {}u < p.w && y < p.h) {{\nlet o = ({px_y} * p.w + {px_x}) * {oq}u;\n",
                8 * n
            )
        } else {
            format!("if (x0 + {n}u < p.w) {{\nlet o = ({px_y} * p.w + {px_x}) * {oq}u;\n")
        };
        if epi == Epi::AddY {
            assert!(fout && !pout, "{key:?}: AddY writes float luma only");
            s += &format!("dst[o] = f32(a0_{n}.x) * wf(p.m_off) + wf(p.b_off) + sa[o].x;\n");
            s += "}\n";
            continue;
        }
        for j in 0..oq {
            s += &format!("var y{j} = vec4<f32>(a{j}_{n}) * m{j} + b{j};\n");
            match epi {
                Epi::None | Epi::Shuffle2xAdd => {}
                Epi::Relu => s += &format!("y{j} = max(y{j}, vec4<f32>());\n"),
                Epi::Prelu => {
                    s += &format!(
                        "let n{j} = max(y{j} * c{j}, vec4<f32>());
y{j} = max(y{j}, vec4<f32>()) + n{j} * d{j};\n"
                    );
                }
                Epi::Attn => s += &format!("y{j} = (sa[o + {j}u] + sb[o + {j}u]) * tanh(y{j});\n"),
                Epi::Lrelu => {
                    s += &format!(
                        "y{j} = select(y{j} * bitcast<f32>(p.c0), y{j}, y{j} > vec4<f32>());\n"
                    )
                }
                Epi::Res => {
                    let h = if tile {
                        format!(
                            "tile[({j}u * {th}u + l.y + {pad}u) * {tp}u + l.x + {}u]",
                            8 * n + pad
                        )
                    } else {
                        format!("src[o + {j}u]")
                    };
                    s += &format!(
                        "y{j} = max(y{j} + vec4<f32>(unpack4xI8({h})) * p.in_scale, vec4<f32>());\n"
                    );
                }
                Epi::ResF => {
                    s += &format!("y{j} = max(y{j} + sa[o + {j}u], vec4<f32>());\n");
                }
                Epi::ResL => {
                    let h = if tile {
                        format!(
                            "tile[({j}u * {th}u + l.y + {pad}u) * {tp}u + l.x + {}u]",
                            8 * n + pad
                        )
                    } else {
                        format!("src[o + {j}u]")
                    };
                    s += &format!(
                        "let z{j} = y{j} + vec4<f32>(unpack4xI8({h})) * p.in_scale;
y{j} = select(z{j} * bitcast<f32>(p.c0), z{j}, z{j} > vec4<f32>());\n"
                    );
                }
                Epi::Add => {
                    s += &format!("y{j} += sa[o + {j}u];\n");
                    for i in cout.saturating_sub(4 * j)..4 {
                        s += &format!("y{j}[{i}] = 0.0;\n");
                    }
                }
                Epi::AddY => unreachable!("{key:?}: handled above"),
            }
            if fout && epi != Epi::Shuffle2xAdd {
                s += &format!("dst[o + {j}u] = y{j};\n");
            }
            if pout {
                s += &format!(
                    "pdst[o + {j}u] = pack4xI8(vec4<i32>(clamp(round(y{j} / p.out_scale), vec4<f32>(-127.0), vec4<f32>(127.0))));\n"
                );
            }
        }
        if epi == Epi::Shuffle2xAdd {
            assert_eq!(cout, 12, "{key:?}: Shuffle2xAdd expects cout == 12");
            assert!(
                fout && !pout,
                "{key:?}: Shuffle2xAdd writes float output only"
            );
            s += &format!(
                "let in_px = sa[{px_y} * p.w + {px_x}];
let out_w2 = p.w * 2u;
for (var sy = 0u; sy < 2u; sy++) {{
 for (var sx = 0u; sx < 2u; sx++) {{
  let sub = sy * 2u + sx;
  var sc0 = 0.0;
  var sc1 = 0.0;
  var sc2 = 0.0;
  for (var ci = 0u; ci < p.c1; ci++) {{
   let iv = in_px[ci];
   let wi = p.c0 + ci * 12u + sub;
   sc0 = fma(wf(wi), iv, sc0);
   sc1 = fma(wf(wi + 4u), iv, sc1);
   sc2 = fma(wf(wi + 8u), iv, sc2);
  }}
  let r0 = y0[sub] + (sc0 + wf(p.c0s + sub));
  let r1 = y1[sub] + (sc1 + wf(p.c0s + 4u + sub));
  let r2 = y2[sub] + (sc2 + wf(p.c0s + 8u + sub));
  dst[({px_y} * 2u + sy) * out_w2 + ({px_x} * 2u + sx)] = vec4<f32>(r0, r1, r2, 0.0);
 }}
}}
"
            );
        }
        s += "}\n";
    }
    s + "}\n"
}

#[cfg(test)]
#[test]
fn add_y_stages_only_luma_weights() {
    for (tile, local_index) in [(true, "l.y * 8u + l.x"), (false, "li")] {
        let key = Key {
            cin: 24,
            cout: 3,
            k: 3,
            fin: false,
            epi: Epi::AddY,
            fout: true,
            pout: false,
            stride: 1,
            split: 0,
            px: 2,
            tile,
        };
        let source = wgsl(key);
        naga::front::wgsl::parse_str(&source).unwrap();
        assert!(source.contains("var<workgroup> wt: array<u32, 54>;"));
        assert!(source.contains(&format!("for (var i = {local_index}; i < 54u; i += 64u)")));
        assert!(source.contains("let g = (p.w_off >> 2u) + i; wt[i] = wts[g].x;"));
        assert!(source.contains("let w0_0 = wt[(wi >> 2u)];"));

        let colour_source = wgsl(Key {
            epi: Epi::Add,
            ..key
        });
        assert!(colour_source.contains("var<workgroup> wt: array<vec4<u32>, 54>;"));
        assert!(colour_source.contains("wt[i] = wts[g];"));
    }
}

#[cfg(test)]
#[test]
fn prelu_tiles_load_each_pixel_in_vector_groups() {
    for (channels, words, loads) in [(16, 4, 1), (24, 2, 3), (32, 4, 2)] {
        let key = Key {
            cin: channels,
            cout: channels,
            k: 3,
            fin: false,
            epi: Epi::Prelu,
            fout: false,
            pout: true,
            stride: 1,
            split: 0,
            px: 2,
            tile: true,
        };
        let source = wgsl(key);
        naga::front::wgsl::parse_str(&source).unwrap();
        assert!(source.contains(&format!("src: array<vec{words}<u32>>;")));
        assert!(source.contains(&format!("* {loads}u;")));
        assert_eq!(source.matches(" = src[at + ").count(), loads);
        assert_eq!(
            source.matches("tile[grid + ").count(),
            channels as usize / 4
        );

        let lrelu = wgsl(Key {
            epi: Epi::Lrelu,
            ..key
        });
        naga::front::wgsl::parse_str(&lrelu).unwrap();
        assert!(lrelu.contains(&format!("src: array<vec{words}<u32>>;")));
    }

    let shuffle = wgsl(Key {
        cin: 32,
        cout: 12,
        k: 3,
        fin: false,
        epi: Epi::Shuffle2xAdd,
        fout: true,
        pout: false,
        stride: 1,
        split: 0,
        px: 2,
        tile: true,
    });
    naga::front::wgsl::parse_str(&shuffle).unwrap();
    assert!(shuffle.contains("src: array<vec4<u32>>;"));
    assert!(shuffle.contains("dst[(y * 2u + sy) * out_w2"));
}

#[cfg(test)]
#[test]
fn general_variants_compile_with_tile_px_and_vector_loads() {
    for (key, needle) in [
        (
            Key {
                cin: 192,
                cout: 192,
                k: 3,
                fin: false,
                epi: Epi::ResL,
                fout: false,
                pout: true,
                stride: 1,
                split: 1,
                px: 2,
                tile: true,
            },
            "src[(o + 0u) / 4u][(o + 0u) % 4u]",
        ),
        (
            Key {
                cin: 192,
                cout: 208,
                k: 2,
                fin: false,
                epi: Epi::None,
                fout: false,
                pout: true,
                stride: 1,
                split: 1,
                px: 4,
                tile: false,
            },
            "src: array<vec4<u32>>;",
        ),
        (
            Key {
                cin: 28,
                cout: 64,
                k: 3,
                fin: false,
                epi: Epi::Lrelu,
                fout: false,
                pout: true,
                stride: 2,
                split: 1,
                px: 4,
                tile: false,
            },
            "src: array<u32>;",
        ),
    ] {
        let source = wgsl(key);
        naga::front::wgsl::parse_str(&source).unwrap();
        assert!(source.contains(needle), "{key:?} missing {needle}");
    }
}
