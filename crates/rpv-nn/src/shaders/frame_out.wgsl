// The RIFE runner's output (one float quad per pixel, Y'CbCr coded / 255, unclamped, `w` x `h`) to the 4:2:0
// layout `Motion::synth` copies into a pool image: luma `w` x `h` samples, then at word `uv` the interleaved
// Cb, Cr of the `(w + 1) / 2` x `(h + 1) / 2` chroma grid, each chroma sample the mean of its 2x2 block (the
// pixels inside the picture). Samples are bytes (`ten` 0) or 16-bit words holding the 10-bit code in the high
// bits (`ten` 1), rounded to nearest and clamped to the code range. One invocation per output word.
struct P { w: u32, h: u32, ten: u32, uv: u32, words: u32 }
var<immediate> p: P;
@group(0) @binding(0) var<storage, read> src: array<vec4<f32>>;
@group(0) @binding(1) var<storage, read_write> dst: array<u32>;
fn code(v: f32) -> u32 {
if (p.ten == 1u) { return u32(clamp(round(v * 1020.0), 0.0, 1023.0)) << 6u; }
return u32(clamp(round(v * 255.0), 0.0, 255.0));
}
fn luma(i: u32) -> u32 {
if (i >= p.w * p.h) { return 0u; }
return code(src[i].x);
}
// Cb and Cr codes of chroma sample `j`, or zeros past the grid.
fn chroma(j: u32) -> vec2<u32> {
let cw = (p.w + 1u) / 2u;
if (j >= cw * ((p.h + 1u) / 2u)) { return vec2<u32>(0u); }
let x = (j % cw) * 2u;
let y = (j / cw) * 2u;
var s = vec2<f32>(0.0);
var n = 0.0;
for (var dy = 0u; dy < 2u; dy++) {
for (var dx = 0u; dx < 2u; dx++) {
if (x + dx < p.w && y + dy < p.h) {
s += src[(y + dy) * p.w + x + dx].yz;
n += 1.0;
}
}
}
s /= n;
return vec2<u32>(code(s.x), code(s.y));
}
@compute @workgroup_size(256, 1, 1)
fn main(@builtin(global_invocation_id) id: vec3<u32>) {
let k = id.x;
if (k >= p.words) { return; }
var word = 0u;
if (p.ten == 1u) {
if (k < p.uv) {
word = luma(2u * k) | (luma(2u * k + 1u) << 16u);
} else {
let c = chroma(k - p.uv);
word = c.x | (c.y << 16u);
}
} else {
if (k < p.uv) {
word = luma(4u * k) | (luma(4u * k + 1u) << 8u) | (luma(4u * k + 2u) << 16u) | (luma(4u * k + 3u) << 24u);
} else {
let a = chroma(2u * (k - p.uv));
let b = chroma(2u * (k - p.uv) + 1u);
word = a.x | (a.y << 8u) | (b.x << 16u) | (b.y << 24u);
}
}
dst[k] = word;
}
