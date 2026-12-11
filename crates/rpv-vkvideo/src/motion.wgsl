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
 flags: u32,                 // classify bit 0: skip match_bits; bit 1: skip hold_cell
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
@group(0) @binding(7) var lin_sampler: sampler;
@group(0) @binding(8) var<storage, read_write> stats: array<atomic<u32>>;
@group(0) @binding(9) var<storage, read_write> out: array<atomic<u32>>;
// One word per flow vector: bit 0 where frame a has texture, the only places whose flow is evidence.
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
// [6] estimator camera S10.5 word, [7] near_x count (native), [8] near_y count (native), [9] spare,
// [10..] flow histograms of consistent textured points: x then y, BINS bins of 1/8 flow pixel.
// Flat areas carry no motion evidence (the accelerator reports zero there), so they do not vote.
const BINS: u32 = 2048u;
const STATS_HDR: u32 = 10u;
const TEXTURE: f32 = 0.012; // ~3/255 between neighbours
var<workgroup> block: atomic<u32>;
var<workgroup> agree: atomic<u32>;
var<workgroup> textured: atomic<u32>;
var<workgroup> counted: atomic<u32>;
var<workgroup> near_x_wg: atomic<u32>;
var<workgroup> near_y_wg: atomic<u32>;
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
  atomicStore(&near_x_wg, 0u); atomicStore(&near_y_wg, 0u);
 }
 workgroupBarrier();
 let native = pc.local != 0u;
 var gx_bin = 0.0;
 var gy_bin = 0.0;
 if (native) {
  let cam_w = atomicLoad(&stats[6]);
  let cx = i32(cam_w << 16u) >> 16;
  let cy = i32(cam_w) >> 16;
  gx_bin = round(f32(cx) / 4.0);
  gy_bin = round(f32(cy) / 4.0);
 }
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
    if (native) {
     if (abs(round(f.x * 8.0) - gx_bin) <= 8.0) { atomicAdd(&near_x_wg, 1u); }
     if (abs(round(f.y * 8.0) - gy_bin) <= 8.0) { atomicAdd(&near_y_wg, 1u); }
    } else {
     atomicAdd(&stats[STATS_HDR + bin(f.x)], 1u);
     atomicAdd(&stats[STATS_HDR + BINS + bin(f.y)], 1u);
    }
   }
  }
  let d = u32(round(abs(luma_at(s) - textureLoad(b_y, s, 0).x) * 1020.0));
  atomicAdd(&block, d);
 }
 workgroupBarrier();
 if (li == 0u) {
  let n = max(atomicLoad(&counted), 1u);
  let sum = atomicLoad(&block);
  let ag = atomicLoad(&agree);
  atomicMax(&stats[4], sum / n);
  atomicAdd(&stats[3], sum);
  atomicAdd(&stats[0], ag);
  atomicAdd(&stats[1], ag);
  atomicAdd(&stats[2], atomicLoad(&textured));
  atomicAdd(&stats[5], n);
  if (native) {
   atomicAdd(&stats[7], atomicLoad(&near_x_wg));
   atomicAdd(&stats[8], atomicLoad(&near_y_wg));
  }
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
  if (ha > 0u) { atomicAdd(&stats[STATS_HDR + li], ha); }
  let hb = atomicLoad(&hist_b[li]);
  if (hb > 0u) { atomicAdd(&stats[STATS_HDR + 16u + li], hb); }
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
// Whether flow cell c in frame a (0) or b (1) moves on its own: at least 5 of the 9 nearest
// vectors have texture, agree both ways and differ from the camera.
fn cell_moves_alone(frame: u32, c: vec2<i32>) -> bool {
 let g = select(-1.0, 1.0, frame == 0u) * global_flow();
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
// Precomputed in `classify` (`evidence` bits 1..3) when inside bounds, else evaluated on demand.
fn moves_alone(frame: u32, qf: vec2<f32>) -> bool {
 let c = vec2<i32>(floor(qf / f32(pc.grid)));
 let size = flow_size();
 if (all(c >= vec2<i32>(0)) && all(c < size)) {
  let ev = atomicLoad(&evidence[u32(c.y) * u32(size.x) + u32(c.x)]);
  if ((ev & 8u) != 0u) { return (ev & (2u << frame)) != 0u; }
 }
 return cell_moves_alone(frame, c);
}
// Luma of t at source point q, hardware bilinear.
fn bilinear(t: texture_2d<f32>, q: vec2<f32>) -> f32 {
 return textureSampleLevel(t, lin_sampler, q / vec2<f32>(f32(pc.w), f32(pc.h)), 0.0).x;
}
fn hold_cell_quant(cell: vec2<u32>) -> vec2<u32> {
 let side = f32(pc.grid * pc.scale);
 let origin = vec2<f32>(cell) * side;
 let g = global_flow() * f32(pc.scale);
 let size = vec2<f32>(f32(pc.w), f32(pc.h));
 let first = floor(origin) + 0.5;
 let last = floor(origin + 0.75 * side) + 0.5;
 // Every bilinear tap of b inside the picture: no clamped border pixel in the measure.
 if (any(last >= size) || any(first + g < vec2<f32>(0.5)) || any(last + g > size - 0.5)) { return vec2<u32>(0u); }
 var sum = 0.0;
 for (var j = 0u; j < 4u; j++) {
  for (var i = 0u; i < 4u; i++) {
   let q = floor(origin + vec2<f32>(f32(i), f32(j)) * 0.25 * side) + 0.5;
   let here = textureLoad(n1_y, vec2<i32>(q), 0).x;
   let there = bilinear(n2_y, q + g);
   sum += min(abs(here - there), min(abs(here - textureLoad(n2_y, vec2<i32>(q), 0).x), abs(bilinear(n1_y, q + g) - there)));
  }
 }
 return vec2<u32>(u32(round(sum / 16.0 * 255.0 * HOLD_UNIT)), 1u);
}
// The smooth warp of the camera-only picture, written once per pair by the classification: two
// runs of one word per flow vector (a cell). A unit is a quarter of a cell each way (1 px up to
// 1080p, 2 px above), an entry half a cell.
// [0, n): bit k where unit k of the cell (4 a row) matches along the camera's step; then one byte
// per entry (2 a row), its distance in entries to the nearest seed of its row (255: none in reach).
// [n, 2n): bits 0-3, the cell's entries that hold not-camera evidence (seeds); then one byte per
// entry, the ramp: 0 on the grown evidence, 255 a ramp's length from it.
// [2n]: the ramp's length (f32 bits). The pictures read the warp only when hold[3] says the
// classification ran on a moving camera; the analysis zeroes `hold`, so a classification that
// never ran leaves no weights to be read: everything travels.
@group(0) @binding(21) var<storage, read_write> warp: array<u32>;
const MATCH: f32 = 7.0 / 255.0; // luma plus half of each chroma, 3x3 means (the voted prototype)

// The camera's step a -> b in source pixels.
fn camera_step() -> vec2<f32> { return global_flow() * f32(pc.scale); }
// Under half a pixel nothing tells fixed from carried, and everything travels.
fn camera_moves() -> bool { let g = camera_step(); return dot(g, g) >= 0.25; }
fn entry_size() -> f32 { return f32(pc.grid * pc.scale) * 0.5; }
// The prototype's lengths are pixels of a 720-line picture. The evidence grows 3 of them, plus
// what the entries' grid can hide of a distance (never under 3), and at least an entry and a half:
// every pixel of a seed entry then reads a ramp of exactly zero.
fn warp_grow() -> f32 { return max(3.0 * f32(pc.h) / 720.0 + 0.75 * entry_size(), 1.5 * entry_size()); }
// The ramp's length: 2.8 camera steps (the stretch peaks at 1.5 * displacement / ramp, 0.27 at the
// middle instant), within 8 to 128 px of 720 lines, and never under twice the largest displacement
// the classifying picture tells of (a whole step plus its path correction). Classification only:
// the pictures read the length it wrote, and warp_weight covers a displacement larger than that.
// shortcut: a row distance is a byte, so past 250 entries (a 250 px step at 1080p) the ramp stops growing.
// The ramp's length depends strictly on the pair's camera step (never on whichever picture's
// path correction happened to classify the pair first). `warp_cols` stores grown Euclidean distance
// normalized by `warp_store_max()` so `warp_weight` can deterministically widen the ramp per
// picture whenever a path correction exceeds the base ramp without ever moving fixed evidence.
fn warp_ramp() -> f32 { return warp_ramp_for(0.0); }
// The same for a pair whose classifying picture had a path correction `shift` long.
fn warp_ramp_for(shift: f32) -> f32 {
 let s = f32(pc.h) / 720.0;
 let c = length(camera_step());
 return min(max(clamp(2.8 * c, 8.0 * s, 128.0 * s), 2.0 * (c + shift)), 250.0 * entry_size() - warp_grow());
}
// Maximum grown distance stored in the warp field (in source pixels), independent of `pc.shift`.
fn warp_store_max() -> f32 {
 let s = f32(pc.h) / 720.0;
 return min(max(warp_ramp_for(0.0), 32.0 * s), 250.0 * entry_size() - warp_grow());
}
// How far the stored distance field reaches, in entries.
fn warp_reach() -> i32 { return i32(ceil((warp_store_max() + warp_grow()) / entry_size())) + 1; }
fn chroma_at(t: texture_2d<f32>, c: vec2<i32>) -> vec2<f32> {
 let m = vec2<i32>(i32((pc.w + 1u) / 2u) - 1, i32((pc.h + 1u) / 2u) - 1);
 return textureLoad(t, clamp(c, vec2<i32>(0), m), 0).xy;
}
var<workgroup> hold_sum_wg: atomic<u32>;
var<workgroup> hold_cnt_wg: atomic<u32>;
var<workgroup> warp_line: array<u32, 1024>;
var<workgroup> warp_col_has: atomic<u32>;

// Once per pair: each cell's match bits, the pair's unexplained difference, optional `moves_alone`
// bits in `evidence[]`, and workgroup-reduced `hold` totals.
@compute @workgroup_size(8, 8)
fn classify(@builtin(global_invocation_id) id: vec3<u32>, @builtin(local_invocation_index) li: u32) {
 if (li == 0u) {
  atomicStore(&hold_sum_wg, 0u);
  atomicStore(&hold_cnt_wg, 0u);
 }
 workgroupBarrier();
 let size = vec2<u32>(flow_size());
 let in_bounds = id.x < size.x && id.y < size.y;
 if (in_bounds) {
  let run_match = (pc.flags & 1u) == 0u && camera_moves();
  let run_hold = (pc.flags & 2u) == 0u;
  if (run_match) {
   let g = camera_step();
   let side = i32(pc.grid * pc.scale);
   let unit = side / 4;
   let pic_size = vec2<f32>(f32(pc.w), f32(pc.h));
   let m = vec2<i32>(i32(pc.w) - 1, i32(pc.h) - 1);
   var d: array<f32, 36>;
   var s: array<f32, 36>;
   var inner_there: array<f32, 16>;
   for (var k = 0; k < 36; k++) {
    let ix = k % 6;
    let iy = k / 6;
    let c = vec2<i32>(id.xy) * side + vec2<i32>(ix - 1, iy - 1) * unit + unit / 2;
    let at = clamp(c, vec2<i32>(0), m);
    let here = textureLoad(n1_y, at, 0).x;
    let there = bilinear(n2_y, vec2<f32>(c) + 0.5 + g);
    d[k] = here - there;
    s[k] = here - textureLoad(n2_y, at, 0).x;
    if (pc.scale == 1u && ix >= 1 && ix <= 4 && iy >= 1 && iy <= 4) {
     inner_there[(iy - 1) * 4 + (ix - 1)] = there;
    }
   }
   let csize = vec2<f32>(f32((pc.w + 1u) / 2u), f32((pc.h + 1u) / 2u));
   var own_c: array<vec2<f32>, 4>;
   var still_c: array<vec2<f32>, 4>;
   var far_c: array<vec2<f32>, 4>;
   if (pc.scale == 1u) {
    let base_cc = vec2<i32>(id.xy) * 2;
    for (var q = 0; q < 4; q++) {
     let cc = base_cc + vec2<i32>(q % 2, q / 2);
     own_c[q] = chroma_at(n1_uv, cc);
     still_c[q] = chroma_at(n2_uv, cc);
     far_c[q] = textureSampleLevel(n2_uv, lin_sampler, (vec2<f32>(cc) + 0.5 + g * 0.5) / csize, 0.0).xy;
    }
   }
   var bits = 0u;
   for (var k = 0; k < 16; k++) {
    let c = vec2<i32>(id.xy) * side + vec2<i32>(k % 4, k / 4) * unit + unit / 2;
    let at = vec2<f32>(c) + 0.5;
    if (any(c > m) || any(at + g < vec2<f32>(0.0)) || any(at + g > pic_size)) { bits |= 1u << u32(k); continue; }
    var sum = 0.0;
    var still = 0.0;
    for (var j = 0; j < 9; j++) {
     let i = (k / 4 + j / 3) * 6 + k % 4 + j % 3;
     sum += d[i];
     still += s[i];
    }
    var own: vec2<f32>;
    var still_uv: vec2<f32>;
    var far: vec2<f32>;
    if (pc.scale == 1u) {
     let q = (k / 8) * 2 + (k % 4) / 2;
     own = own_c[q];
     still_uv = still_c[q];
     far = far_c[q];
    } else {
     let cc = c / 2;
     own = chroma_at(n1_uv, cc);
     still_uv = chroma_at(n2_uv, cc);
     far = textureSampleLevel(n2_uv, lin_sampler, (vec2<f32>(cc) + 0.5 + g * 0.5) / csize, 0.0).xy;
    }
    let tint = abs(own - far);
    let tint_still = abs(own - still_uv);
    let moved = abs(sum) / 9.0 + 0.5 * (tint.x + tint.y);
    let stayed = abs(still) / 9.0 + 0.5 * (tint_still.x + tint_still.y);
    if (moved < MATCH || stayed >= moved) { bits |= 1u << u32(k); }
   }
   warp[id.y * size.x + id.x] = bits;
   if (run_hold) {
    if (pc.scale == 1u) {
     let side_f = f32(side);
     let origin = vec2<f32>(id.xy) * side_f;
     let first = floor(origin) + 0.5;
     let last = floor(origin + 0.75 * side_f) + 0.5;
     if (!any(last >= pic_size) && !any(first + g < vec2<f32>(0.5)) && !any(last + g > pic_size - 0.5)) {
      var hsum = 0.0;
      for (var j = 0u; j < 4u; j++) {
       for (var i = 0u; i < 4u; i++) {
        let idx = (j + 1u) * 6u + (i + 1u);
        let q = origin + vec2<f32>(f32(i), f32(j)) + 0.5;
        let there = inner_there[j * 4u + i];
        hsum += min(abs(d[idx]), min(abs(s[idx]), abs(bilinear(n1_y, q + g) - there)));
       }
      }
      atomicAdd(&hold_sum_wg, u32(round(hsum / 16.0 * 255.0 * HOLD_UNIT)));
      atomicAdd(&hold_cnt_wg, 1u);
     }
    } else {
     let hc = hold_cell_quant(id.xy);
     if (hc.y > 0u) {
      atomicAdd(&hold_sum_wg, hc.x);
      atomicAdd(&hold_cnt_wg, hc.y);
     }
    }
   }
  } else if (run_hold) {
   let hc = hold_cell_quant(id.xy);
   if (hc.y > 0u) {
    atomicAdd(&hold_sum_wg, hc.x);
    atomicAdd(&hold_cnt_wg, hc.y);
   }
  }
  if ((pc.flags & 4u) != 0u) {
   var ev_bits = 8u;
   let ci = vec2<i32>(id.xy);
   if (cell_moves_alone(0u, ci)) { ev_bits |= 2u; }
   if (cell_moves_alone(1u, ci)) { ev_bits |= 4u; }
   atomicOr(&evidence[id.y * size.x + id.x], ev_bits);
  }
 }
 workgroupBarrier();
 if (li == 0u) {
  let hs = atomicLoad(&hold_sum_wg);
  let hcn = atomicLoad(&hold_cnt_wg);
  if (hs > 0u) { atomicAdd(&hold[0], hs); }
  if (hcn > 0u) { atomicAdd(&hold[1], hcn); }
 }
 if (all(id.xy == vec2<u32>(0u))) {
  atomicStore(&hold[3], select(0u, 1u, (pc.flags & 1u) == 0u && camera_moves()));
  let n = atomicLoad(&hold[5]);
  let over = n > 0u && f32(atomicLoad(&hold[4])) > pc.hold_above * HOLD_UNIT * f32(n);
  atomicStore(&hold[2], select(0u, 1u, atomicLoad(&hold[6]) != 0u || (over && atomicLoad(&hold[7]) != 0u)));
 }
}
// The cell's seeds. Not-camera evidence is a unit with no match within a unit of it (the
// prototype's pixel of slack). The prototype drops blobs under about 6 px of a 720-line picture;
// here a unit of evidence stays when the 7x7 units around it hold that much evidence (a thin line
// stays, a speck goes).
@compute @workgroup_size(8, 8)
fn warp_seed(@builtin(global_invocation_id) id: vec3<u32>) {
 let size = flow_size();
 let c = vec2<i32>(id.xy);
 if (c.x >= size.x || c.y >= size.y || !camera_moves()) { return; }
 // Twelve rows of twelve units: the 3x3 cells around, the cell's own units at bits 4-7 of rows 4-7.
 var rows: array<u32, 12>;
 for (var k = 0; k < 9; k++) {
  let v = clamp(c + vec2<i32>(k % 3 - 1, k / 3 - 1), vec2<i32>(0), size - 1);
  let word = warp[u32(v.y * size.x + v.x)];
  for (var r = 0; r < 4; r++) {
   rows[(k / 3) * 4 + r] |= ((word >> u32(r * 4)) & 15u) << u32((k % 3) * 4);
  }
 }
 var ev: array<u32, 12>;
 for (var r = 1; r < 11; r++) {
  let near = rows[r - 1] | rows[r] | rows[r + 1];
  ev[r] = ~(near | (near << 1u) | (near >> 1u)) & 0x7feu;
 }
 let unit = f32(pc.grid * pc.scale) * 0.25;
 let lines = f32(pc.h) / 720.0;
 let enough = max(u32(round(6.0 * lines * lines / (unit * unit))), 1u);
 var seeds = 0u;
 for (var k = 0; k < 16; k++) {
  let at = vec2<i32>(4 + k % 4, 4 + k / 4);
  if ((ev[at.y] & (1u << u32(at.x))) == 0u) { continue; }
  var n = 0u;
  for (var j = -3; j <= 3; j++) { n += countOneBits((ev[at.y + j] >> u32(at.x - 3)) & 0x7fu); }
  if (n >= enough) { seeds |= 1u << u32((k / 8) * 2 + (k % 4) / 2); }
 }
 warp[u32(size.x * size.y + c.y * size.x + c.x)] = seeds;
}
// Each entry's distance to the nearest seed of its row (1 workgroup per row via shared memory).
@compute @workgroup_size(256)
fn warp_rows(@builtin(workgroup_id) wg: vec3<u32>, @builtin(local_invocation_index) li: u32) {
 let size = flow_size();
 let cy = i32(wg.x);
 if (cy >= size.y || !camera_moves() || size.x > 1024) { return; }
 for (var x = i32(li); x < size.x; x += 256) {
  warp_line[u32(x)] = warp[u32(size.x * size.y + cy * size.x + x)];
 }
 workgroupBarrier();
 let reach = warp_reach() / 2 + 1;
 for (var cx = i32(li); cx < size.x; cx += 256) {
  var best = array<i32, 4>(255, 255, 255, 255);
  let s0 = warp_line[u32(cx)];
  if (s0 != 0u) {
   for (var e = 0; e < 4; e++) {
    for (var s = 0; s < 2; s++) {
     if ((s0 & (1u << u32((e / 2) * 2 + s))) != 0u) { best[e] = min(best[e], abs(s - e % 2)); }
    }
   }
  }
  for (var d = 1; d <= reach; d++) {
   let worst = max(max(best[0], best[1]), max(best[2], best[3]));
   if (2 * d - 1 >= worst) { break; }
   let xl = cx - d;
   if (xl >= 0) {
    let sl = warp_line[u32(xl)];
    if (sl != 0u) {
     for (var e = 0; e < 4; e++) {
      for (var s = 0; s < 2; s++) {
       if ((sl & (1u << u32((e / 2) * 2 + s))) != 0u) { best[e] = min(best[e], 2 * d + e % 2 - s); }
      }
     }
    }
   }
   let xr = cx + d;
   if (xr < size.x) {
    let sr = warp_line[u32(xr)];
    if (sr != 0u) {
     for (var e = 0; e < 4; e++) {
      for (var s = 0; s < 2; s++) {
       if ((sr & (1u << u32((e / 2) * 2 + s))) != 0u) { best[e] = min(best[e], 2 * d + s - e % 2); }
      }
     }
    }
   }
  }
  warp[u32(cy * size.x + cx)] = u32(best[0]) | (u32(best[1]) << 8u) | (u32(best[2]) << 16u) | (u32(best[3]) << 24u);
 }
}
// Each entry's distance to the nearest seed (exact Euclidean via shared-memory column scan with empty-col skip).
@compute @workgroup_size(256)
fn warp_cols(@builtin(workgroup_id) wg: vec3<u32>, @builtin(local_invocation_index) li: u32) {
 let size = flow_size();
 let cx = i32(wg.x);
 if (cx >= size.x || !camera_moves() || size.y > 1024) { return; }
 if (li == 0u) { atomicStore(&warp_col_has, 0u); }
 workgroupBarrier();
 var any_dist = false;
 for (var cy = i32(li); cy < size.y; cy += 256) {
  let w = warp[u32(cy * size.x + cx)];
  warp_line[u32(cy)] = w;
  if (w != 0xffffffffu) { any_dist = true; }
 }
 if (any_dist) { atomicStore(&warp_col_has, 1u); }
 workgroupBarrier();
 let store = warp_store_max();
 if (cx == 0 && li == 0u) { warp[u32(2 * size.x * size.y)] = bitcast<u32>(store); }
 if (atomicLoad(&warp_col_has) == 0u) {
  for (var cy = i32(li); cy < size.y; cy += 256) {
   warp[u32(size.x * size.y + cy * size.x + cx)] = 0xffffffffu;
  }
  return;
 }
 let reach = warp_reach();
 for (var cy = i32(li); cy < size.y; cy += 256) {
  var best = array<f32, 4>(1e9, 1e9, 1e9, 1e9);
  for (var k = 0; k <= reach; k++) {
   let worst = max(max(best[0], best[1]), max(best[2], best[3]));
   if (f32(k * k) >= worst) { break; }
   let y_lo = 2 * cy - k;
   if (y_lo >= 0) {
    let w_lo = warp_line[u32(y_lo / 2)] >> u32((y_lo % 2) * 16);
    for (var e = 0; e < 4; e++) {
     let across = (w_lo >> u32((e % 2) * 8)) & 255u;
     if (across != 255u) {
      let dy = y_lo - 2 * cy - e / 2;
      best[e] = min(best[e], f32(dy * dy) + f32(across * across));
     }
    }
   }
   let y_hi = 2 * cy + 1 + k;
   if (y_hi < 2 * size.y) {
    let w_hi = warp_line[u32(y_hi / 2)] >> u32((y_hi % 2) * 16);
    for (var e = 0; e < 4; e++) {
     let across = (w_hi >> u32((e % 2) * 8)) & 255u;
     if (across != 255u) {
      let dy = y_hi - 2 * cy - e / 2;
      best[e] = min(best[e], f32(dy * dy) + f32(across * across));
     }
    }
   }
  }
  var packed = 0u;
  for (var e = 0; e < 4; e++) {
   let t = clamp((sqrt(best[e]) * entry_size() - warp_grow()) / store, 0.0, 1.0);
   packed |= u32(round(t * 255.0)) << u32(e * 8);
  }
  warp[u32(size.x * size.y + cy * size.x + cx)] = packed;
 }
}
// How much of the displacement d source point p takes, 0 (not-camera evidence, grown: the picture
// stays frame a to the bit) to 1 a ramp's length from it, a smooth step of the distance.
// The effective ramp expands deterministically to at least 2 * length(d) within the stored distance
// field so path corrections never fold or drag fixed evidence; beyond `store`, the excess moves
// evidence too as one piece so stretch stays bounded below 0.75.
fn warp_weight(p: vec2<f32>, d: vec2<f32>) -> f32 {
 if (atomicLoad(&hold[3]) == 0u) { return 1.0; }
 let size = flow_size();
 let store = bitcast<f32>(warp[u32(2 * size.x * size.y)]);
 let over = 2.0 * length(d);
 let ramp = min(max(warp_ramp_for(0.0), over), store);
 let ratio = store / ramp;
 let u = p / entry_size() - 0.5;
 let i = vec2<i32>(floor(u));
 let f = u - floor(u);
 var v: array<f32, 4>;
 for (var k = 0; k < 4; k++) {
  let e = clamp(i + vec2<i32>(k % 2, k / 2), vec2<i32>(0), 2 * size - 1);
  let word = warp[u32(size.x * size.y + (e.y / 2) * size.x + e.x / 2)];
  let raw = f32((word >> u32(((e.y % 2) * 2 + e.x % 2) * 8)) & 255u) / 255.0;
  v[k] = min(raw * ratio, 1.0);
 }
 let w = smoothstep(0.0, 1.0, mix(mix(v[0], v[1], f.x), mix(v[2], v[3], f.x), f.y));
 if (over <= store) { return w; }
 return 1.0 - (1.0 - w) * (store / over);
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
// goes through warp_weight.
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
 if (pc.local == 0u) {
  // Camera only: frame a, carried by the camera's motion times the warp's weight. What is fixed
  // on screen stays as drawn and the background bends smoothly around it. Where that leaves
  // frame a (the side the pan enters by), b one camera step on is the same scene point: the only
  // place a pixel of b enters, and never from what is fixed there (a's edge instead).
  let carried = pc.alpha * camera_step() + vec2<f32>(pc.shift_x, pc.shift_y);
  let q = p - carried * warp_weight(p, carried);
  // Chroma exactly on a's edge (a camera of whole pixels puts it there, sited half a pixel in)
  // has only a's edge sample stretched: b has the point.
  let edge = (q < vec2<f32>(0.0)) | ((q == vec2<f32>(0.0)) & vec2<bool>(plane == 1u));
  if (any(edge) || any(q > vec2<f32>(f32(pc.w), f32(pc.h)))) {
   let far = q + camera_step();
   if (warp_weight(far, carried) > 0.0) { return sample(1u, plane, far); }
  }
  return sample(0u, plane, q);
 }
 let near = select(0u, 1u, pc.alpha > 0.5);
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
 atomicStore(&out[id.x + id.y * 16384u], word);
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
 atomicStore(&out[id.x + id.y * 16384u], word);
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
// pc.nb[1]: canvas_w, canvas_h, origin_x, origin_y (u32/i32 bits); pc.nb[2]: out_w, out_h (u32 bits),
// black_nits, and whether R_b is b's own picture (1) or R_a again (0: b is not restored yet).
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
 // Held or camera only, the picture is frame a; `delta` is the camera's whole displacement.
 var delta = -pc.nb[0].xy * to_out;
 if (!is_held) { delta = -(pc.alpha * camera_step() + vec2<f32>(pc.shift_x, pc.shift_y)) * to_out; }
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
   sc_tile[i] = fetch_rgb(0u, tap, origin, out_size);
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
  // The same warp as synth_point. The shared tile serves the pixels that take the whole
  // displacement from inside the picture; the others are sampled on their own (as drawn where
  // the weight is zero, from b where a has nothing; without b's picture or on what is fixed, a's edge).
  let weight = warp_weight(p_src, -delta * to_src);
  let q = p_out + delta * weight;
  let far = q + camera_step() * to_out;
  if (pc.nb[2].w != 0.0 && (any(q < vec2<f32>(0.0)) || any(q > out_f))
   && warp_weight(far * to_src, -delta * to_src) > 0.0) {
   rgb = sample_rgb(1u, far, origin, out_size);
  } else if (weight >= 1.0) {
   rgb = sample_rgb_shared(lid.xy, 0u, local_px, delta, is_snap, origin, out_size);
  } else {
   rgb = sample_rgb(0u, q, origin, out_size);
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

// Our motion estimator, for cards without the flow accelerator: block matching on a luma pyramid,
// coarse to fine, written as the accelerator's vectors (one per 4x4 block, S10.5).
// Level 0 is the flow-resolution luma (a at binding 11, b at 13); levels 1 to 3 halve it, a's in
// `sa`, b's in `sb`. Vectors go to `out`, two 16-bit halves per word.
// est_down: nb[0] source w, h and destination w, h; nb[1].x source offset, .y destination offset;
// count, the source level.
// est_search: nb[0] level w, h; nb[1].x level offset, .y parent vectors offset, .z own vectors
// offset; nb[2] own grid w, h, parent grid w, h; count, the level; local, 0 a to b, 1 b to a;
// nb[3].x, the full-search radius at the coarsest level (0 elsewhere).
fn est_at(img: u32, level: u32, q: vec2<i32>, size: vec2<i32>, off: u32) -> f32 {
 let c = clamp(q, vec2<i32>(0), size - 1);
 if (level == 0u) {
  if (img == 0u) { return textureLoad(n1_y, c, 0).x; }
  return textureLoad(n2_y, c, 0).x;
 }
 let at = off + u32(c.y) * u32(size.x) + u32(c.x);
 if (img == 0u) { return sa[at]; }
 return sb[at];
}
fn est_pack(v: vec2<i32>) -> u32 { return (u32(v.x) & 0xffffu) | (u32(v.y) << 16u); }
fn est_unpack(w: u32) -> vec2<i32> { return vec2<i32>(i32(w << 16u) >> 16u, i32(w) >> 16u); }

@compute @workgroup_size(8, 8)
fn est_down(@builtin(global_invocation_id) id: vec3<u32>) {
 let src = vec2<i32>(i32(pc.nb[0].x), i32(pc.nb[0].y));
 let dst = vec2<u32>(u32(pc.nb[0].z), u32(pc.nb[0].w));
 if (id.x >= dst.x || id.y >= dst.y) { return; }
 let off = u32(pc.nb[1].x);
 let mask = u32(pc.nb[1].z);
 let p = vec2<i32>(id.xy) * 2;
 let at = u32(pc.nb[1].y) + id.y * dst.x + id.x;
 if (pc.count == 0u && p.x + 1 < src.x && p.y + 1 < src.y) {
  let uv = (vec2<f32>(p) + 1.0) / vec2<f32>(src);
  if ((mask & 1u) != 0u) { sa[at] = textureSampleLevel(n1_y, lin_sampler, uv, 0.0).x; }
  if ((mask & 2u) != 0u) { sb[at] = textureSampleLevel(n2_y, lin_sampler, uv, 0.0).x; }
  return;
 }
 for (var img = 0u; img < 2u; img++) {
  if ((mask & (1u << img)) == 0u) { continue; }
  let s = est_at(img, pc.count, p, src, off) + est_at(img, pc.count, p + vec2<i32>(1, 0), src, off)
   + est_at(img, pc.count, p + vec2<i32>(0, 1), src, off) + est_at(img, pc.count, p + vec2<i32>(1, 1), src, off);
  if (img == 0u) { sa[at] = s * 0.25; } else { sb[at] = s * 0.25; }
 }
}

// Sum of absolute differences of the 8x8 window around a block (its 4x4 and 2 pixels about),
// source picture s against the other one moved by v. Only pixels both pictures have count, scaled
// to the whole window: past an edge the other picture has nothing to match, and its edge pixel
// repeated would match by chance.
fn est_sad(s: u32, origin: vec2<i32>, v: vec2<i32>) -> f32 {
 let size = vec2<i32>(i32(pc.nb[0].x), i32(pc.nb[0].y));
 let off = u32(pc.nb[1].x);
 var sum = 0.0;
 var n = 0.0;
 for (var j = -2; j < 6; j++) {
  for (var i = -2; i < 6; i++) {
   let p = origin + vec2<i32>(i, j);
   if (est_inside(p, size) && est_inside(p + v, size)) {
    sum += abs(est_at(s, pc.count, p, size, off) - est_at(1u - s, pc.count, p + v, size, off));
    n += 1.0;
   }
  }
 }
 return select(1e9, sum * 64.0 / n, n >= 16.0);
}
fn est_sad_pair(origin: vec2<i32>, v: vec2<i32>) -> vec2<f32> {
 let size = vec2<i32>(i32(pc.nb[0].x), i32(pc.nb[0].y));
 var sum_m = 0.0;
 var n_m = 0.0;
 var sum_s = 0.0;
 var n_s = 0.0;
 for (var j = -2; j < 6; j++) {
  for (var i = -2; i < 6; i++) {
   let p = origin + vec2<i32>(i, j);
   if (est_inside(p, size)) {
    let va = est_at(0u, 0u, p, size, 0u);
    sum_s += abs(va - est_at(1u, 0u, p, size, 0u));
    n_s += 1.0;
    if (est_inside(p + v, size)) {
     sum_m += abs(va - est_at(1u, 0u, p + v, size, 0u));
     n_m += 1.0;
    }
   }
  }
 }
 let moved = select(1e9, sum_m * 64.0 / n_m, n_m >= 16.0);
 let stays = select(1e9, sum_s * 64.0 / n_s, n_s >= 16.0);
 return vec2<f32>(moved, stays);
}
fn est_inside(p: vec2<i32>, size: vec2<i32>) -> bool {
 return all(p >= vec2<i32>(0)) && all(p < size);
}
// Whether at least half the window moved by v lands in the other picture.
fn est_lands(origin: vec2<i32>, v: vec2<i32>) -> bool {
 let size = vec2<i32>(i32(pc.nb[0].x), i32(pc.nb[0].y));
 let lo = max(origin - 2 + v, vec2<i32>(0));
 let hi = min(origin + 6 + v, size);
 let d = max(hi - lo, vec2<i32>(0));
 return d.x * d.y >= 32;
}
// Below this SAD (8x8 window, luma 0..1) a block is still: a bar or a title by the edge.
const EST_STILL: f32 = 0.5;
// A vector costs a little per pixel it moves away from its prediction or the camera, whichever is
// nearer: flat blocks, where every vector matches, keep their neighbourhood's motion, and a parent
// gone astray cannot hold a block off the camera it matches.
const EST_SLOPE: f32 = 0.02;
fn est_cost(s: u32, origin: vec2<i32>, v: vec2<i32>, pred: vec2<f32>, camera: vec2<f32>) -> f32 {
 let d = abs(vec2<f32>(v) - pred);
 let e = abs(vec2<f32>(v) - camera);
 return est_sad(s, origin, v) + EST_SLOPE * min(d.x + d.y, e.x + e.y);
}

// Every level keeps its vectors to a fraction (S10.5): a camera of 2 pixels is a quarter pixel
// three levels up, and rounding it there would lose it for good.
@compute @workgroup_size(8, 8)
fn est_search(@builtin(global_invocation_id) id: vec3<u32>) {
 let grid = vec2<u32>(u32(pc.nb[2].x), u32(pc.nb[2].y));
 if (id.x >= grid.x || id.y >= grid.y) { return; }
 let s = pc.local;
 let origin = vec2<i32>(id.xy) * 4;
 let radius = i32(pc.nb[3].x);
 // The camera (`est_pick`), in this level's pixels.
 let camera = vec2<f32>(est_unpack(atomicLoad(&out[u32(pc.nb[3].y)]))) / 32.0 / f32(1u << pc.count);
 var best = vec2<i32>(round(camera));
 var pred = camera;
 var lowest = 0.0;
 if (radius > 0) {
  let centre = best;
  lowest = est_cost(s, origin, best, pred, camera);
  for (var y = -radius; y <= radius; y++) {
   for (var x = -radius; x <= radius; x++) {
    let c = est_cost(s, origin, centre + vec2<i32>(x, y), pred, camera);
    if (c < lowest) { lowest = c; best = centre + vec2<i32>(x, y); }
   }
  }
 } else {
  // Candidates: the parent block's vector and its eight neighbours', doubled, and no motion.
  let pgrid = vec2<i32>(i32(pc.nb[2].z), i32(pc.nb[2].w));
  let parent = vec2<i32>(id.xy / 2u);
  let poff = u32(pc.nb[1].y);
  pred = est_parent(parent, pgrid, poff);
  best = vec2<i32>(round(pred));
  lowest = est_cost(s, origin, best, pred, camera);
  var cands = array<vec2<f32>, 9>();
  var n = 0;
  for (var y = -1; y <= 1; y++) {
   for (var x = -1; x <= 1; x++) {
    if (x != 0 || y != 0) { cands[n] = est_parent(parent + vec2<i32>(x, y), pgrid, poff); n++; }
   }
  }
  cands[8] = vec2<f32>(0.0);
  for (var k = 0; k < 9; k++) {
   let c = vec2<i32>(round(cands[k]));
   let cost = est_cost(s, origin, c, pred, camera);
   if (cost < lowest) { lowest = cost; best = c; }
  }
  let centre = best;
  for (var y = -2; y <= 2; y++) {
   for (var x = -2; x <= 2; x++) {
    let c = centre + vec2<i32>(x, y);
    let cost = est_cost(s, origin, c, pred, camera);
    if (cost < lowest) { lowest = cost; best = c; }
   }
  }
 }
 // Every level tries the camera: a block the parent sent astray comes back to it.
 let cam = vec2<i32>(round(camera));
 let cam_cost = est_cost(s, origin, cam, pred, camera);
 if (cam_cost <= lowest) { lowest = cam_cost; best = cam; }
 // A block the camera brings from past the edge has nothing to match in the other picture: it
 // goes with the camera, unless it stands still.
 if (!est_lands(origin, cam)) {
  let still = est_sad(s, origin, vec2<i32>(0)) < EST_STILL;
  let v = select(camera, vec2<f32>(0.0), still);
  let at = u32(pc.nb[1].z) + id.y * grid.x + id.x;
  atomicStore(&out[at], est_pack(vec2<i32>(round(v * 32.0))));
  return;
 }
 // A parabola through the costs either side places the vector to a fraction; where the picture
 // says nothing along an axis (an edge parallel to it), the camera's motion (else the parent's)
 // stands there: that axis matches equally well everywhere.
 let c0 = est_sad(s, origin, best);
 var f = vec2<f32>(best);
 let l = vec2<f32>(est_sad(s, origin, best - vec2<i32>(1, 0)), est_sad(s, origin, best - vec2<i32>(0, 1)));
 let r = vec2<f32>(est_sad(s, origin, best + vec2<i32>(1, 0)), est_sad(s, origin, best + vec2<i32>(0, 1)));
 let curve = l - 2.0 * c0 + r;
 // A neighbour off the picture (1e9) has no cost to fit: that axis stays whole.
 let off = max(l, r) >= vec2<f32>(1e8);
 let fit = select(clamp(0.5 * (l - r) / max(curve, vec2<f32>(1e-4)), vec2<f32>(-0.5), vec2<f32>(0.5)), vec2<f32>(0.0), off);
 let flat = curve < vec2<f32>(EST_FLAT) & !off;
 let near_camera = abs(camera - f) <= vec2<f32>(2.0);
 let near_parent = abs(pred - f) <= vec2<f32>(1.0);
 let fallback = select(f + fit, select(pred, camera, near_camera), near_camera | near_parent);
 f = select(f + fit, fallback, flat);
 let at = u32(pc.nb[1].z) + id.y * grid.x + id.x;
 atomicStore(&out[at], est_pack(vec2<i32>(round(f * 32.0))));
}
// Below this curvature (SAD of the 8x8 window, luma 0..1) an axis carries no position.
const EST_FLAT: f32 = 0.5;
fn est_parent(q: vec2<i32>, pgrid: vec2<i32>, poff: u32) -> vec2<f32> {
 let c = clamp(q, vec2<i32>(0), pgrid - 1);
 return vec2<f32>(est_unpack(atomicLoad(&out[poff + u32(c.y) * u32(pgrid.x) + u32(c.x)]))) / 16.0;
}

@compute @workgroup_size(8, 8)
fn est_upsample_l2(@builtin(global_invocation_id) id: vec3<u32>) {
 let grid0 = vec2<u32>(u32(pc.nb[2].x), u32(pc.nb[2].y));
 if (id.x >= grid0.x || id.y >= grid0.y) { return; }
 let grid2 = vec2<u32>(u32(pc.nb[2].z), u32(pc.nb[2].w));
 let q = clamp(id.xy / 4u, vec2<u32>(0u), grid2 - 1u);
 let v2 = est_unpack(atomicLoad(&out[u32(pc.nb[1].y) + q.y * grid2.x + q.x]));
 let v0 = clamp(v2 * 4, vec2<i32>(-32767), vec2<i32>(32767));
 atomicStore(&out[u32(pc.nb[1].z) + id.y * grid0.x + id.x], est_pack(v0));
}

// The camera by the whole picture, as a viewer judges it: spatial 16x16 tiles × 16-candidate chunks
// accumulate into fixed-point u32 sums in `out[sums..]`.
var<workgroup> global_tile_b: array<f32, 1296>;
var<workgroup> global_sums4: array<vec4<f32>, 256>;
fn est_centre(level: u32) -> vec2<i32> {
 if (pc.nb[2].z > 0.5) { return vec2<i32>(0); } // the first search starts from no motion
 return vec2<i32>(round(vec2<f32>(est_unpack(atomicLoad(&out[u32(pc.nb[1].y)]))) / 32.0 / f32(1u << level)));
}
// On the finest level a difference counts up to this (luma 0..1, ~38/255): what does not follow
// the camera (a title fixed on screen, a character walking) weighs the same at every candidate
// instead of pulling the camera's fraction its way (a still disc held a 3 px pan at 2.9). Coarser
// levels count it whole: there a fixed shape capped so would outweigh a background the pyramid
// smoothed flat.
const EST_CLIP: f32 = 0.15;
@compute @workgroup_size(256)
fn est_global(@builtin(workgroup_id) wg: vec3<u32>, @builtin(local_invocation_index) li: u32) {
 let r = i32(pc.nb[2].x);
 let side = 2 * r + 1;
 let has_still = pc.nb[2].z > 0.5;
 let num_cands = u32(side * side) + select(0u, 1u, has_still);
 let size = vec2<i32>(i32(pc.nb[0].x), i32(pc.nb[0].y));
 let off = u32(pc.nb[1].x);
 let step = i32(pc.nb[2].y);
 let lo = size / 4;
 let cols = max(size.x / 2 / step, 1);
 let rows = max(size.y / 2 / step, 1);
 let clip = select(1.0, EST_CLIP, pc.count == 0u);
 let centre = est_centre(pc.count);

 let lx = li % 16u;
 let ly = li / 16u;
 let gx = i32(wg.x * 16u + lx);
 let gy = i32(wg.y * 16u + ly);
 let in_bounds = gx < cols && gy < rows;
 let p = lo + vec2<i32>(gx, gy) * step;
 let a_val = select(0.0, est_at(0u, pc.count, p, size, off), in_bounds);

 let b_origin = lo + vec2<i32>(i32(wg.x) * 16, i32(wg.y) * 16) * step + centre - r;
 let bw = 15 * step + 2 * r + 1;
 let b_total = u32(bw * bw);
 for (var idx = li; idx < b_total; idx += 256u) {
  let bx = i32(idx) % bw;
  let by = i32(idx) / bw;
  global_tile_b[idx] = est_at(1u, pc.count, b_origin + vec2<i32>(bx, by), size, off);
 }
 workgroupBarrier();

 let chunk_base = wg.z * 16u;
 var acc = array<f32, 16>();
 for (var c = 0u; c < 16u; c++) {
  let cand = chunk_base + c;
  if (cand >= num_cands) { break; }
  let is_still = cand == u32(side * side);
  let ox = select(i32(cand) % side - r, 0, is_still);
  let oy = select(i32(cand) / side - r, 0, is_still);
  let b_val = global_tile_b[(i32(ly) * step + oy + r) * bw + (i32(lx) * step + ox + r)];
  acc[c] = select(0.0, min(abs(a_val - b_val), clip), in_bounds);
 }

 for (var g = 0u; g < 4u; g++) {
  let base_c = chunk_base + g * 4u;
  if (base_c >= num_cands) { break; }
  global_sums4[li] = vec4<f32>(acc[g * 4u], acc[g * 4u + 1u], acc[g * 4u + 2u], acc[g * 4u + 3u]);
  workgroupBarrier();
  for (var k = 128u; k > 0u; k >>= 1u) {
   if (li < k) { global_sums4[li] += global_sums4[li + k]; }
   workgroupBarrier();
  }
  if (li < 4u) {
   let cand = base_c + li;
   if (cand < num_cands) {
    let q = u32(round(global_sums4[0][li] * 4096.0));
    if (q > 0u) { atomicAdd(&out[u32(pc.nb[1].z) + cand], q); }
   }
  }
  workgroupBarrier();
 }
}
// The lowest of `est_global`'s means, placed to a fraction by a parabola on each axis, becomes the
// camera (same push constants); the backward camera, the word after, is its opposite. One
// invocation.
@compute @workgroup_size(1)
fn est_pick() {
 let r = i32(pc.nb[2].x);
 let side = 2 * r + 1;
 let sums = u32(pc.nb[1].z);
 let size = vec2<i32>(i32(pc.nb[0].x), i32(pc.nb[0].y));
 let step = i32(pc.nb[2].y);
 let n = f32(max(size.x / 2 / step, 1) * max(size.y / 2 / step, 1));
 var best = vec2<i32>(0);
 var lowest = est_mean(sums, side, vec2<i32>(0, 0), n);
 for (var i = 1; i < side * side; i++) {
  let q = vec2<i32>(i % side, i / side);
  let m = est_mean(sums, side, q, n);
  if (m < lowest) { lowest = m; best = q; }
 }
 var f = vec2<f32>(best - r);
 if (best.x > 0 && best.x < side - 1) {
  f.x += est_fit(est_mean(sums, side, best - vec2<i32>(1, 0), n), lowest, est_mean(sums, side, best + vec2<i32>(1, 0), n));
 }
 if (best.y > 0 && best.y < side - 1) {
  f.y += est_fit(est_mean(sums, side, best - vec2<i32>(0, 1), n), lowest, est_mean(sums, side, best + vec2<i32>(0, 1), n));
 }
 var camera = (vec2<f32>(est_centre(pc.count)) + f) * f32(1u << pc.count);
 // Drawings animated over a still camera leave a shallow best match elsewhere: on the first,
 // coarsest search (grain smoothed away there, so a real pan wins by far) a camera off standing
 // still must beat it by a clear margin.
 let moved = any(est_centre(pc.count) + best - r != vec2<i32>(0));
 if (pc.nb[2].z > 0.5 && moved && lowest > EST_STILL_GAIN * est_mean(sums, side, vec2<i32>(0, side), n)) {
  camera = vec2<f32>(0.0);
 }
 let word = vec2<i32>(round(camera * 32.0));
 atomicStore(&out[u32(pc.nb[1].y)], est_pack(word));
 atomicStore(&out[u32(pc.nb[1].y) + 1u], est_pack(-word));
}
const EST_STILL_GAIN: f32 = 0.9;
// After the camera search: 64 parallel workgroups vote on standing still vs camera-moved.
var<workgroup> settle_votes: array<atomic<u32>, 2>;
@compute @workgroup_size(256)
fn est_settle(@builtin(workgroup_id) wg: vec3<u32>, @builtin(local_invocation_index) li: u32) {
 let at = u32(pc.nb[1].y);
 let camera = vec2<i32>(round(vec2<f32>(est_unpack(atomicLoad(&out[at]))) / 32.0));
 if (all(camera == vec2<i32>(0))) { return; }
 if (li < 2u) { atomicStore(&settle_votes[li], 0u); }
 workgroupBarrier();
 let grid = vec2<u32>(u32(pc.nb[2].x) + 2u, u32(pc.nb[2].y) + 2u) / 3u;
 var follow = 0u;
 var still = 0u;
 let total = grid.x * grid.y;
 for (var i = wg.x * 256u + li; i < total; i += 64u * 256u) {
  let origin = vec2<i32>(vec2<u32>(i % grid.x, i / grid.x) * 12u);
  let pair_sad = est_sad_pair(origin, camera);
  let moved = pair_sad.x;
  let stays = pair_sad.y;
  let clear = max(min(moved, stays), EST_FLAT);
  // A block the camera moves off the picture has no say.
  let counts = max(moved, stays) < 1e8;
  follow += select(0u, 1u, counts && stays > 1.5 * clear && moved < stays);
  still += select(0u, 1u, counts && moved > 1.5 * clear && stays < moved);
 }
 atomicAdd(&settle_votes[0], follow);
 atomicAdd(&settle_votes[1], still);
 workgroupBarrier();
 if (li == 0u) {
  let sums = u32(pc.nb[1].z);
  let f_wg = atomicLoad(&settle_votes[0]);
  let s_wg = atomicLoad(&settle_votes[1]);
  if (f_wg > 0u) { atomicAdd(&out[sums], f_wg); }
  if (s_wg > 0u) { atomicAdd(&out[sums + 1u], s_wg); }
 }
}
@compute @workgroup_size(1)
fn est_settle_finish() {
 let at = u32(pc.nb[1].y);
 let camera = vec2<i32>(round(vec2<f32>(est_unpack(atomicLoad(&out[at]))) / 32.0));
 if (all(camera == vec2<i32>(0))) { return; }
 let sums = u32(pc.nb[1].z);
 let follow = atomicLoad(&out[sums]);
 let still = atomicLoad(&out[sums + 1u]);
 if (still > 2u * follow) {
  atomicStore(&out[at], 0u);
  atomicStore(&out[at + 1u], 0u);
 }
}
fn est_mean(sums: u32, side: i32, q: vec2<i32>, n: f32) -> f32 {
 return f32(atomicLoad(&out[sums + u32(q.y * side + q.x)])) / (4096.0 * n);
}
fn est_fit(l: f32, c: f32, r: f32) -> f32 {
 return clamp(0.5 * (l - r) / max(l - 2.0 * c + r, 1e-6), -0.5, 0.5);
}
