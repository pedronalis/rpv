// Motion engine: luma for the flow accelerator, pair statistics and in-between synthesis.
struct Params {
 w: u32, h: u32,          // source extent
 scale: u32,              // source pixels per flow pixel (1 or 2)
 bytes: u32,              // 1 = NV12, 2 = P010
 uv_offset: u32,          // byte offset of the chroma plane in the output
 total: u32,              // output bytes
 alpha: f32,              // instant between a (0) and b (1)
 shift_x: f32, shift_y: f32, // camera correction in source pixels
 glob_x: f32, glob_y: f32,   // camera motion a -> b in flow pixels
 grid: u32,                  // flow pixels per flow vector
 local: u32,                 // 1: interpolate all motion; 0: only camera motion, hold the rest
 count: u32,                 // blend: neighbours (at most 4)
 hold_above: f32,            // synth: hold the pair whose camera-compensated difference exceeds this (8-bit levels; 0 off)
 nb: array<vec4<f32>, 4>,    // blend: per neighbour offset x, y (source pixels) and base weight;
                             // synth: nb[0].xy, the camera correction at a (where a held pair shows a)
}
var<immediate> pc: Params;
@group(0) @binding(0) var a_y: texture_2d<f32>;
@group(0) @binding(1) var a_uv: texture_2d<f32>;
@group(0) @binding(2) var b_y: texture_2d<f32>;
@group(0) @binding(3) var b_uv: texture_2d<f32>;
@group(0) @binding(4) var target_y: texture_storage_2d<r8unorm, write>;
@group(0) @binding(5) var fwd: texture_2d<i32>;
@group(0) @binding(6) var bwd: texture_2d<i32>;
@group(0) @binding(8) var<storage, read_write> stats: array<atomic<u32>>;
@group(0) @binding(9) var<storage, read_write> out: array<u32>;
// One word per flow vector: bit 0 where frame a has texture, the only places whose flow is evidence;
// from the classification, bits 2-15 the mask of what is fixed on screen (bit 2 the cell tells,
// bits 3-6 what it tells, bits 7-10 filled in from the cells that tell, bits 11-15 opened and
// smoothed: the mask) and bits 16-31 strokes fixed on screen (one bit per quarter of the vector's
// cell, each way). Bit 1: neither guess fits the cell (doubt) until the fill has read it, then
// also every cell with something fixed near the camera's path through it (camera_choice works
// only there). Atomic: each mask pass adds its bits while its neighbours read the pass before.
@group(0) @binding(10) var<storage, read_write> evidence: array<atomic<u32>>;

// The pair's mean luma difference that neither the camera nor a fixed drawing explains, in 8-bit
// levels: [0] the sum of each cell's mean in 1/64 level (129600 cells, 4K's flow, fit a u32 at 255),
// [1] the cells counted, [2] the shot was held before this pair, [3] the camera moves in this pair
// (a hold shows); [4..8] the same four words of the pair before it in the shot, else zero.
@group(0) @binding(19) var<storage, read_write> hold: array<atomic<u32>, 8>;
@group(0) @binding(20) var target_rgb: texture_storage_2d<rgba32float, write>;
const HOLD_UNIT: f32 = 64.0;

const THRESHOLD: f32 = 1.5; // forward-backward agreement, flow pixels

fn flow_size() -> vec2<i32> { return vec2<i32>(textureDimensions(fwd)); }
fn vector(t: u32, q: vec2<i32>) -> vec2<f32> {
 let c = clamp(q, vec2<i32>(0), flow_size() - 1);
 var v: vec4<i32>;
 if (t == 0u) { v = textureLoad(fwd, c, 0); } else { v = textureLoad(bwd, c, 0); }
 return vec2<f32>(v.xy) / 32.0;
}
// Flow where there is texture; elsewhere the camera's (flat areas report zero motion, which would
// tear them away from the textured parts of a pan).
fn load_flow(t: u32, p: vec2<f32>) -> vec2<f32> {
 let i = clamp(vec2<i32>(floor(p / f32(pc.grid))), vec2<i32>(0), flow_size() - 1);
 if ((atomicLoad(&evidence[u32(i.y) * u32(flow_size().x) + u32(i.x)]) & 1u) == 0u) {
  return select(-1.0, 1.0, t == 0u) * global_flow();
 }
 return raw_flow(t, p);
}
// Flow (0 forward, 1 backward) at point p in flow pixels; bilinear between vectors on a coarse grid.
fn raw_flow(t: u32, p: vec2<f32>) -> vec2<f32> {
 if (pc.grid == 1u) { return vector(t, vec2<i32>(floor(p))); }
 let u = p / f32(pc.grid) - 0.5;
 let i = vec2<i32>(floor(u));
 let f = u - floor(u);
 let top = mix(vector(t, i), vector(t, i + vec2<i32>(1, 0)), f.x);
 let bottom = mix(vector(t, i + vec2<i32>(0, 1)), vector(t, i + vec2<i32>(1, 1)), f.x);
 return mix(top, bottom, f.y);
}
fn global_flow() -> vec2<f32> { return vec2<f32>(pc.glob_x, pc.glob_y); }

// Luma at flow resolution: a box of scale x scale source pixels.
@compute @workgroup_size(8, 8)
fn luma(@builtin(global_invocation_id) id: vec3<u32>) {
 let size = vec2<u32>(textureDimensions(target_y));
 if (id.x >= size.x || id.y >= size.y) { return; }
 var sum = 0.0;
 for (var j = 0u; j < pc.scale; j++) {
  for (var i = 0u; i < pc.scale; i++) {
   let p = min(id.xy * pc.scale + vec2<u32>(i, j), vec2<u32>(pc.w - 1u, pc.h - 1u));
   sum += textureLoad(a_y, vec2<i32>(p), 0).x;
  }
 }
 textureStore(target_y, vec2<i32>(id.xy), vec4<f32>(sum / f32(pc.scale * pc.scale)));
}

// stats: [0] consistent textured points, [1] histogram samples, [2] textured points,
// [3] sum of |a-b| in 1/1020, [4] largest 8x8 block mean |a-b| in 1/1020, [5] points,
// [8..] flow histograms of consistent textured points: x then y, BINS bins of 1/8 flow pixel.
// Flat areas carry no motion evidence (the accelerator reports zero there), so they do not vote.
const BINS: u32 = 2048u;
const TEXTURE: f32 = 0.012; // ~3/255 between neighbours
var<workgroup> block: atomic<u32>;
var<workgroup> agree: atomic<u32>;
var<workgroup> textured: atomic<u32>;
var<workgroup> counted: atomic<u32>;
fn bin(v: f32) -> u32 { return u32(clamp(round(v * 8.0) + f32(BINS / 2u), 0.0, f32(BINS - 1u))); }
fn luma_at(c: vec2<i32>) -> f32 {
 return textureLoad(a_y, clamp(c, vec2<i32>(0), vec2<i32>(i32(pc.w) - 1, i32(pc.h) - 1)), 0).x;
}
fn block_mean(c: vec2<i32>, size: i32) -> f32 {
 var sum = 0.0;
 for (var j = 0; j < size; j++) {
  for (var i = 0; i < size; i++) { sum += luma_at(c + vec2<i32>(i - size / 2, j - size / 2)); }
 }
 return sum / f32(size * size);
}
@compute @workgroup_size(8, 8)
fn pair(@builtin(global_invocation_id) id: vec3<u32>, @builtin(local_invocation_index) li: u32) {
 if (li == 0u) {
  atomicStore(&block, 0u); atomicStore(&agree, 0u); atomicStore(&textured, 0u); atomicStore(&counted, 0u);
 }
 workgroupBarrier();
 let size = vec2<u32>(flow_size());
 if (id.x < size.x && id.y < size.y) {
  let p = (vec2<f32>(id.xy) + 0.5) * f32(pc.grid);
  let s = vec2<i32>(min(vec2<u32>(p * f32(pc.scale)), vec2<u32>(pc.w - 1u, pc.h - 1u)));
  // Texture between neighbouring blocks: grain averages away, edges stay.
  let g = i32(pc.scale * pc.grid);
  let gx = abs(block_mean(s + vec2<i32>(g, 0), g) - block_mean(s - vec2<i32>(g, 0), g));
  let gy = abs(block_mean(s + vec2<i32>(0, g), g) - block_mean(s - vec2<i32>(0, g), g));
  atomicAdd(&counted, 1u);
  let has = max(gx, gy) > TEXTURE;
  atomicStore(&evidence[id.y * size.x + id.x], select(0u, 1u, has));
  if (has) {
   atomicAdd(&textured, 1u);
   let f = raw_flow(0u, p);
   let b = raw_flow(1u, p + f);
   if (length(f + b) <= THRESHOLD) {
    atomicAdd(&agree, 1u);
    atomicAdd(&stats[8u + bin(f.x)], 1u);
    atomicAdd(&stats[8u + BINS + bin(f.y)], 1u);
    atomicAdd(&stats[1], 1u);
   }
  }
  let d = u32(round(abs(luma_at(s) - textureLoad(b_y, s, 0).x) * 1020.0));
  atomicAdd(&block, d);
 }
 workgroupBarrier();
 if (li == 0u) {
  let n = max(atomicLoad(&counted), 1u);
  let sum = atomicLoad(&block);
  atomicMax(&stats[4], sum / n);
  atomicAdd(&stats[3], sum);
  atomicAdd(&stats[0], atomicLoad(&agree));
  atomicAdd(&stats[2], atomicLoad(&textured));
  atomicAdd(&stats[5], n);
 }
}

var<workgroup> hist_a: array<atomic<u32>, 16>;
var<workgroup> hist_b: array<atomic<u32>, 16>;

// Pair luma difference without optical flow (`rife2x` cut and duplicate classification).
@compute @workgroup_size(8, 8)
fn pair_diff(@builtin(global_invocation_id) id: vec3<u32>, @builtin(local_invocation_index) li: u32) {
 if (li == 0u) {
  atomicStore(&block, 0u);
  atomicStore(&counted, 0u);
 }
 if (li < 16u) {
  atomicStore(&hist_a[li], 0u);
  atomicStore(&hist_b[li], 0u);
 }
 workgroupBarrier();
 let step = pc.scale * pc.grid;
 let cols = (pc.w + step - 1u) / step;
 let rows = (pc.h + step - 1u) / step;
 if (id.x < cols && id.y < rows) {
  let p = (vec2<f32>(id.xy) + 0.5) * f32(pc.grid);
  let s = vec2<i32>(min(vec2<u32>(p * f32(pc.scale)), vec2<u32>(pc.w - 1u, pc.h - 1u)));
  let la = luma_at(s);
  let lb = textureLoad(b_y, s, 0).x;
  atomicAdd(&counted, 1u);
  atomicAdd(&hist_a[min(u32(la * 16.0), 15u)], 1u);
  atomicAdd(&hist_b[min(u32(lb * 16.0), 15u)], 1u);
  let d = u32(round(abs(la - lb) * 1020.0));
  atomicAdd(&block, d);
 }
 workgroupBarrier();
 if (li < 16u) {
  let ha = atomicLoad(&hist_a[li]);
  if (ha > 0u) { atomicAdd(&stats[8u + li], ha); }
  let hb = atomicLoad(&hist_b[li]);
  if (hb > 0u) { atomicAdd(&stats[24u + li], hb); }
 }
 if (li == 0u) {
  let n = max(atomicLoad(&counted), 1u);
  let sum = atomicLoad(&block);
  atomicMax(&stats[4], sum / n);
  atomicAdd(&stats[3], sum);
  atomicAdd(&stats[5], n);
 }
}

// Lanczos-4: an 8-tap windowed sinc, nearly flat to 0.8 Nyquist so sharpness does not pulse with the fraction.
fn lanczos(x: f32) -> f32 {
 let ax = abs(x);
 if (ax < 1e-4) { return 1.0; }
 if (ax >= 4.0) { return 0.0; }
 let px = 3.14159265 * x;
 return 4.0 * sin(px) * sin(px / 4.0) / (px * px);
}
// Sample plane (0 luma, 1 chroma) of frame (0 a, 1 b) at source position q (pixel units, centers at .5).
fn sample(frame: u32, plane: u32, q: vec2<f32>) -> vec2<f32> {
 var u = q - 0.5;
 if (plane == 1u) { u = q * 0.5 - vec2<f32>(0.25, 0.5); } // MPEG-2 chroma siting: left, vertically centred
 let base = floor(u);
 let frac = u - base;
 var size: vec2<i32>;
 if (plane == 0u) { size = vec2<i32>(i32(pc.w), i32(pc.h)); } else { size = vec2<i32>(i32((pc.w + 1u) / 2u), i32((pc.h + 1u) / 2u)); }
 if (all(abs(frac) < vec2<f32>(1e-4))) {
  let c = clamp(vec2<i32>(base), vec2<i32>(0), size - 1);
  return fetch(frame, plane, c);
 }
 var wx: array<f32, 8>; var wy: array<f32, 8>;
 var sx = 0.0; var sy = 0.0;
 for (var i = 0; i < 8; i++) {
  wx[i] = lanczos(f32(i - 3) - frac.x); sx += wx[i];
  wy[i] = lanczos(f32(i - 3) - frac.y); sy += wy[i];
 }
 var acc = vec2<f32>(0.0);
 for (var j = 0; j < 8; j++) {
  var row = vec2<f32>(0.0);
  for (var i = 0; i < 8; i++) {
   let c = clamp(vec2<i32>(base) + vec2<i32>(i - 3, j - 3), vec2<i32>(0), size - 1);
   row += wx[i] * fetch(frame, plane, c);
  }
  acc += wy[j] * row;
 }
 // Anti-ringing: stay within the four nearest samples, so line art gets no halo that pulses with
 // the fraction (the flicker of the first preview).
 let c0 = clamp(vec2<i32>(base), vec2<i32>(0), size - 1);
 let c1 = clamp(vec2<i32>(base) + vec2<i32>(1, 1), vec2<i32>(0), size - 1);
 let n0 = fetch(frame, plane, c0); let n1 = fetch(frame, plane, vec2<i32>(c1.x, c0.y));
 let n2 = fetch(frame, plane, vec2<i32>(c0.x, c1.y)); let n3 = fetch(frame, plane, c1);
 return clamp(acc / (sx * sy), min(min(n0, n1), min(n2, n3)), max(max(n0, n1), max(n2, n3)));
}
fn fetch(frame: u32, plane: u32, c: vec2<i32>) -> vec2<f32> {
 if (frame == 0u) {
  if (plane == 0u) { return textureLoad(a_y, c, 0).xx; }
  return textureLoad(a_uv, c, 0).xy;
 }
 if (plane == 0u) { return textureLoad(b_y, c, 0).xx; }
 return textureLoad(b_uv, c, 0).xy;
}

// Flow from the instant t to frame a (0) or b (1), source pixels, approximated from both pair flows.
fn to_frame(frame: u32, p: vec2<f32>) -> vec2<f32> {
 let s = f32(pc.scale);
 let t = pc.alpha;
 let f01 = load_flow(0u, p / s) * s;
 let f10 = load_flow(1u, p / s) * s;
 if (frame == 0u) { return -(1.0 - t) * t * f01 + t * t * f10; }
 return (1.0 - t) * (1.0 - t) * f01 - t * (1.0 - t) * f10;
}
// Whether the neighbourhood of flow point qf in frame a (0) or b (1) moves on its own: at least 5
// of the 9 nearest vectors have texture, agree both ways and differ from the camera. A lone vector
// on a thin outline is noise, and holding it would break the line.
fn moves_alone(frame: u32, qf: vec2<f32>) -> bool {
 let g = select(-1.0, 1.0, frame == 0u) * global_flow();
 let c = vec2<i32>(floor(qf / f32(pc.grid)));
 let size = flow_size();
 var votes = 0u;
 for (var j = -1; j <= 1; j++) {
  for (var i = -1; i <= 1; i++) {
   let v = clamp(c + vec2<i32>(i, j), vec2<i32>(0), size - 1);
   if ((atomicLoad(&evidence[u32(v.y) * u32(size.x) + u32(v.x)]) & 1u) == 0u) { continue; }
   let pf = (vec2<f32>(v) + 0.5) * f32(pc.grid);
   let f = raw_flow(frame, pf);
   let b = raw_flow(1u - frame, pf + f);
   if (length(f + b) <= THRESHOLD && length(f - g) > THRESHOLD) { votes += 1u; }
  }
 }
 return votes >= 5u;
}
// Pixel q of a: |a - b| in place (x), and the lesser of |a - b| one camera step ahead and one behind
// (y). What is fixed on screen fails both ways; the background beside it fails one at most.
fn pixel_path(ta: texture_2d<f32>, tb: texture_2d<f32>, q: vec2<i32>) -> vec2<f32> {
 let m = vec2<i32>(i32(pc.w) - 1, i32(pc.h) - 1);
 let g = vec2<i32>(round(global_flow() * f32(pc.scale)));
 let here = textureLoad(ta, clamp(q, vec2<i32>(0), m), 0).x;
 let after = textureLoad(tb, clamp(q, vec2<i32>(0), m), 0).x;
 return vec2<f32>(abs(here - after), min(abs(here - textureLoad(tb, clamp(q + g, vec2<i32>(0), m), 0).x),
  abs(textureLoad(ta, clamp(q - g, vec2<i32>(0), m), 0).x - after)));
}
// What the pair says about the drawing of a at source point at, read at its pixel, or at the pixel
// it lies between that pixel_path alone calls fixed: a picture sampled at this point would take
// some of that one in (z = 1; 0.4 where only the sampling kernel's second lobe reaches one).
// x: mean |a - b| in place over the pixels around that look like it (a thin stroke is judged by its
// own pixels), in the best of the four 3 px squares that have the pixel as a corner (a pixel just
// inside the edge of a fixed figure is judged by the figure's side alone), and never better than
// the pixel's own (the first background pixel beside the figure does not borrow its fit).
// y: pixel_path of the pixel. w: the same mean in the worst of the four squares.
fn still_fit(ta: texture_2d<f32>, tb: texture_2d<f32>, at: vec2<f32>) -> vec4<f32> {
 let m = vec2<i32>(i32(pc.w) - 1, i32(pc.h) - 1);
 var c = clamp(vec2<i32>(floor(at)), vec2<i32>(0), m);
 var own = pixel_path(ta, tb, c);
 var touched = 0.0;
 let base = vec2<i32>(floor(at - 0.5));
 // A point on a pixel centre along an axis is sampled from that row or column alone.
 let off = abs(fract(at - 0.5) - 0.5);
 let reach = select(vec2<f32>(2.0), vec2<f32>(0.75), off > vec2<f32>(0.499));
 for (var k = 0; k < 16; k++) {
  let q = clamp(base + vec2<i32>(k % 4 - 1, k / 4 - 1), vec2<i32>(0), m);
  let d = abs(vec2<f32>(q) + 0.5 - at);
  if (any(d >= reach)) { continue; }
  let e = pixel_path(ta, tb, q);
  if (e.y <= 8.0 * e.x + 0.03) { continue; }
  if (any(d >= vec2<f32>(1.0))) { touched = max(touched, 0.4); continue; }
  if (touched < 1.0 || e.y > own.y) { c = q; own = e; touched = 1.0; }
 }
 let centre = textureLoad(ta, c, 0).x;
 var still = vec4<f32>(0.0);
 var weight = vec4<f32>(0.0);
 for (var y = -2; y <= 2; y++) {
  for (var x = -2; x <= 2; x++) {
   let q = clamp(c + vec2<i32>(x, y), vec2<i32>(0), m);
   let here = textureLoad(ta, q, 0).x;
   let like = max(1.0 - abs(here - centre) / 0.12, 0.0);
   let w = like * like * vec4<f32>(f32(x <= 0 && y <= 0), f32(x >= 0 && y <= 0), f32(x <= 0 && y >= 0), f32(x >= 0 && y >= 0));
   still += w * abs(here - textureLoad(tb, q, 0).x);
   weight += w;
  }
 }
 let fit = still / weight; // the centre weighs 1 in all four
 return vec4<f32>(max(min(min(fit.x, fit.y), min(fit.z, fit.w)), own.x), own.y, touched, max(max(fit.x, fit.y), max(fit.z, fit.w)));
}
// Mean |a - b| along the camera's path over the pixels of the 3 px square of a at source point pa
// that look like its centre.
fn carried_cost(ta: texture_2d<f32>, tb: texture_2d<f32>, pa: vec2<f32>) -> f32 {
 let g = global_flow() * f32(pc.scale);
 let m = vec2<i32>(i32(pc.w) - 1, i32(pc.h) - 1);
 let ca = clamp(vec2<i32>(floor(pa)), vec2<i32>(0), m);
 let centre = textureLoad(ta, ca, 0).x;
 var sum = vec2<f32>(0.0);
 for (var y = -1; y <= 1; y++) {
  for (var x = -1; x <= 1; x++) {
   let qa = clamp(ca + vec2<i32>(x, y), vec2<i32>(0), m);
   let here = textureLoad(ta, qa, 0).x;
   let like = max(1.0 - abs(here - centre) / 0.12, 0.0);
   sum += like * like * vec2<f32>(abs(here - bilinear(tb, vec2<f32>(qa) + 0.5 + g)), 1.0);
  }
 }
 return sum.x / sum.y;
}
// Whether source point q lies on a stroke fixed on screen (the classification's bits).
fn on_stroke(q: vec2<f32>) -> bool {
 let side = i32(pc.grid * pc.scale);
 let c = clamp(vec2<i32>(floor(q)), vec2<i32>(0), vec2<i32>(i32(pc.w) - 1, i32(pc.h) - 1));
 let cell = min(c / side, flow_size() - 1);
 let part = min((c - cell * side) * 4 / side, vec2<i32>(3));
 let word = atomicLoad(&evidence[u32(cell.y) * u32(flow_size().x) + u32(cell.x)]);
 return ((word >> u32(16 + part.y * 4 + part.x)) & 1u) != 0u;
}
// The mask of what is fixed on screen at source point q, 0 (travels with the camera) to 1, bilinear
// between the cells.
fn fixed_mask(q: vec2<f32>) -> f32 {
 let size = flow_size();
 let u = q / f32(pc.grid * pc.scale) - 0.5;
 let i = vec2<i32>(floor(u));
 let f = u - floor(u);
 var v: array<f32, 4>;
 for (var k = 0; k < 4; k++) {
  let c = clamp(i + vec2<i32>(k % 2, k / 2), vec2<i32>(0), size - 1);
  v[k] = f32((atomicLoad(&evidence[u32(c.y) * u32(size.x) + u32(c.x)]) >> 11u) & 31u) / 31.0;
 }
 return mix(mix(v[0], v[1], f.x), mix(v[2], v[3], f.x), f.y);
}
// The mask at source point q with the edge drawn by the pixels: inside the mask's transition strip
// the pixels like q's in the 3 px square around it pull it to fixed where b repeats a in place better than along the
// camera's path and to moving where the reverse holds, by a soft weight (a doubtful edge reads soft,
// never speckled). Outside the strip the mask stands.
fn fixed_at(ta: texture_2d<f32>, tb: texture_2d<f32>, q: vec2<f32>) -> f32 {
 let mask = fixed_mask(q);
 let strip = smoothstep(0.0, 0.3, mask) * (1.0 - smoothstep(0.7, 1.0, mask));
 if (strip <= 0.0) { return mask; }
 let m = vec2<i32>(i32(pc.w) - 1, i32(pc.h) - 1);
 let c = clamp(vec2<i32>(floor(q)), vec2<i32>(0), m);
 let centre = textureLoad(ta, c, 0).x;
 var sum = vec3<f32>(0.0);
 for (var k = 0; k < 9; k++) {
  let n = clamp(c + vec2<i32>(k % 3 - 1, k / 3 - 1), vec2<i32>(0), m);
  // The pixels that look like q's own: the other side of the edge would speak for its side.
  let like = max(1.0 - abs(textureLoad(ta, n, 0).x - centre) / 0.12, 0.0);
  sum += like * like * vec3<f32>(pixel_path(ta, tb, n), 1.0);
 }
 // 1.5/255 on both sides: flat areas tell nothing and keep the mask's value.
 let e = sum.xy / sum.z + 0.006;
 return clamp(mask + strip * (smoothstep(1.2, 2.0, e.y / e.x) - smoothstep(1.2, 2.0, e.x / e.y)), 0.0, 1.0);
}
// The share of b in what the camera carries: lean > 0 says a's end of the path is the fixed one.
fn from_b(lean: f32, near: u32) -> f32 {
 return select(smoothstep(0.1, 0.4, lean), 1.0 - smoothstep(0.1, 0.4, -lean), near == 1u);
}
// Camera only, output point p: x = the share shown as drawn (a at p), y = how much of the
// camera-carried share comes from b (the near picture alone where neither end is fixed, so grain
// travels as one piece; the lean to the other end is soft, a hard switch reads as ragged patches). The carried point leaves a at pa and reaches b at pb.
// The mask decides figures: fixed at p, a stays; fixed at pa only, a would drag the figure into the
// background it uncovers, so b gives the background; at pb only, the reverse; fixed at both ends,
// nothing travels through p and a stays.
// Strokes too thin for the mask (a caption over the pan) are decided pixel by pixel, whatever the
// mask says around them: each of p, pa and pb is fixed where b repeats it in place better than along the
// camera's path, through p or through the point itself; between clear wins the guesses mix. Where
// the path through p fits, only a near-exact repeat in place is fixed (a thin stroke the background
// passes under), not background that both neighbouring strokes cover a step away.
fn camera_choice(ta: texture_2d<f32>, tb: texture_2d<f32>, near: u32, p: vec2<f32>) -> vec2<f32> {
 let s = f32(pc.scale);
 // Bit 1 clear: nothing fixed near the camera's path through this cell, the near picture travels.
 let cell = clamp(vec2<i32>(p) / i32(pc.grid * pc.scale), vec2<i32>(0), flow_size() - 1);
 if ((atomicLoad(&evidence[u32(cell.y) * u32(flow_size().x) + u32(cell.x)]) & 2u) == 0u) { return vec2<f32>(0.0, f32(near)); }
 let pa = p - pc.alpha * global_flow() * s - vec2<f32>(pc.shift_x, pc.shift_y);
 let pb = pa + global_flow() * s;
 let mask = vec3<f32>(fixed_at(ta, tb, p), fixed_at(ta, tb, pa), fixed_at(ta, tb, pb));
 var stay = max(mask.x, min(mask.y, mask.z));
 var lean = mask.y - mask.z;
 // A stroke at p decides whatever the mask says; one at an end of the path only away from the mask
 // (a figure's own outline is a stroke too, and the mask already places it).
 var share = select(0.0, 1.0 - smoothstep(0.0, 0.25, max(mask.x, max(mask.y, mask.z))), on_stroke(pa) || on_stroke(pb));
 if (on_stroke(p)) { share = 1.0; }
 if (share <= 0.0 || stay >= 1.0) { return vec2<f32>(stay, from_b(lean, near)); }
 let here = still_fit(ta, tb, p);
 let left = still_fit(ta, tb, pa);
 let reached = still_fit(ta, tb, pb);
 let through = carried_cost(ta, tb, pa);
 let still = vec3<f32>(here.x, left.x, reached.x);
 // 1.5/255 on both sides keeps flat areas, where every guess fits, with the camera.
 var ratio = (max(vec3<f32>(here.y, left.y, reached.y), vec3<f32>(through)) + 0.006) / (still + 0.006);
 // An end far behind the clearest of the three is not fixed: beside a fixed figure the path fails
 // for the background too (the figure covers one end), and only the figure's end fits in place.
 let clear = max(ratio.x, max(ratio.y, ratio.z));
 var fixed = share * smoothstep(vec3<f32>(1.2), vec3<f32>(2.0), ratio)
  * smoothstep(vec3<f32>(0.25), vec3<f32>(0.5), ratio / clear)
  * (1.0 - smoothstep(vec3<f32>(1.0), vec3<f32>(2.0), still / (2.0 * through + 0.02)));
 fixed = max(fixed, share * vec3<f32>(0.0, left.z, reached.z));
 // Beside something fixed the path through p fails for the background too, and background that b
 // happens to repeat in place would stay: there p is fixed on its own path, or as part of a flat
 // area (every square around it repeats), and only if it repeats as well as the fixed end does.
 let end = max(fixed.y, fixed.z);
 let flat = 1.0 - smoothstep(0.012, 0.024, here.w);
 ratio.x = (max(here.y, through * max(flat, 1.0 - end)) + 0.006) / (still.x + 0.006);
 let best = select(still.y, still.z, fixed.z > fixed.y);
 fixed.x = share * smoothstep(1.2, 2.0, ratio.x) * (1.0 - smoothstep(1.0, 2.0, still.x / (2.0 * through + 0.02)))
  * mix(1.0, smoothstep(0.25, 0.5, (best + 0.006) / (still.x + 0.006)), end);
 lean += fixed.y - fixed.z;
 let both = min(fixed.y, fixed.z);
 return vec2<f32>(max(stay, max(fixed.x, select(0.0, both, both > 0.5))), from_b(lean, near));
}
// Luma of t at source point q, bilinear.
fn bilinear(t: texture_2d<f32>, q: vec2<f32>) -> f32 {
 let u = q - 0.5;
 let i = vec2<i32>(floor(u));
 let f = u - floor(u);
 let m = vec2<i32>(i32(pc.w) - 1, i32(pc.h) - 1);
 let p00 = textureLoad(t, clamp(i, vec2<i32>(0), m), 0).x;
 let p10 = textureLoad(t, clamp(i + vec2<i32>(1, 0), vec2<i32>(0), m), 0).x;
 let p01 = textureLoad(t, clamp(i + vec2<i32>(0, 1), vec2<i32>(0), m), 0).x;
 let p11 = textureLoad(t, clamp(i + vec2<i32>(1, 1), vec2<i32>(0), m), 0).x;
 return mix(mix(p00, p10, f.x), mix(p01, p11, f.x), f.y);
}
// One cell's share of the pair's unexplained difference: 4x4 samples on the pair itself (bindings
// 11 and 13 in a synthesis) of the least of |a(p) - b(p + g)| (it travels with the camera),
// |a(p) - b(p)| (it is fixed on screen) and |a(p + g) - b(p + g)| (the camera carries it behind
// something fixed); skipped where p + g leaves the picture.
fn hold_cell(cell: vec2<u32>) {
 let side = f32(pc.grid * pc.scale);
 let origin = vec2<f32>(cell) * side;
 let g = global_flow() * f32(pc.scale);
 let size = vec2<f32>(f32(pc.w), f32(pc.h));
 let first = floor(origin) + 0.5;
 let last = floor(origin + 0.75 * side) + 0.5;
 // Every bilinear tap of b inside the picture: no clamped border pixel in the measure.
 if (any(last >= size) || any(first + g < vec2<f32>(0.5)) || any(last + g > size - 0.5)) { return; }
 var sum = 0.0;
 for (var j = 0u; j < 4u; j++) {
  for (var i = 0u; i < 4u; i++) {
   let q = floor(origin + vec2<f32>(f32(i), f32(j)) * 0.25 * side) + 0.5;
   let here = textureLoad(n1_y, vec2<i32>(q), 0).x;
   let there = bilinear(n2_y, q + g);
   sum += min(abs(here - there), min(abs(here - textureLoad(n2_y, vec2<i32>(q), 0).x), abs(bilinear(n1_y, q + g) - there)));
  }
 }
 atomicAdd(&hold[0], u32(round(sum / 16.0 * 255.0 * HOLD_UNIT)));
 atomicAdd(&hold[1], 1u);
}
const STROKE: f32 = 0.047; // ~12/255 between neighbours: line art, not grain
// Whether pixel c of a may lie on a stroke fixed on screen: a strong edge that b repeats in place
// while the camera's path fails it one way or the other. A line along the pan passes the path and
// travels. It only opens the per-pixel check of camera_choice, which decides.
fn fixed_stroke(c: vec2<i32>, g: vec2<f32>) -> bool {
 let m = vec2<i32>(i32(pc.w) - 1, i32(pc.h) - 1);
 let q = clamp(c, vec2<i32>(0), m);
 let here = textureLoad(n1_y, q, 0).x;
 let after = textureLoad(n2_y, q, 0).x;
 var edge = 0.0;
 for (var k = 0; k < 4; k++) {
  let d = vec2<i32>(select(0, 2 * k - 1, k < 2), select(2 * k - 5, 0, k < 2));
  edge = max(edge, abs(here - textureLoad(n1_y, clamp(q + d, vec2<i32>(0), m), 0).x));
 }
 if (edge < STROKE || abs(here - after) > 0.2 * edge + 0.006) { return false; }
 let at = vec2<f32>(q) + 0.5;
 return max(abs(here - bilinear(n2_y, at + g)), abs(bilinear(n1_y, at - g) - after)) >= 0.5 * edge;
}
// The cell's stroke bits: each quarter of the cell (each way) within 1 px of such a pixel. Only with
// a camera step of half a pixel or more: sharp lettering carried half of a 2 px step already tears.
fn strokes(cell: vec2<u32>) -> u32 {
 let g = global_flow() * f32(pc.scale);
 if (dot(g, g) < 0.25) { return 0u; }
 let side = i32(pc.grid * pc.scale);
 let origin = vec2<i32>(cell) * side;
 var bits = 0u;
 for (var y = -1; y <= side; y++) {
  for (var x = -1; x <= side; x++) {
   if (!fixed_stroke(origin + vec2<i32>(x, y), g)) { continue; }
   // A stroke is a line: three more such pixels within 2 px. A pixel or two that b happens to
   // repeat in textured background would stay behind as a dot.
   var others = 0;
   for (var k = 0; k < 25 && others < 3; k++) {
    if (k != 12 && fixed_stroke(origin + vec2<i32>(x + k % 5 - 2, y + k / 5 - 2), g)) { others++; }
   }
   if (others < 3) { continue; }
   for (var k = 0; k < 9; k++) {
    let q = vec2<i32>(x + k % 3 - 1, y + k / 3 - 1);
    if (all(q >= vec2<i32>(0)) && all(q < vec2<i32>(side))) {
     let part = q * 4 / side;
     bits |= 1u << u32(16 + part.y * 4 + part.x);
    }
   }
  }
 }
 return bits;
}
// What the cell tells about being fixed on screen, bits 2-6, from the mean over 4x4 samples of
// |a - b| in place (x), the same within a pixel (y: a followed figure drifts) and along the camera's
// path, the better of ahead and behind (z: the figure covers one end of the background beside it).
// Fixed: the path fails twice as badly as the place; moving: the reverse; else (a flat panel, a soft
// sky, the outline's own cells, a drawing that changed) it does not tell (0). The 2/255 keeps grain
// from telling. Only with a camera step of 3 px or more: below it the cells cannot tell the two apart.
fn cell_fixed(cell: vec2<u32>) -> u32 {
 let g = global_flow() * f32(pc.scale);
 if (dot(g, g) < 9.0) { return 0u; }
 let side = f32(pc.grid * pc.scale);
 let origin = vec2<f32>(cell) * side;
 let m = vec2<i32>(i32(pc.w) - 1, i32(pc.h) - 1);
 var sum = vec3<f32>(0.0);
 var fixed = 0;
 for (var k = 0; k < 16; k++) {
  let q = floor(origin + vec2<f32>(f32(k % 4), f32(k / 4)) * 0.25 * side) + 0.5;
  let c = min(vec2<i32>(q), m);
  let here = textureLoad(n1_y, c, 0).x;
  let after = textureLoad(n2_y, c, 0).x;
  var still = abs(here - after);
  for (var n = 0; n < 4; n++) {
   let d = vec2<i32>(select(0, 2 * n - 1, n < 2), select(2 * n - 5, 0, n < 2));
   still = min(still, abs(here - textureLoad(n2_y, clamp(c + d, vec2<i32>(0), m), 0).x));
  }
  let path = min(abs(here - bilinear(n2_y, q + g)), abs(bilinear(n1_y, q - g) - after));
  sum += vec3<f32>(abs(here - after), still, path);
  if (path > 2.0 * still + 0.02) { fixed += 1; }
 }
 sum /= 16.0;
 // Four samples of their own are enough: the cell on a thin figure's edge is half background.
 if (sum.z > 2.0 * sum.y + 0.008 || fixed >= 4) { return 4u | (15u << 3u); }
 if (sum.x > 2.0 * sum.z + 0.008) { return 4u; }
 // Bit 1, doubt: neither fits (4/255), as in the outline's band or a pocket of background
 // narrower than two camera steps, where both ends of the path are covered.
 return select(0u, 2u, sum.y > 0.016 && sum.z > 0.016);
}
// Whether flow cell c is fixed after the fill (bits 7-10: most of what tells is fixed), 0 or 15.
fn filled(c: vec2<i32>) -> i32 {
 let size = flow_size();
 let v = clamp(c, vec2<i32>(0), size - 1);
 return select(0, 15, ((atomicLoad(&evidence[u32(v.y) * u32(size.x) + u32(v.x)]) >> 7u) & 15u) >= 8u);
}
// A cell that does not tell (a flat panel, a soft sky, the band the figure covers at one end) takes
// the value of the nearest telling cells along the eight directions, each weighed by nearness, up to
// 48 cells away: a flat interior between fixed cells is fixed, a sky between moving cells moves.
// A fixed cell weighs three moving ones: an edge that stays through a pan is the rarer sign, and the
// flat inside of a thin figure has the moving background as close as its own outline.
@compute @workgroup_size(8, 8)
fn mask_fill(@builtin(global_invocation_id) id: vec3<u32>) {
 let size = flow_size();
 let c = vec2<i32>(id.xy);
 if (c.x >= size.x || c.y >= size.y) { return; }
 let i = id.y * u32(size.x) + id.x;
 let own = atomicLoad(&evidence[i]);
 var value = f32((own >> 3u) & 15u);
 if ((own & 4u) == 0u) {
  var sum = vec2<f32>(0.0);
  var nearest = 1e9;
  for (var k = 0; k < 9; k++) {
   let d = vec2<i32>(k % 3 - 1, k / 3 - 1);
   if (all(d == vec2<i32>(0))) { continue; }
   for (var n = 1; n <= 48; n++) {
    let v = c + n * d;
    if (any(v < vec2<i32>(0)) || any(v >= size)) { break; }
    let word = atomicLoad(&evidence[u32(v.y) * u32(size.x) + u32(v.x)]);
    if ((word & 4u) != 0u) {
     let v = f32((word >> 3u) & 15u);
     sum += vec2<f32>(v, 1.0) * select(1.0, 3.0, v > 0.0) / f32(n);
     if (v > 0.0) { nearest = min(nearest, f32(n) * length(vec2<f32>(d))); }
     break;
    }
   }
  }
  value = select(0.0, sum.x / sum.y, sum.y > 0.0);
  // Doubt holds: beside what is fixed, within two camera steps where neither guess fits and one
  // where both do (a rope's flat inside), the cell stays. A piece of background standing still
  // beside a fixed figure is not seen; a torn one is.
  let reach = length(global_flow()) * f32(pc.scale) / f32(pc.grid * pc.scale) * select(1.0, 2.0, (own & 2u) != 0u);
  if (nearest <= max(reach, 1.5)) { value = 15.0; }
 }
 atomicOr(&evidence[i], u32(round(value)) << 7u);
}
// The mask: the filled values opened (the least of each 3x3, then the most of those: a caption's
// stroke or a mouth on a panning face is thinner than three cells and leaves the mask, so a face is
// not cut into held squares; strokes have their own bits) and smoothed over 3x3.
@compute @workgroup_size(8, 8)
fn mask_smooth(@builtin(global_invocation_id) id: vec3<u32>) {
 let size = flow_size();
 let c = vec2<i32>(id.xy);
 if (c.x >= size.x || c.y >= size.y) { return; }
 // Nothing filled and no stroke within 4 cells of the path one camera step each way: the mask is
 // zero here and at both ends of every path through the cell, and the synthesis skips its checks.
 let step = global_flow() * f32(pc.scale) / f32(pc.grid * pc.scale);
 let wide = abs(step.x) >= abs(step.y);
 let along = select(step.y, step.x, wide);
 let slope = select(0.0, select(step.x, step.y, wide) / along, abs(along) > 1e-6);
 let reach = i32(ceil(abs(along)));
 var busy = false;
 for (var t = -reach - 4; t <= reach + 4 && !busy; t++) {
  let cross = i32(round(f32(clamp(t, -reach, reach)) * slope));
  for (var j = -4; j <= 4 && !busy; j++) {
   let v = clamp(c + select(vec2<i32>(cross + j, t), vec2<i32>(t, cross + j), wide), vec2<i32>(0), size - 1);
   let word = atomicLoad(&evidence[u32(v.y) * u32(size.x) + u32(v.x)]);
   busy = ((word >> 7u) & 15u) >= 8u || (word >> 16u) != 0u;
  }
 }
 if (!busy) { return; }
 var sum = 0;
 for (var k = 0; k < 9; k++) {
  let at = c + vec2<i32>(k % 3 - 1, k / 3 - 1);
  var most = 0;
  for (var n = 0; n < 9; n++) {
   let mid = at + vec2<i32>(n % 3 - 1, n / 3 - 1);
   var least = 15;
   for (var j = 0; j < 9; j++) { least = min(least, filled(mid + vec2<i32>(j % 3 - 1, j / 3 - 1))); }
   most = max(most, least);
  }
  sum += most * (2 - abs(k % 3 - 1)) * (2 - abs(k / 3 - 1));
 }
 atomicOr(&evidence[id.y * u32(size.x) + id.x], 2u | (u32(round(f32(sum) / 240.0 * 31.0)) << 11u));
}
// Once per pair: what each cell tells about the mask and the stroke bits of each vector's evidence word, the pair's unexplained
// difference, and whether the shot was already held (the pair before it was held and showed it).
@compute @workgroup_size(8, 8)
fn classify(@builtin(global_invocation_id) id: vec3<u32>) {
 let size = vec2<u32>(flow_size());
 if (id.x >= size.x || id.y >= size.y) { return; }
 let i = id.y * size.x + id.x;
 atomicStore(&evidence[i], (atomicLoad(&evidence[i]) & 1u) | cell_fixed(id.xy) | strokes(id.xy));
 hold_cell(id.xy);
 if (all(id.xy == vec2<u32>(0u))) {
  let g = global_flow() * f32(pc.scale);
  atomicStore(&hold[3], select(0u, 1u, dot(g, g) >= 0.25));
  let n = atomicLoad(&hold[5]);
  let over = n > 0u && f32(atomicLoad(&hold[4])) > pc.hold_above * HOLD_UNIT * f32(n);
  atomicStore(&hold[2], select(0u, 1u, atomicLoad(&hold[6]) != 0u || (over && atomicLoad(&hold[7]) != 0u)));
 }
}
// The camera does not explain the pair (a figure moves on its own during a pan, or grain and old
// compression swamp it): every in-between picture is a, never a torn guess. A shot held once stays
// held to its end: smooth and held pairs taking turns read worse than either.
fn held_pair() -> bool {
 if (pc.hold_above <= 0.0 || pc.alpha <= 0.0) { return false; }
 let n = atomicLoad(&hold[1]);
 return atomicLoad(&hold[2]) != 0u || (n > 0u && f32(atomicLoad(&hold[0])) > pc.hold_above * HOLD_UNIT * f32(n));
}
// Forward-backward disagreement of the point q of frame a (0) or b (1), and whether it moves with the camera.
fn check(frame: u32, q: vec2<f32>) -> vec2<f32> {
 let s = f32(pc.scale);
 let f = load_flow(frame, q / s);
 let back = load_flow(1u - frame, q / s + f);
 let e = length(f + back);
 return vec2<f32>(e, select(1.0, 0.0, moves_alone(frame, q / s)));
}
// The source position of output point p in the chosen frame (xy) and its disagreement (z),
// with the camera correction where the point moves with the camera. All motion only: camera only
// goes through camera_choice.
fn source(frame: u32, p: vec2<f32>) -> vec3<f32> {
 let shift = vec2<f32>(pc.shift_x, pc.shift_y);
 let q = p + to_frame(frame, p);
 let c = check(frame, q);
 if (c.y > 0.0 && any(shift != vec2<f32>(0.0))) {
  let moved = q - shift;
  if (check(frame, moved).y > 0.0) { return vec3<f32>(moved, c.x); }
 }
 return vec3<f32>(q, c.x);
}
// The nearest picture where it is trusted (grain intact), else the other, else a weighted mix of
// both warped samples: a soft patch in an occlusion reads better than a torn edge. Trust scales with
// how far the picture is carried: the flow's disagreement times that distance is the position error,
// so next to a real picture it is always used as is.
fn synth_point(plane: u32, p: vec2<f32>) -> vec2<f32> {
 // Held: a exactly where the camera's even path puts it, as the pairs around it are shown; whole
 // pixels jumped up to half a pixel off that path, a visible tremor on a standing camera.
 if (held_pair()) { return sample(0u, plane, p - pc.nb[0].xy); }
 let near = select(0u, 1u, pc.alpha > 0.5);
 if (pc.local == 0u) {
  // Camera only: what moves with the camera moves rigidly by the camera's motion, so grain and
  // line art travel as one piece; what is fixed on screen stays as drawn, the picture the file
  // shows at this instant, a, until b's own time.
  let c = camera_choice(a_y, b_y, near, p);
  let g = global_flow() * f32(pc.scale);
  if (c.x >= 1.0) { return sample(0u, plane, p); }
  let pa = p - pc.alpha * g - vec2<f32>(pc.shift_x, pc.shift_y);
  var carried: vec2<f32>;
  if (c.y <= 0.0) {
   carried = sample(0u, plane, pa);
  } else if (c.y >= 1.0) {
   carried = sample(1u, plane, pa + g);
  } else {
   carried = mix(sample(0u, plane, pa), sample(1u, plane, pa + g), c.y);
  }
  if (c.x <= 0.0) { return carried; }
  return mix(carried, sample(0u, plane, p), c.x);
 }
 let first = source(near, p);
 let d_near = min(pc.alpha, 1.0 - pc.alpha);
 if (first.z * d_near <= 0.5) { return sample(near, plane, first.xy); }
 let second = source(1u - near, p);
 let d_other = 1.0 - d_near;
 if (second.z >= 0.0 && second.z * d_other <= 0.5) { return sample(1u - near, plane, second.xy); }
 let wn = d_other / (0.25 + first.z * d_near);
 let wo = d_near / (0.25 + max(second.z, 0.0) * d_other);
 return (wn * sample(near, plane, first.xy) + wo * sample(1u - near, plane, second.xy)) / (wn + wo);
}

@compute @workgroup_size(64)
fn synth(@builtin(global_invocation_id) id: vec3<u32>) {
 let start = (id.x + id.y * 16384u) * 4u;
 if (start >= pc.total) { return; }
 let luma_bytes = pc.w * pc.h * pc.bytes;
 let cw = (pc.w + 1u) / 2u;
 var word = 0u;
 var last = vec3<i32>(-1);
 var value = vec2<f32>(0.0);
 for (var i = 0u; i < 4u; i += pc.bytes) {
  let at = start + i;
  var v = 0.0;
  if (at < luma_bytes) {
   let index = at / pc.bytes;
   let x = index % pc.w; let y = index / pc.w;
   v = synth_point(0u, vec2<f32>(f32(x), f32(y)) + 0.5).x;
  } else if (at >= pc.uv_offset) {
   let index = (at - pc.uv_offset) / pc.bytes;
   let x = (index / 2u) % cw; let y = index / (cw * 2u);
   let key = vec3<i32>(1, i32(x), i32(y));
   if (any(key != last)) {
    value = synth_point(1u, vec2<f32>(f32(x) * 2.0 + 0.5, f32(y) * 2.0 + 1.0));
    last = key;
   }
   v = select(value.y, value.x, index % 2u == 0u);
  }
  var packed: u32;
  if (pc.bytes == 1u) { packed = u32(clamp(round(v * 255.0), 0.0, 255.0)); }
  else { packed = u32(clamp(round(v * 65535.0 / 64.0), 0.0, 1023.0)) << 6u; }
  word |= packed << (i * 8u);
 }
 out[id.x + id.y * 16384u] = word;
}

// Blend: the centre picture (bindings 0, 1) mixed with up to four neighbours, each shifted by one
// offset for the whole picture (neighbour 0 on bindings 2, 3; 1 to 3 on 11 to 16). Four passes:
// blend_align writes the aligned neighbour minus the centre (luma) to `sa`, blend_mean the absolute
// 3x3 mean of it, blend_max the horizontal 9-wide maximum of that (to `sb`), and `blend` takes the
// vertical maximum, turns it into the neighbour's weight at that pixel, and writes the picture.
const CENTRE: f32 = 3.0;
// The guard, in 8-bit levels; the pictures are read as 0..1 at either depth, so 10-bit needs no scaling.
const GUARD_LOW: f32 = 16.0 / 255.0;
const GUARD_HIGH: f32 = 20.0 / 255.0;
// The chroma guard, per chroma pixel: luma alone passes a neighbour of the same brightness and
// another colour (a tan jacket over a blue sky) and its colour ghosts. Aligned neighbours stay under
// 1.3 levels on a clean pan and under 6 on 99.3% of a grainy one.
const CHROMA_LOW: f32 = 6.0 / 255.0;
const CHROMA_HIGH: f32 = 10.0 / 255.0;
@group(0) @binding(11) var n1_y: texture_2d<f32>;
@group(0) @binding(12) var n1_uv: texture_2d<f32>;
@group(0) @binding(13) var n2_y: texture_2d<f32>;
@group(0) @binding(14) var n2_uv: texture_2d<f32>;
@group(0) @binding(15) var n3_y: texture_2d<f32>;
@group(0) @binding(16) var n3_uv: texture_2d<f32>;
// Per neighbour k and pixel i of N = w * h: sa[k * N + i] difference, sa[(4 + k) * N + i] its mean; sb[k * N + i] maximum.
@group(0) @binding(17) var<storage, read_write> sa: array<f32>;
@group(0) @binding(18) var<storage, read_write> sb: array<f32>;
// Lanczos-4 weights of the four neighbours, normalised: [k * 16 + i] along x, [k * 16 + 8 + i] along y.
var<workgroup> lw: array<f32, 64>;

fn nb_fetch(k: u32, plane: u32, c: vec2<i32>) -> vec2<f32> {
 switch k {
  case 0u: {
   if (plane == 0u) { return textureLoad(b_y, c, 0).xx; }
   return textureLoad(b_uv, c, 0).xy;
  }
  case 1u: {
   if (plane == 0u) { return textureLoad(n1_y, c, 0).xx; }
   return textureLoad(n1_uv, c, 0).xy;
  }
  case 2u: {
   if (plane == 0u) { return textureLoad(n2_y, c, 0).xx; }
   return textureLoad(n2_uv, c, 0).xy;
  }
  default: {
   if (plane == 0u) { return textureLoad(n3_y, c, 0).xx; }
   return textureLoad(n3_uv, c, 0).xy;
  }
 }
}
// Offset of neighbour k in the pixels of the plane (the chroma planes have half the resolution).
fn nb_shift(k: u32, plane: u32) -> vec2<f32> {
 let o = pc.nb[k].xy;
 return select(o, o * 0.5, plane == 1u);
}
// Once per workgroup of 64: the weights of `sample`, computed for the four offsets, not per pixel.
fn tap_weights(li: u32, plane: u32) {
 let k = li / 16u;
 let i = li % 8u;
 let s = nb_shift(k, plane);
 let u = select(s.x, s.y, (li / 8u) % 2u == 1u);
 let w = lanczos(f32(i) - 3.0 - (u - floor(u)));
 lw[li] = w;
 workgroupBarrier();
 var sum = 0.0;
 for (var j = 0u; j < 8u; j++) { sum += lw[li - i + j]; }
 workgroupBarrier();
 lw[li] = w / sum;
 workgroupBarrier();
}
// What `sample` returns for neighbour k at pixel p of the plane: its picture at p + the offset.
fn aligned(k: u32, plane: u32, p: vec2<i32>, size: vec2<i32>) -> vec2<f32> {
 let s = nb_shift(k, plane);
 let fl = floor(s);
 let frac = s - fl;
 let base = p + vec2<i32>(fl);
 let lo = vec2<i32>(0);
 if (all(abs(frac) < vec2<f32>(1e-4))) { return nb_fetch(k, plane, clamp(base, lo, size - 1)); }
 var acc = vec2<f32>(0.0);
 for (var j = 0; j < 8; j++) {
  var row = vec2<f32>(0.0);
  for (var i = 0; i < 8; i++) {
   row += lw[k * 16u + u32(i)] * nb_fetch(k, plane, clamp(base + vec2<i32>(i - 3, j - 3), lo, size - 1));
  }
  acc += lw[k * 16u + 8u + u32(j)] * row;
 }
 // The anti-ringing clamp of `sample`.
 let c0 = clamp(base, lo, size - 1);
 let c1 = clamp(base + vec2<i32>(1, 1), lo, size - 1);
 let n0 = nb_fetch(k, plane, c0); let n1 = nb_fetch(k, plane, vec2<i32>(c1.x, c0.y));
 let n2 = nb_fetch(k, plane, vec2<i32>(c0.x, c1.y)); let n3 = nb_fetch(k, plane, c1);
 return clamp(acc, min(min(n0, n1), min(n2, n3)), max(max(n0, n1), max(n2, n3)));
}
@compute @workgroup_size(8, 8)
fn blend_align(@builtin(global_invocation_id) id: vec3<u32>, @builtin(local_invocation_index) li: u32) {
 tap_weights(li, 0u);
 if (id.x >= pc.w || id.y >= pc.h) { return; }
 let p = vec2<i32>(id.xy);
 let c = textureLoad(a_y, p, 0).x;
 let n = pc.w * pc.h;
 for (var k = 0u; k < pc.count; k++) {
  if (pc.nb[k].z <= 0.0) { continue; }
  sa[k * n + id.y * pc.w + id.x] = aligned(k, 0u, p, vec2<i32>(i32(pc.w), i32(pc.h))).x - c;
 }
}
@compute @workgroup_size(8, 8)
fn blend_mean(@builtin(global_invocation_id) id: vec3<u32>) {
 if (id.x >= pc.w || id.y >= pc.h) { return; }
 let m = vec2<i32>(i32(pc.w) - 1, i32(pc.h) - 1);
 let n = pc.w * pc.h;
 for (var k = 0u; k < pc.count; k++) {
  if (pc.nb[k].z <= 0.0) { continue; }
  var sum = 0.0;
  for (var j = -1; j <= 1; j++) {
   for (var i = -1; i <= 1; i++) {
    let q = clamp(vec2<i32>(id.xy) + vec2<i32>(i, j), vec2<i32>(0), m);
    sum += sa[k * n + u32(q.y) * pc.w + u32(q.x)];
   }
  }
  sa[(4u + k) * n + id.y * pc.w + id.x] = abs(sum / 9.0);
 }
}
@compute @workgroup_size(8, 8)
fn blend_max(@builtin(global_invocation_id) id: vec3<u32>) {
 if (id.x >= pc.w || id.y >= pc.h) { return; }
 let n = pc.w * pc.h;
 for (var k = 0u; k < pc.count; k++) {
  if (pc.nb[k].z <= 0.0) { continue; }
  var top = 0.0;
  for (var i = -4; i <= 4; i++) {
   let x = u32(clamp(i32(id.x) + i, 0, i32(pc.w) - 1));
   top = max(top, sa[(4u + k) * n + id.y * pc.w + x]);
  }
  sb[k * n + id.y * pc.w + id.x] = top;
 }
}
// How much neighbour k counts at luma pixel p, 0 to 1: the largest guard value within 4 px.
fn trust(k: u32, p: vec2<i32>) -> f32 {
 let n = pc.w * pc.h;
 var top = 0.0;
 for (var j = -4; j <= 4; j++) {
  let y = u32(clamp(p.y + j, 0, i32(pc.h) - 1));
  top = max(top, sb[k * n + y * pc.w + u32(p.x)]);
 }
 return 1.0 - smoothstep(GUARD_LOW, GUARD_HIGH, top);
}
// The blended value of pixel p of the plane (0 luma, 1 chroma). Chroma takes the weights of the
// luma pixel at its top left, lowered where the neighbour's colour differs.
fn blend_point(plane: u32, p: vec2<i32>) -> vec2<f32> {
 let luma = vec2<i32>(i32(pc.w), i32(pc.h));
 var c: vec2<f32>;
 var size = luma;
 var at = p;
 if (plane == 0u) { c = textureLoad(a_y, p, 0).xx; }
 else {
  c = textureLoad(a_uv, p, 0).xy;
  size = (luma + 1) / 2;
  at = min(p * 2, luma - 1);
 }
 var sum = vec2<f32>(0.0);
 var total = CENTRE;
 for (var k = 0u; k < pc.count; k++) {
  let base = pc.nb[k].z;
  if (base <= 0.0) { continue; }
  var w = base * trust(k, at);
  var e: vec2<f32>;
  if (plane == 0u) { e = vec2<f32>(sa[k * pc.w * pc.h + u32(p.y) * pc.w + u32(p.x)]); }
  else {
   e = aligned(k, 1u, p, size) - c;
   w *= 1.0 - smoothstep(CHROMA_LOW, CHROMA_HIGH, max(abs(e.x), abs(e.y)));
  }
  sum += w * e;
  total += w;
 }
 return c + sum / total;
}
// The packed picture (luma rows, then interleaved chroma rows) of the blend, one word per invocation.
@compute @workgroup_size(64)
fn blend(@builtin(global_invocation_id) id: vec3<u32>, @builtin(local_invocation_index) li: u32) {
 tap_weights(li, 1u);
 let start = (id.x + id.y * 16384u) * 4u;
 if (start >= pc.total) { return; }
 let luma_bytes = pc.w * pc.h * pc.bytes;
 let cw = (pc.w + 1u) / 2u;
 var word = 0u;
 var last = vec3<i32>(-1);
 var value = vec2<f32>(0.0);
 for (var i = 0u; i < 4u; i += pc.bytes) {
  let at = start + i;
  var v = 0.0;
  if (at < luma_bytes) {
   let index = at / pc.bytes;
   let x = index % pc.w; let y = index / pc.w;
   v = blend_point(0u, vec2<i32>(i32(x), i32(y))).x;
  } else if (at >= pc.uv_offset) {
   let index = (at - pc.uv_offset) / pc.bytes;
   let x = (index / 2u) % cw; let y = index / (cw * 2u);
   let key = vec3<i32>(1, i32(x), i32(y));
   if (any(key != last)) {
    value = blend_point(1u, vec2<i32>(i32(x), i32(y)));
    last = key;
   }
   v = select(value.y, value.x, index % 2u == 0u);
  }
  var packed: u32;
  if (pc.bytes == 1u) { packed = u32(clamp(round(v * 255.0), 0.0, 255.0)); }
  else { packed = u32(clamp(round(v * 65535.0 / 64.0), 0.0, 1023.0)) << 6u; }
  word |= packed << (i * 8u);
 }
 out[id.x + id.y * 16384u] = word;
}

fn source_delta(frame: u32, p: vec2<f32>) -> vec3<f32> {
 let shift = vec2<f32>(pc.shift_x, pc.shift_y);
 let d = to_frame(frame, p);
 let q = p + d;
 let c = check(frame, q);
 if (c.y > 0.0 && any(shift != vec2<f32>(0.0))) {
  if (check(frame, q - shift).y > 0.0) { return vec3<f32>(d - shift, c.x); }
 }
 return vec3<f32>(d, c.x);
}

fn fetch_rgb(frame: u32, c: vec2<i32>, origin: vec2<i32>, size: vec2<i32>) -> vec3<f32> {
 let p = origin + clamp(c, vec2<i32>(0), size - 1);
 if (frame == 0u) { return textureLoad(a_y, p, 0).rgb; }
 return textureLoad(b_y, p, 0).rgb;
}

fn sample_rgb(frame: u32, q: vec2<f32>, origin: vec2<i32>, size: vec2<i32>) -> vec3<f32> {
 let u = q - 0.5;
 let r = round(u);
 if (all(abs(u - r) < vec2<f32>(1e-4))) {
  return fetch_rgb(frame, vec2<i32>(r), origin, size);
 }
 let base = floor(u);
 let frac = u - base;
 var wx: array<f32, 8>; var wy: array<f32, 8>;
 var sx = 0.0; var sy = 0.0;
 for (var i = 0; i < 8; i++) {
  wx[i] = lanczos(f32(i - 3) - frac.x); sx += wx[i];
  wy[i] = lanczos(f32(i - 3) - frac.y); sy += wy[i];
 }
 var acc = vec3<f32>(0.0);
 for (var j = 0; j < 8; j++) {
  var row = vec3<f32>(0.0);
  for (var i = 0; i < 8; i++) {
   row += wx[i] * fetch_rgb(frame, vec2<i32>(base) + vec2<i32>(i - 3, j - 3), origin, size);
  }
  acc += wy[j] * row;
 }
 let c0 = vec2<i32>(base);
 let n0 = fetch_rgb(frame, c0, origin, size);
 let n1 = fetch_rgb(frame, c0 + vec2<i32>(1, 0), origin, size);
 let n2 = fetch_rgb(frame, c0 + vec2<i32>(0, 1), origin, size);
 let n3 = fetch_rgb(frame, c0 + vec2<i32>(1, 1), origin, size);
 return clamp(acc / (sx * sy), min(min(n0, n1), min(n2, n3)), max(max(n0, n1), max(n2, n3)));
}

var<workgroup> sc_wx: array<f32, 8>;
var<workgroup> sc_wy: array<f32, 8>;
var<workgroup> sc_tile: array<vec3<f32>, 225>;
var<workgroup> sc_horiz: array<vec3<f32>, 120>;

fn sample_rgb_shared(lid: vec2<u32>, frame: u32, local_px: vec2<i32>, delta: vec2<f32>, is_snap: bool, origin: vec2<i32>, out_size: vec2<i32>) -> vec3<f32> {
 if (is_snap) {
  return fetch_rgb(frame, local_px + vec2<i32>(round(delta)), origin, out_size);
 }
 var sx = 0.0; var sy = 0.0;
 for (var k = 0u; k < 8u; k++) { sx += sc_wx[k]; sy += sc_wy[k]; }
 var acc = vec3<f32>(0.0);
 for (var j = 0u; j < 8u; j++) {
  acc += sc_wy[j] * sc_horiz[(lid.y + j) * 8u + lid.x];
 }
 let base = (lid.y + 3u) * 15u + (lid.x + 3u);
 let n0 = sc_tile[base];
 let n1 = sc_tile[base + 1u];
 let n2 = sc_tile[base + 15u];
 let n3 = sc_tile[base + 16u];
 return clamp(acc / (sx * sy), min(min(n0, n1), min(n2, n3)), max(max(n0, n1), max(n2, n3)));
}

// Screen-space synthesis from already-restored target-linear images R_a (a_y) and R_b (b_y),
// writing target-linear RGB across the full canvas into target_rgb.
// pc.nb[1]: canvas_w, canvas_h, origin_x, origin_y (u32/i32 bits); pc.nb[2]: out_w, out_h (u32 bits), black_nits.
@compute @workgroup_size(8, 8)
fn synth_canvas(
 @builtin(global_invocation_id) id: vec3<u32>,
 @builtin(local_invocation_index) li: u32,
 @builtin(local_invocation_id) lid: vec3<u32>,
 @builtin(workgroup_id) wg: vec3<u32>,
) {
 let canvas = vec2<u32>(bitcast<u32>(pc.nb[1].x), bitcast<u32>(pc.nb[1].y));
 let origin = vec2<i32>(bitcast<i32>(pc.nb[1].z), bitcast<i32>(pc.nb[1].w));
 let out_size = vec2<i32>(bitcast<i32>(pc.nb[2].x), bitcast<i32>(pc.nb[2].y));
 let src_f = vec2<f32>(f32(pc.w), f32(pc.h));
 let out_f = vec2<f32>(out_size);
 let to_src = src_f / out_f;
 let to_out = out_f / src_f;
 let is_held = held_pair();
 let uniform_path = is_held || pc.local == 0u;
 let wg_local0 = vec2<i32>(wg.xy * 8u) - origin;
 let wg_overlaps = wg_local0.x + 8 > 0 && wg_local0.y + 8 > 0
  && wg_local0.x < out_size.x && wg_local0.y < out_size.y;
 let sample_frame = select(select(0u, 1u, pc.alpha > 0.5), 0u, is_held);
 var delta = -pc.nb[0].xy * to_out;
 if (!is_held) {
  let g = global_flow() * f32(pc.scale);
  let carried = select(-pc.alpha * g, (1.0 - pc.alpha) * g, sample_frame == 1u);
  delta = (carried - vec2<f32>(pc.shift_x, pc.shift_y)) * to_out;
 }
 let fdelta = floor(delta);
 let frac = delta - fdelta;
 let is_snap = min(frac.x, 1.0 - frac.x) < 1e-4 && min(frac.y, 1.0 - frac.y) < 1e-4;
 let use_shared = uniform_path && wg_overlaps && !is_snap;
 if (use_shared) {
  let base0 = wg_local0 + vec2<i32>(fdelta);
  if (li < 8u) {
   let d = f32(i32(li) - 3);
   sc_wx[li] = lanczos(d - frac.x);
   sc_wy[li] = lanczos(d - frac.y);
  }
  for (var i = li; i < 225u; i += 64u) {
   let tap = base0 + vec2<i32>(i32(i % 15u) - 3, i32(i / 15u) - 3);
   sc_tile[i] = fetch_rgb(sample_frame, tap, origin, out_size);
  }
  workgroupBarrier();
  for (var i = li; i < 120u; i += 64u) {
   let hx = i % 8u;
   let hy = i / 8u;
   let row_base = hy * 15u + hx;
   var row = vec3<f32>(0.0);
   for (var k = 0u; k < 8u; k++) {
    row += sc_wx[k] * sc_tile[row_base + k];
   }
   sc_horiz[i] = row;
  }
  workgroupBarrier();
 }
 if (id.x >= canvas.x || id.y >= canvas.y) { return; }
 let local_px = vec2<i32>(id.xy) - origin;
 if (local_px.x < 0 || local_px.y < 0 || local_px.x >= out_size.x || local_px.y >= out_size.y) {
  let black = pc.nb[2].z;
  textureStore(target_rgb, vec2<i32>(id.xy), vec4<f32>(black, black, black, 1.0));
  return;
 }
 let p_out = vec2<f32>(local_px) + 0.5;
 let p_src = p_out * to_src;
 var rgb: vec3<f32>;
 if (is_held) {
  rgb = sample_rgb_shared(lid.xy, 0u, local_px, delta, is_snap, origin, out_size);
 } else if (pc.local == 0u) {
  // The same choice as synth_point, on the shown pictures' luma.
  let c = camera_choice(n1_uv, n3_y, sample_frame, p_src);
  if (c.x >= 1.0) {
   rgb = fetch_rgb(0u, local_px, origin, out_size);
  } else {
   var s: vec3<f32>;
   let far = select(c.y, 1.0 - c.y, sample_frame == 1u);
   if (far < 1.0) { s = sample_rgb_shared(lid.xy, sample_frame, local_px, delta, is_snap, origin, out_size); }
   if (far > 0.0) {
    // The shared tile holds the near picture; the other one is sampled on its own.
    let g = global_flow() * f32(pc.scale);
    let carried = select((1.0 - pc.alpha) * g, -pc.alpha * g, sample_frame == 1u);
    let t = sample_rgb(1u - sample_frame, p_out + (carried - vec2<f32>(pc.shift_x, pc.shift_y)) * to_out, origin, out_size);
    if (far < 1.0) { s = mix(s, t, far); } else { s = t; }
   }
   if (c.x > 0.0) {
    rgb = mix(s, fetch_rgb(0u, local_px, origin, out_size), c.x);
   } else {
    rgb = s;
   }
  }
 } else {
  let near = select(0u, 1u, pc.alpha > 0.5);
  let first = source_delta(near, p_src);
  let q_first = p_out + first.xy * to_out;
  if (first.z < 0.0) {
   let held = fetch_rgb(0u, local_px, origin, out_size);
   if (first.z <= -1.0) { rgb = held; }
   else { rgb = mix(sample_rgb(near, q_first, origin, out_size), held, -first.z); }
  } else {
   let d_near = min(pc.alpha, 1.0 - pc.alpha);
   if (first.z * d_near <= 0.5) {
    rgb = sample_rgb(near, q_first, origin, out_size);
   } else {
    let second = source_delta(1u - near, p_src);
    let q_second = p_out + second.xy * to_out;
    let d_other = 1.0 - d_near;
    if (second.z >= 0.0 && second.z * d_other <= 0.5) {
     rgb = sample_rgb(1u - near, q_second, origin, out_size);
    } else {
     let wn = d_other / (0.25 + first.z * d_near);
     let wo = d_near / (0.25 + max(second.z, 0.0) * d_other);
     rgb = (wn * sample_rgb(near, q_first, origin, out_size)
      + wo * sample_rgb(1u - near, q_second, origin, out_size)) / (wn + wo);
    }
   }
  }
 }
 textureStore(target_rgb, vec2<i32>(id.xy), vec4<f32>(rgb, 1.0));
}
