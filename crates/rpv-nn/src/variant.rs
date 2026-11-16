//! WGSL of the packed-int8 convolution variants. Shared by `build.rs` (which compiles them) and the library.
//! One variant per (cin, cout, kernel) and epilogue: the shapes are literals, the inner loop is the one of
//! `rpv-image-vk/examples/conv-bench.rs` (a `vec4<i32>` accumulator per output quad, `dot4I8Packed` per output
//! channel, one packed weight word per (tap, input quad, output channel)).

/// What a variant does after the integer accumulation: `relu` after the float result, `fout` writes the float
/// form (binding 4), `pout` writes the packed form with the readers' scale (binding 1).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Key {
    pub cin: u32,
    pub cout: u32,
    pub k: u32,
    pub relu: bool,
    pub fout: bool,
    pub pout: bool,
}

impl Key {
    // Used by `build.rs`, which includes this file.
    #[allow(dead_code)]
    pub fn name(&self) -> String {
        format!(
            "q-{}-{}-{}-{}{}{}",
            self.cin,
            self.cout,
            self.k,
            u8::from(self.relu),
            u8::from(self.fout),
            u8::from(self.pout)
        )
    }
}

/// The shader source; `build.rs` compiles it. Immediates (words): picture width and height, weight words offset,
/// multiplier offset, bias offset, scale of the packed output (f32 bits).
#[allow(dead_code)]
pub fn wgsl(key: Key) -> String {
    let Key {
        cin,
        cout,
        k,
        relu,
        fout,
        pout,
    } = key;
    let (cq, oq, coutp, pad) = (cin / 4, cout.div_ceil(4), cout.div_ceil(4) * 4, k / 2);
    let mut s = String::from(
        "struct P { w: u32, h: u32, w_off: u32, m_off: u32, b_off: u32, out_scale: f32 }
@group(0) @binding(0) var<storage, read> src: array<u32>;
@group(0) @binding(5) var<storage, read> wts: array<u32>;
var<immediate> p: P;
",
    );
    if pout {
        s += "@group(0) @binding(1) var<storage, read_write> pdst: array<u32>;\n";
    }
    if fout {
        s += "@group(0) @binding(4) var<storage, read_write> dst: array<vec4<f32>>;\n";
    }
    s += "@compute @workgroup_size(8, 8, 1)
fn main(@builtin(global_invocation_id) id: vec3<u32>) {
if (id.x >= p.w || id.y >= p.h) { return; }
";
    for j in 0..oq {
        s += &format!("var a{j} = vec4<i32>();\n");
    }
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
    s += &format!("}}\n}}\n}}\nlet o = (id.y * p.w + id.x) * {oq}u;\n");
    for j in 0..oq {
        let word = |at: &str, i: u32| format!("bitcast<f32>(wts[p.{at} + {}u])", 4 * j + i);
        let vec4 = |at: &str| {
            format!(
                "vec4<f32>({}, {}, {}, {})",
                word(at, 0),
                word(at, 1),
                word(at, 2),
                word(at, 3)
            )
        };
        // The float result is `float32(acc) * (s_act * s_weight) + bias`; the multiplier is stored per channel.
        s += &format!(
            "var y{j} = vec4<f32>(a{j}) * {} + {};\n",
            vec4("m_off"),
            vec4("b_off")
        );
        if relu {
            s += &format!("y{j} = max(y{j}, vec4<f32>());\n");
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
