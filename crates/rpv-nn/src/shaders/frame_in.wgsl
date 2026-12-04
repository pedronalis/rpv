// A decoded 4:2:0 frame (luma and chroma plane views) to the RIFE runner's source: one float quad per pixel
// (Y', Cb, Cr, 0), each the coded value on the 8-bit scale divided by 255, no range conversion, `w` x `h`
// row-major, read from the frame at (`cx`, `cy`). Chroma is replicated over its 2x2 block (the inverse of the
// output pass's 2x2 mean). `scale` brings a view value to its stored integer (255 for 8-bit views, 65535 for the
// 16-bit views of 10-bit frames); `unit` divides that integer (255, or 64 * 4 * 255 for high-aligned 10-bit codes).
struct P { w: u32, h: u32, cx: u32, cy: u32, scale: f32, unit: f32 }
var<immediate> p: P;
@group(0) @binding(0) var luma: texture_2d<f32>;
@group(0) @binding(1) var chroma: texture_2d<f32>;
@group(0) @binding(2) var<storage, read_write> dst: array<vec4<f32>>;
@compute @workgroup_size(8, 8, 1)
fn main(@builtin(global_invocation_id) id: vec3<u32>) {
if (id.x >= p.w || id.y >= p.h) { return; }
let y = textureLoad(luma, vec2<u32>(p.cx + id.x, p.cy + id.y), 0).x;
let c = textureLoad(chroma, vec2<u32>(p.cx / 2u + id.x / 2u, p.cy / 2u + id.y / 2u), 0).xy;
dst[id.y * p.w + id.x] = vec4<f32>(round(vec3<f32>(y, c.x, c.y) * p.scale) / p.unit, 0.0);
}
