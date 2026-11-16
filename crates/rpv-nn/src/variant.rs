//! WGSL of the packed-int8 convolution variants. Shared by `build.rs` (which compiles them) and the library.
//! One variant per (cin, cout, kernel) and epilogue: the shapes are literals, the inner loop is the one of
//! `rpv-image-vk/examples/conv-bench.rs` (a `vec4<i32>` accumulator per output quad, `dot4I8Packed` per output
//! channel, one packed weight word per (tap, input quad, output channel)).

/// What a variant computes after the accumulation, in float32 and in the order of the separate ops it replaces:
/// `Relu` a ReLU; `Prelu` the exporter's five-op PReLU (`relu(y) + relu(y * c0) * c1`, per-channel or scalar
/// constants); `Attn` the SPAN attention tail (`(a + b) * tanh(y)`, `a` and `b` read as float tensors).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Epi {
    None,
    Relu,
    Prelu,
    Attn,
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
}

impl Key {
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
        )
    }
}

/// The shader source; `build.rs` compiles it. Immediates (words): picture width and height, weight words offset,
/// multiplier offset, bias offset, scale of the packed output (f32 bits), then the word offset and the stride
/// (1 per channel, 0 scalar) of the two constants of a PReLU.
#[allow(dead_code)]
pub fn wgsl(key: Key) -> String {
    let Key {
        cin,
        cout,
        k,
        fin,
        epi,
        fout,
        pout,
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
    if fout {
        s += "@group(0) @binding(4) var<storage, read_write> dst: array<vec4<f32>>;\n";
    }
    s += "@compute @workgroup_size(8, 8, 1)
fn main(@builtin(global_invocation_id) id: vec3<u32>) {
if (id.x >= p.w || id.y >= p.h) { return; }
";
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
let wi = p.w_off / 4u + (u32(ky * {k} + kx) * {cin}u + ci) * {oq}u;
"
        );
        for j in 0..oq {
            s += &format!("a{j} = fma(v, wts[wi + {j}u], a{j});\n");
        }
        s += "}\n}\n}\n";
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
let wi = p.w_off + (tap * {cq}u + q) * {coutp}u;
"
        );
        for j in 0..oq {
            let dot = |i: u32| format!("dot4I8Packed(wts[wi + {}u], v)", 4 * j + i);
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
