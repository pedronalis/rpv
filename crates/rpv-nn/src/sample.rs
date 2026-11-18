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
