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

const THRESHOLD: f32 = 1.0; // forward-backward agreement, flow pixels

fn flow_size() -> vec2<i32> { return vec2<i32>(textureDimensions(fwd)); }
fn vector(t: u32, q: vec2<i32>) -> vec2<f32> {
 let c = clamp(q, vec2<i32>(0), flow_size() - 1);
 var v: vec4<i32>;
 if (t == 0u) { v = textureLoad(fwd, c, 0); } else { v = textureLoad(bwd, c, 0); }
 return vec2<f32>(v.xy) / 32.0;
}
// Flow (0 forward, 1 backward) at point p in flow pixels; bilinear between vectors on a coarse grid.
fn load_flow(t: u32, p: vec2<f32>) -> vec2<f32> {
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
  let step = i32(pc.scale * pc.grid / 2u);
  let gx = abs(luma_at(s + vec2<i32>(step, 0)) - luma_at(s - vec2<i32>(step, 0)));
  let gy = abs(luma_at(s + vec2<i32>(0, step)) - luma_at(s - vec2<i32>(0, step)));
  atomicAdd(&counted, 1u);
  if (max(gx, gy) > TEXTURE) {
   atomicAdd(&textured, 1u);
   let f = load_flow(0u, p);
   let b = load_flow(1u, p + f);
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
 return acc / (sx * sy);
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
// Whether the point q of frame a (0) or b (1) is seen in the other frame, and whether it moves with the camera.
fn visible(frame: u32, q: vec2<f32>) -> vec2<bool> {
 let s = f32(pc.scale);
 let f = load_flow(frame, q / s);
 let back = load_flow(1u - frame, q / s + f);
 let g = select(-1.0, 1.0, frame == 0u) * global_flow();
 let ok = length(f + back) <= THRESHOLD;
 return vec2<bool>(ok, ok && length(f - g) <= THRESHOLD);
}
// The source position of output point p in the chosen frame, with the camera correction where it applies.
fn source(frame: u32, p: vec2<f32>) -> vec3<f32> {
 let q = p + to_frame(frame, p);
 let v = visible(frame, q);
 if (!v.x) { return vec3<f32>(q, 0.0); }
 let shift = vec2<f32>(pc.shift_x, pc.shift_y);
 if (v.y && any(shift != vec2<f32>(0.0))) {
  let moved = q - shift;
  if (visible(frame, moved).y) { return vec3<f32>(moved, 1.0); }
 }
 return vec3<f32>(q, 1.0);
}
fn synth_point(plane: u32, p: vec2<f32>) -> vec2<f32> {
 let near = select(0u, 1u, pc.alpha > 0.5);
 let first = source(near, p);
 if (first.z > 0.0) { return sample(near, plane, first.xy); }
 let second = source(1u - near, p);
 if (second.z > 0.0) { return sample(1u - near, plane, second.xy); }
 return sample(near, plane, p);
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
