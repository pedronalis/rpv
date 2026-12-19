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
                             // synth: nb[0].xy, the camera correction at a, .z verified rigid pair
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
// [1] cells counted, [2] nonzero while held (CamFlow recovery countdown), [3] warp, camera motion
// and local mismatch bits; [4..8] the same four words of the pair before it in the shot, else zero.
@group(0) @binding(19) var<storage, read_write> hold: array<atomic<u32>, 8>;
@group(0) @binding(20) var target_rgb: texture_storage_2d<rgba32float, write>;
@group(0) @binding(22) var target_flow0: texture_storage_2d<rg16sint, write>;
@group(0) @binding(23) var target_flow1: texture_storage_2d<rg16sint, write>;
@group(0) @binding(24) var cam_flow_tex: texture_2d<f32>;
@group(0) @binding(25) var cam_meta_tex: texture_2d<f32>;
// The band around CamFlow's fixed strokes, written once per pair by `camflow_zone`.
@group(0) @binding(26) var cam_zone_img: texture_storage_2d<rgba8unorm, write>;
@group(0) @binding(27) var cam_zone_tex: texture_2d<f32>;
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
fn global_flow() -> vec2<f32> {
 if ((pc.flags & 8u) != 0u) {
  let cam_w = atomicLoad(&stats[6]);
  return vec2<f32>(f32(i32(cam_w << 16u) >> 16), f32(i32(cam_w) >> 16)) / 32.0;
 }
 return vec2<f32>(pc.glob_x, pc.glob_y);
}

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
// [6] estimator camera S10.5 word, [7] near_x count (native), [8] near_y count (native),
// [9] native: exact difference until dup_gate, then verified rigid motion; NVOF: camera y,
// [10..] flow histograms of consistent textured points: x then y, BINS bins of 1/8 flow pixel.
// Flat areas carry no motion evidence (the accelerator reports zero there), so they do not vote.
const BINS: u32 = 2048u;
const STATS_HDR: u32 = 10u;
const STATS_INDIRECT: u32 = 10u + 2u * BINS;
const INDIRECT_SLOTS: u32 = 17u;
const STATS_PRECOMPUTED: u32 = STATS_INDIRECT + INDIRECT_SLOTS * 3u;
const TEXTURE: f32 = 0.012; // ~3/255 between neighbours
var<workgroup> block: atomic<u32>;
var<workgroup> agree: atomic<u32>;
var<workgroup> textured: atomic<u32>;
var<workgroup> counted: atomic<u32>;
var<workgroup> near_x_wg: atomic<u32>;
var<workgroup> near_y_wg: atomic<u32>;
var<workgroup> pair_bm: array<f32, 100>;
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
fn pair(@builtin(global_invocation_id) id: vec3<u32>, @builtin(local_invocation_id) lid: vec3<u32>, @builtin(workgroup_id) wg: vec3<u32>, @builtin(local_invocation_index) li: u32) {
 if (li == 0u) {
  atomicStore(&block, 0u); atomicStore(&agree, 0u); atomicStore(&textured, 0u); atomicStore(&counted, 0u);
  atomicStore(&near_x_wg, 0u); atomicStore(&near_y_wg, 0u);
 }
 let g = i32(pc.scale * pc.grid);
 let interior_wg = ((wg.x * 8u + 8u) * pc.grid + pc.grid / 2u) * pc.scale < pc.w
  && ((wg.y * 8u + 8u) * pc.grid + pc.grid / 2u) * pc.scale < pc.h;
 if (interior_wg) {
  for (var idx = li; idx < 100u; idx += 64u) {
   let tx = i32(idx % 10u) - 1;
   let ty = i32(idx / 10u) - 1;
   let bxy = vec2<i32>(i32(wg.x * 8u) + tx, i32(wg.y * 8u) + ty);
   let bp = (vec2<f32>(bxy) + 0.5) * f32(pc.grid);
   let bs = vec2<i32>(floor(bp * f32(pc.scale)));
   pair_bm[idx] = block_mean(bs, g);
  }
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
  var gx: f32;
  var gy: f32;
  if (interior_wg) {
   let ci = (lid.y + 1u) * 10u + (lid.x + 1u);
   gx = abs(pair_bm[ci + 1u] - pair_bm[ci - 1u]);
   gy = abs(pair_bm[ci + 10u] - pair_bm[ci - 10u]);
  } else {
   // Texture between neighbouring blocks: grain averages away, edges stay.
   gx = abs(block_mean(s + vec2<i32>(g, 0), g) - block_mean(s - vec2<i32>(g, 0), g));
   gy = abs(block_mean(s + vec2<i32>(0, g), g) - block_mean(s - vec2<i32>(0, g), g));
  }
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

// Pair luma difference without optical flow (`rife2x` when `pc.local == 0u`, or native Level-2
// duplicate gate writing `[sum, max, count]` into `stats[10..12]` when `pc.local != 0u`).
@compute @workgroup_size(8, 8)
fn pair_diff(@builtin(global_invocation_id) id: vec3<u32>, @builtin(local_invocation_index) li: u32) {
 if (li == 0u) {
  atomicStore(&block, 0u);
  atomicStore(&counted, 0u);
 }
 let l2_gate = pc.local != 0u;
 if (!l2_gate && li < 16u) {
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
  if (!l2_gate) {
   atomicAdd(&hist_a[min(u32(la * 16.0), 15u)], 1u);
   atomicAdd(&hist_b[min(u32(lb * 16.0), 15u)], 1u);
  }
  let d = u32(round(abs(la - lb) * 1020.0));
  atomicAdd(&block, d);
 }
 workgroupBarrier();
 if (!l2_gate && li < 16u) {
  let ha = atomicLoad(&hist_a[li]);
  if (ha > 0u) { atomicAdd(&stats[STATS_HDR + li], ha); }
  let hb = atomicLoad(&hist_b[li]);
  if (hb > 0u) { atomicAdd(&stats[STATS_HDR + 16u + li], hb); }
 }
 if (li == 0u) {
  let n = max(atomicLoad(&counted), 1u);
  let sum = atomicLoad(&block);
  if (l2_gate) {
   atomicMax(&stats[STATS_HDR + 1u], sum / n);
   atomicAdd(&stats[STATS_HDR], sum);
   atomicAdd(&stats[STATS_HDR + 2u], n);
  } else {
   atomicMax(&stats[4], sum / n);
   atomicAdd(&stats[3], sum);
   atomicAdd(&stats[5], n);
  }
 }
}

var<workgroup> exact_diff_wg: atomic<u32>;
// Level-1 exact duplicate detector: sets `stats[9] = 1u` if any texel in `a_y` differs from `b_y`.
@compute @workgroup_size(8, 8)
fn luma_exact_diff(@builtin(global_invocation_id) id: vec3<u32>, @builtin(local_invocation_index) li: u32) {
 if (li == 0u) { atomicStore(&exact_diff_wg, 0u); }
 workgroupBarrier();
 let x0 = id.x * 4u;
 if (id.y < pc.h && x0 < pc.w) {
  var diff = 0u;
  let y = i32(id.y);
  let x_end = min(x0 + 4u, pc.w);
  for (var x = x0; x < x_end; x++) {
   let la = textureLoad(a_y, vec2<i32>(i32(x), y), 0).x;
   let lb = textureLoad(b_y, vec2<i32>(i32(x), y), 0).x;
   if (bitcast<u32>(la) != bitcast<u32>(lb)) { diff = 1u; break; }
  }
  if (diff != 0u) { atomicStore(&exact_diff_wg, 1u); }
 }
 workgroupBarrier();
 if (li == 0u && atomicLoad(&exact_diff_wg) != 0u) {
  atomicStore(&stats[9], 1u);
 }
}

// Level-1 indirect dispatch gate: enables indirect slots masked in `pc.count` iff `stats[9] != 0`.
@compute @workgroup_size(64)
fn dup_gate(@builtin(local_invocation_index) li: u32) {
 let has_diff = atomicLoad(&stats[9]) != 0u;
 workgroupBarrier();
 if (li == 0u) { atomicStore(&stats[9], 0u); }
 if (!has_diff) { return; }
 let words = INDIRECT_SLOTS * 3u;
 if (li < words) {
  let slot = li / 3u;
  if ((pc.count & (1u << slot)) != 0u) {
   atomicStore(&stats[STATS_INDIRECT + li], atomicLoad(&stats[STATS_PRECOMPUTED + li]));
  }
 }
}

// Level-2 indirect dispatch gate (`Native` only): skips `est_search*` + `pair` when camera < 0.3 px
// and `pair_diff` proves `PairVerdict::Duplicate`.
@compute @workgroup_size(64)
fn dup_gate_l2(@builtin(local_invocation_index) li: u32) {
 let n_raw = atomicLoad(&stats[STATS_HDR + 2u]);
 let sum = atomicLoad(&stats[STATS_HDR]);
 let max_b = atomicLoad(&stats[STATS_HDR + 1u]);
 let cam_w = atomicLoad(&stats[6]);
 workgroupBarrier();
 if (n_raw == 0u) { return; }
 let cx = f32(i32(cam_w << 16u) >> 16) / 32.0 * f32(pc.scale);
 let cy = f32(i32(cam_w) >> 16) / 32.0 * f32(pc.scale);
 let still = length(vec2<f32>(cx, cy)) < 0.3;
 let diff_mean = f32(sum) / f32(n_raw) / 4.0;
 let diff_max = f32(max_b) / 4.0;
 let is_dup = still && diff_mean < 0.5 && diff_max < 4.0;
 if (li < 3u) { atomicStore(&stats[STATS_HDR + li], 0u); }
 if (is_dup) {
  if (li == 0u) {
   atomicStore(&stats[3], sum);
   atomicStore(&stats[4], max_b);
   atomicStore(&stats[5], n_raw);
  }
  return;
 }
 let words = INDIRECT_SLOTS * 3u;
 if (li < words) {
  let slot = li / 3u;
  if ((pc.count & (1u << slot)) != 0u) {
   atomicStore(&stats[STATS_INDIRECT + li], atomicLoad(&stats[STATS_PRECOMPUTED + li]));
  }
 }
}

var<workgroup> cg_mask: u32;
// Enables `classify` (slot 11) and `warp_*` (slots 13..15) indirect dispatches when native
// analysis detects `PairVerdict::Motion` and detail allows them.
@compute @workgroup_size(64)
fn classify_gate(@builtin(local_invocation_index) li: u32) {
 if (li == 0u) {
  let agree = atomicLoad(&stats[0]);
  let textured = max(atomicLoad(&stats[2]), 1u);
  let diff_sum = atomicLoad(&stats[3]);
  let diff_max_raw = atomicLoad(&stats[4]);
  let points = max(atomicLoad(&stats[5]), 1u);
  let cam_w = atomicLoad(&stats[6]);
  let gx = f32(i32(cam_w << 16u) >> 16) / 32.0 * f32(pc.scale);
  let gy = f32(i32(cam_w) >> 16) / 32.0 * f32(pc.scale);
  let cam_len = length(vec2<f32>(gx, gy));
  let consistent = f32(agree) / f32(textured);
  let diff_mean = f32(diff_sum) / f32(points) / 4.0;
  let diff_max = f32(diff_max_raw) / 4.0;
  let is_dup = cam_len < 0.3 && diff_mean < 0.5 && diff_max < 4.0;
  let is_cut = consistent < 0.1 || (consistent < 0.25 && diff_mean > 8.0);
  let is_motion = !is_dup && !is_cut;
  let mode = pc.flags;
  let steady_skip = (mode == 2u) && (cam_len < 0.5);
  var mask = 0u;
  if (is_motion && !steady_skip) {
   mask |= pc.count;
   if (mode != 1u && cam_len >= 0.499) {
    mask |= pc.local;
   }
  }
  cg_mask = mask;
 }
 workgroupBarrier();
 let mask = cg_mask;
 let words = INDIRECT_SLOTS * 3u;
 if (li < words) {
  let slot = li / 3u;
  if ((mask & (1u << slot)) != 0u) {
   atomicStore(&stats[STATS_INDIRECT + li], atomicLoad(&stats[STATS_PRECOMPUTED + li]));
  }
 }
}

var<workgroup> pp_hist: array<u32, 2048>;
var<workgroup> pp_win: array<u32, 256>;
var<workgroup> pp_idx: array<u32, 256>;
var<workgroup> pp_n: array<u32, 256>;
var<workgroup> pp_sum: array<i32, 256>;
var<workgroup> pp_near: array<u32, 256>;

// Reduces one NVOF 1/8-pixel histogram (`wg.x = 0` for X, `1` for Y) to `(peak, near)` in
// `stats[6]/[9]` and `stats[7]/[8]`, matching CPU `peak()` and `near()` for a 40 B readback.
@compute @workgroup_size(256)
fn pair_peak(@builtin(workgroup_id) wg: vec3<u32>, @builtin(local_invocation_index) li: u32) {
 let base = STATS_HDR + wg.x * BINS;
 for (var i = li; i < BINS; i += 256u) {
  pp_hist[i] = atomicLoad(&stats[base + i]);
 }
 workgroupBarrier();
 var best_w = 0u;
 var best_c = 0u;
 var any = false;
 for (var c = li; c < BINS; c += 256u) {
  if (pp_hist[c] > 0u) {
   let lo = u32(max(i32(c) - 4, 0));
   let hi = min(c + 5u, BINS);
   var w = 0u;
   for (var j = lo; j < hi; j++) { w += pp_hist[j]; }
   if (!any || w > best_w || (w == best_w && c > best_c)) {
    best_w = w;
    best_c = c;
    any = true;
   }
  }
 }
 pp_win[li] = select(0u, best_w + 1u, any);
 pp_idx[li] = best_c;
 workgroupBarrier();
 for (var stride = 128u; stride > 0u; stride >>= 1u) {
  if (li < stride) {
   let rw = pp_win[li + stride];
   let ri = pp_idx[li + stride];
   let lw = pp_win[li];
   let li_idx = pp_idx[li];
   if (rw > lw || (rw == lw && rw > 0u && ri > li_idx)) {
    pp_win[li] = rw;
    pp_idx[li] = ri;
   }
  }
  workgroupBarrier();
 }
 var g = 0.0;
 if (pp_win[0] > 0u) {
  let c = i32(pp_idx[0]);
  let lo = max(c - 6, 0);
  let hi = min(c + 7, i32(BINS));
  var ln = 0u;
  var lsum = 0;
  let k = lo + i32(li);
  if (k < hi) {
   let hv = pp_hist[u32(k)];
   ln = hv;
   lsum = i32(hv) * (k - i32(BINS / 2u));
  }
  pp_n[li] = ln;
  pp_sum[li] = lsum;
  workgroupBarrier();
  if (li < 8u) {
   pp_n[li] += pp_n[li + 8u];
   pp_sum[li] += pp_sum[li + 8u];
  }
  workgroupBarrier();
  if (li < 4u) {
   pp_n[li] += pp_n[li + 4u];
   pp_sum[li] += pp_sum[li + 4u];
  }
  workgroupBarrier();
  if (li < 2u) {
   pp_n[li] += pp_n[li + 2u];
   pp_sum[li] += pp_sum[li + 2u];
  }
  workgroupBarrier();
  if (li == 0u) {
   let total_n = pp_n[0] + pp_n[1];
   let total_s = pp_sum[0] + pp_sum[1];
   let abs_s = u32(abs(total_s));
   let q = abs_s / total_n;
   let r = abs_s % total_n;
   let mag = (f32(q) + f32(r) / f32(total_n)) * 0.125;
   let g_val = select(mag, -mag, total_s < 0);
   pp_win[0] = bitcast<u32>(g_val);
  }
  workgroupBarrier();
  g = bitcast<f32>(pp_win[0]);
 }
 let x8 = g * 8.0;
 let centre = i32(select(floor(x8 + 0.5), ceil(x8 - 0.5), x8 < 0.0)) + i32(BINS / 2u);
 let n_lo = max(centre - 8, 0);
 let n_hi = min(centre + 9, i32(BINS));
 let idx = n_lo + i32(li);
 var near_part = 0u;
 if (idx < n_hi) { near_part = pp_hist[u32(idx)]; }
 pp_near[li] = near_part;
 workgroupBarrier();
 if (li < 16u) { pp_near[li] += pp_near[li + 16u]; }
 workgroupBarrier();
 if (li < 8u) { pp_near[li] += pp_near[li + 8u]; }
 workgroupBarrier();
 if (li < 4u) { pp_near[li] += pp_near[li + 4u]; }
 workgroupBarrier();
 if (li < 2u) { pp_near[li] += pp_near[li + 2u]; }
 workgroupBarrier();
 if (li == 0u) {
  let near_total = pp_near[0] + pp_near[1];
  if (wg.x == 0u) {
   atomicStore(&stats[6], bitcast<u32>(g));
   atomicStore(&stats[7], near_total);
  } else {
   atomicStore(&stats[9], bitcast<u32>(g));
   atomicStore(&stats[8], near_total);
  }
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
// Lanczos-4 weights along one axis via trig recurrence in two vec4 registers (used by blend & synth_canvas).
fn lanczos_weights(frac: f32) -> mat2x4<f32> {
 let t = frac - 0.5;
 let t2 = t * t;
 var ev = fma(vec4<f32>(-0.0272354875, 0.00529478956, 0.013492859, -0.00939763244), vec4<f32>(t2),
  vec4<f32>(0.0109435758, 0.119350851, -0.232217237, 0.130218923));
 ev = fma(ev, vec4<f32>(t2), vec4<f32>(0.0496098995, -0.269806623, 0.722871959, -0.513499439));
 ev = fma(ev, vec4<f32>(t2), vec4<f32>(-0.0126612261, 0.0599097647, -0.166415393, 0.620383084));
 var od = fma(vec4<f32>(-0.0306089409, 0.0595157519, -0.0903178975, 0.111411832), vec4<f32>(t2),
  vec4<f32>(0.11495465, -0.235199258, 0.400901645, -0.540118992));
 od = fma(od, vec4<f32>(t2), vec4<f32>(-0.151790857, 0.324750036, -0.765573859, 1.34891486));
 od = fma(od, vec4<f32>(t2), vec4<f32>(0.0312411766, -0.0674172118, 0.16774793, -1.30521166)) * t;
 let c0 = ev + od;
 let diff = ev - od;
 let c1 = vec4<f32>(diff.w, diff.z, diff.y, diff.x);
 let sum = c0.x + c0.y + c0.z + c0.w + c1.x + c1.y + c1.z + c1.w;
 let inv = 1.0 / sum;
 return mat2x4<f32>(c0 * inv, c1 * inv);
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
 let wx = lanczos_weights(frac.x);
 let wy = lanczos_weights(frac.y);
 let b = vec2<i32>(base);
 var acc = vec2<f32>(0.0);
 var n0 = vec2<f32>(0.0); var n1 = vec2<f32>(0.0);
 var n2 = vec2<f32>(0.0); var n3 = vec2<f32>(0.0);
 for (var j = 0; j < 8; j++) {
  let y = clamp(b.y + j - 3, 0, size.y - 1);
  let f0 = fetch(frame, plane, vec2<i32>(clamp(b.x - 3, 0, size.x - 1), y));
  let f1 = fetch(frame, plane, vec2<i32>(clamp(b.x - 2, 0, size.x - 1), y));
  let f2 = fetch(frame, plane, vec2<i32>(clamp(b.x - 1, 0, size.x - 1), y));
  let f3 = fetch(frame, plane, vec2<i32>(clamp(b.x, 0, size.x - 1), y));
  let f4 = fetch(frame, plane, vec2<i32>(clamp(b.x + 1, 0, size.x - 1), y));
  let f5 = fetch(frame, plane, vec2<i32>(clamp(b.x + 2, 0, size.x - 1), y));
  let f6 = fetch(frame, plane, vec2<i32>(clamp(b.x + 3, 0, size.x - 1), y));
  let f7 = fetch(frame, plane, vec2<i32>(clamp(b.x + 4, 0, size.x - 1), y));
  if (j == 3) { n0 = f3; n1 = f4; }
  if (j == 4) { n2 = f3; n3 = f4; }
  let row = wx[0][0] * f0 + wx[0][1] * f1 + wx[0][2] * f2 + wx[0][3] * f3
          + wx[1][0] * f4 + wx[1][1] * f5 + wx[1][2] * f6 + wx[1][3] * f7;
  let wj = select(wy[0][j], wy[1][j - 4], j >= 4);
  acc += wj * row;
 }
 // Anti-ringing: stay within the four nearest samples captured on rows 3 and 4.
 return clamp(acc, min(min(n0, n1), min(n2, n3)), max(max(n0, n1), max(n2, n3)));
}
fn fetch(frame: u32, plane: u32, c: vec2<i32>) -> vec2<f32> {
 if (frame == 0u) {
  if (plane == 0u) { return textureLoad(a_y, c, 0).xx; }
  return textureLoad(a_uv, c, 0).xy;
 }
 if (plane == 0u) { return textureLoad(b_y, c, 0).xx; }
 return textureLoad(b_uv, c, 0).xy;
}

// Contrast-adaptive Lanczos-4 plane sampler: +/-0.03 grain headroom in flat regions, strict clamp on sharp edges.
fn sample_ar(frame: u32, plane: u32, q: vec2<f32>) -> vec2<f32> {
 var u = q - 0.5;
 if (plane == 1u) { u = q * 0.5 - vec2<f32>(0.25, 0.5); }
 let base = floor(u);
 let frac = u - base;
 var size: vec2<i32>;
 if (plane == 0u) { size = vec2<i32>(i32(pc.w), i32(pc.h)); } else { size = vec2<i32>(i32((pc.w + 1u) / 2u), i32((pc.h + 1u) / 2u)); }
 if (all(abs(frac) < vec2<f32>(1e-4))) {
  let c = clamp(vec2<i32>(base), vec2<i32>(0), size - 1);
  return fetch(frame, plane, c);
 }
 let wx = lanczos_weights(frac.x);
 let wy = lanczos_weights(frac.y);
 let b = vec2<i32>(base);
 var acc = vec2<f32>(0.0);
 var n0 = vec2<f32>(0.0); var n1 = vec2<f32>(0.0);
 var n2 = vec2<f32>(0.0); var n3 = vec2<f32>(0.0);
 for (var j = 0; j < 8; j++) {
  let y = clamp(b.y + j - 3, 0, size.y - 1);
  let f0 = fetch(frame, plane, vec2<i32>(clamp(b.x - 3, 0, size.x - 1), y));
  let f1 = fetch(frame, plane, vec2<i32>(clamp(b.x - 2, 0, size.x - 1), y));
  let f2 = fetch(frame, plane, vec2<i32>(clamp(b.x - 1, 0, size.x - 1), y));
  let f3 = fetch(frame, plane, vec2<i32>(clamp(b.x, 0, size.x - 1), y));
  let f4 = fetch(frame, plane, vec2<i32>(clamp(b.x + 1, 0, size.x - 1), y));
  let f5 = fetch(frame, plane, vec2<i32>(clamp(b.x + 2, 0, size.x - 1), y));
  let f6 = fetch(frame, plane, vec2<i32>(clamp(b.x + 3, 0, size.x - 1), y));
  let f7 = fetch(frame, plane, vec2<i32>(clamp(b.x + 4, 0, size.x - 1), y));
  if (j == 3) { n0 = f3; n1 = f4; }
  if (j == 4) { n2 = f3; n3 = f4; }
  let row = wx[0][0] * f0 + wx[0][1] * f1 + wx[0][2] * f2 + wx[0][3] * f3
          + wx[1][0] * f4 + wx[1][1] * f5 + wx[1][2] * f6 + wx[1][3] * f7;
  let wj = select(wy[0][j], wy[1][j - 4], j >= 4);
  acc += wj * row;
 }
 let lo = min(min(n0, n1), min(n2, n3));
 let hi = max(max(n0, n1), max(n2, n3));
 let span = select(max(hi.x - lo.x, hi.y - lo.y), hi.x - lo.x, plane == 0u);
 let pad = 0.03 * (1.0 - clamp((span - 0.08) / 0.12, 0.0, 1.0));
 return clamp(acc, max(lo - pad, vec2<f32>(0.0)), min(hi + pad, vec2<f32>(1.0)));
}

struct CamSample {
 d0: vec2<f32>,
 d1: vec2<f32>,
 m_pm: f32,
 r_pm: f32,
 fixed_stroke: f32,
}

fn camflow_uv_flow(q_src: vec2<f32>) -> vec2<f32> {
 let inv_s = select(1.0, 0.5, (pc.flags & 32u) != 0u);
 return (q_src * inv_s * 0.5) / vec2<f32>(textureDimensions(cam_flow_tex));
}

fn camflow_uv_meta(q_src: vec2<f32>) -> vec2<f32> {
 let inv_s = select(1.0, 0.5, (pc.flags & 32u) != 0u);
 return (q_src * inv_s) / vec2<f32>(textureDimensions(cam_meta_tex));
}

// The gaps, rims and shadow of a fixed stroke stay with it, as the legacy camera's bend keeps them:
// the flow there is torn between the still stroke and the moving scenery, so the scenery around a
// stroke would drag pieces of it along, each back in place at the next real frame. Holding a over a
// band around it held the moving scenery by the letters too, juddering at 24 Hz. Each texel covers
// 2x2 meta texels; g, the gate, is the lock within 12 px@1080 plus half the camera step, where the
// scenery follows the camera: a credit's tip can stand past its lock, and a camera sample lands up
// to a step away; r is the stroke's 1.5 px rim.
// Once per pair, so every phase decides alike. Locks are bilinear 2x2 means in steps of 2 meta
// texels; two locked texels of four are enough, one alone is noise. The gate is a separable max
// over the workgroup's tile of locks: a few reads per texel whatever the camera step.
// shortcut: the gate stops at 28 px@1080 (and 20 texels, ~40 source px, from 8K up), so in pans faster than ~32 px/frame a credit's tip can drag again; grow the cap and ZONE_R if credits flicker on such a pan

// A new fixed stroke has no history yet. Look for a contrast against
// both motion samples, or a sharp edge present in both pictures when a
// wide stroke covers one of the motion samples.
fn new_stroke(q: vec2<f32>, step: vec2<f32>) -> bool {
 let da = vec2<f32>(textureDimensions(n1_y));
 let db = vec2<f32>(textureDimensions(n2_y));
 let a = textureGather(0, n1_y, lin_sampler, q / da);
 let b = textureGather(0, n2_y, lin_sampler, q / db);
 let f = a - textureGather(0, n2_y, lin_sampler, (q + step) / db);
 let r = b - textureGather(0, n1_y, lin_sampler, (q - step) / da);
 let both = max(min(f, r), min(-f, -r));
 let dx = min(abs(a - a.wzyx), abs(b - b.wzyx));
 let dy = min(abs(a - a.yxwz), abs(b - b.yxwz));
 let sharp = max(dx, dy) > vec4<f32>(64.0 / 255.0);
 let edge = sharp & (max(abs(f), abs(r)) > vec4<f32>(32.0 / 255.0));
 let same = abs(a - b) < vec4<f32>(12.0 / 255.0);
 if ((pc.flags & 64u) == 0u) {
  return any(same & (edge | (both > vec4<f32>(40.0 / 255.0))));
 }
 // During a redraw two outlines can intersect, even in the preceding
 // lock map. Confirm a stationary run along the stroke, in both sources.
 let contrast = same & (edge | (both > vec4<f32>(20.0 / 255.0)));
 if (!any(contrast)) { return false; }
 let axes = array<vec2<f32>, 4>(vec2<f32>(1, 0), vec2<f32>(0, 1), vec2<f32>(1, 1), vec2<f32>(1, -1));
 for (var i = 0; i < 4; i++) {
  let axis = axes[i];
  let before_a = textureGather(0, n1_y, lin_sampler, (q - axis) / da);
  let before_b = textureGather(0, n2_y, lin_sampler, (q - axis) / db);
  let after_a = textureGather(0, n1_y, lin_sampler, (q + axis) / da);
  let after_b = textureGather(0, n2_y, lin_sampler, (q + axis) / db);
  let lo = min(min(a, b), min(min(before_a, before_b), min(after_a, after_b)));
  let hi = max(max(a, b), max(max(before_a, before_b), max(after_a, after_b)));
  // A short line may vary in brightness along its length. Compare the
  // two drawings point by point before allowing that extra variation.
  let change = max(abs(a - b), max(abs(before_a - before_b), abs(after_a - after_b)));
  let tolerance = select(vec4<f32>(7.5), vec4<f32>(23.5), change < vec4<f32>(4.5 / 255.0));
  let run = contrast & (hi - lo < tolerance / 255.0);
  if (any(run & edge)) { return true; }
  // A compressed line can vary along its length. In that case require
  // three full locks at the same positions as well as two exposed sides.
  var line = run;
  let shimmer = (both > vec4<f32>(20.0 / 255.0)) & (change < vec4<f32>(12.0 / 255.0)) & !run;
  if (any(shimmer) && (pc.flags & 32u) == 0u) {
   let size = vec2<f32>(textureDimensions(cam_meta_tex));
   let c = textureGather(3, cam_meta_tex, lin_sampler, q / size);
   let l = textureGather(3, cam_meta_tex, lin_sampler, (q - axis) / size);
   let r = textureGather(3, cam_meta_tex, lin_sampler, (q + axis) / size);
   line |= shimmer & (min(c, min(l, r)) == vec4<f32>(1.0));
  }
  if (!any(line)) { continue; }
  // A flat area shared by two poses has no stroke across the run.
  let n = vec2<f32>(-axis.y, axis.x) * 5.0;
  let l = a - textureGather(0, n1_y, lin_sampler, (q + n) / da);
  let r0 = b - textureGather(0, n2_y, lin_sampler, (q + n) / db);
  let u = a - textureGather(0, n1_y, lin_sampler, (q - n) / da);
  let v = b - textureGather(0, n2_y, lin_sampler, (q - n) / db);
  let across = max(min(min(l, r0), min(u, v)), -max(max(l, r0), max(u, v)));
  if (any(line & (across > vec4<f32>(12.0 / 255.0)))) { return true; }
 }
 return false;
}

// A moving outline can match itself for one pair. Binding 27 in this pass
// is the preceding pair's raw meta. A persistent mark anywhere in the
// expanded tile protects the whole tile, including the gaps between strokes.
var<workgroup> zone_marks: atomic<u32>;
var<workgroup> zone_error: array<atomic<u32>, 3>;
const ZONE_R: i32 = 20;
var<workgroup> zone_lock: array<f32, 2304>; // (8 + 2 * ZONE_R)^2
var<workgroup> zone_row: array<f32, 384>; // (8 + 2 * ZONE_R) * 8
@compute @workgroup_size(8, 8)
fn camflow_zone(
 @builtin(global_invocation_id) id: vec3<u32>,
 @builtin(local_invocation_id) lid: vec3<u32>,
 @builtin(workgroup_id) wg: vec3<u32>,
) {
 let size = textureDimensions(cam_zone_img);
 let inv_s = select(1.0, 0.5, (pc.flags & 32u) != 0u);
 let px = f32(pc.h) / 1080.0;
 // The camera step from the push constants: the band never reads the stats buffer, unbound here.
 let step = vec2<f32>(pc.glob_x, pc.glob_y) * f32(pc.scale);
 let radius = min(6.0 * px + 0.25 * length(step), min(14.0 * px, f32(ZONE_R) / inv_s));
 let r = i32(ceil(radius * inv_s));
 let meta_size = vec2<f32>(textureDimensions(cam_meta_tex));
 let t = 8 + 2 * r;
 let origin = vec2<i32>(wg.xy) * 8 - r;
 let li = i32(lid.y * 8u + lid.x);
 if (li == 0) {
  atomicStore(&zone_marks, 0u);
  for (var j = 0; j < 3; j++) { atomicStore(&zone_error[j], 0u); }
 }
 workgroupBarrier();
 let changing_pose = (pc.flags & 64u) != 0u;
 var marks = 0u;
 // The lock at each tile texel's centre, then its max along x over 2r + 1 texels, then along y.
 for (var k = li; k < t * t; k += 64) {
  let q = 2.0 * vec2<f32>(origin + vec2<i32>(k % t, k / t)) + 1.0;
  let lock = textureSampleLevel(cam_meta_tex, lin_sampler, q / meta_size, 0.0).w;
  zone_lock[k] = lock;
  if (pc.count != 0u && lock > 0.0) {
   // A cropped picture can have a dark outer row or column in both
   // drawings. A clamped 2x2 gather there cannot confirm a caption.
   let margin = min(q, meta_size - q);
   if (changing_pose && any(margin <= vec2<f32>(1.0))) { continue; }
   marks |= 1u;
   if (changing_pose && (pc.flags & 128u) != 0u && lock >= 0.5) {
    marks |= 2u;
    continue;
   }
   if (lock >= select(0.125, 0.0625, changing_pose) && (lock < 0.5 || marks != 3u)) {
    // At half resolution a lock spans four 2x2 gathers in the source.
    let side = i32(1.0 / inv_s);
    for (var y = 1 - side; y < side; y += 2) {
     for (var x = 1 - side; x < side; x += 2) {
      let centre = q / inv_s + vec2<f32>(f32(x), f32(y));
      // Cover the seams between gathers as well as their interiors.
      if (new_stroke(centre, round(step)) || new_stroke(centre + 1.0, round(step))) {
       // A one-pixel line can have a weak 2x2 mean even when both
       // pictures agree. Give the confirmed line the full gate.
       zone_lock[k] = max(lock, 0.5);
       marks |= 2u;
      }
     }
    }
   }
   // On a changing pose the previous outline alone cannot prove a caption.
   if (changing_pose || marks == 3u || lock < 0.125) { continue; }
   // A stroke and its 1.5 px rim on each side must fit inside the
   // protected band. Beyond it, a nearby lock can be the trailing edge
   // of a moving drawing. Require the same position and full contrast.
   let fits = length(step) + 3.0 <= 2.0 * radius;
   var prior = textureSampleLevel(cam_zone_tex, lin_sampler, q / meta_size, 0.0).w >= 0.125;
   if (fits && !prior) {
    for (var j = -1; j <= 1; j++) {
     for (var i = -1; i <= 1; i++) {
      let prev_q = q + 2.0 * vec2<f32>(f32(i), f32(j));
      let prev = textureSampleLevel(cam_zone_tex, lin_sampler, prev_q / meta_size, 0.0).w;
      prior = prior || prev >= 0.125;
     }
    }
   }
   if (prior) {
    let p = q / inv_s;
    let contrast = select(12.0, 6.0, fits) / 255.0;
    if (lock >= 0.5 || abs(bilinear(n1_y, p) - bilinear(n2_y, p + step)) > contrast
        || abs(bilinear(n2_y, p) - bilinear(n1_y, p - step)) > contrast) { marks |= 2u; }
   }
  }
 }
 if (marks != 0u) { atomicOr(&zone_marks, marks); }
 workgroupBarrier();
 // Compare stationary and camera-aligned luma in both directions. Sample
 // the tile and its halo once per pair, never extrapolate across a border.
 let evidence = atomicLoad(&zone_marks);
 let redraw = changing_pose && (evidence & 2u) == 0u;
 let check_motion = pc.count != 0u && (evidence & 2u) == 0u && !redraw;
 if (check_motion) {
  let dims = vec2<f32>(f32(pc.w), f32(pc.h));
  let q = (vec2<f32>(origin) + (vec2<f32>(lid.xy) + 0.5) * (f32(t) / 8.0)) * (2.0 / inv_s);
  if (all(q >= abs(step) + 0.5) && all(q <= dims - abs(step) - 0.5)) {
   let a = bilinear(n1_y, q);
   let b = bilinear(n2_y, q);
   let f = bilinear(n2_y, q + step);
   let bwd = bilinear(n1_y, q - step);
   let err = vec3<u32>(round(255.0 * abs(vec3<f32>(a - b, a - f, b - bwd))));
   atomicAdd(&zone_error[0], err.x);
   atomicAdd(&zone_error[1], err.y);
   atomicAdd(&zone_error[2], err.z);
  }
 }
 for (var k = li; k < t * 8; k += 64) {
  let row = (k / 8) * t + k % 8;
  var m = 0.0;
  for (var i = 0; i <= 2 * r; i++) { m = max(m, zone_lock[row + i]); }
  zone_row[k] = m;
 }
 workgroupBarrier();
 var gate = 0.0;
 for (var j = 0; j <= 2 * r; j++) { gate = max(gate, zone_row[(i32(lid.y) + j) * 8 + i32(lid.x)]); }
 if (id.x < size.x && id.y < size.y) {
  let centre = 2.0 * vec2<f32>(id.xy) + 1.0;
  let still = atomicLoad(&zone_error[0]);
  let moved = max(atomicLoad(&zone_error[1]), atomicLoad(&zone_error[2]));
  let aligned = still > 64u * 6u && 5u * moved < 4u * still;
  let release = gate > 0.0 && aligned;
  // On an unmarked tile the local flow can still bend a thin outline.
  // Follow the pan only if both projections explain the tile and its halo.
  let rigid = redraw || (release && length(step) <= 28.0 * px) || (aligned && 6u * moved < still);
  textureStore(cam_zone_img, vec2<i32>(id.xy), vec4<f32>(stroke_halo(centre / inv_s), clamp(2.0 * gate, 0.0, 1.0), f32(release), f32(rigid)));
 }
}

// Still under 6 levels of luma difference |a - b|, moving over 12.
fn still_luma(d: f32) -> f32 {
 return 1.0 - smoothstep(6.0, 12.0, 255.0 * d);
}

// `camflow_zone`'s band at source point q: x the stroke's rim, y the gate. Normalised by the band's
// own storage. The last two channels flag an unconfirmed moving contour and a rigid fit.
fn stroke_zone(q: vec2<f32>) -> vec4<f32> {
 let meta_size = vec2<f32>(textureDimensions(cam_meta_tex));
 let uv = camflow_uv_meta(q) * meta_size / (2.0 * vec2<f32>(textureDimensions(cam_zone_tex)));
 return textureSampleLevel(cam_zone_tex, lin_sampler, uv, 0.0);
}

fn stroke_lock(q: vec2<f32>) -> f32 {
 return textureSampleLevel(cam_meta_tex, lin_sampler, camflow_uv_meta(q), 0.0).w;
}

// How still the pair a, b stands at source pixel q.
fn still_at(q: vec2<f32>) -> f32 {
 let c = clamp(vec2<i32>(floor(q)), vec2<i32>(0), vec2<i32>(textureDimensions(n1_y)) - 1);
 return still_luma(abs(textureLoad(n1_y, c, 0).x - textureLoad(n2_y, c, 0).x));
}

// The stroke lock at q and its rim.
fn stroke_at(q: vec2<f32>) -> f32 {
 return max(stroke_lock(q), stroke_zone(q).x);
}

// The bilinear value of a gathered 2x2 footprint at fraction f. Gather order: x (0, 1), y (1, 1),
// z (1, 0), w (0, 0).
fn gathered(g: vec4<f32>, f: vec2<f32>) -> f32 {
 return mix(mix(g.w, g.z, f.x), mix(g.x, g.y, f.x), f.y);
}

// How much each camera sample, a's at qa and b's at qb, stands in front of the scenery: the stroke
// lock and its rim; and where the two disagree (something on one side hides the scenery the camera
// carries), a sample whose pixel stands about still across a and b: the parts of a credit the lock
// misses. A stroke's edge shimmers up to ~20 levels with the compression, so one still pixel of
// the sample's 2x2 footprint is enough. Where they agree, smooth scenery that looks still keeps
// following the camera, and the other picture is never read.
fn front_of(qa: vec2<f32>, qb: vec2<f32>) -> vec2<f32> {
 let size = vec2<f32>(textureDimensions(n1_y));
 let fa = fract(qa - 0.5);
 let fb = fract(qb - 0.5);
 let a_at_qa = textureGather(0, n1_y, lin_sampler, qa / size);
 let b_at_qb = textureGather(0, n2_y, lin_sampler, qb / size);
 let torn = smoothstep(16.0, 32.0, 255.0 * abs(gathered(a_at_qa, fa) - gathered(b_at_qb, fb)));
 var k = vec2<f32>(stroke_at(qa), stroke_at(qb));
 if (torn > 0.0) {
  let da = abs(a_at_qa - textureGather(0, n2_y, lin_sampler, qa / size));
  let db = abs(b_at_qb - textureGather(0, n1_y, lin_sampler, qb / size));
  let sa = 1.0 - smoothstep(12.0, 24.0, 255.0 * min(min(da.x, da.y), min(da.z, da.w)));
  let sb = 1.0 - smoothstep(12.0, 24.0, 255.0 * min(min(db.x, db.y), min(db.z, db.w)));
  k = max(k, torn * vec2<f32>(sa, sb));
 }
 return k;
}

// The rim of a fixed stroke keeps its still mean: the flow there is torn between the still stroke and
// the moving scenery. Four bilinear taps read a 2x2 mean each; two locked texels of four are enough,
// one alone is noise. Only read inside `camflow_zone`'s gate, which always covers it.
fn stroke_halo(q: vec2<f32>) -> f32 {
 var m = 0.0;
 for (var k = 0u; k < 4u; k++) {
  let o = vec2<f32>(select(-1.5, 1.5, (k & 1u) != 0u), select(-1.5, 1.5, (k & 2u) != 0u));
  m = max(m, textureSampleLevel(cam_meta_tex, lin_sampler, camflow_uv_meta(q + o), 0.0).w);
 }
 return clamp(2.0 * m, 0.0, 1.0);
}

fn camflow_eval(p_src: vec2<f32>, t: f32) -> CamSample {
 let la = (2.0 * t - 1.0) * (t - 1.0);
 let lb = t * (2.0 * t - 1.0);
 var q_src = p_src;
 var fl = textureSampleLevel(cam_flow_tex, lin_sampler, camflow_uv_flow(q_src), 0.0);
 if (abs(t - 0.5) > 1e-4) {
  for (var it = 0u; it < 2u; it++) {
   let d = la * fl.xy + lb * fl.zw;
   q_src = p_src - d;
   fl = textureSampleLevel(cam_flow_tex, lin_sampler, camflow_uv_flow(q_src), 0.0);
  }
 }
 let delta = la * fl.xy + lb * fl.zw;
 let shift = vec2<f32>(pc.shift_x, pc.shift_y);
 let cm = textureSampleLevel(cam_meta_tex, lin_sampler, camflow_uv_meta(q_src), 0.0);
 var fixed_stroke = cm.w;
 if (abs(t - 0.5) > 1e-4) {
  fixed_stroke = textureSampleLevel(cam_meta_tex, lin_sampler, camflow_uv_meta(p_src), 0.0).w;
 }
 return CamSample(fl.xy - delta - shift, fl.zw - delta - shift, cm.x, cm.y, fixed_stroke);
}

// A fixed stroke sits in front of the scenery: a side whose sample lands on it (k0, k1) would carry
// the stroke into the moving picture, so the a side's weight `w0` goes to whichever side sees the
// scenery.
fn behind_stroke(w0: f32, k0: f32, k1: f32) -> f32 {
 return w0 + (1.0 - w0) * k1 * (1.0 - k0) - w0 * k0 * (1.0 - k1);
}

// A verified translation carries the complete stroke. At the leading and
// trailing edges the nearer frame may not contain it yet (or any more).
fn rigid_frame(p: vec2<f32>, t: f32, shift: vec2<f32>, has_b: bool, scale: vec2<f32>) -> u32 {
 if (!has_b) { return 0u; }
 let near = select(1u, 0u, t < 0.5);
 let q = p + (f32(near) - t) * camera_step() - shift;
 let size = vec2<f32>(f32(pc.w), f32(pc.h));
 let margin = min(q, size - q);
 let visible = all(margin >= vec2<f32>(0.5) / scale);
 // Do not carry a cropped outer texel into the picture if the other
 // drawing covers the whole filter footprint, including at corners.
 let other = q + (1.0 - 2.0 * f32(near)) * camera_step();
 let handoff = any(margin < vec2<f32>(1.5)) && all(min(other, size - other) >= vec2<f32>(1.5));
 return select(1u - near, near, visible && !handoff);
}

fn camflow_synth_plane(plane: u32, p_src: vec2<f32>) -> vec2<f32> {
 let t = clamp(pc.alpha, 0.0, 1.0);
 let shift = vec2<f32>(pc.shift_x, pc.shift_y);
 let zone = stroke_zone(p_src);
 if (pc.nb[0].z > 0.5 || zone.w > 0.5) {
  let frame = rigid_frame(p_src, t, shift, true, vec2<f32>(1.0));
  return sample_ar(frame, plane, p_src + (f32(frame) - t) * camera_step() - shift);
 }
 let cs = camflow_eval(p_src, t);
 let near_frame = select(1u, 0u, t < 0.5);
 let near_shift = select((1.0 - t) * camera_step() - shift, -(t * camera_step() + shift), t < 0.5);
 var out_v = vec2<f32>(0.0);
 if (zone.y < 1.0 && cs.r_pm <= 0.151) {
  out_v = sample_ar(near_frame, plane, p_src + near_shift);
 } else if (zone.y < 1.0) {
  let lo_t = select(0.68, 0.12, t < 0.5);
  let u = clamp((cs.m_pm - lo_t) * 5.0, 0.0, 1.0);
  let w_sharp = behind_stroke(u * u * (3.0 - 2.0 * u), stroke_lock(p_src + cs.d0), stroke_lock(p_src + cs.d1));
  if (w_sharp >= 1.0 - 1e-4) {
   out_v = sample_ar(0u, plane, p_src + cs.d0);
  } else if (w_sharp <= 1e-4) {
   out_v = sample_ar(1u, plane, p_src + cs.d1);
  } else {
   let w0 = sample_ar(0u, plane, p_src + cs.d0);
   let w1 = sample_ar(1u, plane, p_src + cs.d1);
   out_v = mix(w1, w0, w_sharp);
  }
  if (cs.r_pm < 0.549) {
   let src_near = sample_ar(near_frame, plane, p_src + near_shift);
   let u_r = smoothstep(0.15, 0.55, cs.r_pm);
   out_v = mix(src_near, out_v, u_r);
  }
 }
 var fixed_stroke = cs.fixed_stroke;
 if (zone.y > 0.0) {
  // In the gate the flow is torn between the still stroke and the moving scenery: the scenery follows
  // the camera, each side giving way where its sample lands on a still pixel. Still pixels keep a, the
  // moving scenery only where both sides land on still ones.
  let qa = p_src - (t * camera_step() + shift);
  let qb = p_src + (1.0 - t) * camera_step() - shift;
  let k = front_of(qa, qb);
  let ka = k.x;
  let kb = k.y;
  let wa = behind_stroke(select(0.0, 1.0, t < 0.5), ka, kb);
  var cam: vec2<f32>;
  if (wa >= 1.0 - 1e-4) {
   cam = sample_ar(0u, plane, qa);
  } else if (wa <= 1e-4) {
   cam = sample_ar(1u, plane, qb);
  } else {
   cam = mix(sample_ar(1u, plane, qb), sample_ar(0u, plane, qa), wa);
  }
  out_v = mix(out_v, cam, zone.y);
  if (zone.z > 0.5) { return out_v; }
  // The band's 2x2 stillness would hold moving pixels beside still ones: this pixel decides its own.
  let rim = stroke_halo(p_src);
  let held = max(rim, zone.y * still_at(p_src));
  out_v = mix(out_v, sample(0u, plane, p_src), held + (1.0 - held) * min(ka, kb));
  fixed_stroke = max(fixed_stroke, rim);
 }
 if (fixed_stroke > 1e-3) {
  let s0 = sample(0u, plane, p_src);
  let s1 = sample(1u, plane, p_src);
  out_v = mix(out_v, 0.5 * (s0 + s1), fixed_stroke);
 }
 return out_v;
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
// Luma of t at source point q, hardware bilinear. Normalised by the storage, not the picture: a
// 1080p H.264 picture lives in 1920x1088, and the picture's height stretched b by 0.7%.
fn bilinear(t: texture_2d<f32>, q: vec2<f32>) -> f32 {
 return textureSampleLevel(t, lin_sampler, q / vec2<f32>(textureDimensions(t)), 0.0).x;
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

var<workgroup> cls_d: array<f32, 1156>;
var<workgroup> cls_s: array<f32, 1156>;
var<workgroup> cls_h: array<f32, 1024>;
var<workgroup> cls_alone: array<u32, 100>;

// Once per pair: each cell's match bits, the pair's unexplained difference, optional `moves_alone`
// bits in `evidence[]`, and workgroup-reduced `hold` totals.
@compute @workgroup_size(8, 8)
fn classify(
 @builtin(global_invocation_id) id: vec3<u32>,
 @builtin(local_invocation_id) lid: vec3<u32>,
 @builtin(workgroup_id) wg: vec3<u32>,
 @builtin(local_invocation_index) li: u32,
) {
 let run_hold = (pc.flags & 2u) == 0u;
 if (run_hold) {
  if (li == 0u) {
   atomicStore(&hold_sum_wg, 0u);
   atomicStore(&hold_cnt_wg, 0u);
  }
  workgroupBarrier();
 }
 let size = vec2<u32>(flow_size());
 let size_i = vec2<i32>(size);
 let in_bounds = id.x < size.x && id.y < size.y;
 let run_match = (pc.flags & 65u) == 0u && camera_moves();
 let run_alone = (pc.flags & 4u) != 0u;
 let g = camera_step();
 let side = i32(pc.grid * pc.scale);
 let unit = side / 4;
 let pic_size = vec2<f32>(f32(pc.w), f32(pc.h));
 let m = vec2<i32>(i32(pc.w) - 1, i32(pc.h) - 1);
 if (run_match) {
  let fill_h = run_hold && pc.scale == 1u;
  for (var idx = li; idx < 1156u; idx += 64u) {
   let tx = idx % 34u;
   let ty = idx / 34u;
   let c = (vec2<i32>(wg.xy * 32u) + vec2<i32>(i32(tx) - 1, i32(ty) - 1)) * unit + unit / 2;
   let at = clamp(c, vec2<i32>(0), m);
   let here = textureLoad(n1_y, at, 0).x;
   let there = bilinear(n2_y, vec2<f32>(c) + 0.5 + g);
   let d_val = here - there;
   let s_val = here - textureLoad(n2_y, at, 0).x;
   cls_d[idx] = d_val;
   cls_s[idx] = s_val;
   if (fill_h && tx >= 1u && tx <= 32u && ty >= 1u && ty <= 32u) {
    cls_h[(ty - 1u) * 32u + (tx - 1u)] = min(abs(d_val), min(abs(s_val), abs(bilinear(n1_y, vec2<f32>(c) + 0.5 + g) - there)));
   }
  }
  workgroupBarrier();
  if (in_bounds) {
   let csize = vec2<f32>(textureDimensions(n2_uv)); // the storage, as in `bilinear`
   var bits = 0u;
   if (pc.scale == 1u) {
    let base_cc = vec2<i32>(id.xy) * 2;
    let base_l = lid.xy * 4u;
    for (var qy = 0u; qy < 2u; qy++) {
     for (var qx = 0u; qx < 2u; qx++) {
      let cc = base_cc + vec2<i32>(i32(qx), i32(qy));
      let own = chroma_at(n1_uv, cc);
      let still_uv = chroma_at(n2_uv, cc);
      let far = textureSampleLevel(n2_uv, lin_sampler, (vec2<f32>(cc) + 0.5 + g * 0.5) / csize, 0.0).xy;
      let tint = abs(own - far);
      let tint_still = abs(own - still_uv);
      let c_diff = 0.5 * (tint.x + tint.y);
      let c_still = 0.5 * (tint_still.x + tint_still.y);
      for (var dy = 0u; dy < 2u; dy++) {
       for (var dx = 0u; dx < 2u; dx++) {
        let kx = qx * 2u + dx;
        let ky = qy * 2u + dy;
        let k = ky * 4u + kx;
        let c = vec2<i32>(id.xy) * side + vec2<i32>(i32(kx), i32(ky)) * unit + unit / 2;
        let at = vec2<f32>(c) + 0.5;
        if (any(c > m) || any(at + g < vec2<f32>(0.0)) || any(at + g > pic_size)) { bits |= 1u << k; continue; }
        let row0 = (base_l.y + ky) * 34u + base_l.x + kx;
        let row1 = row0 + 34u;
        let row2 = row0 + 68u;
        let sum = cls_d[row0] + cls_d[row0 + 1u] + cls_d[row0 + 2u]
         + cls_d[row1] + cls_d[row1 + 1u] + cls_d[row1 + 2u]
         + cls_d[row2] + cls_d[row2 + 1u] + cls_d[row2 + 2u];
        let still = cls_s[row0] + cls_s[row0 + 1u] + cls_s[row0 + 2u]
         + cls_s[row1] + cls_s[row1 + 1u] + cls_s[row1 + 2u]
         + cls_s[row2] + cls_s[row2 + 1u] + cls_s[row2 + 2u];
        let moved = abs(sum) / 9.0 + c_diff;
        let stayed = abs(still) / 9.0 + c_still;
        if (moved < MATCH || stayed >= moved) { bits |= 1u << k; }
       }
      }
     }
    }
   } else {
    let base_l = lid.xy * 4u;
    for (var ky = 0u; ky < 4u; ky++) {
     for (var kx = 0u; kx < 4u; kx++) {
      let k = ky * 4u + kx;
      let c = vec2<i32>(id.xy) * side + vec2<i32>(i32(kx), i32(ky)) * unit + unit / 2;
      let at = vec2<f32>(c) + 0.5;
      if (any(c > m) || any(at + g < vec2<f32>(0.0)) || any(at + g > pic_size)) { bits |= 1u << k; continue; }
      let row0 = (base_l.y + ky) * 34u + base_l.x + kx;
      let row1 = row0 + 34u;
      let row2 = row0 + 68u;
      let sum = cls_d[row0] + cls_d[row0 + 1u] + cls_d[row0 + 2u]
       + cls_d[row1] + cls_d[row1 + 1u] + cls_d[row1 + 2u]
       + cls_d[row2] + cls_d[row2 + 1u] + cls_d[row2 + 2u];
      let still = cls_s[row0] + cls_s[row0 + 1u] + cls_s[row0 + 2u]
       + cls_s[row1] + cls_s[row1 + 1u] + cls_s[row1 + 2u]
       + cls_s[row2] + cls_s[row2 + 1u] + cls_s[row2 + 2u];
      let cc = c / 2;
      let own = chroma_at(n1_uv, cc);
      let still_uv = chroma_at(n2_uv, cc);
      let far = textureSampleLevel(n2_uv, lin_sampler, (vec2<f32>(cc) + 0.5 + g * 0.5) / csize, 0.0).xy;
      let tint = abs(own - far);
      let tint_still = abs(own - still_uv);
      let moved = abs(sum) / 9.0 + 0.5 * (tint.x + tint.y);
      let stayed = abs(still) / 9.0 + 0.5 * (tint_still.x + tint_still.y);
      if (moved < MATCH || stayed >= moved) { bits |= 1u << k; }
     }
    }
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
      let hy0 = lid.y * 4u;
      let hx0 = lid.x * 4u;
      for (var j = 0u; j < 4u; j++) {
       let hr = (hy0 + j) * 32u + hx0;
       hsum += cls_h[hr] + cls_h[hr + 1u] + cls_h[hr + 2u] + cls_h[hr + 3u];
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
  }
 } else if (run_hold && in_bounds) {
  let hc = hold_cell_quant(id.xy);
  if (hc.y > 0u) {
   atomicAdd(&hold_sum_wg, hc.x);
   atomicAdd(&hold_cnt_wg, hc.y);
  }
 }
 if (run_alone) {
  let g_flow = global_flow();
  for (var idx = li; idx < 100u; idx += 64u) {
   let vx = i32(wg.x * 8u) + i32(idx % 10u) - 1;
   let vy = i32(wg.y * 8u) + i32(idx / 10u) - 1;
   let v = clamp(vec2<i32>(vx, vy), vec2<i32>(0), size_i - 1);
   var abits = 0u;
   if ((atomicLoad(&evidence[u32(v.y) * size.x + u32(v.x)]) & 1u) != 0u) {
    let pf = (vec2<f32>(v) + 0.5) * f32(pc.grid);
    let f0 = vector(0u, v);
    let b0 = raw_flow(1u, pf + f0);
    if (length(f0 + b0) <= THRESHOLD && length(f0 - g_flow) > THRESHOLD) { abits |= 1u; }
    let f1 = vector(1u, v);
    let b1 = raw_flow(0u, pf + f1);
    if (length(f1 + b1) <= THRESHOLD && length(f1 + g_flow) > THRESHOLD) { abits |= 2u; }
   }
   cls_alone[idx] = abits;
  }
  workgroupBarrier();
  if (in_bounds) {
   var v0 = 0u;
   var v1 = 0u;
   let cx = lid.x;
   let cy = lid.y;
   for (var j = 0u; j < 3u; j++) {
    let r = (cy + j) * 10u + cx;
    let a0 = cls_alone[r];
    let a1 = cls_alone[r + 1u];
    let a2 = cls_alone[r + 2u];
    v0 += (a0 & 1u) + (a1 & 1u) + (a2 & 1u);
    v1 += ((a0 >> 1u) & 1u) + ((a1 >> 1u) & 1u) + ((a2 >> 1u) & 1u);
   }
   var ev_bits = 8u;
   if (v0 >= 5u) { ev_bits |= 2u; }
   if (v1 >= 5u) { ev_bits |= 4u; }
   atomicOr(&evidence[id.y * size.x + id.x], ev_bits);
  }
 }
 if (run_hold) {
  workgroupBarrier();
  if (li == 0u) {
   let hs = atomicLoad(&hold_sum_wg);
   let hcn = atomicLoad(&hold_cnt_wg);
   if (hs > 0u) { atomicAdd(&hold[0], hs); }
   if (hcn > 0u) { atomicAdd(&hold[1], hcn); }
   // A drawing animated on twos can disappear in a low frame mean. Veto
   // recovery on a strong local mismatch, ignoring mostly clipped tiles.
   if ((pc.flags & 64u) != 0u && hcn >= 32u && camera_moves() &&
       f32(hs) > 5.0 * pc.hold_above * HOLD_UNIT * f32(hcn)) {
    atomicOr(&hold[3], 4u);
    // The first workgroup can finish before this tile. Keep the veto
    // on the release pair itself, without starting a hold on a free pan.
    if (atomicLoad(&hold[6]) != 0u) { atomicOr(&hold[2], 3u); }
   }
  }
 }
 if (all(id.xy == vec2<u32>(0u))) {
  let warp_on = (pc.flags & 65u) == 0u && camera_moves();
  let hold_on = (pc.flags & 1u) == 0u && camera_moves();
  atomicOr(&hold[3], select(0u, 1u, warp_on) | select(0u, 2u, hold_on));
  let n = atomicLoad(&hold[5]);
  let limit = pc.hold_above * HOLD_UNIT * f32(n);
  let residual = f32(atomicLoad(&hold[4]));
  let previous = atomicLoad(&hold[7]);
  let moving = (previous & 3u) != 0u;
  let over = n > 0u && residual > limit && moving;
  let carry = atomicLoad(&hold[6]);
  var pending = select(0u, 1u, carry != 0u || over);
  // CamFlow can restart from a cold pair. Require three consecutive, clearly
  // reliable pans first. A single dip below the cutoff would alternate cadence.
  if ((pc.flags & 64u) != 0u && pending != 0u) {
   let clean = moving && (previous & 4u) == 0u && n > 0u && residual < 0.85 * limit;
   pending = select(3u, carry - 1u, clean);
  }
  atomicOr(&hold[2], pending);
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
 let es = entry_size();
 let grow = warp_grow();
 for (var cy = i32(li); cy < size.y; cy += 256) {
  var best = array<f32, 4>(1e9, 1e9, 1e9, 1e9);
  for (var k = 0; k <= reach; k++) {
   let worst = max(max(best[0], best[1]), max(best[2], best[3]));
   if (f32(k * k) >= worst) { break; }
   let y_lo = 2 * cy - k;
   if (y_lo >= 0) {
    let w_lo = warp_line[u32(y_lo / 2)] >> u32((y_lo % 2) * 16);
    let dy_top = y_lo - 2 * cy;
    let dy_bot = dy_top - 1;
    let dyt_sq = f32(dy_top * dy_top);
    let dyb_sq = f32(dy_bot * dy_bot);
    let a0 = w_lo & 255u;
    let a1 = (w_lo >> 8u) & 255u;
    if (a0 != 255u) {
     let ax = f32(a0 * a0);
     best[0] = min(best[0], dyt_sq + ax);
     best[2] = min(best[2], dyb_sq + ax);
    }
    if (a1 != 255u) {
     let ax = f32(a1 * a1);
     best[1] = min(best[1], dyt_sq + ax);
     best[3] = min(best[3], dyb_sq + ax);
    }
   }
   let y_hi = 2 * cy + 1 + k;
   if (y_hi < 2 * size.y) {
    let w_hi = warp_line[u32(y_hi / 2)] >> u32((y_hi % 2) * 16);
    let dy_top = y_hi - 2 * cy;
    let dy_bot = dy_top - 1;
    let dyt_sq = f32(dy_top * dy_top);
    let dyb_sq = f32(dy_bot * dy_bot);
    let a0 = w_hi & 255u;
    let a1 = (w_hi >> 8u) & 255u;
    if (a0 != 255u) {
     let ax = f32(a0 * a0);
     best[0] = min(best[0], dyt_sq + ax);
     best[2] = min(best[2], dyb_sq + ax);
    }
    if (a1 != 255u) {
     let ax = f32(a1 * a1);
     best[1] = min(best[1], dyt_sq + ax);
     best[3] = min(best[3], dyb_sq + ax);
    }
   }
  }
  var packed = 0u;
  for (var e = 0; e < 4; e++) {
   let t = clamp((sqrt(best[e]) * es - grow) / store, 0.0, 1.0);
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
 if ((atomicLoad(&hold[3]) & 1u) == 0u) { return 1.0; }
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
// compression swamp it): every in-between picture is a, never a torn guess. The classifier carries
// the hold across pairs so borderline measurements do not change cadence every frame.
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
  if (!moves_alone(frame, moved / f32(pc.scale))) { return vec3<f32>(moved, c.x); }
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
 if (pc.local == 0u && (pc.flags & 16u) != 0u) {
  return camflow_synth_plane(plane, p);
 }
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

var<workgroup> sl_tile: array<f32, 920>;
var<workgroup> sl_horiz: array<f32, 768>;
var<workgroup> sl_wx: array<f32, 8>;
var<workgroup> sl_wy: array<f32, 8>;
var<workgroup> sl_warp_min: atomic<u32>;
var<workgroup> sl_warp_max: atomic<u32>;

@compute @workgroup_size(128)
fn synth_luma(
 @builtin(workgroup_id) wg: vec3<u32>,
 @builtin(local_invocation_index) li: u32,
 @builtin(subgroup_invocation_id) sg_li: u32,
) {
 let lid = vec2<u32>(li & 7u, li >> 3u);
 let id = vec2<u32>(wg.x * 8u + lid.x, wg.y * 16u + lid.y);
 let w_words = (pc.w * pc.bytes) / 4u;
 let wg_pw = 32u;
 let wx0 = i32(wg.x * wg_pw);
 let wy0 = i32(wg.y * 16u);
 let is_held = held_pair();
 let use_camflow = !is_held && pc.local == 0u && (pc.flags & 16u) != 0u;
 let uniform_path = !use_camflow && (is_held || pc.local == 0u);
 var delta = -pc.nb[0].xy;
 if (!is_held) { delta = -(pc.alpha * camera_step() + vec2<f32>(pc.shift_x, pc.shift_y)); }
 let fdelta = floor(delta);
 let frac = delta - fdelta;
 let is_snap = min(frac.x, 1.0 - frac.x) < 1e-4 && min(frac.y, 1.0 - frac.y) < 1e-4;
 var all_one = is_held;
 var all_zero = false;
 if (!is_held && pc.local == 0u && !use_camflow) {
  let hold3 = atomicLoad(&hold[3]) & 1u;
  if (hold3 == 0u) {
   all_one = true;
  } else {
   if (li == 0u) {
    atomicStore(&sl_warp_min, 255u);
    atomicStore(&sl_warp_max, 0u);
   }
   workgroupBarrier();
   let p_min = vec2<f32>(f32(wx0) + 0.5, f32(wy0) + 0.5);
   let p_max = vec2<f32>(min(f32(wx0 + 31), f32(pc.w) - 0.5), min(f32(wy0 + 15), f32(pc.h) - 0.5));
   let es = entry_size();
   let fsize = flow_size();
   let e_lo = clamp(vec2<i32>(floor(p_min / es - 0.5)), vec2<i32>(0), 2 * fsize - 1);
   let e_hi = clamp(vec2<i32>(floor(p_max / es - 0.5)) + 1, vec2<i32>(0), 2 * fsize - 1);
   let ew = u32(e_hi.x - e_lo.x + 1);
   let eh = u32(e_hi.y - e_lo.y + 1);
   let ecnt = ew * eh;
   var smin = 255u;
   var smax = 0u;
   for (var idx = li; idx < ecnt; idx += 128u) {
    let e = e_lo + vec2<i32>(i32(idx % ew), i32(idx / ew));
    let word = warp[u32(fsize.x * fsize.y + (e.y / 2) * fsize.x + e.x / 2)];
    let raw = (word >> u32(((e.y % 2) * 2 + e.x % 2) * 8)) & 255u;
    smin = min(smin, raw);
    smax = max(smax, raw);
   }
   let wmin = subgroupMin(smin);
   let wmax = subgroupMax(smax);
   if (sg_li == 0u) {
    atomicMin(&sl_warp_min, wmin);
    atomicMax(&sl_warp_max, wmax);
   }
   workgroupBarrier();
   let store = bitcast<f32>(warp[u32(2 * fsize.x * fsize.y)]);
   let over = 2.0 * length(-delta);
   let ramp = min(max(warp_ramp_for(0.0), over), store);
   let ratio = store / ramp;
   all_one = f32(atomicLoad(&sl_warp_min)) * ratio >= 255.0;
   all_zero = atomicLoad(&sl_warp_max) == 0u && over <= store;
  }
 }
 let use_shared = uniform_path && !is_snap && (is_held || all_one);
 let tile_w = 39u;
 let lsize = vec2<i32>(i32(pc.w), i32(pc.h));
 if (use_shared) {
  if (li == 0u) {
   let wx = lanczos_weights(frac.x);
   for (var i = 0u; i < 4u; i++) { sl_wx[i] = wx[0][i]; sl_wx[4u + i] = wx[1][i]; }
  } else if (li == 1u) {
   let wy = lanczos_weights(frac.y);
   for (var i = 0u; i < 4u; i++) { sl_wy[i] = wy[0][i]; sl_wy[4u + i] = wy[1][i]; }
  }
  let base0 = vec2<i32>(wx0, wy0) + vec2<i32>(fdelta);
  let total_t = tile_w * 23u;
  for (var i = li; i < total_t; i += 128u) {
   let tx = i % tile_w;
   let ty = i / tile_w;
   let tap = clamp(base0 + vec2<i32>(i32(tx) - 3, i32(ty) - 3), vec2<i32>(0), lsize - 1);
   sl_tile[i] = textureLoad(a_y, tap, 0).x;
  }
  workgroupBarrier();
  let wx0_w = sl_wx[0]; let wx1_w = sl_wx[1]; let wx2_w = sl_wx[2]; let wx3_w = sl_wx[3];
  let wx4_w = sl_wx[4]; let wx5_w = sl_wx[5]; let wx6_w = sl_wx[6]; let wx7_w = sl_wx[7];
  let total_h = wg_pw * 23u;
  for (var i = li; i < total_h; i += 128u) {
   let hx = i % wg_pw;
   let hy = i / wg_pw;
   let rb = hy * tile_w + hx;
   sl_horiz[i] = wx0_w * sl_tile[rb] + wx1_w * sl_tile[rb + 1u]
    + wx2_w * sl_tile[rb + 2u] + wx3_w * sl_tile[rb + 3u]
    + wx4_w * sl_tile[rb + 4u] + wx5_w * sl_tile[rb + 5u]
    + wx6_w * sl_tile[rb + 6u] + wx7_w * sl_tile[rb + 7u];
  }
  workgroupBarrier();
 }
 let px_base = id.x * 4u;
 if (px_base >= pc.w || id.y >= pc.h) { return; }
 var word0 = 0u;
 var word1 = 0u;
 let src_f = vec2<f32>(f32(pc.w), f32(pc.h));
 let idelta = vec2<i32>(round(delta));
 for (var sub = 0u; sub < 4u; sub++) {
  let px = px_base + sub;
  if (px >= pc.w) { break; }
  var v = 0.0;
  let p = vec2<f32>(f32(px), f32(id.y)) + 0.5;
  if (is_held) {
   if (is_snap) {
    v = textureLoad(a_y, clamp(vec2<i32>(i32(px), i32(id.y)) + idelta, vec2<i32>(0), lsize - 1), 0).x;
   } else {
    let lx_s = lid.x * 4u + sub;
    var acc = 0.0;
    for (var j = 0u; j < 8u; j++) { acc += sl_wy[j] * sl_horiz[(lid.y + j) * wg_pw + lx_s]; }
    let b = (lid.y + 3u) * tile_w + (lx_s + 3u);
    let n0 = sl_tile[b]; let n1 = sl_tile[b + 1u];
    let n2 = sl_tile[b + tile_w]; let n3 = sl_tile[b + tile_w + 1u];
    v = clamp(acc, min(min(n0, n1), min(n2, n3)), max(max(n0, n1), max(n2, n3)));
   }
  } else if (all_zero) {
   v = textureLoad(a_y, vec2<i32>(i32(px), i32(id.y)), 0).x;
  } else if (all_one) {
   let q = p + delta;
   if (any(q < vec2<f32>(0.0)) || any(q > src_f)) {
    v = synth_point(0u, p).x;
   } else if (is_snap) {
    v = textureLoad(a_y, clamp(vec2<i32>(i32(px), i32(id.y)) + idelta, vec2<i32>(0), lsize - 1), 0).x;
   } else {
    let lx_s = lid.x * 4u + sub;
    var acc = 0.0;
    for (var j = 0u; j < 8u; j++) { acc += sl_wy[j] * sl_horiz[(lid.y + j) * wg_pw + lx_s]; }
    let b = (lid.y + 3u) * tile_w + (lx_s + 3u);
    let n0 = sl_tile[b]; let n1 = sl_tile[b + 1u];
    let n2 = sl_tile[b + tile_w]; let n3 = sl_tile[b + tile_w + 1u];
    v = clamp(acc, min(min(n0, n1), min(n2, n3)), max(max(n0, n1), max(n2, n3)));
   }
  } else {
   v = synth_point(0u, p).x;
  }
  let pv = pack_out_sample(v);
  if (pc.bytes == 1u) {
   word0 |= pv << (sub * 8u);
  } else if (sub < 2u) {
   word0 |= pv << (sub * 16u);
  } else {
   word1 |= pv << ((sub - 2u) * 16u);
  }
 }
 if (pc.bytes == 1u) {
  if (id.x < w_words) { atomicStore(&out[id.y * w_words + id.x], word0); }
 } else {
  let w_base = id.y * w_words + id.x * 2u;
  if (id.x * 2u < w_words) { atomicStore(&out[w_base], word0); }
  if (id.x * 2u + 1u < w_words) { atomicStore(&out[w_base + 1u], word1); }
 }
}

var<workgroup> sch_tile: array<vec2<f32>, 552>;
var<workgroup> sch_horiz: array<vec2<f32>, 368>;
var<workgroup> sch_wx: array<f32, 8>;
var<workgroup> sch_wy: array<f32, 8>;
var<workgroup> sch_warp_min: atomic<u32>;
var<workgroup> sch_warp_max: atomic<u32>;

@compute @workgroup_size(128)
fn synth_chroma(
 @builtin(workgroup_id) wg: vec3<u32>,
 @builtin(local_invocation_index) li: u32,
 @builtin(subgroup_invocation_id) sg_li: u32,
) {
 let lid = vec2<u32>(li & 7u, li >> 3u);
 let id = vec2<u32>(wg.x * 8u + lid.x, wg.y * 16u + lid.y);
 let cw = (pc.w + 1u) / 2u;
 let ch = (pc.h + 1u) / 2u;
 let c_words = (cw * 2u * pc.bytes) / 4u;
 let wg_cw = 16u;
 let cx0 = i32(wg.x * wg_cw);
 let cy0 = i32(wg.y * 16u);
 let is_held = held_pair();
 let use_camflow = !is_held && pc.local == 0u && (pc.flags & 16u) != 0u;
 let uniform_path = !use_camflow && (is_held || pc.local == 0u);
 var delta = -pc.nb[0].xy;
 if (!is_held) { delta = -(pc.alpha * camera_step() + vec2<f32>(pc.shift_x, pc.shift_y)); }
 let cdelta = delta * 0.5;
 let fdelta = floor(cdelta);
 let frac = cdelta - fdelta;
 let is_snap = min(frac.x, 1.0 - frac.x) < 1e-4 && min(frac.y, 1.0 - frac.y) < 1e-4;
 var all_one = is_held;
 var all_zero = false;
 if (!is_held && pc.local == 0u && !use_camflow) {
  let hold3 = atomicLoad(&hold[3]) & 1u;
  if (hold3 == 0u) {
   all_one = true;
  } else {
   if (li == 0u) {
    atomicStore(&sch_warp_min, 255u);
    atomicStore(&sch_warp_max, 0u);
   }
   workgroupBarrier();
   let p_min = vec2<f32>(f32(cx0) * 2.0 + 0.5, f32(cy0) * 2.0 + 1.0);
   let p_max = vec2<f32>(min(f32(cx0 + 15) * 2.0 + 0.5, f32(pc.w) - 0.5), min(f32(cy0 + 15) * 2.0 + 1.0, f32(pc.h) - 0.5));
   let es = entry_size();
   let fsize = flow_size();
   let e_lo = clamp(vec2<i32>(floor(p_min / es - 0.5)), vec2<i32>(0), 2 * fsize - 1);
   let e_hi = clamp(vec2<i32>(floor(p_max / es - 0.5)) + 1, vec2<i32>(0), 2 * fsize - 1);
   let ew = u32(e_hi.x - e_lo.x + 1);
   let eh = u32(e_hi.y - e_lo.y + 1);
   let ecnt = ew * eh;
   var smin = 255u;
   var smax = 0u;
   for (var idx = li; idx < ecnt; idx += 128u) {
    let e = e_lo + vec2<i32>(i32(idx % ew), i32(idx / ew));
    let word = warp[u32(fsize.x * fsize.y + (e.y / 2) * fsize.x + e.x / 2)];
    let raw = (word >> u32(((e.y % 2) * 2 + e.x % 2) * 8)) & 255u;
    smin = min(smin, raw);
    smax = max(smax, raw);
   }
   let wmin = subgroupMin(smin);
   let wmax = subgroupMax(smax);
   if (sg_li == 0u) {
    atomicMin(&sch_warp_min, wmin);
    atomicMax(&sch_warp_max, wmax);
   }
   workgroupBarrier();
   let store = bitcast<f32>(warp[u32(2 * fsize.x * fsize.y)]);
   let over = 2.0 * length(-delta);
   let ramp = min(max(warp_ramp_for(0.0), over), store);
   let ratio = store / ramp;
   all_one = f32(atomicLoad(&sch_warp_min)) * ratio >= 255.0;
   all_zero = atomicLoad(&sch_warp_max) == 0u && over <= store;
  }
 }
 let use_shared = uniform_path && !is_snap && (is_held || all_one);
 let tile_w = 23u;
 let csize = vec2<i32>(i32(cw), i32(ch));
 if (use_shared) {
  if (li == 0u) {
   let wx = lanczos_weights(frac.x);
   for (var i = 0u; i < 4u; i++) { sch_wx[i] = wx[0][i]; sch_wx[4u + i] = wx[1][i]; }
  } else if (li == 1u) {
   let wy = lanczos_weights(frac.y);
   for (var i = 0u; i < 4u; i++) { sch_wy[i] = wy[0][i]; sch_wy[4u + i] = wy[1][i]; }
  }
  let base0 = vec2<i32>(cx0, cy0) + vec2<i32>(fdelta);
  let total_t = tile_w * 23u;
  for (var i = li; i < total_t; i += 128u) {
   let tx = i % tile_w;
   let ty = i / tile_w;
   let tap = clamp(base0 + vec2<i32>(i32(tx) - 3, i32(ty) - 3), vec2<i32>(0), csize - 1);
   sch_tile[i] = textureLoad(a_uv, tap, 0).xy;
  }
  workgroupBarrier();
  let wx0_w = sch_wx[0]; let wx1_w = sch_wx[1]; let wx2_w = sch_wx[2]; let wx3_w = sch_wx[3];
  let wx4_w = sch_wx[4]; let wx5_w = sch_wx[5]; let wx6_w = sch_wx[6]; let wx7_w = sch_wx[7];
  let total_h = wg_cw * 23u;
  for (var i = li; i < total_h; i += 128u) {
   let hx = i % wg_cw;
   let hy = i / wg_cw;
   let rb = hy * tile_w + hx;
   sch_horiz[i] = wx0_w * sch_tile[rb] + wx1_w * sch_tile[rb + 1u]
    + wx2_w * sch_tile[rb + 2u] + wx3_w * sch_tile[rb + 3u]
    + wx4_w * sch_tile[rb + 4u] + wx5_w * sch_tile[rb + 5u]
    + wx6_w * sch_tile[rb + 6u] + wx7_w * sch_tile[rb + 7u];
  }
  workgroupBarrier();
 }
 let px_base = id.x * 2u;
 if (px_base >= cw || id.y >= ch) { return; }
 var word0 = 0u;
 var word1 = 0u;
 let src_f = vec2<f32>(f32(pc.w), f32(pc.h));
 let idelta = vec2<i32>(round(cdelta));
 let uv_word_off = pc.uv_offset / 4u;
 for (var sub = 0u; sub < 2u; sub++) {
  let px = px_base + sub;
  if (px >= cw) { break; }
  var res = vec2<f32>(0.0);
  let p = vec2<f32>(f32(px) * 2.0 + 0.5, f32(id.y) * 2.0 + 1.0);
  if (is_held) {
   if (is_snap) {
    res = textureLoad(a_uv, clamp(vec2<i32>(i32(px), i32(id.y)) + idelta, vec2<i32>(0), csize - 1), 0).xy;
   } else {
    let lx_s = lid.x * 2u + sub;
    var acc = vec2<f32>(0.0);
    for (var j = 0u; j < 8u; j++) { acc += sch_wy[j] * sch_horiz[(lid.y + j) * wg_cw + lx_s]; }
    let b = (lid.y + 3u) * tile_w + (lx_s + 3u);
    let n0 = sch_tile[b]; let n1 = sch_tile[b + 1u];
    let n2 = sch_tile[b + tile_w]; let n3 = sch_tile[b + tile_w + 1u];
    res = clamp(acc, min(min(n0, n1), min(n2, n3)), max(max(n0, n1), max(n2, n3)));
   }
  } else if (all_zero) {
   res = textureLoad(a_uv, vec2<i32>(i32(px), i32(id.y)), 0).xy;
  } else if (all_one) {
   let q = p + delta;
   if (any(q <= vec2<f32>(0.0)) || any(q > src_f)) {
    res = synth_point(1u, p);
   } else if (is_snap) {
    res = textureLoad(a_uv, clamp(vec2<i32>(i32(px), i32(id.y)) + idelta, vec2<i32>(0), csize - 1), 0).xy;
   } else {
    let lx_s = lid.x * 2u + sub;
    var acc = vec2<f32>(0.0);
    for (var j = 0u; j < 8u; j++) { acc += sch_wy[j] * sch_horiz[(lid.y + j) * wg_cw + lx_s]; }
    let b = (lid.y + 3u) * tile_w + (lx_s + 3u);
    let n0 = sch_tile[b]; let n1 = sch_tile[b + 1u];
    let n2 = sch_tile[b + tile_w]; let n3 = sch_tile[b + tile_w + 1u];
    res = clamp(acc, min(min(n0, n1), min(n2, n3)), max(max(n0, n1), max(n2, n3)));
   }
  } else {
   res = synth_point(1u, p);
  }
  let pu = pack_out_sample(res.x);
  let pv = pack_out_sample(res.y);
  if (pc.bytes == 1u) {
   word0 |= (pu | (pv << 8u)) << (sub * 16u);
  } else if (sub == 0u) {
   word0 = pu | (pv << 16u);
  } else {
   word1 = pu | (pv << 16u);
  }
 }
 if (pc.bytes == 1u) {
  if (id.x < c_words) { atomicStore(&out[uv_word_off + id.y * c_words + id.x], word0); }
 } else {
  let w_base = uv_word_off + id.y * c_words + id.x * 2u;
  if (id.x * 2u < c_words) { atomicStore(&out[w_base], word0); }
  if (id.x * 2u + 1u < c_words) { atomicStore(&out[w_base + 1u], word1); }
 }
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
@group(0) @binding(17) var<storage, read_write> sa: array<u32>;
@group(0) @binding(18) var<storage, read_write> sb: array<u32>;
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
// Once per workgroup of 64: the weights of `sample`, computed via trig recurrence for the four offsets.
fn tap_weights(li: u32, plane: u32) {
 if (li < 8u) {
  let k = li / 2u;
  let axis = li % 2u;
  let s = nb_shift(k, plane);
  let u = select(s.x, s.y, axis == 1u);
  let w = lanczos_weights(u - floor(u));
  let base = k * 16u + axis * 8u;
  for (var i = 0u; i < 4u; i++) {
   lw[base + i] = w[0][i];
   lw[base + 4u + i] = w[1][i];
  }
 }
 workgroupBarrier();
}
fn two_banks() -> bool {
 return pc.count > 2u && (pc.nb[2].z > 0.0 || pc.nb[3].z > 0.0);
}
fn pack_half4(v: vec4<f32>) -> vec2<u32> {
 return vec2<u32>(pack2x16float(v.xy), pack2x16float(v.zw));
}
fn unpack_half4_sa(idx: u32, n: u32) -> vec4<f32> {
 let a = unpack2x16float(sa[idx]);
 let b = unpack2x16float(sa[n + idx]);
 return vec4<f32>(a, b);
}
fn unpack_half4_sb(idx: u32, n: u32) -> vec4<f32> {
 let a = unpack2x16float(sb[idx]);
 let b = unpack2x16float(sb[n + idx]);
 return vec4<f32>(a, b);
}
fn unpack_half4_u32(lo: u32, hi: u32) -> vec4<f32> {
 return vec4<f32>(unpack2x16float(lo), unpack2x16float(hi));
}
// What `sample` returns for neighbour k at pixel p of the plane (non-shared fallback).
fn aligned(k: u32, plane: u32, p: vec2<i32>, size: vec2<i32>) -> vec2<f32> {
 let s = nb_shift(k, plane);
 let fl = floor(s);
 let frac = s - fl;
 let base = p + vec2<i32>(fl);
 let lo = vec2<i32>(0);
 if (all(abs(frac) < vec2<f32>(1e-4))) { return nb_fetch(k, plane, clamp(base, lo, size - 1)); }
 var acc = vec2<f32>(0.0);
 var n0 = vec2<f32>(0.0); var n1 = vec2<f32>(0.0);
 var n2 = vec2<f32>(0.0); var n3 = vec2<f32>(0.0);
 for (var j = 0; j < 8; j++) {
  var row = vec2<f32>(0.0);
  for (var i = 0; i < 8; i++) {
   let v = nb_fetch(k, plane, clamp(base + vec2<i32>(i - 3, j - 3), lo, size - 1));
   if (j == 3 && i == 3) { n0 = v; }
   if (j == 3 && i == 4) { n1 = v; }
   if (j == 4 && i == 3) { n2 = v; }
   if (j == 4 && i == 4) { n3 = v; }
   row += lw[k * 16u + u32(i)] * v;
  }
  acc += lw[k * 16u + 8u + u32(j)] * row;
 }
 return clamp(acc, min(min(n0, n1), min(n2, n3)), max(max(n0, n1), max(n2, n3)));
}

var<workgroup> ba_tile: array<f32, 529>;
var<workgroup> ba_horiz: array<f32, 368>;
@compute @workgroup_size(16, 16)
fn blend_align(
 @builtin(global_invocation_id) id: vec3<u32>,
 @builtin(local_invocation_id) lid: vec3<u32>,
 @builtin(workgroup_id) wg: vec3<u32>,
 @builtin(local_invocation_index) li: u32,
) {
 tap_weights(li, 0u);
 let p = vec2<i32>(id.xy);
 let size = vec2<i32>(i32(pc.w), i32(pc.h));
 let lo = vec2<i32>(0);
 let in_bounds = id.x < pc.w && id.y < pc.h;
 let c = select(0.0, textureLoad(a_y, clamp(p, lo, size - 1), 0).x, in_bounds);
 var diffs = vec4<f32>(0.0);
 for (var k = 0u; k < pc.count; k++) {
  if (pc.nb[k].z <= 0.0) { continue; }
  let s = nb_shift(k, 0u);
  let fl = floor(s);
  let frac = s - fl;
  let is_snap = all(abs(frac) < vec2<f32>(1e-4));
  if (is_snap) {
   if (in_bounds) {
    diffs[k] = nb_fetch(k, 0u, clamp(p + vec2<i32>(fl), lo, size - 1)).x - c;
   }
  } else {
   let base0 = vec2<i32>(wg.xy * 16u) + vec2<i32>(fl);
   for (var i = li; i < 529u; i += 256u) {
    let tap = clamp(base0 + vec2<i32>(i32(i % 23u) - 3, i32(i / 23u) - 3), lo, size - 1);
    ba_tile[i] = nb_fetch(k, 0u, tap).x;
   }
   workgroupBarrier();
   let w_base = k * 16u;
   let wx0_w = lw[w_base]; let wx1_w = lw[w_base + 1u]; let wx2_w = lw[w_base + 2u]; let wx3_w = lw[w_base + 3u];
   let wx4_w = lw[w_base + 4u]; let wx5_w = lw[w_base + 5u]; let wx6_w = lw[w_base + 6u]; let wx7_w = lw[w_base + 7u];
   for (var i = li; i < 368u; i += 256u) {
    let hx = i % 16u;
    let hy = i / 16u;
    let rb = hy * 23u + hx;
    ba_horiz[i] = wx0_w * ba_tile[rb] + wx1_w * ba_tile[rb + 1u]
     + wx2_w * ba_tile[rb + 2u] + wx3_w * ba_tile[rb + 3u]
     + wx4_w * ba_tile[rb + 4u] + wx5_w * ba_tile[rb + 5u]
     + wx6_w * ba_tile[rb + 6u] + wx7_w * ba_tile[rb + 7u];
   }
   workgroupBarrier();
   if (in_bounds) {
    let h0 = lid.y * 16u + lid.x;
    let acc = lw[w_base + 8u] * ba_horiz[h0] + lw[w_base + 9u] * ba_horiz[h0 + 16u]
     + lw[w_base + 10u] * ba_horiz[h0 + 32u] + lw[w_base + 11u] * ba_horiz[h0 + 48u]
     + lw[w_base + 12u] * ba_horiz[h0 + 64u] + lw[w_base + 13u] * ba_horiz[h0 + 80u]
     + lw[w_base + 14u] * ba_horiz[h0 + 96u] + lw[w_base + 15u] * ba_horiz[h0 + 112u];
    let b = (lid.y + 3u) * 23u + (lid.x + 3u);
    let n0 = ba_tile[b];
    let n1 = ba_tile[b + 1u];
    let n2 = ba_tile[b + 23u];
    let n3 = ba_tile[b + 24u];
    diffs[k] = clamp(acc, min(min(n0, n1), min(n2, n3)), max(max(n0, n1), max(n2, n3))) - c;
   }
   workgroupBarrier();
  }
 }
 if (in_bounds) {
  let n = pc.w * pc.h;
  let idx = id.y * pc.w + id.x;
  let packed = pack_half4(diffs);
  sa[idx] = packed.x;
  if (two_banks()) { sa[n + idx] = packed.y; }
 }
}

var<workgroup> bm_tile: array<vec4<f32>, 468>;
var<workgroup> bm_mean: array<vec4<f32>, 384>;
@compute @workgroup_size(16, 16)
fn blend_mean_max(
 @builtin(global_invocation_id) id: vec3<u32>,
 @builtin(local_invocation_id) lid: vec3<u32>,
 @builtin(workgroup_id) wg: vec3<u32>,
 @builtin(local_invocation_index) li: u32,
) {
 let n = pc.w * pc.h;
 let iw = i32(pc.w);
 let ih = i32(pc.h);
 let gx0 = i32(wg.x * 16u) - 5;
 let gy0 = i32(wg.y * 16u) - 1;
 let two = two_banks();
 for (var i = li; i < 468u; i += 256u) {
  let tx = i32(i % 26u);
  let ty = i32(i / 26u);
  let sx = u32(clamp(gx0 + tx, 0, iw - 1));
  let sy = u32(clamp(gy0 + ty, 0, ih - 1));
  let gidx = sy * pc.w + sx;
  let a = unpack2x16float(sa[gidx]);
  let b = select(vec2<f32>(0.0), unpack2x16float(sa[n + gidx]), two);
  bm_tile[i] = vec4<f32>(a, b);
 }
 workgroupBarrier();
 for (var idx = li; idx < 384u; idx += 256u) {
  let mx = i32(idx % 24u);
  let my = i32(idx / 24u);
  let gx_c = clamp(i32(wg.x * 16u) + mx - 4, 0, iw - 1);
  let gy_c = clamp(i32(wg.y * 16u) + my, 0, ih - 1);
  var sum = vec4<f32>(0.0);
  for (var jj = -1; jj <= 1; jj++) {
   let ty = u32(clamp(gy_c + jj, 0, ih - 1) - gy0);
   for (var ii = -1; ii <= 1; ii++) {
    let tx = u32(clamp(gx_c + ii, 0, iw - 1) - gx0);
    sum += bm_tile[ty * 26u + tx];
   }
  }
  bm_mean[idx] = abs(sum / 9.0);
 }
 workgroupBarrier();
 if (id.x < pc.w && id.y < pc.h) {
  var top = vec4<f32>(0.0);
  let row_base = lid.y * 24u;
  for (var dx = -4; dx <= 4; dx++) {
   let mx = u32(clamp(i32(id.x) + dx, 0, iw - 1) - (i32(wg.x * 16u) - 4));
   top = max(top, bm_mean[row_base + mx]);
  }
  let gidx = id.y * pc.w + id.x;
  let packed = pack_half4(top);
  sb[gidx] = packed.x;
  if (two) { sb[n + gidx] = packed.y; }
 }
}
// How much neighbour k counts at luma pixel p, 0 to 1: the largest guard value within 4 px.
fn trust(k: u32, p: vec2<i32>) -> f32 {
 let n = pc.w * pc.h;
 var top = 0.0;
 let bank = k / 2u;
 let comp = k % 2u;
 for (var j = -4; j <= 4; j++) {
  let y = u32(clamp(p.y + j, 0, i32(pc.h) - 1));
  let v = unpack2x16float(sb[bank * n + y * pc.w + u32(p.x)]);
  top = max(top, select(v.x, v.y, comp == 1u));
 }
 return 1.0 - smoothstep(GUARD_LOW, GUARD_HIGH, top);
}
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
 let d4 = unpack_half4_sa(u32(p.y) * pc.w + u32(p.x), pc.w * pc.h);
 for (var k = 0u; k < pc.count; k++) {
  let base = pc.nb[k].z;
  if (base <= 0.0) { continue; }
  var w = base * trust(k, at);
  var e: vec2<f32>;
  if (plane == 0u) { e = vec2<f32>(d4[k]); }
  else {
   e = aligned(k, 1u, p, size) - c;
   w *= 1.0 - smoothstep(CHROMA_LOW, CHROMA_HIGH, max(abs(e.x), abs(e.y)));
  }
  sum += w * e;
  total += w;
 }
 return c + sum / total;
}
fn pack_out_sample(v: f32) -> u32 {
 if (pc.bytes == 1u) { return u32(clamp(round(v * 255.0), 0.0, 255.0)); }
 return u32(clamp(round(v * 65535.0 / 64.0), 0.0, 1023.0)) << 6u;
}
var<workgroup> bml_tile: array<vec2<u32>, 1092>;
var<workgroup> bml_mean: array<vec4<f32>, 960>;
// Fused 3x3 mean + 9x9 max + luma blend (`32x16` pixels per 8x16 WG, 4 px/thread) with 1/4-res `sb`.
@compute @workgroup_size(8, 16)
fn blend_mean_max_luma(
 @builtin(global_invocation_id) id: vec3<u32>,
 @builtin(local_invocation_id) lid: vec3<u32>,
 @builtin(workgroup_id) wg: vec3<u32>,
 @builtin(local_invocation_index) li: u32,
) {
 let n = pc.w * pc.h;
 let cw = (pc.w + 1u) / 2u;
 let ch = (pc.h + 1u) / 2u;
 let n_sb = cw * ch;
 let iw = i32(pc.w);
 let ih = i32(pc.h);
 let wx0 = i32(wg.x * 32u);
 let wy0 = i32(wg.y * 16u);
 let gx0 = wx0 - 5;
 let gy0 = wy0 - 5;
 let two = two_banks();
 for (var i = li; i < 1092u; i += 128u) {
  let tx = i32(i % 42u);
  let ty = i32(i / 42u);
  let sx = u32(clamp(gx0 + tx, 0, iw - 1));
  let sy = u32(clamp(gy0 + ty, 0, ih - 1));
  let gidx = sy * pc.w + sx;
  let w0 = sa[gidx];
  let w1 = select(0u, sa[n + gidx], two);
  bml_tile[i] = vec2<u32>(w0, w1);
 }
 workgroupBarrier();
 var d_self: array<vec2<u32>, 4>;
 for (var sub = 0u; sub < 4u; sub++) {
  d_self[sub] = bml_tile[(lid.y + 5u) * 42u + (lid.x * 4u + sub + 5u)];
 }
 for (var idx = li; idx < 960u; idx += 128u) {
  let mx = i32(idx % 40u);
  let my = i32(idx / 40u);
  let gx_c = clamp(wx0 + mx - 4, 0, iw - 1);
  let gy_c = clamp(wy0 + my - 4, 0, ih - 1);
  var sum = vec4<f32>(0.0);
  for (var jj = -1; jj <= 1; jj++) {
   let ty = u32(clamp(gy_c + jj, 0, ih - 1) - gy0);
   for (var ii = -1; ii <= 1; ii++) {
    let tx = u32(clamp(gx_c + ii, 0, iw - 1) - gx0);
    let pk = bml_tile[ty * 42u + tx];
    sum += vec4<f32>(unpack2x16float(pk.x), unpack2x16float(pk.y));
   }
  }
  bml_mean[idx] = abs(sum / 9.0);
 }
 workgroupBarrier();
 for (var idx = li; idx < 768u; idx += 128u) {
  let hx = i32(idx % 32u);
  let hy = i32(idx / 32u);
  var top_h = vec4<f32>(0.0);
  let row_base = u32(hy) * 40u;
  let px_h = wx0 + hx;
  for (var dx = -4; dx <= 4; dx++) {
   let mx = u32(clamp(px_h + dx, 0, iw - 1) - (wx0 - 4));
   top_h = max(top_h, bml_mean[row_base + mx]);
  }
  bml_tile[idx] = pack_half4(top_h);
 }
 workgroupBarrier();
 let px_base = id.x * 4u;
 if (px_base >= pc.w || id.y >= pc.h) { return; }
 let w_words = (pc.w * pc.bytes) / 4u;
 var word0 = 0u;
 var word1 = 0u;
 let row_sb_even = (id.y & 1u) == 0u;
 for (var sub = 0u; sub < 4u; sub++) {
  let px = px_base + sub;
  if (px >= pc.w) { break; }
  let lx_s = lid.x * 4u + sub;
  var top0 = vec2<f32>(0.0);
  var top1 = vec2<f32>(0.0);
  for (var j = 0u; j < 9u; j++) {
   let pk = bml_tile[(lid.y + j) * 32u + lx_s];
   top0 = max(top0, unpack2x16float(pk.x));
   if (two) { top1 = max(top1, unpack2x16float(pk.y)); }
  }
  let top = vec4<f32>(top0, top1);
  if (row_sb_even && (sub & 1u) == 0u) {
   let pk_sb = pack_half4(top);
   let sbi = (id.y >> 1u) * cw + (px >> 1u);
   sb[sbi] = pk_sb.x;
   if (two) { sb[n_sb + sbi] = pk_sb.y; }
  }
  let c = textureLoad(a_y, vec2<i32>(i32(px), i32(id.y)), 0).x;
  let d4 = vec4<f32>(unpack2x16float(d_self[sub].x), unpack2x16float(d_self[sub].y));
  var sum = 0.0;
  var total = CENTRE;
  for (var k = 0u; k < pc.count; k++) {
   let base = pc.nb[k].z;
   if (base <= 0.0) { continue; }
   let w = base * (1.0 - smoothstep(GUARD_LOW, GUARD_HIGH, top[k]));
   sum += w * d4[k];
   total += w;
  }
  let pv = pack_out_sample(c + sum / total);
  if (pc.bytes == 1u) {
   word0 |= pv << (sub * 8u);
  } else if (sub < 2u) {
   word0 |= pv << (sub * 16u);
  } else {
   word1 |= pv << ((sub - 2u) * 16u);
  }
 }
 if (pc.bytes == 1u) {
  if (id.x < w_words) { atomicStore(&out[id.y * w_words + id.x], word0); }
 } else {
  let w_base = id.y * w_words + id.x * 2u;
  if (id.x * 2u < w_words) { atomicStore(&out[w_base], word0); }
  if (id.x * 2u + 1u < w_words) { atomicStore(&out[w_base + 1u], word1); }
 }
}

var<workgroup> bl_sb: array<u32, 1024>;
@compute @workgroup_size(8, 8)
fn blend_luma(
 @builtin(global_invocation_id) id: vec3<u32>,
 @builtin(local_invocation_id) lid: vec3<u32>,
 @builtin(workgroup_id) wg: vec3<u32>,
 @builtin(local_invocation_index) li: u32,
) {
 let per_word = 4u / pc.bytes;
 let w_words = (pc.w * pc.bytes) / 4u;
 let wg_pw = 8u * per_word;
 let x0 = wg.x * wg_pw;
 let n = pc.w * pc.h;
 let two = two_banks();
 let total_sb = wg_pw * 16u;
 for (var i = li; i < total_sb; i += 64u) {
  let sx = min(x0 + (i % wg_pw), pc.w - 1u);
  let sy = u32(clamp(i32(wg.y * 8u) + i32(i / wg_pw) - 4, 0, i32(pc.h) - 1));
  let gidx = sy * pc.w + sx;
  bl_sb[2u * i] = sb[gidx];
  if (two) { bl_sb[2u * i + 1u] = sb[n + gidx]; }
 }
 workgroupBarrier();
 if (id.x >= w_words || id.y >= pc.h) { return; }
 var word = 0u;
 let shift_step = pc.bytes * 8u;
 for (var sub = 0u; sub < per_word; sub++) {
  let px = id.x * per_word + sub;
  let lx_s = lid.x * per_word + sub;
  var top0 = vec2<f32>(0.0);
  var top1 = vec2<f32>(0.0);
  for (var j = 0u; j < 9u; j++) {
   let si = (lid.y + j) * wg_pw + lx_s;
   top0 = max(top0, unpack2x16float(bl_sb[2u * si]));
   if (two) { top1 = max(top1, unpack2x16float(bl_sb[2u * si + 1u])); }
  }
  let top = vec4<f32>(top0, top1);
  let c = textureLoad(a_y, vec2<i32>(i32(px), i32(id.y)), 0).x;
  let p_idx = id.y * pc.w + px;
  let da = unpack2x16float(sa[p_idx]);
  let db = select(vec2<f32>(0.0), unpack2x16float(sa[n + p_idx]), two);
  let d4 = vec4<f32>(da, db);
  var sum = 0.0;
  var total = CENTRE;
  for (var k = 0u; k < pc.count; k++) {
   let base = pc.nb[k].z;
   if (base <= 0.0) { continue; }
   let w = base * (1.0 - smoothstep(GUARD_LOW, GUARD_HIGH, top[k]));
   sum += w * d4[k];
   total += w;
  }
  word |= pack_out_sample(c + sum / total) << (sub * shift_step);
 }
 atomicStore(&out[id.y * w_words + id.x], word);
}
var<workgroup> bc_tile: array<vec2<f32>, 552>;
var<workgroup> bc_horiz: array<vec2<f32>, 368>;
@compute @workgroup_size(8, 16)
fn blend_chroma(
 @builtin(global_invocation_id) id: vec3<u32>,
 @builtin(local_invocation_id) lid: vec3<u32>,
 @builtin(workgroup_id) wg: vec3<u32>,
 @builtin(local_invocation_index) li: u32,
) {
 tap_weights(li, 1u);
 let cw = (pc.w + 1u) / 2u;
 let ch = (pc.h + 1u) / 2u;
 let c_words = (cw * 2u * pc.bytes) / 4u;
 let wg_cw = 16u;
 let cx0 = wg.x * wg_cw;
 let n_sb = cw * ch;
 let two = two_banks();
 let csize = vec2<i32>(i32(cw), i32(ch));
 let lo = vec2<i32>(0);
 let px_base = id.x * 2u;
 let in_bounds = px_base < cw && id.y < ch;
 var aln0 = array<vec2<f32>, 4>(vec2<f32>(0.0), vec2<f32>(0.0), vec2<f32>(0.0), vec2<f32>(0.0));
 var aln1 = array<vec2<f32>, 4>(vec2<f32>(0.0), vec2<f32>(0.0), vec2<f32>(0.0), vec2<f32>(0.0));
 for (var k = 0u; k < pc.count; k++) {
  if (pc.nb[k].z <= 0.0) { continue; }
  let s = nb_shift(k, 1u);
  let fl = floor(s);
  let frac = s - fl;
  let is_snap = all(abs(frac) < vec2<f32>(1e-4));
  if (is_snap) {
   if (in_bounds) {
    for (var sub = 0u; sub < 2u; sub++) {
     let px = px_base + sub;
     if (px < cw) {
      let v = nb_fetch(k, 1u, clamp(vec2<i32>(i32(px), i32(id.y)) + vec2<i32>(fl), lo, csize - 1));
      if (sub == 0u) { aln0[k] = v; } else { aln1[k] = v; }
     }
    }
   }
  } else {
   let tile_w = 23u;
   let tile_total = 529u;
   let base0 = vec2<i32>(i32(cx0), i32(wg.y * 16u)) + vec2<i32>(fl);
   for (var i = li; i < tile_total; i += 128u) {
    let tap = clamp(base0 + vec2<i32>(i32(i % tile_w) - 3, i32(i / tile_w) - 3), lo, csize - 1);
    bc_tile[i] = nb_fetch(k, 1u, tap);
   }
   workgroupBarrier();
   let k_lw = k * 16u;
   let w0 = lw[k_lw]; let w1 = lw[k_lw + 1u]; let w2 = lw[k_lw + 2u]; let w3 = lw[k_lw + 3u];
   let w4 = lw[k_lw + 4u]; let w5 = lw[k_lw + 5u]; let w6 = lw[k_lw + 6u]; let w7 = lw[k_lw + 7u];
   let horiz_total = wg_cw * 23u;
   for (var i = li; i < horiz_total; i += 128u) {
    let hx = i % wg_cw;
    let hy = i / wg_cw;
    let rb = hy * tile_w + hx;
    bc_horiz[i] = w0 * bc_tile[rb] + w1 * bc_tile[rb + 1u] + w2 * bc_tile[rb + 2u] + w3 * bc_tile[rb + 3u]
     + w4 * bc_tile[rb + 4u] + w5 * bc_tile[rb + 5u] + w6 * bc_tile[rb + 6u] + w7 * bc_tile[rb + 7u];
   }
   workgroupBarrier();
   if (in_bounds) {
    let v0 = lw[k_lw + 8u]; let v1 = lw[k_lw + 9u]; let v2 = lw[k_lw + 10u]; let v3 = lw[k_lw + 11u];
    let v4 = lw[k_lw + 12u]; let v5 = lw[k_lw + 13u]; let v6 = lw[k_lw + 14u]; let v7 = lw[k_lw + 15u];
    for (var sub = 0u; sub < 2u; sub++) {
     let px = px_base + sub;
     if (px >= cw) { break; }
     let lx_s = lid.x * 2u + sub;
     let hb = lid.y * wg_cw + lx_s;
     let acc = v0 * bc_horiz[hb] + v1 * bc_horiz[hb + wg_cw] + v2 * bc_horiz[hb + 2u * wg_cw] + v3 * bc_horiz[hb + 3u * wg_cw]
      + v4 * bc_horiz[hb + 4u * wg_cw] + v5 * bc_horiz[hb + 5u * wg_cw] + v6 * bc_horiz[hb + 6u * wg_cw] + v7 * bc_horiz[hb + 7u * wg_cw];
     let b = (lid.y + 3u) * tile_w + (lx_s + 3u);
     let n0 = bc_tile[b];
     let n1 = bc_tile[b + 1u];
     let n2 = bc_tile[b + tile_w];
     let n3 = bc_tile[b + tile_w + 1u];
     let v = clamp(acc, min(min(n0, n1), min(n2, n3)), max(max(n0, n1), max(n2, n3)));
     if (sub == 0u) { aln0[k] = v; } else { aln1[k] = v; }
    }
   }
   workgroupBarrier();
  }
 }
 if (!in_bounds) { return; }
 var word0 = 0u;
 var word1 = 0u;
 let uv_word_off = pc.uv_offset / 4u;
 for (var sub = 0u; sub < 2u; sub++) {
  let px = px_base + sub;
  if (px >= cw) { break; }
  let sbi = id.y * cw + px;
  let top0 = unpack2x16float(sb[sbi]);
  let top1 = select(vec2<f32>(0.0), unpack2x16float(sb[n_sb + sbi]), two);
  let top = vec4<f32>(top0, top1);
  let c = textureLoad(a_uv, vec2<i32>(i32(px), i32(id.y)), 0).xy;
  var sum = vec2<f32>(0.0);
  var total = CENTRE;
  for (var k = 0u; k < pc.count; k++) {
   let base = pc.nb[k].z;
   if (base <= 0.0) { continue; }
   let aln = select(aln1[k], aln0[k], sub == 0u);
   let e = aln - c;
   var w = base * (1.0 - smoothstep(GUARD_LOW, GUARD_HIGH, top[k]));
   w *= 1.0 - smoothstep(CHROMA_LOW, CHROMA_HIGH, max(abs(e.x), abs(e.y)));
   sum += w * e;
   total += w;
  }
  let res = c + sum / total;
  let u_b = pack_out_sample(res.x);
  let v_b = pack_out_sample(res.y);
  if (pc.bytes == 1u) {
   word0 |= (u_b | (v_b << 8u)) << (sub * 16u);
  } else if (sub == 0u) {
   word0 = u_b | (v_b << 16u);
  } else {
   word1 = u_b | (v_b << 16u);
  }
 }
 if (pc.bytes == 1u) {
  if (id.x < c_words) { atomicStore(&out[uv_word_off + id.y * c_words + id.x], word0); }
 } else {
  let w_base = uv_word_off + id.y * c_words + id.x * 2u;
  if (id.x * 2u < c_words) { atomicStore(&out[w_base], word0); }
  if (id.x * 2u + 1u < c_words) { atomicStore(&out[w_base + 1u], word1); }
 }
}
// The packed picture (fallback for widths not aligned to 4 bytes), one word per invocation.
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
  word |= pack_out_sample(v) << (i * 8u);
 }
 atomicStore(&out[id.x + id.y * 16384u], word);
}

fn source_delta(frame: u32, p: vec2<f32>) -> vec3<f32> {
 let shift = vec2<f32>(pc.shift_x, pc.shift_y);
 let d = to_frame(frame, p);
 let q = p + d;
 let c = check(frame, q);
 if (c.y > 0.0 && any(shift != vec2<f32>(0.0))) {
  if (!moves_alone(frame, (q - shift) / f32(pc.scale))) { return vec3<f32>(d - shift, c.x); }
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
 let wx = lanczos_weights(frac.x);
 let wy = lanczos_weights(frac.y);
 let b = vec2<i32>(base);
 var acc = vec3<f32>(0.0);
 var n0 = vec3<f32>(0.0); var n1 = vec3<f32>(0.0);
 var n2 = vec3<f32>(0.0); var n3 = vec3<f32>(0.0);
 for (var j = 0; j < 8; j++) {
  let y = b.y + j - 3;
  let f0 = fetch_rgb(frame, vec2<i32>(b.x - 3, y), origin, size);
  let f1 = fetch_rgb(frame, vec2<i32>(b.x - 2, y), origin, size);
  let f2 = fetch_rgb(frame, vec2<i32>(b.x - 1, y), origin, size);
  let f3 = fetch_rgb(frame, vec2<i32>(b.x, y), origin, size);
  let f4 = fetch_rgb(frame, vec2<i32>(b.x + 1, y), origin, size);
  let f5 = fetch_rgb(frame, vec2<i32>(b.x + 2, y), origin, size);
  let f6 = fetch_rgb(frame, vec2<i32>(b.x + 3, y), origin, size);
  let f7 = fetch_rgb(frame, vec2<i32>(b.x + 4, y), origin, size);
  if (j == 3) { n0 = f3; n1 = f4; }
  if (j == 4) { n2 = f3; n3 = f4; }
  let row = wx[0][0] * f0 + wx[0][1] * f1 + wx[0][2] * f2 + wx[0][3] * f3
          + wx[1][0] * f4 + wx[1][1] * f5 + wx[1][2] * f6 + wx[1][3] * f7;
  let wj = select(wy[0][j], wy[1][j - 4], j >= 4);
  acc += wj * row;
 }
 return clamp(acc, min(min(n0, n1), min(n2, n3)), max(max(n0, n1), max(n2, n3)));
}

fn sample_rgb_ar(frame: u32, q: vec2<f32>, origin: vec2<i32>, size: vec2<i32>) -> vec3<f32> {
 let u = q - 0.5;
 let r = round(u);
 if (all(abs(u - r) < vec2<f32>(1e-4))) {
  return fetch_rgb(frame, vec2<i32>(r), origin, size);
 }
 let base = floor(u);
 let frac = u - base;
 let wx = lanczos_weights(frac.x);
 let wy = lanczos_weights(frac.y);
 let b = vec2<i32>(base);
 var acc = vec3<f32>(0.0);
 var n0 = vec3<f32>(0.0); var n1 = vec3<f32>(0.0);
 var n2 = vec3<f32>(0.0); var n3 = vec3<f32>(0.0);
 for (var j = 0; j < 8; j++) {
  let y = b.y + j - 3;
  let f0 = fetch_rgb(frame, vec2<i32>(b.x - 3, y), origin, size);
  let f1 = fetch_rgb(frame, vec2<i32>(b.x - 2, y), origin, size);
  let f2 = fetch_rgb(frame, vec2<i32>(b.x - 1, y), origin, size);
  let f3 = fetch_rgb(frame, vec2<i32>(b.x, y), origin, size);
  let f4 = fetch_rgb(frame, vec2<i32>(b.x + 1, y), origin, size);
  let f5 = fetch_rgb(frame, vec2<i32>(b.x + 2, y), origin, size);
  let f6 = fetch_rgb(frame, vec2<i32>(b.x + 3, y), origin, size);
  let f7 = fetch_rgb(frame, vec2<i32>(b.x + 4, y), origin, size);
  if (j == 3) { n0 = f3; n1 = f4; }
  if (j == 4) { n2 = f3; n3 = f4; }
  let row = wx[0][0] * f0 + wx[0][1] * f1 + wx[0][2] * f2 + wx[0][3] * f3
          + wx[1][0] * f4 + wx[1][1] * f5 + wx[1][2] * f6 + wx[1][3] * f7;
  let wj = select(wy[0][j], wy[1][j - 4], j >= 4);
  acc += wj * row;
 }
 return clamp_rgb_ar(acc, n0, n1, n2, n3);
}

fn clamp_rgb_ar(acc: vec3<f32>, n0: vec3<f32>, n1: vec3<f32>, n2: vec3<f32>, n3: vec3<f32>) -> vec3<f32> {
 let lo = min(min(n0, n1), min(n2, n3));
 let hi = max(max(n0, n1), max(n2, n3));
 let ref_scale = max(max(hi.r, max(hi.g, hi.b)), 1.0);
 let diff = hi - lo;
 let span_n = max(diff.r, max(diff.g, diff.b)) / ref_scale;
 let pad = 0.03 * ref_scale * (1.0 - clamp((span_n - 0.08) / 0.12, 0.0, 1.0));
 return clamp(acc, max(lo - pad, vec3<f32>(0.0)), hi + pad);
}

var<workgroup> sc_wx: array<f32, 8>;
var<workgroup> sc_wy: array<f32, 8>;
// Padded 19x19 planar tile (361 = 19*19) serves 15x15 separable and dynamic <=4px bbox completes.
var<workgroup> sc_r: array<f32, 361>;
var<workgroup> sc_g: array<f32, 361>;
var<workgroup> sc_b: array<f32, 361>;
var<workgroup> sc_hr: array<f32, 120>;
var<workgroup> sc_hg: array<f32, 120>;
var<workgroup> sc_hb: array<f32, 120>;
var<workgroup> sc_red_i: array<vec4<i32>, 8>;
var<workgroup> sc_red_f: array<vec4<f32>, 8>;
var<workgroup> sc_red_u: array<u32, 9>;

var<workgroup> sc_cam_wx: array<f32, 8>;
var<workgroup> sc_cam_wy: array<f32, 8>;
// Padded 23x25 planar tile (stride 25 coprime with 32 banks) for 16x16 Camera/Leve/Held synth_canvas_cam.
var<workgroup> sc_cam_r: array<f32, 575>;
var<workgroup> sc_cam_g: array<f32, 575>;
var<workgroup> sc_cam_b: array<f32, 575>;
var<workgroup> sc_cam_hr: array<f32, 368>;
var<workgroup> sc_cam_hg: array<f32, 368>;
var<workgroup> sc_cam_hb: array<f32, 368>;
var<workgroup> sc_cam_warp_min: atomic<u32>;
var<workgroup> sc_cam_warp_max: atomic<u32>;

// 39x41 f16-packed input + f16-packed horizontal SMEM tile (22.8 KB) for 32x32 synth_canvas_cam_f16 (`pipelines[27]`).
var<workgroup> sc_cam_f16_tex: array<vec2<u32>, 1599>;
var<workgroup> sc_cam_f16_h: array<vec2<u32>, 1248>;

fn sc_fill_shared(li: u32, frame: u32, base0: vec2<i32>, frac: vec2<f32>, origin: vec2<i32>, out_size: vec2<i32>) {
 if (li == 0u) {
  let wx = lanczos_weights(frac.x);
  for (var i = 0u; i < 4u; i++) { sc_wx[i] = wx[0][i]; sc_wx[4u + i] = wx[1][i]; }
 } else if (li == 1u) {
  let wy = lanczos_weights(frac.y);
  for (var i = 0u; i < 4u; i++) { sc_wy[i] = wy[0][i]; sc_wy[4u + i] = wy[1][i]; }
 }
 for (var i = li; i < 225u; i += 64u) {
  let tx = i % 15u;
  let ty = i / 15u;
  let tap = base0 + vec2<i32>(i32(tx) - 3, i32(ty) - 3);
  let v = fetch_rgb(frame, tap, origin, out_size);
  let idx = ty * 19u + tx;
  sc_r[idx] = v.r;
  sc_g[idx] = v.g;
  sc_b[idx] = v.b;
 }
 workgroupBarrier();
 let w0 = sc_wx[0]; let w1 = sc_wx[1]; let w2 = sc_wx[2]; let w3 = sc_wx[3];
 let w4 = sc_wx[4]; let w5 = sc_wx[5]; let w6 = sc_wx[6]; let w7 = sc_wx[7];
 for (var i = li; i < 120u; i += 64u) {
  let hx = i % 8u;
  let hy = i / 8u;
  let rb = hy * 19u + hx;
  sc_hr[i] = w0 * sc_r[rb] + w1 * sc_r[rb + 1u] + w2 * sc_r[rb + 2u] + w3 * sc_r[rb + 3u]
   + w4 * sc_r[rb + 4u] + w5 * sc_r[rb + 5u] + w6 * sc_r[rb + 6u] + w7 * sc_r[rb + 7u];
  sc_hg[i] = w0 * sc_g[rb] + w1 * sc_g[rb + 1u] + w2 * sc_g[rb + 2u] + w3 * sc_g[rb + 3u]
   + w4 * sc_g[rb + 4u] + w5 * sc_g[rb + 5u] + w6 * sc_g[rb + 6u] + w7 * sc_g[rb + 7u];
  sc_hb[i] = w0 * sc_b[rb] + w1 * sc_b[rb + 1u] + w2 * sc_b[rb + 2u] + w3 * sc_b[rb + 3u]
   + w4 * sc_b[rb + 4u] + w5 * sc_b[rb + 5u] + w6 * sc_b[rb + 6u] + w7 * sc_b[rb + 7u];
 }
 workgroupBarrier();
}

fn sc_fill_tile_bbox(li: u32, frame: u32, tile0: vec2<i32>, tile_dims: vec2<u32>, origin: vec2<i32>, out_size: vec2<i32>) {
 let tw = tile_dims.x;
 let total = tw * tile_dims.y;
 for (var i = li; i < total; i += 64u) {
  let tx = i % tw;
  let ty = i / tw;
  let tap = tile0 + vec2<i32>(i32(tx), i32(ty));
  let v = fetch_rgb(frame, tap, origin, out_size);
  let idx = ty * 19u + tx;
  sc_r[idx] = v.r;
  sc_g[idx] = v.g;
  sc_b[idx] = v.b;
 }
 workgroupBarrier();
}

fn sample_rgb_tile19(tile0: vec2<i32>, q: vec2<f32>) -> vec3<f32> {
 let u = q - 0.5;
 let r = round(u);
 if (all(abs(u - r) < vec2<f32>(1e-4))) {
  let ri = vec2<u32>(vec2<i32>(r) - tile0);
  let idx = ri.y * 19u + ri.x;
  return vec3<f32>(sc_r[idx], sc_g[idx], sc_b[idx]);
 }
 let base = floor(u);
 let frac = u - base;
 let base_in_tile = vec2<u32>(vec2<i32>(base) - tile0);
 let wx = lanczos_weights(frac.x);
 let wy = lanczos_weights(frac.y);
 let w0 = wx[0][0]; let w1 = wx[0][1]; let w2 = wx[0][2]; let w3 = wx[0][3];
 let w4 = wx[1][0]; let w5 = wx[1][1]; let w6 = wx[1][2]; let w7 = wx[1][3];
 var acc = vec3<f32>(0.0);
 var n0 = vec3<f32>(0.0); var n1 = vec3<f32>(0.0);
 var n2 = vec3<f32>(0.0); var n3 = vec3<f32>(0.0);
 for (var j = 0u; j < 8u; j++) {
  let rb = (base_in_tile.y + j - 3u) * 19u + (base_in_tile.x - 3u);
  let rr = w0 * sc_r[rb] + w1 * sc_r[rb + 1u] + w2 * sc_r[rb + 2u] + w3 * sc_r[rb + 3u]
         + w4 * sc_r[rb + 4u] + w5 * sc_r[rb + 5u] + w6 * sc_r[rb + 6u] + w7 * sc_r[rb + 7u];
  let rg = w0 * sc_g[rb] + w1 * sc_g[rb + 1u] + w2 * sc_g[rb + 2u] + w3 * sc_g[rb + 3u]
         + w4 * sc_g[rb + 4u] + w5 * sc_g[rb + 5u] + w6 * sc_g[rb + 6u] + w7 * sc_g[rb + 7u];
  let rb_c = w0 * sc_b[rb] + w1 * sc_b[rb + 1u] + w2 * sc_b[rb + 2u] + w3 * sc_b[rb + 3u]
           + w4 * sc_b[rb + 4u] + w5 * sc_b[rb + 5u] + w6 * sc_b[rb + 6u] + w7 * sc_b[rb + 7u];
  if (j == 3u) {
   n0 = vec3<f32>(sc_r[rb + 3u], sc_g[rb + 3u], sc_b[rb + 3u]);
   n1 = vec3<f32>(sc_r[rb + 4u], sc_g[rb + 4u], sc_b[rb + 4u]);
  } else if (j == 4u) {
   n2 = vec3<f32>(sc_r[rb + 3u], sc_g[rb + 3u], sc_b[rb + 3u]);
   n3 = vec3<f32>(sc_r[rb + 4u], sc_g[rb + 4u], sc_b[rb + 4u]);
  }
  let wj = select(wy[0][j], wy[1][j - 4u], j >= 4u);
  acc += wj * vec3<f32>(rr, rg, rb_c);
 }
 return clamp(acc, min(min(n0, n1), min(n2, n3)), max(max(n0, n1), max(n2, n3)));
}

fn sample_rgb_shared(lid: vec2<u32>, frame: u32, local_px: vec2<i32>, delta: vec2<f32>, is_snap: bool, origin: vec2<i32>, out_size: vec2<i32>) -> vec3<f32> {
 if (is_snap) {
  return fetch_rgb(frame, local_px + vec2<i32>(round(delta)), origin, out_size);
 }
 let h0 = lid.y * 8u + lid.x;
 let r = sc_wy[0] * sc_hr[h0] + sc_wy[1] * sc_hr[h0 + 8u] + sc_wy[2] * sc_hr[h0 + 16u] + sc_wy[3] * sc_hr[h0 + 24u]
  + sc_wy[4] * sc_hr[h0 + 32u] + sc_wy[5] * sc_hr[h0 + 40u] + sc_wy[6] * sc_hr[h0 + 48u] + sc_wy[7] * sc_hr[h0 + 56u];
 let g = sc_wy[0] * sc_hg[h0] + sc_wy[1] * sc_hg[h0 + 8u] + sc_wy[2] * sc_hg[h0 + 16u] + sc_wy[3] * sc_hg[h0 + 24u]
  + sc_wy[4] * sc_hg[h0 + 32u] + sc_wy[5] * sc_hg[h0 + 40u] + sc_wy[6] * sc_hg[h0 + 48u] + sc_wy[7] * sc_hg[h0 + 56u];
 let b = sc_wy[0] * sc_hb[h0] + sc_wy[1] * sc_hb[h0 + 8u] + sc_wy[2] * sc_hb[h0 + 16u] + sc_wy[3] * sc_hb[h0 + 24u]
  + sc_wy[4] * sc_hb[h0 + 32u] + sc_wy[5] * sc_hb[h0 + 40u] + sc_wy[6] * sc_hb[h0 + 48u] + sc_wy[7] * sc_hb[h0 + 56u];
 let acc = vec3<f32>(r, g, b);
 let base = (lid.y + 3u) * 19u + (lid.x + 3u);
 let n0 = vec3<f32>(sc_r[base], sc_g[base], sc_b[base]);
 let n1 = vec3<f32>(sc_r[base + 1u], sc_g[base + 1u], sc_b[base + 1u]);
 let n2 = vec3<f32>(sc_r[base + 19u], sc_g[base + 19u], sc_b[base + 19u]);
 let n3 = vec3<f32>(sc_r[base + 20u], sc_g[base + 20u], sc_b[base + 20u]);
 return clamp(acc, min(min(n0, n1), min(n2, n3)), max(max(n0, n1), max(n2, n3)));
}

// Screen-space synthesis from already-restored target-linear images R_a (a_y) and R_b (b_y),
// writing target-linear RGB across the full canvas into target_rgb.
// pc.nb[1]: canvas_w, canvas_h, origin_x, origin_y (u32/i32 bits); pc.nb[2]: out_w, out_h (u32 bits),
// black_nits, and whether R_b is b's own picture (1) or R_a again (0: b is not restored yet).
// Completa (`local != 0`): 8x8 workgroup keeps agree_mode register/SMEM occupancy high.
@compute @workgroup_size(64)
fn synth_canvas(
 @builtin(local_invocation_index) li: u32,
 @builtin(workgroup_id) wg: vec3<u32>,
 @builtin(subgroup_invocation_id) sg_li: u32,
 @builtin(subgroup_size) sg_size: u32,
) {
 let lid = vec2<u32>(li & 7u, li >> 3u);
 let id = vec2<u32>(wg.x * 8u + lid.x, wg.y * 8u + lid.y);
 let canvas = vec2<u32>(bitcast<u32>(pc.nb[1].x), bitcast<u32>(pc.nb[1].y));
 let origin = vec2<i32>(bitcast<i32>(pc.nb[1].z), bitcast<i32>(pc.nb[1].w));
 let out_size = vec2<i32>(bitcast<i32>(pc.nb[2].x), bitcast<i32>(pc.nb[2].y));
 let src_f = vec2<f32>(f32(pc.w), f32(pc.h));
 let out_f = vec2<f32>(out_size);
 let to_src = src_f / out_f;
 let to_out = out_f / src_f;
 let is_held = held_pair();
 let wg_local0 = vec2<i32>(wg.xy * 8u) - origin;
 let wg_overlaps = wg_local0.x + 8 > 0 && wg_local0.y + 8 > 0
  && wg_local0.x < out_size.x && wg_local0.y < out_size.y;
 let local_px = vec2<i32>(id.xy) - origin;
 let active_px = id.x < canvas.x && id.y < canvas.y
  && local_px.x >= 0 && local_px.y >= 0 && local_px.x < out_size.x && local_px.y < out_size.y;
 if (is_held) {
  let delta = -pc.nb[0].xy * to_out;
  let fdelta = floor(delta);
  let frac = delta - fdelta;
  let is_snap = min(frac.x, 1.0 - frac.x) < 1e-4 && min(frac.y, 1.0 - frac.y) < 1e-4;
  if (wg_overlaps && !is_snap) {
   sc_fill_shared(li, 0u, wg_local0 + vec2<i32>(fdelta), frac, origin, out_size);
  }
  if (!active_px) {
   if (id.x < canvas.x && id.y < canvas.y) {
    let black = pc.nb[2].z;
    textureStore(target_rgb, vec2<i32>(id.xy), vec4<f32>(black, black, black, 1.0));
   }
   return;
  }
  let rgb = sample_rgb_shared(lid.xy, 0u, local_px, delta, is_snap, origin, out_size);
  textureStore(target_rgb, vec2<i32>(id.xy), vec4<f32>(rgb, 1.0));
  return;
 }
 let p_out = vec2<f32>(local_px) + 0.5;
 let p_src = p_out * to_src;
 let near = select(0u, 1u, pc.alpha > 0.5);
 let d_near = min(pc.alpha, 1.0 - pc.alpha);
 var first = vec3<f32>(0.0);
 var q_first = vec2<f32>(0.0);
 if (active_px) {
  first = source_delta(near, p_src);
  q_first = p_out + first.xy * to_out;
 }
 let valid_first = active_px && first.z > -1.0;
 let u = q_first - 0.5;
 let fl_i = vec2<i32>(floor(u));
 let qf_fr = u - floor(u);
 let qf_disp = fl_i - local_px;
 let single_tile = first.z >= 0.0 && first.z * d_near <= 0.5;
 let no_second = first.z * d_near <= 0.5;
 let r_i = vec2<i32>(round(u));
 let is_snap_px = all(abs(u - vec2<f32>(r_i)) < vec2<f32>(1e-4));
 let dmin_sg = vec2<i32>(
  subgroupMin(select(1000000, qf_disp.x, valid_first)),
  subgroupMin(select(1000000, qf_disp.y, valid_first)),
 );
 let dmax_sg = vec2<i32>(
  subgroupMax(select(-1000000, qf_disp.x, valid_first)),
  subgroupMax(select(-1000000, qf_disp.y, valid_first)),
 );
 let fmin_sg = vec2<f32>(
  subgroupMin(select(1.0, qf_fr.x, valid_first)),
  subgroupMin(select(1.0, qf_fr.y, valid_first)),
 );
 let fmax_sg = vec2<f32>(
  subgroupMax(select(0.0, qf_fr.x, valid_first)),
  subgroupMax(select(0.0, qf_fr.y, valid_first)),
 );
 let any_v_sg = subgroupAny(valid_first);
 let all_s_sg = subgroupAll(!active_px || single_tile);
 let all_sn_sg = subgroupAll(!active_px || (single_tile && is_snap_px));
 let all_one_src_sg = subgroupAll(!active_px || no_second);
 let flags_sg = select(0u, 1u, any_v_sg)
  | select(0u, 2u, all_s_sg)
  | select(0u, 4u, all_sn_sg)
  | select(0u, 8u, all_one_src_sg);
 var dmin = dmin_sg;
 var dmax = dmax_sg;
 var fmin = fmin_sg;
 var fmax = fmax_sg;
 var any_v = any_v_sg;
 var all_s = all_s_sg;
 var all_sn = all_sn_sg;
 var all_one_src = all_one_src_sg;
 if (sg_size < 64u) {
  let num_sg = (64u + sg_size - 1u) / sg_size;
  if (sg_li == 0u) {
   let sg_idx = li / sg_size;
   sc_red_i[sg_idx] = vec4<i32>(dmin_sg, dmax_sg);
   sc_red_f[sg_idx] = vec4<f32>(fmin_sg, fmax_sg);
   sc_red_u[sg_idx] = flags_sg;
  }
  workgroupBarrier();
  dmin = sc_red_i[0].xy;
  dmax = sc_red_i[0].zw;
  fmin = sc_red_f[0].xy;
  fmax = sc_red_f[0].zw;
  var acc_u = sc_red_u[0];
  for (var k = 1u; k < num_sg; k++) {
   let ri = sc_red_i[k];
   let rf = sc_red_f[k];
   let ru = sc_red_u[k];
   dmin = min(dmin, ri.xy);
   dmax = max(dmax, ri.zw);
   fmin = min(fmin, rf.xy);
   fmax = max(fmax, rf.zw);
   acc_u = (acc_u | (ru & 1u)) & ((ru & 14u) | 1u);
  }
  any_v = (acc_u & 1u) != 0u;
  all_s = (acc_u & 2u) != 0u;
  all_sn = (acc_u & 4u) != 0u;
  all_one_src = (acc_u & 8u) != 0u;
 }
 var agree_mode = 0u;
 let span = dmax - dmin;
 let tile0 = wg_local0 + dmin - 3;
 if (wg_overlaps && any_v) {
  if (all_sn) {
   agree_mode = 3u;
  } else if (all_s && all(dmin == dmax) && all(abs(fmax - fmin) < vec2<f32>(1e-4))
   && min(fmin.x, 1.0 - fmin.x) >= 1e-4 && min(fmin.y, 1.0 - fmin.y) >= 1e-4) {
   agree_mode = 2u;
   sc_fill_shared(li, near, wg_local0 + dmin, fmin, origin, out_size);
  } else if (all_one_src && all(span >= vec2<i32>(0)) && all(span <= vec2<i32>(4))) {
   agree_mode = 1u;
   sc_fill_tile_bbox(li, near, tile0, vec2<u32>(span) + 15u, origin, out_size);
  }
 }
 if (!active_px) {
  if (id.x < canvas.x && id.y < canvas.y) {
   let black = pc.nb[2].z;
   textureStore(target_rgb, vec2<i32>(id.xy), vec4<f32>(black, black, black, 1.0));
  }
  return;
 }
 var rgb: vec3<f32>;
 if (agree_mode == 3u) {
  rgb = fetch_rgb(near, r_i, origin, out_size);
 } else if (agree_mode == 2u) {
  rgb = sample_rgb_shared(lid.xy, near, local_px, vec2<f32>(0.0), false, origin, out_size);
 } else if (agree_mode == 1u) {
  if (first.z <= -1.0) {
   rgb = fetch_rgb(0u, local_px, origin, out_size);
  } else {
   let sn = sample_rgb_tile19(tile0, q_first);
   rgb = select(sn, mix(sn, fetch_rgb(0u, local_px, origin, out_size), -first.z), first.z < 0.0);
  }
 } else if (first.z < 0.0) {
  let held = fetch_rgb(0u, local_px, origin, out_size);
  if (first.z <= -1.0) { rgb = held; }
  else { rgb = mix(sample_rgb(near, q_first, origin, out_size), held, -first.z); }
 } else if (first.z * d_near <= 0.5) {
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
 textureStore(target_rgb, vec2<i32>(id.xy), vec4<f32>(rgb, 1.0));
}

fn sc_cam_fill_shared(li: u32, frame: u32, base0: vec2<i32>, frac: vec2<f32>, origin: vec2<i32>, out_size: vec2<i32>) {
 if (li == 0u) {
  let wx = lanczos_weights(frac.x);
  for (var i = 0u; i < 4u; i++) { sc_cam_wx[i] = wx[0][i]; sc_cam_wx[4u + i] = wx[1][i]; }
 } else if (li == 1u) {
  let wy = lanczos_weights(frac.y);
  for (var i = 0u; i < 4u; i++) { sc_cam_wy[i] = wy[0][i]; sc_cam_wy[4u + i] = wy[1][i]; }
 }
 for (var i = li; i < 529u; i += 256u) {
  let tx = i % 23u;
  let ty = i / 23u;
  let tap = base0 + vec2<i32>(i32(tx) - 3, i32(ty) - 3);
  let v = fetch_rgb(frame, tap, origin, out_size);
  let idx = ty * 25u + tx;
  sc_cam_r[idx] = v.r;
  sc_cam_g[idx] = v.g;
  sc_cam_b[idx] = v.b;
 }
 workgroupBarrier();
 let w0 = sc_cam_wx[0]; let w1 = sc_cam_wx[1]; let w2 = sc_cam_wx[2]; let w3 = sc_cam_wx[3];
 let w4 = sc_cam_wx[4]; let w5 = sc_cam_wx[5]; let w6 = sc_cam_wx[6]; let w7 = sc_cam_wx[7];
 for (var i = li; i < 368u; i += 256u) {
  let hx = i % 16u;
  let hy = i / 16u;
  let rb = hy * 25u + hx;
  sc_cam_hr[i] = w0 * sc_cam_r[rb] + w1 * sc_cam_r[rb + 1u] + w2 * sc_cam_r[rb + 2u] + w3 * sc_cam_r[rb + 3u]
   + w4 * sc_cam_r[rb + 4u] + w5 * sc_cam_r[rb + 5u] + w6 * sc_cam_r[rb + 6u] + w7 * sc_cam_r[rb + 7u];
  sc_cam_hg[i] = w0 * sc_cam_g[rb] + w1 * sc_cam_g[rb + 1u] + w2 * sc_cam_g[rb + 2u] + w3 * sc_cam_g[rb + 3u]
   + w4 * sc_cam_g[rb + 4u] + w5 * sc_cam_g[rb + 5u] + w6 * sc_cam_g[rb + 6u] + w7 * sc_cam_g[rb + 7u];
  sc_cam_hb[i] = w0 * sc_cam_b[rb] + w1 * sc_cam_b[rb + 1u] + w2 * sc_cam_b[rb + 2u] + w3 * sc_cam_b[rb + 3u]
   + w4 * sc_cam_b[rb + 4u] + w5 * sc_cam_b[rb + 5u] + w6 * sc_cam_b[rb + 6u] + w7 * sc_cam_b[rb + 7u];
 }
 workgroupBarrier();
}

fn sample_rgb_cam_shared(lid: vec2<u32>, frame: u32, local_px: vec2<i32>, delta: vec2<f32>, is_snap: bool, origin: vec2<i32>, out_size: vec2<i32>) -> vec3<f32> {
 if (is_snap) {
  return fetch_rgb(frame, local_px + vec2<i32>(round(delta)), origin, out_size);
 }
 let h0 = lid.y * 16u + lid.x;
 let r = sc_cam_wy[0] * sc_cam_hr[h0] + sc_cam_wy[1] * sc_cam_hr[h0 + 16u] + sc_cam_wy[2] * sc_cam_hr[h0 + 32u] + sc_cam_wy[3] * sc_cam_hr[h0 + 48u]
  + sc_cam_wy[4] * sc_cam_hr[h0 + 64u] + sc_cam_wy[5] * sc_cam_hr[h0 + 80u] + sc_cam_wy[6] * sc_cam_hr[h0 + 96u] + sc_cam_wy[7] * sc_cam_hr[h0 + 112u];
 let g = sc_cam_wy[0] * sc_cam_hg[h0] + sc_cam_wy[1] * sc_cam_hg[h0 + 16u] + sc_cam_wy[2] * sc_cam_hg[h0 + 32u] + sc_cam_wy[3] * sc_cam_hg[h0 + 48u]
  + sc_cam_wy[4] * sc_cam_hg[h0 + 64u] + sc_cam_wy[5] * sc_cam_hg[h0 + 80u] + sc_cam_wy[6] * sc_cam_hg[h0 + 96u] + sc_cam_wy[7] * sc_cam_hg[h0 + 112u];
 let b = sc_cam_wy[0] * sc_cam_hb[h0] + sc_cam_wy[1] * sc_cam_hb[h0 + 16u] + sc_cam_wy[2] * sc_cam_hb[h0 + 32u] + sc_cam_wy[3] * sc_cam_hb[h0 + 48u]
  + sc_cam_wy[4] * sc_cam_hb[h0 + 64u] + sc_cam_wy[5] * sc_cam_hb[h0 + 80u] + sc_cam_wy[6] * sc_cam_hb[h0 + 96u] + sc_cam_wy[7] * sc_cam_hb[h0 + 112u];
 let acc = vec3<f32>(r, g, b);
 let base = (lid.y + 3u) * 25u + (lid.x + 3u);
 let n0 = vec3<f32>(sc_cam_r[base], sc_cam_g[base], sc_cam_b[base]);
 let n1 = vec3<f32>(sc_cam_r[base + 1u], sc_cam_g[base + 1u], sc_cam_b[base + 1u]);
 let n2 = vec3<f32>(sc_cam_r[base + 25u], sc_cam_g[base + 25u], sc_cam_b[base + 25u]);
 let n3 = vec3<f32>(sc_cam_r[base + 26u], sc_cam_g[base + 26u], sc_cam_b[base + 26u]);
 return clamp(acc, min(min(n0, n1), min(n2, n3)), max(max(n0, n1), max(n2, n3)));
}

fn sample_rgb_cam_ar_shared(lid: vec2<u32>, frame: u32, local_px: vec2<i32>, delta: vec2<f32>, is_snap: bool, origin: vec2<i32>, out_size: vec2<i32>) -> vec3<f32> {
 if (is_snap) {
  return fetch_rgb(frame, local_px + vec2<i32>(round(delta)), origin, out_size);
 }
 let h0 = lid.y * 16u + lid.x;
 let r = sc_cam_wy[0] * sc_cam_hr[h0] + sc_cam_wy[1] * sc_cam_hr[h0 + 16u] + sc_cam_wy[2] * sc_cam_hr[h0 + 32u] + sc_cam_wy[3] * sc_cam_hr[h0 + 48u]
  + sc_cam_wy[4] * sc_cam_hr[h0 + 64u] + sc_cam_wy[5] * sc_cam_hr[h0 + 80u] + sc_cam_wy[6] * sc_cam_hr[h0 + 96u] + sc_cam_wy[7] * sc_cam_hr[h0 + 112u];
 let g = sc_cam_wy[0] * sc_cam_hg[h0] + sc_cam_wy[1] * sc_cam_hg[h0 + 16u] + sc_cam_wy[2] * sc_cam_hg[h0 + 32u] + sc_cam_wy[3] * sc_cam_hg[h0 + 48u]
  + sc_cam_wy[4] * sc_cam_hg[h0 + 64u] + sc_cam_wy[5] * sc_cam_hg[h0 + 80u] + sc_cam_wy[6] * sc_cam_hg[h0 + 96u] + sc_cam_wy[7] * sc_cam_hg[h0 + 112u];
 let b = sc_cam_wy[0] * sc_cam_hb[h0] + sc_cam_wy[1] * sc_cam_hb[h0 + 16u] + sc_cam_wy[2] * sc_cam_hb[h0 + 32u] + sc_cam_wy[3] * sc_cam_hb[h0 + 48u]
  + sc_cam_wy[4] * sc_cam_hb[h0 + 64u] + sc_cam_wy[5] * sc_cam_hb[h0 + 80u] + sc_cam_wy[6] * sc_cam_hb[h0 + 96u] + sc_cam_wy[7] * sc_cam_hb[h0 + 112u];
 let acc = vec3<f32>(r, g, b);
 let base = (lid.y + 3u) * 25u + (lid.x + 3u);
 let n0 = vec3<f32>(sc_cam_r[base], sc_cam_g[base], sc_cam_b[base]);
 let n1 = vec3<f32>(sc_cam_r[base + 1u], sc_cam_g[base + 1u], sc_cam_b[base + 1u]);
 let n2 = vec3<f32>(sc_cam_r[base + 25u], sc_cam_g[base + 25u], sc_cam_b[base + 25u]);
 let n3 = vec3<f32>(sc_cam_r[base + 26u], sc_cam_g[base + 26u], sc_cam_b[base + 26u]);
 return clamp_rgb_ar(acc, n0, n1, n2, n3);
}

fn pack_f16_tex(v: vec3<f32>) -> vec2<u32> {
 return vec2<u32>(pack2x16float(v.rg), pack2x16float(vec2<f32>(v.b, 0.0)));
}

fn unpack_f16_tex(p: vec2<u32>) -> vec3<f32> {
 return vec3<f32>(unpack2x16float(p.x), unpack2x16float(p.y).x);
}

fn sc_cam_f16_fill_shared(li: u32, frame: u32, base0: vec2<i32>, frac: vec2<f32>, origin: vec2<i32>, out_size: vec2<i32>) {
 if (li == 0u) {
  let wx = lanczos_weights(frac.x);
  for (var i = 0u; i < 4u; i++) { sc_cam_wx[i] = wx[0][i]; sc_cam_wx[4u + i] = wx[1][i]; }
 } else if (li == 1u) {
  let wy = lanczos_weights(frac.y);
  for (var i = 0u; i < 4u; i++) { sc_cam_wy[i] = wy[0][i]; sc_cam_wy[4u + i] = wy[1][i]; }
 }
 for (var i = li; i < 1521u; i += 256u) {
  let tx = i % 39u;
  let ty = i / 39u;
  let tap = base0 + vec2<i32>(i32(tx) - 3, i32(ty) - 3);
  sc_cam_f16_tex[ty * 41u + tx] = pack_f16_tex(fetch_rgb(frame, tap, origin, out_size));
 }
 workgroupBarrier();
 let w0 = sc_cam_wx[0]; let w1 = sc_cam_wx[1]; let w2 = sc_cam_wx[2]; let w3 = sc_cam_wx[3];
 let w4 = sc_cam_wx[4]; let w5 = sc_cam_wx[5]; let w6 = sc_cam_wx[6]; let w7 = sc_cam_wx[7];
 for (var i = li; i < 1248u; i += 256u) {
  let hx = i % 32u;
  let hy = i / 32u;
  let rb = hy * 41u + hx;
  let acc = w0 * unpack_f16_tex(sc_cam_f16_tex[rb])
   + w1 * unpack_f16_tex(sc_cam_f16_tex[rb + 1u])
   + w2 * unpack_f16_tex(sc_cam_f16_tex[rb + 2u])
   + w3 * unpack_f16_tex(sc_cam_f16_tex[rb + 3u])
   + w4 * unpack_f16_tex(sc_cam_f16_tex[rb + 4u])
   + w5 * unpack_f16_tex(sc_cam_f16_tex[rb + 5u])
   + w6 * unpack_f16_tex(sc_cam_f16_tex[rb + 6u])
   + w7 * unpack_f16_tex(sc_cam_f16_tex[rb + 7u]);
  sc_cam_f16_h[i] = pack_f16_tex(acc);
 }
 workgroupBarrier();
}

fn sample_rgb_cam_f16_shared(lxy: vec2<u32>, frame: u32, local_px: vec2<i32>, delta: vec2<f32>, is_snap: bool, origin: vec2<i32>, out_size: vec2<i32>) -> vec3<f32> {
 if (is_snap) {
  return fetch_rgb(frame, local_px + vec2<i32>(round(delta)), origin, out_size);
 }
 let h0 = lxy.y * 32u + lxy.x;
 let acc = sc_cam_wy[0] * unpack_f16_tex(sc_cam_f16_h[h0])
  + sc_cam_wy[1] * unpack_f16_tex(sc_cam_f16_h[h0 + 32u])
  + sc_cam_wy[2] * unpack_f16_tex(sc_cam_f16_h[h0 + 64u])
  + sc_cam_wy[3] * unpack_f16_tex(sc_cam_f16_h[h0 + 96u])
  + sc_cam_wy[4] * unpack_f16_tex(sc_cam_f16_h[h0 + 128u])
  + sc_cam_wy[5] * unpack_f16_tex(sc_cam_f16_h[h0 + 160u])
  + sc_cam_wy[6] * unpack_f16_tex(sc_cam_f16_h[h0 + 192u])
  + sc_cam_wy[7] * unpack_f16_tex(sc_cam_f16_h[h0 + 224u]);
 let base = (lxy.y + 3u) * 41u + (lxy.x + 3u);
 let n0 = unpack_f16_tex(sc_cam_f16_tex[base]);
 let n1 = unpack_f16_tex(sc_cam_f16_tex[base + 1u]);
 let n2 = unpack_f16_tex(sc_cam_f16_tex[base + 41u]);
 let n3 = unpack_f16_tex(sc_cam_f16_tex[base + 42u]);
 return clamp(acc, min(min(n0, n1), min(n2, n3)), max(max(n0, n1), max(n2, n3)));
}

fn sample_rgb_cam_f16_ar_shared(lxy: vec2<u32>, frame: u32, local_px: vec2<i32>, delta: vec2<f32>, is_snap: bool, origin: vec2<i32>, out_size: vec2<i32>) -> vec3<f32> {
 if (is_snap) {
  return fetch_rgb(frame, local_px + vec2<i32>(round(delta)), origin, out_size);
 }
 let h0 = lxy.y * 32u + lxy.x;
 let acc = sc_cam_wy[0] * unpack_f16_tex(sc_cam_f16_h[h0])
  + sc_cam_wy[1] * unpack_f16_tex(sc_cam_f16_h[h0 + 32u])
  + sc_cam_wy[2] * unpack_f16_tex(sc_cam_f16_h[h0 + 64u])
  + sc_cam_wy[3] * unpack_f16_tex(sc_cam_f16_h[h0 + 96u])
  + sc_cam_wy[4] * unpack_f16_tex(sc_cam_f16_h[h0 + 128u])
  + sc_cam_wy[5] * unpack_f16_tex(sc_cam_f16_h[h0 + 160u])
  + sc_cam_wy[6] * unpack_f16_tex(sc_cam_f16_h[h0 + 192u])
  + sc_cam_wy[7] * unpack_f16_tex(sc_cam_f16_h[h0 + 224u]);
 let base = (lxy.y + 3u) * 41u + (lxy.x + 3u);
 let n0 = unpack_f16_tex(sc_cam_f16_tex[base]);
 let n1 = unpack_f16_tex(sc_cam_f16_tex[base + 1u]);
 let n2 = unpack_f16_tex(sc_cam_f16_tex[base + 41u]);
 let n3 = unpack_f16_tex(sc_cam_f16_tex[base + 42u]);
 return clamp_rgb_ar(acc, n0, n1, n2, n3);
}

fn camflow_sample_rgb(
 frame: u32,
 disp_out: vec2<f32>,
 p_out: vec2<f32>,
 local_px: vec2<i32>,
 lxy: vec2<u32>,
 cam_frame: u32,
 cam_delta: vec2<f32>,
 cam_is_snap: bool,
 smem_mode: u32,
 to_out: vec2<f32>,
 origin: vec2<i32>,
 out_size: vec2<i32>,
) -> vec3<f32> {
 let tol = vec2<f32>(0.04) * max(to_out, vec2<f32>(1.0));
 if (smem_mode != 0u && frame == cam_frame && all(abs(disp_out - cam_delta) <= tol)) {
  if (smem_mode == 2u) {
   return sample_rgb_cam_f16_ar_shared(lxy, cam_frame, local_px, cam_delta, cam_is_snap, origin, out_size);
  }
  return sample_rgb_cam_ar_shared(lxy, cam_frame, local_px, cam_delta, cam_is_snap, origin, out_size);
 }
 return sample_rgb_ar(frame, p_out + disp_out, origin, out_size);
}

fn camflow_synth_rgb(
 p_src: vec2<f32>,
 p_out: vec2<f32>,
 local_px: vec2<i32>,
 lxy: vec2<u32>,
 cam_frame: u32,
 cam_delta: vec2<f32>,
 cam_is_snap: bool,
 smem_mode: u32,
 to_out: vec2<f32>,
 origin: vec2<i32>,
 out_size: vec2<i32>,
 has_b: bool,
) -> vec3<f32> {
 let t = clamp(pc.alpha, 0.0, 1.0);
 let shift = vec2<f32>(pc.shift_x, pc.shift_y);
 let zone = stroke_zone(p_src);
 if (pc.nb[0].z > 0.5 || zone.w > 0.5) {
  let frame = rigid_frame(p_src, t, shift, has_b, to_out);
  let delta = ((f32(frame) - t) * camera_step() - shift) * to_out;
  return camflow_sample_rgb(frame, delta, p_out, local_px, lxy, cam_frame, cam_delta, cam_is_snap, smem_mode, to_out, origin, out_size);
 }
 let cs = camflow_eval(p_src, t);
 let near_frame = select(1u, 0u, !has_b || t < 0.5);
 let near_shift = select(((1.0 - t) * camera_step() - shift) * to_out, -(t * camera_step() + shift) * to_out, near_frame == 0u);
 var rigid_out = vec3<f32>(0.0);
 if (zone.y < 1.0 && cs.r_pm <= 0.151) {
  rigid_out = camflow_sample_rgb(near_frame, near_shift, p_out, local_px, lxy, cam_frame, cam_delta, cam_is_snap, smem_mode, to_out, origin, out_size);
 } else if (zone.y < 1.0) {
  if (!has_b) {
   rigid_out = camflow_sample_rgb(0u, cs.d0 * to_out, p_out, local_px, lxy, cam_frame, cam_delta, cam_is_snap, smem_mode, to_out, origin, out_size);
  } else {
   let lo_t = select(0.68, 0.12, t < 0.5);
   let u = clamp((cs.m_pm - lo_t) * 5.0, 0.0, 1.0);
   let w_sharp = behind_stroke(u * u * (3.0 - 2.0 * u), stroke_lock(p_src + cs.d0), stroke_lock(p_src + cs.d1));
   if (w_sharp >= 1.0 - 1e-4) {
    rigid_out = camflow_sample_rgb(0u, cs.d0 * to_out, p_out, local_px, lxy, cam_frame, cam_delta, cam_is_snap, smem_mode, to_out, origin, out_size);
   } else if (w_sharp <= 1e-4) {
    rigid_out = camflow_sample_rgb(1u, cs.d1 * to_out, p_out, local_px, lxy, cam_frame, cam_delta, cam_is_snap, smem_mode, to_out, origin, out_size);
   } else {
    let w0 = camflow_sample_rgb(0u, cs.d0 * to_out, p_out, local_px, lxy, cam_frame, cam_delta, cam_is_snap, smem_mode, to_out, origin, out_size);
    let w1 = camflow_sample_rgb(1u, cs.d1 * to_out, p_out, local_px, lxy, cam_frame, cam_delta, cam_is_snap, smem_mode, to_out, origin, out_size);
    rigid_out = mix(w1, w0, w_sharp);
   }
  }
  if (cs.r_pm < 0.549) {
   var src_near: vec3<f32>;
   if (near_frame == 0u && dot(near_shift, near_shift) <= 1e-6) {
    src_near = fetch_rgb(0u, local_px, origin, out_size);
   } else {
    src_near = camflow_sample_rgb(near_frame, near_shift, p_out, local_px, lxy, cam_frame, cam_delta, cam_is_snap, smem_mode, to_out, origin, out_size);
   }
   let u_r = smoothstep(0.15, 0.55, cs.r_pm);
   rigid_out = mix(src_near, rigid_out, u_r);
  }
 }
 var fixed_stroke = cs.fixed_stroke;
 if (zone.y > 0.0) {
  // As in `camflow_synth_plane`: the scenery follows the camera, still pixels keep a, the moving
  // scenery only where both sides land on still ones (without b, where a's lands on one).
  let da = -(t * camera_step() + shift);
  let db = (1.0 - t) * camera_step() - shift;
  var ka = stroke_at(p_src + da);
  var both = ka;
  var cam = camflow_sample_rgb(0u, da * to_out, p_out, local_px, lxy, cam_frame, cam_delta, cam_is_snap, smem_mode, to_out, origin, out_size);
  if (has_b) {
   let k = front_of(p_src + da, p_src + db);
   ka = k.x;
   let kb = k.y;
   both = min(ka, kb);
   let wa = behind_stroke(select(0.0, 1.0, t < 0.5), ka, kb);
   if (wa <= 1.0 - 1e-4) {
    let cam_b = camflow_sample_rgb(1u, db * to_out, p_out, local_px, lxy, cam_frame, cam_delta, cam_is_snap, smem_mode, to_out, origin, out_size);
    cam = mix(cam_b, cam, wa);
   }
  }
  rigid_out = mix(rigid_out, cam, zone.y);
  if (zone.z > 0.5) { return rigid_out; }
  let rim = stroke_halo(p_src);
  let src0 = fetch_rgb(0u, local_px, origin, out_size);
  var held: f32;
  if (has_b) {
   let luma = vec3<f32>(0.2126, 0.7152, 0.0722);
   held = max(rim, zone.y * still_luma(abs(dot(src0 - fetch_rgb(1u, local_px, origin, out_size), luma))));
  } else {
   held = max(rim, zone.y * still_at(p_src));
  }
  rigid_out = mix(rigid_out, src0, held + (1.0 - held) * both);
  fixed_stroke = max(fixed_stroke, rim);
 }
 if (fixed_stroke > 1e-3) {
  let src0 = fetch_rgb(0u, local_px, origin, out_size);
  var stat = src0;
  if (has_b) {
   stat = 0.5 * (src0 + fetch_rgb(1u, local_px, origin, out_size));
  }
  rigid_out = mix(rigid_out, stat, fixed_stroke);
 }
 return rigid_out;
}

// Camera/Leve/Held screen-space synthesis (`local == 0`): 16x16 workgroup cuts tile halo overhead in half.
@compute @workgroup_size(256)
fn synth_canvas_cam(
 @builtin(local_invocation_index) li: u32,
 @builtin(workgroup_id) wg: vec3<u32>,
 @builtin(subgroup_invocation_id) sg_li: u32,
) {
 let lid = vec2<u32>(li & 15u, li >> 4u);
 let id = vec2<u32>(wg.x * 16u + lid.x, wg.y * 16u + lid.y);
 let canvas = vec2<u32>(bitcast<u32>(pc.nb[1].x), bitcast<u32>(pc.nb[1].y));
 let origin = vec2<i32>(bitcast<i32>(pc.nb[1].z), bitcast<i32>(pc.nb[1].w));
 let out_size = vec2<i32>(bitcast<i32>(pc.nb[2].x), bitcast<i32>(pc.nb[2].y));
 let src_f = vec2<f32>(f32(pc.w), f32(pc.h));
 let out_f = vec2<f32>(out_size);
 let to_src = src_f / out_f;
 let to_out = out_f / src_f;
 let is_held = held_pair();
 let use_camflow = !is_held && (pc.flags & 16u) != 0u;
 let wg_local0 = vec2<i32>(wg.xy * 16u) - origin;
 let wg_overlaps = wg_local0.x + 16 > 0 && wg_local0.y + 16 > 0
  && wg_local0.x < out_size.x && wg_local0.y < out_size.y;
 var delta = -pc.nb[0].xy * to_out;
 if (!is_held) { delta = -(pc.alpha * camera_step() + vec2<f32>(pc.shift_x, pc.shift_y)) * to_out; }
 let fdelta = floor(delta);
 let frac = delta - fdelta;
 let is_snap = min(frac.x, 1.0 - frac.x) < 1e-4 && min(frac.y, 1.0 - frac.y) < 1e-4;
 var all_one = is_held;
 var all_zero = false;
 if (!is_held && !use_camflow && wg_overlaps) {
  let hold3 = atomicLoad(&hold[3]) & 1u;
  if (hold3 == 0u) {
   all_one = true;
  } else {
   if (li == 0u) {
    atomicStore(&sc_cam_warp_min, 255u);
    atomicStore(&sc_cam_warp_max, 0u);
   }
   workgroupBarrier();
   let p_min_src = max(vec2<f32>(wg_local0) + 0.5, vec2<f32>(0.5)) * to_src;
   let p_max_src = min(vec2<f32>(wg_local0) + 15.5, out_f - 0.5) * to_src;
   let es = entry_size();
   let fsize = flow_size();
   let e_lo = clamp(vec2<i32>(floor(p_min_src / es - 0.5)), vec2<i32>(0), 2 * fsize - 1);
   let e_hi = clamp(vec2<i32>(floor(p_max_src / es - 0.5)) + 1, vec2<i32>(0), 2 * fsize - 1);
   let ew = u32(e_hi.x - e_lo.x + 1);
   let eh = u32(e_hi.y - e_lo.y + 1);
   let ecnt = ew * eh;
   var smin = 255u;
   var smax = 0u;
   for (var idx = li; idx < ecnt; idx += 256u) {
    let e = e_lo + vec2<i32>(i32(idx % ew), i32(idx / ew));
    let word = warp[u32(fsize.x * fsize.y + (e.y / 2) * fsize.x + e.x / 2)];
    let raw = (word >> u32(((e.y % 2) * 2 + e.x % 2) * 8)) & 255u;
    smin = min(smin, raw);
    smax = max(smax, raw);
   }
   let wmin = subgroupMin(smin);
   let wmax = subgroupMax(smax);
   if (sg_li == 0u) {
    atomicMin(&sc_cam_warp_min, wmin);
    atomicMax(&sc_cam_warp_max, wmax);
   }
   workgroupBarrier();
   let store = bitcast<f32>(warp[u32(2 * fsize.x * fsize.y)]);
   let over = 2.0 * length(-delta * to_src);
   let ramp = min(max(warp_ramp_for(0.0), over), store);
   let ratio = store / ramp;
   all_one = f32(atomicLoad(&sc_cam_warp_min)) * ratio >= 255.0;
   all_zero = atomicLoad(&sc_cam_warp_max) == 0u && over <= store;
  }
 }
 let has_b = pc.nb[2].w != 0.0;
 let cam_t = clamp(pc.alpha, 0.0, 1.0);
 let cam_frame = select(1u, 0u, !has_b || cam_t < 0.5);
 var cam_delta = delta;
 if (use_camflow && cam_frame == 1u) {
  cam_delta = ((1.0 - cam_t) * camera_step() - vec2<f32>(pc.shift_x, pc.shift_y)) * to_out;
 }
 let fcam_delta = floor(cam_delta);
 let cam_frac = cam_delta - fcam_delta;
 let cam_is_snap = min(cam_frac.x, 1.0 - cam_frac.x) < 1e-4 && min(cam_frac.y, 1.0 - cam_frac.y) < 1e-4;
 let use_shared = wg_overlaps && ((!use_camflow && !is_snap && !all_zero) || (use_camflow && !cam_is_snap));
 if (use_shared) {
  sc_cam_fill_shared(
   li,
   select(0u, cam_frame, use_camflow),
   wg_local0 + select(vec2<i32>(fdelta), vec2<i32>(fcam_delta), use_camflow),
   select(frac, cam_frac, use_camflow),
   origin,
   out_size,
  );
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
  rgb = sample_rgb_cam_shared(lid.xy, 0u, local_px, delta, is_snap, origin, out_size);
 } else if (use_camflow) {
  rgb = camflow_synth_rgb(p_src, p_out, local_px, lid.xy, cam_frame, cam_delta, cam_is_snap, select(0u, 1u, wg_overlaps), to_out, origin, out_size, has_b);
 } else if (all_zero) {
  rgb = fetch_rgb(0u, local_px, origin, out_size);
 } else if (all_one) {
  let q = p_out + delta;
  let far = q + camera_step() * to_out;
  if (pc.nb[2].w != 0.0 && (any(q < vec2<f32>(0.0)) || any(q > out_f))
   && warp_weight(far * to_src, -delta * to_src) > 0.0) {
   rgb = sample_rgb(1u, far, origin, out_size);
  } else {
   rgb = sample_rgb_cam_shared(lid.xy, 0u, local_px, delta, is_snap, origin, out_size);
  }
 } else {
  let weight = warp_weight(p_src, -delta * to_src);
  let q = p_out + delta * weight;
  let far = q + camera_step() * to_out;
  if (pc.nb[2].w != 0.0 && (any(q < vec2<f32>(0.0)) || any(q > out_f))
   && warp_weight(far * to_src, -delta * to_src) > 0.0) {
   rgb = sample_rgb(1u, far, origin, out_size);
  } else if (weight >= 1.0) {
   rgb = sample_rgb_cam_shared(lid.xy, 0u, local_px, delta, is_snap, origin, out_size);
  } else {
   rgb = sample_rgb(0u, q, origin, out_size);
  }
 }
 textureStore(target_rgb, vec2<i32>(id.xy), vec4<f32>(rgb, 1.0));
}

// 32x32 f16-packed Camera/Leve/Held screen-space synthesis (`pipelines[27]`).
@compute @workgroup_size(256)
fn synth_canvas_cam_f16(
 @builtin(local_invocation_index) li: u32,
 @builtin(workgroup_id) wg: vec3<u32>,
 @builtin(subgroup_invocation_id) sg_li: u32,
) {
 let lid = vec2<u32>(li & 15u, li >> 4u);
 let canvas = vec2<u32>(bitcast<u32>(pc.nb[1].x), bitcast<u32>(pc.nb[1].y));
 let origin = vec2<i32>(bitcast<i32>(pc.nb[1].z), bitcast<i32>(pc.nb[1].w));
 let out_size = vec2<i32>(bitcast<i32>(pc.nb[2].x), bitcast<i32>(pc.nb[2].y));
 let src_f = vec2<f32>(f32(pc.w), f32(pc.h));
 let out_f = vec2<f32>(out_size);
 let to_src = src_f / out_f;
 let to_out = out_f / src_f;
 let is_held = held_pair();
 let use_camflow = !is_held && (pc.flags & 16u) != 0u;
 let wg_local0 = vec2<i32>(wg.xy * 32u) - origin;
 let wg_overlaps = wg_local0.x + 32 > 0 && wg_local0.y + 32 > 0
  && wg_local0.x < out_size.x && wg_local0.y < out_size.y;
 var delta = -pc.nb[0].xy * to_out;
 if (!is_held) { delta = -(pc.alpha * camera_step() + vec2<f32>(pc.shift_x, pc.shift_y)) * to_out; }
 let fdelta = floor(delta);
 let frac = delta - fdelta;
 let is_snap = min(frac.x, 1.0 - frac.x) < 1e-4 && min(frac.y, 1.0 - frac.y) < 1e-4;
 var all_one = is_held;
 var all_zero = false;
 if (!is_held && !use_camflow && wg_overlaps) {
  let hold3 = atomicLoad(&hold[3]) & 1u;
  if (hold3 == 0u) {
   all_one = true;
  } else {
   if (li == 0u) {
    atomicStore(&sc_cam_warp_min, 255u);
    atomicStore(&sc_cam_warp_max, 0u);
   }
   workgroupBarrier();
   let p_min_src = max(vec2<f32>(wg_local0) + 0.5, vec2<f32>(0.5)) * to_src;
   let p_max_src = min(vec2<f32>(wg_local0) + 31.5, out_f - 0.5) * to_src;
   let es = entry_size();
   let fsize = flow_size();
   let e_lo = clamp(vec2<i32>(floor(p_min_src / es - 0.5)), vec2<i32>(0), 2 * fsize - 1);
   let e_hi = clamp(vec2<i32>(floor(p_max_src / es - 0.5)) + 1, vec2<i32>(0), 2 * fsize - 1);
   let ew = u32(e_hi.x - e_lo.x + 1);
   let eh = u32(e_hi.y - e_lo.y + 1);
   let ecnt = ew * eh;
   var smin = 255u;
   var smax = 0u;
   for (var idx = li; idx < ecnt; idx += 256u) {
    let e = e_lo + vec2<i32>(i32(idx % ew), i32(idx / ew));
    let word = warp[u32(fsize.x * fsize.y + (e.y / 2) * fsize.x + e.x / 2)];
    let raw = (word >> u32(((e.y % 2) * 2 + e.x % 2) * 8)) & 255u;
    smin = min(smin, raw);
    smax = max(smax, raw);
   }
   let wmin = subgroupMin(smin);
   let wmax = subgroupMax(smax);
   if (sg_li == 0u) {
    atomicMin(&sc_cam_warp_min, wmin);
    atomicMax(&sc_cam_warp_max, wmax);
   }
   workgroupBarrier();
   let store = bitcast<f32>(warp[u32(2 * fsize.x * fsize.y)]);
   let over = 2.0 * length(-delta * to_src);
   let ramp = min(max(warp_ramp_for(0.0), over), store);
   let ratio = store / ramp;
   all_one = f32(atomicLoad(&sc_cam_warp_min)) * ratio >= 255.0;
   all_zero = atomicLoad(&sc_cam_warp_max) == 0u && over <= store;
  }
 }
 let has_b = pc.nb[2].w != 0.0;
 let cam_t = clamp(pc.alpha, 0.0, 1.0);
 let cam_frame = select(1u, 0u, !has_b || cam_t < 0.5);
 var cam_delta = delta;
 if (use_camflow && cam_frame == 1u) {
  cam_delta = ((1.0 - cam_t) * camera_step() - vec2<f32>(pc.shift_x, pc.shift_y)) * to_out;
 }
 let fcam_delta = floor(cam_delta);
 let cam_frac = cam_delta - fcam_delta;
 let cam_is_snap = min(cam_frac.x, 1.0 - cam_frac.x) < 1e-4 && min(cam_frac.y, 1.0 - cam_frac.y) < 1e-4;
 let use_shared = wg_overlaps && ((!use_camflow && !is_snap && !all_zero) || (use_camflow && !cam_is_snap));
 if (use_shared) {
  sc_cam_f16_fill_shared(
   li,
   select(0u, cam_frame, use_camflow),
   wg_local0 + select(vec2<i32>(fdelta), vec2<i32>(fcam_delta), use_camflow),
   select(frac, cam_frac, use_camflow),
   origin,
   out_size,
  );
 }
 let cam_step = camera_step();
 let black = pc.nb[2].z;
 for (var sy = 0u; sy < 32u; sy += 16u) {
  for (var sx = 0u; sx < 32u; sx += 16u) {
   let lxy = vec2<u32>(lid.x + sx, lid.y + sy);
   let pid = wg.xy * 32u + lxy;
   if (pid.x >= canvas.x || pid.y >= canvas.y) { continue; }
   let local_px = vec2<i32>(pid) - origin;
   if (local_px.x < 0 || local_px.y < 0 || local_px.x >= out_size.x || local_px.y >= out_size.y) {
    textureStore(target_rgb, vec2<i32>(pid), vec4<f32>(black, black, black, 1.0));
    continue;
   }
   let p_out = vec2<f32>(local_px) + 0.5;
   let p_src = p_out * to_src;
   var rgb: vec3<f32>;
   if (is_held) {
    rgb = sample_rgb_cam_f16_shared(lxy, 0u, local_px, delta, is_snap, origin, out_size);
   } else if (use_camflow) {
    rgb = camflow_synth_rgb(p_src, p_out, local_px, lxy, cam_frame, cam_delta, cam_is_snap, select(0u, 2u, wg_overlaps), to_out, origin, out_size, has_b);
   } else if (all_zero) {
    rgb = fetch_rgb(0u, local_px, origin, out_size);
   } else if (all_one) {
    let q = p_out + delta;
    let far = q + cam_step * to_out;
    if (pc.nb[2].w != 0.0 && (any(q < vec2<f32>(0.0)) || any(q > out_f))
     && warp_weight(far * to_src, -delta * to_src) > 0.0) {
     rgb = sample_rgb(1u, far, origin, out_size);
    } else {
     rgb = sample_rgb_cam_f16_shared(lxy, 0u, local_px, delta, is_snap, origin, out_size);
    }
   } else {
    let weight = warp_weight(p_src, -delta * to_src);
    let q = p_out + delta * weight;
    let far = q + cam_step * to_out;
    if (pc.nb[2].w != 0.0 && (any(q < vec2<f32>(0.0)) || any(q > out_f))
     && warp_weight(far * to_src, -delta * to_src) > 0.0) {
     rgb = sample_rgb(1u, far, origin, out_size);
    } else if (weight >= 1.0) {
     rgb = sample_rgb_cam_f16_shared(lxy, 0u, local_px, delta, is_snap, origin, out_size);
    } else {
     rgb = sample_rgb(0u, q, origin, out_size);
    }
   }
   textureStore(target_rgb, vec2<i32>(pid), vec4<f32>(rgb, 1.0));
  }
 }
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
 return bitcast<f32>(select(sb[at], sa[at], img == 0u));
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
  if ((mask & 1u) != 0u) {
   let uv = (vec2<f32>(p) + 1.0) / vec2<f32>(textureDimensions(n1_y));
   sa[at] = bitcast<u32>(textureSampleLevel(n1_y, lin_sampler, uv, 0.0).x);
  }
  if ((mask & 2u) != 0u) {
   let uv = (vec2<f32>(p) + 1.0) / vec2<f32>(textureDimensions(n2_y));
   sb[at] = bitcast<u32>(textureSampleLevel(n2_y, lin_sampler, uv, 0.0).x);
  }
  return;
 }
 for (var img = 0u; img < 2u; img++) {
  if ((mask & (1u << img)) == 0u) { continue; }
  let s = est_at(img, pc.count, p, src, off) + est_at(img, pc.count, p + vec2<i32>(1, 0), src, off)
   + est_at(img, pc.count, p + vec2<i32>(0, 1), src, off) + est_at(img, pc.count, p + vec2<i32>(1, 1), src, off);
  let word = bitcast<u32>(s * 0.25);
  if (img == 0u) { sa[at] = word; } else { sb[at] = word; }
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
fn est_sad_pair(origin: vec2<i32>, v: vec2<i32>) -> vec4<f32> {
 let size = vec2<i32>(i32(pc.nb[0].x), i32(pc.nb[0].y));
 var sum_m = 0.0;
 var n_m = 0.0;
 var sum_s = 0.0;
 var n_s = 0.0;
 var peak = 0.0;
 var low = vec2<f32>(1.0);
 var high = vec2<f32>(0.0);
 for (var j = -2; j < 6; j++) {
  for (var i = -2; i < 6; i++) {
   let p = origin + vec2<i32>(i, j);
   if (est_inside(p, size)) {
    let va = est_at(0u, 0u, p, size, 0u);
    let fixed_error = abs(va - est_at(1u, 0u, p, size, 0u));
    sum_s += fixed_error;
    n_s += 1.0;
    if (est_inside(p + v, size)) {
     let vb = est_at(1u, 0u, p + v, size, 0u);
     let d = abs(va - vb);
     low = min(low, vec2<f32>(va, vb));
     high = max(high, vec2<f32>(va, vb));
     sum_m += d;
     // Even one stationary mark can share its block with a strong pan.
     let fixed_mark = d > 7.0 / 255.0 && fixed_error <= 7.0 / 255.0;
     peak = max(peak, select(d, 1.0, fixed_mark));
     n_m += 1.0;
    }
   }
  }
 }
 let moved = select(1e9, sum_m * 64.0 / n_m, n_m >= 16.0);
 let stays = select(1e9, sum_s * 64.0 / n_s, n_s >= 16.0);
 // Include the top and left seams in the contrast check only. Otherwise
 // a glyph aligned with the 8x8 grid is a collection of flat blocks.
 if (pc.nb[2].z > 0.5 && n_m > 0.0) {
  let corner = max(origin - 2, -v);
  for (var k = 0; k < 2; k++) {
   let q = corner - vec2<i32>(k, 1 - k);
   if (est_inside(q, size) && est_inside(q + v, size)) {
    let pair = vec2<f32>(est_at(0u, 0u, q, size, 0u), est_at(1u, 0u, q + v, size, 0u));
    low = min(low, pair);
    high = max(high, pair);
   }
  }
 }
 let contrast = high - low;
 return vec4<f32>(moved, stays, peak, min(contrast.x, contrast.y));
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

var<workgroup> cs_tile_s: array<f32, 400>;
var<workgroup> cs_tile_t: array<f32, 1444>;
var<workgroup> cs_hsum_t: array<f32, 1178>;
var<workgroup> cs_vsum_t: array<f32, 841>;
var<workgroup> cs_sum_s: array<f32, 16>;
var<workgroup> cs_best_cost: array<f32, 16>;
var<workgroup> cs_best_ord: array<u32, 16>;

fn cs_sad_tile(lxy: vec2<u32>, origin: vec2<i32>, v: vec2<i32>, delta: vec2<i32>, size: vec2<i32>, budget: f32) -> f32 {
 let lo = max(vec2<i32>(-2), max(-origin, -(origin + v)));
 let hi = min(vec2<i32>(6), min(size - origin, size - (origin + v)));
 let dims = max(hi - lo, vec2<i32>(0));
 let count = dims.x * dims.y;
 if (count < 16) { return 1e9; }
 let max_sum = select(1e9, budget * (f32(count) / 64.0) + 1e-4, budget < 1e20);
 let s_base = vec2<i32>(lxy) * 4 + 2;
 let t_base = s_base + delta + 9;
 var sum = 0.0;
 for (var j = lo.y; j < hi.y; j++) {
  let sr = (s_base.y + j) * 20 + s_base.x;
  let tr = (t_base.y + j) * 38 + t_base.x;
  for (var i = lo.x; i < hi.x; i++) {
   sum += abs(cs_tile_s[sr + i] - cs_tile_t[tr + i]);
  }
  if (sum > max_sum) { return -1.0; }
 }
 return sum * 64.0 / f32(count);
}

@compute @workgroup_size(16, 4, 4)
fn est_search_coarse(
 @builtin(local_invocation_id) lid: vec3<u32>,
 @builtin(workgroup_id) wg: vec3<u32>,
 @builtin(local_invocation_index) li: u32,
 @builtin(subgroup_size) sg_size: u32,
) {
 let grid = vec2<u32>(u32(pc.nb[2].x), u32(pc.nb[2].y));
 let s = pc.local;
 let size = vec2<i32>(i32(pc.nb[0].x), i32(pc.nb[0].y));
 let off = u32(pc.nb[1].x);
 let camera = vec2<f32>(est_unpack(atomicLoad(&out[u32(pc.nb[3].y)]))) / 32.0 / f32(1u << pc.count);
 let centre = vec2<i32>(round(camera));
 let s_origin = vec2<i32>(wg.xy * 4u) * 4 - 2;
 let t_origin = s_origin + centre - 9;
 for (var idx = li; idx < 400u; idx += 256u) {
  let p = s_origin + vec2<i32>(i32(idx % 20u), i32(idx / 20u));
  cs_tile_s[idx] = est_at(s, pc.count, p, size, off);
 }
 for (var idx = li; idx < 1444u; idx += 256u) {
  let p = t_origin + vec2<i32>(i32(idx % 38u), i32(idx / 38u));
  cs_tile_t[idx] = est_at(1u - s, pc.count, p, size, off);
 }
 workgroupBarrier();
 for (var idx = li; idx < 1178u; idx += 256u) {
  let col = idx % 31u;
  let row = idx / 31u;
  let b = row * 38u + col;
  cs_hsum_t[idx] = cs_tile_t[b] + cs_tile_t[b + 1u] + cs_tile_t[b + 2u] + cs_tile_t[b + 3u]
   + cs_tile_t[b + 4u] + cs_tile_t[b + 5u] + cs_tile_t[b + 6u] + cs_tile_t[b + 7u];
 }
 if (li < 16u) {
  let bx_s = (li & 3u) * 4u;
  let by_s = (li >> 2u) * 4u;
  var ss = 0.0;
  for (var j = 0u; j < 8u; j++) {
   let sr = (by_s + j) * 20u + bx_s;
   ss += cs_tile_s[sr] + cs_tile_s[sr + 1u] + cs_tile_s[sr + 2u] + cs_tile_s[sr + 3u]
    + cs_tile_s[sr + 4u] + cs_tile_s[sr + 5u] + cs_tile_s[sr + 6u] + cs_tile_s[sr + 7u];
  }
  cs_sum_s[li] = ss;
 }
 workgroupBarrier();
 for (var idx = li; idx < 841u; idx += 256u) {
  let tx = idx % 29u + 1u;
  let ty = idx / 29u + 1u;
  cs_vsum_t[idx] = cs_hsum_t[ty * 31u + tx] + cs_hsum_t[(ty + 1u) * 31u + tx]
   + cs_hsum_t[(ty + 2u) * 31u + tx] + cs_hsum_t[(ty + 3u) * 31u + tx]
   + cs_hsum_t[(ty + 4u) * 31u + tx] + cs_hsum_t[(ty + 5u) * 31u + tx]
   + cs_hsum_t[(ty + 6u) * 31u + tx] + cs_hsum_t[(ty + 7u) * 31u + tx];
 }
 workgroupBarrier();
 let lxy = lid.yz;
 let blk = lxy.y * 4u + lxy.x;
 let bx = wg.x * 4u + lxy.x;
 let by = wg.y * 4u + lxy.y;
 let in_grid = bx < grid.x && by < grid.y;
 let origin = vec2<i32>(i32(bx), i32(by)) * 4;
 let lands = est_lands(origin, centre);
 let run_search = in_grid && lands;
 let interior_s = all(origin >= vec2<i32>(2)) && all(origin + 6 <= size);
 let sum_s = cs_sum_s[blk];
 var best_cost = 1e30;
 var best_ord = 0xffffffffu;
 for (var base = 0u; base < 289u; base += 16u) {
  let k = base + lid.x;
  if (run_search && k < 289u) {
   let raw = select(select(k, k - 1u, k <= 144u), 144u, k == 0u);
   let ord = select(raw + 1u, 0u, k == 0u);
   let delta = vec2<i32>(i32(raw % 17u) - 8, i32(raw / 17u) - 8);
   let v = centre + delta;
   let d = abs(vec2<f32>(v) - camera);
   let pen = EST_SLOPE * (d.x + d.y);
   if (pen <= best_cost) {
    var skip = false;
    if (interior_s && all(origin + v >= vec2<i32>(2)) && all(origin + v + 6 <= size)) {
     let t_tl = vec2<u32>(vec2<i32>(lxy) * 4 + delta + 8);
     let sum_t = cs_vsum_t[t_tl.y * 29u + t_tl.x];
     if (abs(sum_s - sum_t) + pen - 1e-3 > best_cost) { skip = true; }
    }
    if (!skip) {
     let sad = cs_sad_tile(lxy, origin, v, delta, size, best_cost - pen);
     if (sad >= 0.0) {
      let cost = sad + pen;
      if (cost < best_cost || (cost == best_cost && ord < best_ord)) {
       best_cost = cost;
       best_ord = ord;
      }
     }
    }
   }
  }
  for (var mask = 4u; mask > 0u; mask >>= 1u) {
   let oc = subgroupShuffleXor(best_cost, mask);
   let oo = subgroupShuffleXor(best_ord, mask);
   if (oc < best_cost || (oc == best_cost && oo < best_ord)) {
    best_cost = oc;
    best_ord = oo;
   }
  }
  if (sg_size >= 16u) {
   let oc = subgroupShuffleXor(best_cost, 8u);
   let oo = subgroupShuffleXor(best_ord, 8u);
   if (oc < best_cost || (oc == best_cost && oo < best_ord)) {
    best_cost = oc;
    best_ord = oo;
   }
  }
 }
 if (lid.x == 8u) {
  cs_best_cost[blk] = best_cost;
  cs_best_ord[blk] = best_ord;
 }
 workgroupBarrier();
 if (lid.x != 0u || !in_grid) { return; }
 if (sg_size < 16u) {
  let oc = cs_best_cost[blk];
  let oo = cs_best_ord[blk];
  if (oc < best_cost || (oc == best_cost && oo < best_ord)) {
   best_cost = oc;
   best_ord = oo;
  }
 }
 if (!lands) {
  let still = est_sad(s, origin, vec2<i32>(0)) < EST_STILL;
  let v = select(camera, vec2<f32>(0.0), still);
  let at = u32(pc.nb[1].z) + by * grid.x + bx;
  atomicStore(&out[at], est_pack(vec2<i32>(round(v * 32.0))));
  return;
 }
 let win_ord = best_ord;
 let win_raw = select(win_ord - 1u, 144u, win_ord == 0u);
 let delta = vec2<i32>(i32(win_raw % 17u) - 8, i32(win_raw / 17u) - 8);
 let best = centre + delta;
 let c0 = cs_sad_tile(lxy, origin, best, delta, size, 1e30);
 var f = vec2<f32>(best);
 let l = vec2<f32>(
  cs_sad_tile(lxy, origin, best - vec2<i32>(1, 0), delta - vec2<i32>(1, 0), size, 1e30),
  cs_sad_tile(lxy, origin, best - vec2<i32>(0, 1), delta - vec2<i32>(0, 1), size, 1e30),
 );
 let r = vec2<f32>(
  cs_sad_tile(lxy, origin, best + vec2<i32>(1, 0), delta + vec2<i32>(1, 0), size, 1e30),
  cs_sad_tile(lxy, origin, best + vec2<i32>(0, 1), delta + vec2<i32>(0, 1), size, 1e30),
 );
 let curve = l - 2.0 * c0 + r;
 let off_pic = max(l, r) >= vec2<f32>(1e8);
 let fit = select(clamp(0.5 * (l - r) / max(curve, vec2<f32>(1e-4)), vec2<f32>(-0.5), vec2<f32>(0.5)), vec2<f32>(0.0), off_pic);
 let flat = curve < vec2<f32>(EST_FLAT) & !off_pic;
 let near_camera = abs(camera - f) <= vec2<f32>(2.0);
 f = select(f + fit, select(f + fit, camera, near_camera), flat);
 let at = u32(pc.nb[1].z) + by * grid.x + bx;
 atomicStore(&out[at], est_pack(vec2<i32>(round(f * 32.0))));
}

var<workgroup> es_tile_s: array<f32, 1296>;
var<workgroup> es_tile_t: array<f32, 2304>;
var<workgroup> es_parents: array<vec2<f32>, 36>;

fn est_pen(v: vec2<i32>, pred: vec2<f32>, camera: vec2<f32>) -> f32 {
 let d = abs(vec2<f32>(v) - pred);
 let e = abs(vec2<f32>(v) - camera);
 return EST_SLOPE * min(d.x + d.y, e.x + e.y);
}

fn es_sad(s: u32, lxy: vec2<u32>, origin: vec2<i32>, v: vec2<i32>, cam_i: vec2<i32>, size: vec2<i32>, off: u32, budget: f32) -> f32 {
 let d_cam = v - cam_i;
 let in_t = all(abs(d_cam) <= vec2<i32>(6));
 if (in_t && all(origin >= vec2<i32>(2)) && all(origin + 6 <= size)
  && all(origin + v >= vec2<i32>(2)) && all(origin + v + 6 <= size)) {
  let max_sum = select(1e9, budget + 1e-4, budget < 1e20);
  let sr0 = i32(lxy.y * 4u) * 36 + i32(lxy.x * 4u);
  let tr0 = (i32(lxy.y * 4u) + d_cam.y + 6) * 48 + (i32(lxy.x * 4u) + d_cam.x + 6);
  var sum = 0.0;
  for (var j = 0; j < 8; j++) {
   let sr = sr0 + j * 36;
   let tr = tr0 + j * 48;
   sum += abs(es_tile_s[sr] - es_tile_t[tr])
    + abs(es_tile_s[sr + 1] - es_tile_t[tr + 1])
    + abs(es_tile_s[sr + 2] - es_tile_t[tr + 2])
    + abs(es_tile_s[sr + 3] - es_tile_t[tr + 3])
    + abs(es_tile_s[sr + 4] - es_tile_t[tr + 4])
    + abs(es_tile_s[sr + 5] - es_tile_t[tr + 5])
    + abs(es_tile_s[sr + 6] - es_tile_t[tr + 6])
    + abs(es_tile_s[sr + 7] - es_tile_t[tr + 7]);
   if ((j & 1) == 1 && sum > max_sum) { return -1.0; }
  }
  return sum;
 }
 let lo = max(vec2<i32>(-2), max(-origin, -(origin + v)));
 let hi = min(vec2<i32>(6), min(size - origin, size - (origin + v)));
 let dims = max(hi - lo, vec2<i32>(0));
 let count = dims.x * dims.y;
 if (count < 16) { return 1e9; }
 let max_sum = select(1e9, budget * (f32(count) / 64.0) + 1e-4, budget < 1e20);
 let s_base = vec2<i32>(lxy) * 4 + 2;
 var sum = 0.0;
 if (in_t) {
  let t_base = s_base + d_cam + 6;
  for (var j = lo.y; j < hi.y; j++) {
   let sr = (s_base.y + j) * 36 + s_base.x;
   let tr = (t_base.y + j) * 48 + t_base.x;
   for (var i = lo.x; i < hi.x; i++) {
    sum += abs(es_tile_s[sr + i] - es_tile_t[tr + i]);
   }
   if (sum > max_sum) { return -1.0; }
  }
 } else {
  for (var j = lo.y; j < hi.y; j++) {
   let sr = (s_base.y + j) * 36 + s_base.x;
   for (var i = lo.x; i < hi.x; i++) {
    let p = origin + vec2<i32>(i, j) + v;
    sum += abs(es_tile_s[sr + i] - est_at(1u - s, pc.count, p, size, off));
   }
   if (sum > max_sum) { return -1.0; }
  }
 }
 return sum * 64.0 / f32(count);
}

// Every level keeps its vectors to a fraction (S10.5): a camera of 2 pixels is a quarter pixel
// three levels up, and rounding it there would lose it for good.
@compute @workgroup_size(8, 8)
fn est_search(
 @builtin(global_invocation_id) id: vec3<u32>,
 @builtin(local_invocation_id) lid: vec3<u32>,
 @builtin(workgroup_id) wg: vec3<u32>,
 @builtin(local_invocation_index) li: u32,
) {
 let grid = vec2<u32>(u32(pc.nb[2].x), u32(pc.nb[2].y));
 let s = pc.local;
 let size = vec2<i32>(i32(pc.nb[0].x), i32(pc.nb[0].y));
 let off = u32(pc.nb[1].x);
 let camera = vec2<f32>(est_unpack(atomicLoad(&out[u32(pc.nb[3].y)]))) / 32.0 / f32(1u << pc.count);
 let cam_i = vec2<i32>(round(camera));
 let s_origin = vec2<i32>(wg.xy * 8u) * 4 - 2;
 let t_origin = s_origin + cam_i - 6;
 for (var idx = li; idx < 1296u; idx += 64u) {
  let p = s_origin + vec2<i32>(i32(idx % 36u), i32(idx / 36u));
  es_tile_s[idx] = est_at(s, pc.count, p, size, off);
 }
 for (var idx = li; idx < 2304u; idx += 64u) {
  let p = t_origin + vec2<i32>(i32(idx % 48u), i32(idx / 48u));
  es_tile_t[idx] = est_at(1u - s, pc.count, p, size, off);
 }
 let pgrid = vec2<i32>(i32(pc.nb[2].z), i32(pc.nb[2].w));
 let poff = u32(pc.nb[1].y);
 if (li < 36u) {
  let pc_xy = vec2<i32>(i32(wg.x * 4u) + i32(li % 6u) - 1, i32(wg.y * 4u) + i32(li / 6u) - 1);
  es_parents[li] = est_parent(pc_xy, pgrid, poff);
 }
 workgroupBarrier();
 if (id.x >= grid.x || id.y >= grid.y) { return; }
 let origin = vec2<i32>(id.xy) * 4;
 if (!est_lands(origin, cam_i)) {
  let zero_sad = es_sad(s, lid.xy, origin, vec2<i32>(0), cam_i, size, off, 1e30);
  let still = zero_sad < EST_STILL;
  let v = select(camera, vec2<f32>(0.0), still);
  let at = u32(pc.nb[1].z) + id.y * grid.x + id.x;
  atomicStore(&out[at], est_pack(vec2<i32>(round(v * 32.0))));
  return;
 }
 let p_lx = lid.x / 2u + 1u;
 let p_ly = lid.y / 2u + 1u;
 let pred = es_parents[p_ly * 6u + p_lx];
 var best = vec2<i32>(round(pred));
 var best_sad = es_sad(s, lid.xy, origin, best, cam_i, size, off, 1e30);
 var lowest = best_sad + est_pen(best, pred, camera);
 let origin_c = best;
 var seen_lo = 1u << 27u;
 var seen_hi = 0u;
 var card = vec4<f32>(-1.0);
 var centre = best;
 var centre_sad = best_sad;
 if (!(lowest == 0.0 && all(best == cam_i))) {
  for (var y = -1; y <= 1; y++) {
   for (var x = -1; x <= 1; x++) {
    if (x == 0 && y == 0) { continue; }
    let c = vec2<i32>(round(es_parents[u32(i32(p_ly) + y) * 6u + u32(i32(p_lx) + x)]));
    let sd = c - origin_c + 3;
    var dup = false;
    if (all(sd >= vec2<i32>(0)) && all(sd < vec2<i32>(8))) {
     let bit = u32(sd.y * 8 + sd.x);
     if (bit < 32u) {
      let m = 1u << bit;
      dup = (seen_lo & m) != 0u;
      seen_lo |= m;
     } else {
      let m = 1u << (bit - 32u);
      dup = (seen_hi & m) != 0u;
      seen_hi |= m;
     }
    }
    if (dup) { continue; }
    let pen = est_pen(c, pred, camera);
    if (pen < lowest) {
     let sad = es_sad(s, lid.xy, origin, c, cam_i, size, off, lowest - pen);
     if (sad >= 0.0) {
      let cost = sad + pen;
      if (cost < lowest) { lowest = cost; best = c; best_sad = sad; }
     }
    }
   }
  }
  {
   let c = vec2<i32>(0);
   let sd = c - origin_c + 3;
   var dup = false;
   if (all(sd >= vec2<i32>(0)) && all(sd < vec2<i32>(8))) {
    let bit = u32(sd.y * 8 + sd.x);
    if (bit < 32u) {
     let m = 1u << bit;
     dup = (seen_lo & m) != 0u;
     seen_lo |= m;
    } else {
     let m = 1u << (bit - 32u);
     dup = (seen_hi & m) != 0u;
     seen_hi |= m;
    }
   }
   if (!dup) {
    let pen = est_pen(c, pred, camera);
    if (pen < lowest) {
     let sad = es_sad(s, lid.xy, origin, c, cam_i, size, off, lowest - pen);
     if (sad >= 0.0) {
      let cost = sad + pen;
      if (cost < lowest) { lowest = cost; best = c; best_sad = sad; }
     }
    }
   }
  }
  centre = best;
  if (any(cam_i != centre)) {
   let sd = cam_i - origin_c + 3;
   if (all(sd >= vec2<i32>(0)) && all(sd < vec2<i32>(8))) {
    let bit = u32(sd.y * 8 + sd.x);
    if (bit < 32u) { seen_lo |= 1u << bit; } else { seen_hi |= 1u << (bit - 32u); }
   }
   let cam_pen = est_pen(cam_i, pred, camera);
   if (cam_pen <= lowest) {
    let cam_sad = es_sad(s, lid.xy, origin, cam_i, cam_i, size, off, lowest - cam_pen);
    if (cam_sad >= 0.0) {
     let cam_cost = cam_sad + cam_pen;
     if (cam_cost <= lowest) { lowest = cam_cost; best = cam_i; best_sad = cam_sad; }
    }
   }
  }
  centre_sad = select(-1.0, best_sad, all(best == centre));
  for (var y = -1; y <= 1; y++) {
   for (var x = -1; x <= 1; x++) {
    if (x == 0 && y == 0) { continue; }
    let c = centre + vec2<i32>(x, y);
    if (all(c == cam_i)) { continue; }
    let sd = c - origin_c + 3;
    if (all(sd >= vec2<i32>(0)) && all(sd < vec2<i32>(8))) {
     let bit = u32(sd.y * 8 + sd.x);
     let seen = select((seen_hi & (1u << (bit - 32u))) != 0u, (seen_lo & (1u << bit)) != 0u, bit < 32u);
     if (seen) { continue; }
    }
    let pen = est_pen(c, pred, camera);
    if (pen < lowest) {
     let sad = es_sad(s, lid.xy, origin, c, cam_i, size, off, lowest - pen);
     if (sad >= 0.0) {
      if (y == 0 && x == -1) { card.x = sad; }
      else if (y == 0 && x == 1) { card.y = sad; }
      else if (x == 0 && y == -1) { card.z = sad; }
      else if (x == 0 && y == 1) { card.w = sad; }
      let cost = sad + pen;
      if (cost < lowest) { lowest = cost; best = c; best_sad = sad; }
     }
    }
   }
  }
  for (var y = -2; y <= 2; y++) {
   for (var x = -2; x <= 2; x++) {
    if (abs(x) <= 1 && abs(y) <= 1) { continue; }
    let c = centre + vec2<i32>(x, y);
    if (all(c == cam_i)) { continue; }
    let sd = c - origin_c + 3;
    if (all(sd >= vec2<i32>(0)) && all(sd < vec2<i32>(8))) {
     let bit = u32(sd.y * 8 + sd.x);
     let seen = select((seen_hi & (1u << (bit - 32u))) != 0u, (seen_lo & (1u << bit)) != 0u, bit < 32u);
     if (seen) { continue; }
    }
    let pen = est_pen(c, pred, camera);
    if (pen < lowest) {
     let sad = es_sad(s, lid.xy, origin, c, cam_i, size, off, lowest - pen);
     if (sad >= 0.0) {
      let cost = sad + pen;
      if (cost < lowest) { lowest = cost; best = c; best_sad = sad; }
     }
    }
   }
  }
 }
 // A parabola through the costs either side places the vector to a fraction; where the picture
 // says nothing along an axis (an edge parallel to it), the camera's motion (else the parent's)
 // stands there: that axis matches equally well everywhere.
 let c0 = best_sad;
 var f = vec2<f32>(best);
 let diff_best = best - centre;
 var lx = -1.0;
 var ly = -1.0;
 var rx = -1.0;
 var ry = -1.0;
 if (all(diff_best == vec2<i32>(0))) {
  lx = card.x; rx = card.y; ly = card.z; ry = card.w;
 } else if (diff_best.x == 1 && diff_best.y == 0) {
  lx = centre_sad;
 } else if (diff_best.x == -1 && diff_best.y == 0) {
  rx = centre_sad;
 } else if (diff_best.x == 0 && diff_best.y == 1) {
  ly = centre_sad;
 } else if (diff_best.x == 0 && diff_best.y == -1) {
  ry = centre_sad;
 }
 if (lx < 0.0) { lx = es_sad(s, lid.xy, origin, best - vec2<i32>(1, 0), cam_i, size, off, 1e30); }
 if (ly < 0.0) { ly = es_sad(s, lid.xy, origin, best - vec2<i32>(0, 1), cam_i, size, off, 1e30); }
 if (rx < 0.0) { rx = es_sad(s, lid.xy, origin, best + vec2<i32>(1, 0), cam_i, size, off, 1e30); }
 if (ry < 0.0) { ry = es_sad(s, lid.xy, origin, best + vec2<i32>(0, 1), cam_i, size, off, 1e30); }
 let l = vec2<f32>(lx, ly);
 let r = vec2<f32>(rx, ry);
 let curve = l - 2.0 * c0 + r;
 // A neighbour off the picture (1e9) has no cost to fit: that axis stays whole.
 let off_pic = max(l, r) >= vec2<f32>(1e8);
 let fit = select(clamp(0.5 * (l - r) / max(curve, vec2<f32>(1e-4)), vec2<f32>(-0.5), vec2<f32>(0.5)), vec2<f32>(0.0), off_pic);
 let flat = curve < vec2<f32>(EST_FLAT) & !off_pic;
 let near_camera = abs(camera - f) <= vec2<f32>(2.0);
 let near_parent = abs(pred - f) <= vec2<f32>(1.0);
 let fallback = select(f + fit, select(pred, camera, near_camera), near_camera | near_parent);
 f = select(f + fit, fallback, flat);
 let at = u32(pc.nb[1].z) + id.y * grid.x + id.x;
 atomicStore(&out[at], est_pack(vec2<i32>(round(f * 32.0))));
}

var<workgroup> l0_tile_s: array<u32, 612>;
var<workgroup> l0_tile_t: array<u32, 960>;
var<workgroup> l0_parents: array<vec2<f32>, 60>;

fn l0_tex_u8(img: u32, q: vec2<i32>, size: vec2<i32>) -> u32 {
 let c = clamp(q, vec2<i32>(0), size - 1);
 var v: f32;
 if (img == 0u) { v = textureLoad(n1_y, c, 0).x; } else { v = textureLoad(n2_y, c, 0).x; }
 return u32(round(v * 255.0));
}

fn u8x4_sad(a: u32, b: u32) -> i32 {
 return abs(i32(a & 255u) - i32(b & 255u))
  + abs(i32((a >> 8u) & 255u) - i32((b >> 8u) & 255u))
  + abs(i32((a >> 16u) & 255u) - i32((b >> 16u) & 255u))
  + abs(i32(a >> 24u) - i32(b >> 24u));
}

fn l0_sad(s: u32, lxy: vec2<u32>, origin: vec2<i32>, v: vec2<i32>, cam_i: vec2<i32>, size: vec2<i32>, budget: f32) -> f32 {
 let d_cam = v - cam_i;
 let in_t = all(abs(d_cam) <= vec2<i32>(6));
 if (in_t && all(origin >= vec2<i32>(2)) && all(origin + 6 <= size)
  && all(origin + v >= vec2<i32>(2)) && all(origin + v + 6 <= size)) {
  let max_sum_i = select(1000000, i32(ceil(budget * 255.0 + 0.03)), budget < 1e20);
  let tx = i32(lxy.x) * 4 + d_cam.x + 6;
  let twx = u32(tx) >> 2u;
  let rem = u32(tx) & 3u;
  let ty0 = u32(i32(lxy.y) * 4 + d_cam.y + 6);
  let sy0 = lxy.y * 4u;
  var sum_i = 0;
  if (rem == 0u) {
   var sr = sy0 * 17u + lxy.x;
   var tr = ty0 * 20u + twx;
   for (var j = 0u; j < 4u; j++) {
    sum_i += u8x4_sad(l0_tile_s[sr], l0_tile_t[tr])
           + u8x4_sad(l0_tile_s[sr + 1u], l0_tile_t[tr + 1u])
           + u8x4_sad(l0_tile_s[sr + 17u], l0_tile_t[tr + 20u])
           + u8x4_sad(l0_tile_s[sr + 18u], l0_tile_t[tr + 21u]);
    if (sum_i > max_sum_i) { return -1.0; }
    sr += 34u;
    tr += 40u;
   }
  } else {
   let sh = rem * 8u;
   let inv = 32u - sh;
   var sr = sy0 * 17u + lxy.x;
   var tr = ty0 * 20u + twx;
   for (var j = 0u; j < 4u; j++) {
    let w0 = l0_tile_t[tr];
    let w1 = l0_tile_t[tr + 1u];
    let w2 = l0_tile_t[tr + 2u];
    let t0 = (w0 >> sh) | (w1 << inv);
    let t1 = (w1 >> sh) | (w2 << inv);
    let u0 = l0_tile_t[tr + 20u];
    let u1 = l0_tile_t[tr + 21u];
    let u2 = l0_tile_t[tr + 22u];
    let q0 = (u0 >> sh) | (u1 << inv);
    let q1 = (u1 >> sh) | (u2 << inv);
    sum_i += u8x4_sad(l0_tile_s[sr], t0) + u8x4_sad(l0_tile_s[sr + 1u], t1)
           + u8x4_sad(l0_tile_s[sr + 17u], q0) + u8x4_sad(l0_tile_s[sr + 18u], q1);
    if (sum_i > max_sum_i) { return -1.0; }
    sr += 34u;
    tr += 40u;
   }
  }
  return f32(sum_i) / 255.0;
 }
 let lo = max(vec2<i32>(-2), max(-origin, -(origin + v)));
 let hi = min(vec2<i32>(6), min(size - origin, size - (origin + v)));
 let dims = max(hi - lo, vec2<i32>(0));
 let count = dims.x * dims.y;
 if (count < 16) { return 1e9; }
 let max_sum_i = select(1000000, i32(ceil(budget * (f32(count) * 255.0 / 64.0) + 0.03)), budget < 1e20);
 let s_base = vec2<i32>(lxy) * 4 + 2;
 var sum_i = 0;
 if (in_t) {
  let t_base = s_base + d_cam + 6;
  for (var j = lo.y; j < hi.y; j++) {
   let sr = u32(s_base.y + j) * 17u;
   let tr = u32(t_base.y + j) * 20u;
   for (var i = lo.x; i < hi.x; i++) {
    let sx = u32(s_base.x + i);
    let tx = u32(t_base.x + i);
    let sw = l0_tile_s[sr + (sx >> 2u)];
    let tw = l0_tile_t[tr + (tx >> 2u)];
    let sv = i32((sw >> ((sx & 3u) * 8u)) & 255u);
    let tv = i32((tw >> ((tx & 3u) * 8u)) & 255u);
    sum_i += abs(sv - tv);
   }
   if (sum_i > max_sum_i) { return -1.0; }
  }
 } else {
  for (var j = lo.y; j < hi.y; j++) {
   let sr = u32(s_base.y + j) * 17u;
   for (var i = lo.x; i < hi.x; i++) {
    let sx = u32(s_base.x + i);
    let sw = l0_tile_s[sr + (sx >> 2u)];
    let sv = i32((sw >> ((sx & 3u) * 8u)) & 255u);
    let p = origin + vec2<i32>(i, j) + v;
    let tv = i32(l0_tex_u8(1u - s, p, size));
    sum_i += abs(sv - tv);
   }
   if (sum_i > max_sum_i) { return -1.0; }
  }
 }
 return f32(sum_i) * 64.0 / (255.0 * f32(count));
}

@compute @workgroup_size(16, 8)
fn est_search_l0(
 @builtin(global_invocation_id) id: vec3<u32>,
 @builtin(local_invocation_id) lid: vec3<u32>,
 @builtin(workgroup_id) wg: vec3<u32>,
 @builtin(local_invocation_index) li: u32,
) {
 let grid = vec2<u32>(u32(pc.nb[2].x), u32(pc.nb[2].y));
 let s = pc.local;
 let size = vec2<i32>(i32(pc.nb[0].x), i32(pc.nb[0].y));
 let camera = vec2<f32>(est_unpack(atomicLoad(&out[u32(pc.nb[3].y)]))) / 32.0;
 let cam_i = vec2<i32>(round(camera));
 let s_origin = vec2<i32>(wg.xy * vec2<u32>(16u, 8u)) * 4 - 2;
 let t_origin = s_origin + cam_i - 6;
 for (var idx = li; idx < 612u; idx += 128u) {
  let wx = idx % 17u;
  let ty = idx / 17u;
  let px0 = s_origin.x + i32(wx * 4u);
  let py = s_origin.y + i32(ty);
  var w = 0u;
  for (var k = 0u; k < 4u; k++) {
   w |= l0_tex_u8(s, vec2<i32>(px0 + i32(k), py), size) << (k * 8u);
  }
  l0_tile_s[idx] = w;
 }
 for (var idx = li; idx < 960u; idx += 128u) {
  let wx = idx % 20u;
  let ty = idx / 20u;
  let px0 = t_origin.x + i32(wx * 4u);
  let py = t_origin.y + i32(ty);
  var w = 0u;
  for (var k = 0u; k < 4u; k++) {
   w |= l0_tex_u8(1u - s, vec2<i32>(px0 + i32(k), py), size) << (k * 8u);
  }
  l0_tile_t[idx] = w;
 }
 let pgrid = vec2<i32>(i32(pc.nb[2].z), i32(pc.nb[2].w));
 let poff = u32(pc.nb[1].y);
 if (li < 60u) {
  let pc_xy = vec2<i32>(i32(wg.x * 8u) + i32(li % 10u) - 1, i32(wg.y * 4u) + i32(li / 10u) - 1);
  l0_parents[li] = est_parent(pc_xy, pgrid, poff);
 }
 workgroupBarrier();
 if (id.x >= grid.x || id.y >= grid.y) { return; }
 let origin = vec2<i32>(id.xy) * 4;
 if (!est_lands(origin, cam_i)) {
  let zero_sad = l0_sad(s, lid.xy, origin, vec2<i32>(0), cam_i, size, 1e30);
  let still = zero_sad < EST_STILL;
  let v = select(camera, vec2<f32>(0.0), still);
  let vv = vec2<i32>(round(v * 32.0));
  if (s == 0u) { textureStore(target_flow0, vec2<i32>(id.xy), vec4<i32>(vv, 0, 0)); }
  else { textureStore(target_flow1, vec2<i32>(id.xy), vec4<i32>(vv, 0, 0)); }
  return;
 }
 let p_lx = lid.x / 2u + 1u;
 let p_ly = lid.y / 2u + 1u;
 let pred = l0_parents[p_ly * 10u + p_lx];
 var best = vec2<i32>(round(pred));
 var best_sad = l0_sad(s, lid.xy, origin, best, cam_i, size, 1e30);
 var lowest = best_sad + est_pen(best, pred, camera);
 let origin_c = best;
 var seen_lo = 1u << 27u;
 var seen_hi = 0u;
 var card = vec4<f32>(-1.0);
 var centre = best;
 var centre_sad = best_sad;
 if (!(lowest == 0.0 && all(best == cam_i))) {
  for (var y = -1; y <= 1; y++) {
   for (var x = -1; x <= 1; x++) {
    if (x == 0 && y == 0) { continue; }
    let c = vec2<i32>(round(l0_parents[u32(i32(p_ly) + y) * 10u + u32(i32(p_lx) + x)]));
    let sd = c - origin_c + 3;
    var dup = false;
    if (all(sd >= vec2<i32>(0)) && all(sd < vec2<i32>(8))) {
     let bit = u32(sd.y * 8 + sd.x);
     if (bit < 32u) {
      let m = 1u << bit;
      dup = (seen_lo & m) != 0u;
      seen_lo |= m;
     } else {
      let m = 1u << (bit - 32u);
      dup = (seen_hi & m) != 0u;
      seen_hi |= m;
     }
    }
    if (dup) { continue; }
    let pen = est_pen(c, pred, camera);
    if (pen < lowest) {
     let sad = l0_sad(s, lid.xy, origin, c, cam_i, size, lowest - pen);
     if (sad >= 0.0) {
      let cost = sad + pen;
      if (cost < lowest) { lowest = cost; best = c; best_sad = sad; }
     }
    }
   }
  }
  {
   let c = vec2<i32>(0);
   let sd = c - origin_c + 3;
   var dup = false;
   if (all(sd >= vec2<i32>(0)) && all(sd < vec2<i32>(8))) {
    let bit = u32(sd.y * 8 + sd.x);
    if (bit < 32u) {
     let m = 1u << bit;
     dup = (seen_lo & m) != 0u;
     seen_lo |= m;
    } else {
     let m = 1u << (bit - 32u);
     dup = (seen_hi & m) != 0u;
     seen_hi |= m;
    }
   }
   if (!dup) {
    let pen = est_pen(c, pred, camera);
    if (pen < lowest) {
     let sad = l0_sad(s, lid.xy, origin, c, cam_i, size, lowest - pen);
     if (sad >= 0.0) {
      let cost = sad + pen;
      if (cost < lowest) { lowest = cost; best = c; best_sad = sad; }
     }
    }
   }
  }
  centre = best;
  if (any(cam_i != centre)) {
   let sd = cam_i - origin_c + 3;
   if (all(sd >= vec2<i32>(0)) && all(sd < vec2<i32>(8))) {
    let bit = u32(sd.y * 8 + sd.x);
    if (bit < 32u) { seen_lo |= 1u << bit; } else { seen_hi |= 1u << (bit - 32u); }
   }
   let cam_pen = est_pen(cam_i, pred, camera);
   if (cam_pen <= lowest) {
    let cam_sad = l0_sad(s, lid.xy, origin, cam_i, cam_i, size, lowest - cam_pen);
    if (cam_sad >= 0.0) {
     let cam_cost = cam_sad + cam_pen;
     if (cam_cost <= lowest) { lowest = cam_cost; best = cam_i; best_sad = cam_sad; }
    }
   }
  }
  centre_sad = select(-1.0, best_sad, all(best == centre));
  for (var y = -1; y <= 1; y++) {
   for (var x = -1; x <= 1; x++) {
    if (x == 0 && y == 0) { continue; }
    let c = centre + vec2<i32>(x, y);
    if (all(c == cam_i)) { continue; }
    let sd = c - origin_c + 3;
    if (all(sd >= vec2<i32>(0)) && all(sd < vec2<i32>(8))) {
     let bit = u32(sd.y * 8 + sd.x);
     let seen = select((seen_hi & (1u << (bit - 32u))) != 0u, (seen_lo & (1u << bit)) != 0u, bit < 32u);
     if (seen) { continue; }
    }
    let pen = est_pen(c, pred, camera);
    if (pen < lowest) {
     let sad = l0_sad(s, lid.xy, origin, c, cam_i, size, lowest - pen);
     if (sad >= 0.0) {
      if (y == 0 && x == -1) { card.x = sad; }
      else if (y == 0 && x == 1) { card.y = sad; }
      else if (x == 0 && y == -1) { card.z = sad; }
      else if (x == 0 && y == 1) { card.w = sad; }
      let cost = sad + pen;
      if (cost < lowest) { lowest = cost; best = c; best_sad = sad; }
     }
    }
   }
  }
  for (var y = -2; y <= 2; y++) {
   for (var x = -2; x <= 2; x++) {
    if (abs(x) <= 1 && abs(y) <= 1) { continue; }
    let c = centre + vec2<i32>(x, y);
    if (all(c == cam_i)) { continue; }
    let sd = c - origin_c + 3;
    if (all(sd >= vec2<i32>(0)) && all(sd < vec2<i32>(8))) {
     let bit = u32(sd.y * 8 + sd.x);
     let seen = select((seen_hi & (1u << (bit - 32u))) != 0u, (seen_lo & (1u << bit)) != 0u, bit < 32u);
     if (seen) { continue; }
    }
    let pen = est_pen(c, pred, camera);
    if (pen < lowest) {
     let sad = l0_sad(s, lid.xy, origin, c, cam_i, size, lowest - pen);
     if (sad >= 0.0) {
      let cost = sad + pen;
      if (cost < lowest) { lowest = cost; best = c; best_sad = sad; }
     }
    }
   }
  }
 }
 let c0 = best_sad;
 var f = vec2<f32>(best);
 let diff_best = best - centre;
 var lx = -1.0;
 var ly = -1.0;
 var rx = -1.0;
 var ry = -1.0;
 if (all(diff_best == vec2<i32>(0))) {
  lx = card.x; rx = card.y; ly = card.z; ry = card.w;
 } else if (diff_best.x == 1 && diff_best.y == 0) {
  lx = centre_sad;
 } else if (diff_best.x == -1 && diff_best.y == 0) {
  rx = centre_sad;
 } else if (diff_best.x == 0 && diff_best.y == 1) {
  ly = centre_sad;
 } else if (diff_best.x == 0 && diff_best.y == -1) {
  ry = centre_sad;
 }
 if (lx < 0.0) { lx = l0_sad(s, lid.xy, origin, best - vec2<i32>(1, 0), cam_i, size, 1e30); }
 if (ly < 0.0) { ly = l0_sad(s, lid.xy, origin, best - vec2<i32>(0, 1), cam_i, size, 1e30); }
 if (rx < 0.0) { rx = l0_sad(s, lid.xy, origin, best + vec2<i32>(1, 0), cam_i, size, 1e30); }
 if (ry < 0.0) { ry = l0_sad(s, lid.xy, origin, best + vec2<i32>(0, 1), cam_i, size, 1e30); }
 let l = vec2<f32>(lx, ly);
 let r = vec2<f32>(rx, ry);
 let curve = l - 2.0 * c0 + r;
 let off_pic = max(l, r) >= vec2<f32>(1e8);
 let fit = select(clamp(0.5 * (l - r) / max(curve, vec2<f32>(1e-4)), vec2<f32>(-0.5), vec2<f32>(0.5)), vec2<f32>(0.0), off_pic);
 let flat = curve < vec2<f32>(EST_FLAT) & !off_pic;
 let near_camera = abs(camera - f) <= vec2<f32>(2.0);
 let near_parent = abs(pred - f) <= vec2<f32>(1.0);
 let fallback = select(f + fit, select(pred, camera, near_camera), near_camera | near_parent);
 f = select(f + fit, fallback, flat);
 let vv = vec2<i32>(round(f * 32.0));
 if (s == 0u) { textureStore(target_flow0, vec2<i32>(id.xy), vec4<i32>(vv, 0, 0)); }
 else { textureStore(target_flow1, vec2<i32>(id.xy), vec4<i32>(vv, 0, 0)); }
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
 let q_idx = q.y * grid2.x + q.x;
 let v2_f = est_unpack(atomicLoad(&out[u32(pc.nb[1].y) + q_idx]));
 let v0_f = clamp(v2_f * 4, vec2<i32>(-32767), vec2<i32>(32767));
 textureStore(target_flow0, vec2<i32>(id.xy), vec4<i32>(v0_f, 0, 0));
 let v2_b = est_unpack(atomicLoad(&out[u32(pc.nb[1].z) + q_idx]));
 let v0_b = clamp(v2_b * 4, vec2<i32>(-32767), vec2<i32>(32767));
 textureStore(target_flow1, vec2<i32>(id.xy), vec4<i32>(v0_b, 0, 0));
}

// The camera by the whole picture, as a viewer judges it: spatial 16x16 tiles × 16-candidate chunks
// accumulate into fixed-point u32 sums in `out[sums..]`.
var<workgroup> global_tile_b: array<f32, 3844>;
var<workgroup> global_sums4: array<vec4<f32>, 32>;
// CamFlow's first search spans +/-64 source pixels with 4 px spacing near
// zero and 8 px outside. Tile width is at most 30 + 2 * 16 = 62.
fn est_offset(q: i32) -> i32 {
 return select(q, q + sign(q) * max(abs(q) - 4, 0), pc.count == 2u);
}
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
fn est_global(
 @builtin(workgroup_id) wg: vec3<u32>,
 @builtin(local_invocation_index) li: u32,
 @builtin(subgroup_invocation_id) sg_li: u32,
 @builtin(subgroup_size) sg_size: u32,
) {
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
 // Use the entire overlap for CamFlow. A central window or gaps between
 // tiles can hide a whole credit line. Stagger the sampling phase across
 // rows and columns so a periodic stroke cannot fall between all samples.
 let wide = pc.nb[0].z > 0.5;
 let span = select(15 * step + 1, select(16 * step, 30, step == 2), wide);
 let tile = select(lo, vec2<i32>(0), wide) + vec2<i32>(wg.xy) * 16 * step;
 let local = vec2<i32>(i32(lx), i32(ly));
 var offset = local * step;
 if (wide) { offset = min(offset + local.yx % vec2<i32>(step), vec2<i32>(span - 1)); }
 let p = tile + offset;
 var in_bounds = gx < cols && gy < rows;
 if (wide) { in_bounds = est_inside(p, size) && est_inside(p + centre, size); }
 let a_val = select(0.0, est_at(0u, pc.count, p, size, off), in_bounds);

 let halo = est_offset(r);
 let b_origin = tile + centre - halo;
 let bw = span + 2 * halo;
 let b_total = u32(bw * bw);
 for (var idx = li; idx < b_total; idx += 256u) {
  let bx = i32(idx) % bw;
  let by = i32(idx) / bw;
  global_tile_b[idx] = est_at(1u, pc.count, b_origin + vec2<i32>(bx, by), size, off);
 }
 workgroupBarrier();

 let cands_per_wg = max(u32(pc.nb[2].w), 16u);
 let wg_base = wg.z * cands_per_wg;
 let wg_end = min(wg_base + cands_per_wg, num_cands);
 let still_cand = u32(side * side);
 for (var base_c = wg_base; base_c < wg_end; base_c += 4u) {
  var v0 = 0.0;
  var v1 = 0.0;
  var v2 = 0.0;
  var v3 = 0.0;
  if (in_bounds) {
   if (base_c < wg_end) {
    let is_still = base_c == still_cand;
    let ox = select(i32(base_c) % side - r, 0, is_still);
    let oy = select(i32(base_c) / side - r, 0, is_still);
    let b_val = global_tile_b[(offset.y + est_offset(oy) + halo) * bw + (offset.x + est_offset(ox) + halo)];
    v0 = min(abs(a_val - b_val), clip);
   }
   let c1 = base_c + 1u;
   if (c1 < wg_end) {
    let is_still = c1 == still_cand;
    let ox = select(i32(c1) % side - r, 0, is_still);
    let oy = select(i32(c1) / side - r, 0, is_still);
    let b_val = global_tile_b[(offset.y + est_offset(oy) + halo) * bw + (offset.x + est_offset(ox) + halo)];
    v1 = min(abs(a_val - b_val), clip);
   }
   let c2 = base_c + 2u;
   if (c2 < wg_end) {
    let is_still = c2 == still_cand;
    let ox = select(i32(c2) % side - r, 0, is_still);
    let oy = select(i32(c2) / side - r, 0, is_still);
    let b_val = global_tile_b[(offset.y + est_offset(oy) + halo) * bw + (offset.x + est_offset(ox) + halo)];
    v2 = min(abs(a_val - b_val), clip);
   }
   let c3 = base_c + 3u;
   if (c3 < wg_end) {
    let is_still = c3 == still_cand;
    let ox = select(i32(c3) % side - r, 0, is_still);
    let oy = select(i32(c3) / side - r, 0, is_still);
    let b_val = global_tile_b[(offset.y + est_offset(oy) + halo) * bw + (offset.x + est_offset(ox) + halo)];
    v3 = min(abs(a_val - b_val), clip);
   }
  }
  let wsum = subgroupAdd(vec4<f32>(v0, v1, v2, v3));
  if (sg_li == 0u) { global_sums4[li / sg_size] = wsum; }
  workgroupBarrier();
  if (li < 4u) {
   let cand = base_c + li;
   if (cand < wg_end) {
    let num_sg = (256u + sg_size - 1u) / sg_size;
    var sum = 0.0;
    for (var k = 0u; k < num_sg; k++) { sum += global_sums4[k][li]; }
    let q = u32(round(sum * 4096.0));
    if (q > 0u) { atomicAdd(&out[u32(pc.nb[1].z) + cand], q); }
   }
  }
  workgroupBarrier();
 }
}
// The lowest of `est_global`'s means, placed to a fraction by a parabola on each axis, becomes the
// camera (same push constants); the backward camera, the word after, is its opposite.
var<workgroup> ep_val: array<u32, 64>;
var<workgroup> ep_idx: array<u32, 64>;
@compute @workgroup_size(64)
fn est_pick(@builtin(local_invocation_index) li: u32) {
 let r = i32(pc.nb[2].x);
 let side = 2 * r + 1;
 let total = u32(side * side);
 let sums = u32(pc.nb[1].z);
 let size = vec2<i32>(i32(pc.nb[0].x), i32(pc.nb[0].y));
 let step = i32(pc.nb[2].y);
 let divisor = select(2, 1, pc.nb[0].z > 0.5);
 let n = f32(max(size.x / divisor / step, 1) * max(size.y / divisor / step, 1));
 var my_val = 0xffffffffu;
 var my_idx = 0u;
 for (var i = li; i < total; i += 64u) {
  let v = atomicLoad(&out[sums + i]);
  if (v < my_val) { my_val = v; my_idx = i; }
 }
 ep_val[li] = my_val;
 ep_idx[li] = my_idx;
 workgroupBarrier();
 for (var stride = 32u; stride > 0u; stride >>= 1u) {
  if (li < stride) {
   let ov = ep_val[li + stride];
   let oi = ep_idx[li + stride];
   if (ov < ep_val[li] || (ov == ep_val[li] && oi < ep_idx[li])) {
    ep_val[li] = ov;
    ep_idx[li] = oi;
   }
  }
  workgroupBarrier();
 }
 if (li == 0u) {
  // A flat match must not bias every refinement towards the top left.
  let best_i = select(i32(ep_idx[0]), i32(total / 2u), atomicLoad(&out[sums + total / 2u]) == ep_val[0]);
  let best = vec2<i32>(best_i % side, best_i / side);
  let lowest = f32(ep_val[0]) / (4096.0 * n);
  var f = vec2<f32>(best - r);
  if (best.x > 0 && best.x < side - 1) {
   f.x += est_fit(est_mean(sums, side, best - vec2<i32>(1, 0), n), lowest, est_mean(sums, side, best + vec2<i32>(1, 0), n));
  }
  if (best.y > 0 && best.y < side - 1) {
   f.y += est_fit(est_mean(sums, side, best - vec2<i32>(0, 1), n), lowest, est_mean(sums, side, best + vec2<i32>(0, 1), n));
  }
  if (pc.count == 2u) {
   f += sign(f) * max(abs(f) - 4.0, vec2<f32>(0.0));
  }
  var camera = (vec2<f32>(est_centre(pc.count)) + f) * f32(1u << pc.count);
  // Drawings animated over a still camera leave a shallow best match elsewhere: on the first,
  // coarsest search (grain smoothed away there, so a real pan wins by far) a camera off standing
  // still must beat it by a clear margin.
  let moved = any(est_centre(pc.count) + best - r != vec2<i32>(0));
  if (pc.nb[2].z > 0.5 && moved && lowest >= EST_STILL_GAIN * est_mean(sums, side, vec2<i32>(0, side), n)) {
   camera = vec2<f32>(0.0);
  }
  let word = vec2<i32>(round(camera * 32.0));
  atomicStore(&out[u32(pc.nb[1].y)], est_pack(word));
  atomicStore(&out[u32(pc.nb[1].y) + 1u], est_pack(-word));
 }
 workgroupBarrier();
 let clear_count = total + select(0u, 1u, pc.nb[2].z > 0.5);
 for (var i = li; i < clear_count; i += 64u) {
  atomicStore(&out[sums + i], 0u);
 }
}
const EST_STILL_GAIN: f32 = 0.9;
// After the camera search: 64 parallel workgroups vote on standing still vs camera-moved.
var<workgroup> settle_votes: array<atomic<u32>, 5>;
fn settle_grid() -> vec2<u32> {
 let stride = select(3u, 2u, pc.nb[2].z > 0.5);
 return (vec2<u32>(pc.nb[2].xy) + stride - 1u) / stride;
}
@compute @workgroup_size(256)
fn est_settle(@builtin(workgroup_id) wg: vec3<u32>, @builtin(local_invocation_index) li: u32) {
 let at = u32(pc.nb[1].y);
 let camera = vec2<i32>(round(vec2<f32>(est_unpack(atomicLoad(&out[at]))) / 32.0));
 if (all(camera == vec2<i32>(0))) { return; }
 if (li < 5u) { atomicStore(&settle_votes[li], 0u); }
 workgroupBarrier();
 let grid = settle_grid();
 var follow = 0u;
 var still = 0u;
 var dim_follow = 0u;
 var dim_still = 0u;
 var residual = 0u;
 let total = grid.x * grid.y;
 for (var i = wg.x * 256u + li; i < total; i += 64u * 256u) {
  // A 12-pixel stride leaves 4-pixel gaps where a fine fixed caption can hide.
  let tile = vec2<u32>(i % grid.x, i / grid.x);
  let origin = vec2<i32>(select(tile * 12u, tile * 8u + 2u, pc.nb[2].z > 0.5));
  let pair_sad = est_sad_pair(origin, camera);
  let moved = pair_sad.x;
  let stays = pair_sad.y;
  let clear = max(min(moved, stays), EST_FLAT);
  // A block the camera moves off the picture has no say.
  let counts = max(moved, stays) < 1e8;
  follow += select(0u, 1u, counts && stays > 1.5 * clear && moved < stays);
  still += select(0u, 1u, counts && moved > 1.5 * clear && stays < moved);
  // CamFlow: a bright moving subject can outvote a dim wall. Count the
  // same matches down to half a luma level as a separate coverage check.
  if (pc.nb[2].z > 0.5) {
   // Displacing a fading title out of view can match black perfectly.
   // Require detail in at least one common block of the two pictures.
   if (pair_sad.w > 2.0 / 255.0) { residual |= 4u; }
   // Check every overlapping pixel at the integer shift. Compression at a
   // keyframe can change a handful of edge samples. Allow that only where
   // the same block matches the camera at least four times better than still.
   if (pair_sad.z > 0.0) {
    let quiet = pair_sad.z <= 7.0 / 255.0 && (!counts || moved <= 64.0 / 255.0);
    let aligned = counts && 4.0 * moved < stays && moved <= 64.0 * 3.0 / 255.0 && pair_sad.z <= 0.2;
    residual |= select(2u, 1u, quiet || aligned);
   }
   if (!counts) { continue; }
   let dim = 1.5 * max(min(moved, stays), EST_FLAT * 0.25);
   dim_follow += select(0u, 1u, stays > dim && moved < stays);
   dim_still += select(0u, 1u, moved > dim && stays < moved);
  }
 }
 atomicAdd(&settle_votes[0], follow);
 atomicAdd(&settle_votes[1], still);
 if (dim_follow > 0u) { atomicAdd(&settle_votes[2], dim_follow); }
 if (dim_still > 0u) { atomicAdd(&settle_votes[3], dim_still); }
 // Bit 0: small residual. Bit 1: unexplained tile. Bit 2: shared detail.
 if (residual != 0u) { atomicOr(&settle_votes[4], residual); }
 workgroupBarrier();
 if (li < 5u) {
  let sums = u32(pc.nb[1].z);
  let votes = atomicLoad(&settle_votes[li]);
  if (li == 4u) { atomicOr(&out[sums + li], votes); }
  else if (votes > 0u) { atomicAdd(&out[sums + li], votes); }
 }
}
@compute @workgroup_size(1)
fn est_settle_finish() {
 let sums = u32(pc.nb[1].z);
 let at = u32(pc.nb[1].y);
 let camera = vec2<i32>(round(vec2<f32>(est_unpack(atomicLoad(&out[at]))) / 32.0));
 if (any(camera != vec2<i32>(0))) {
  let follow = atomicLoad(&out[sums]);
  let still = atomicLoad(&out[sums + 1u]);
  let dim_follow = atomicLoad(&out[sums + 2u]);
  let dim_still = atomicLoad(&out[sums + 3u]);
  let grid = settle_grid();
  let fitted = vec2<f32>(est_unpack(atomicLoad(&out[at]))) / 32.0;
  let near_integer = all(abs(fitted - vec2<f32>(camera)) <= vec2<f32>(0.125));
  let evidence = atomicLoad(&out[sums + 4u]);
  let residual = evidence & 3u;
  let no_overlap_detail = pc.nb[2].z > 0.5 && (evidence & 4u) == 0u;
  // A fixed caption alone cannot veto a pan. Both votes must favor stillness
  // and the lower-contrast matches must cover at least a fifth of the frame.
  let fixed_scenery = still > follow && dim_still > dim_follow && dim_still * 5u >= grid.x * grid.y;
  if (no_overlap_detail || still > 2u * follow || fixed_scenery) {
   atomicStore(&out[at], 0u);
   atomicStore(&out[at + 1u], 0u);
  } else if (pc.nb[2].z > 0.5 && follow >= 3u && still == 0u && (residual == 0u || (near_integer && residual == 1u))) {
   atomicStore(&out[at], est_pack(camera * 32));
   atomicStore(&out[at + 1u], est_pack(-camera * 32));
   atomicStore(&stats[9], 1u);
  }
 }
 atomicStore(&out[sums], 0u);
 atomicStore(&out[sums + 1u], 0u);
 atomicStore(&out[sums + 2u], 0u);
 atomicStore(&out[sums + 3u], 0u);
 atomicStore(&out[sums + 4u], 0u);
}
fn est_mean(sums: u32, side: i32, q: vec2<i32>, n: f32) -> f32 {
 return f32(atomicLoad(&out[sums + u32(q.y * side + q.x)])) / (4096.0 * n);
}
fn est_fit(l: f32, c: f32, r: f32) -> f32 {
 return clamp(0.5 * (l - r) / max(l - 2.0 * c + r, 1e-6), -0.5, 0.5);
}
