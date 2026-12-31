// Lightweight 4-level pyramidal global camera estimator for Mode::Steady.
// No subgroup extensions or INT8 required; plain workgroup tree reductions only.

struct Params {
    // extract_luma: (vis_w, vis_h, dst_w, dst_h)
    // est_down:     (src_w, src_h, dst_w, dst_h)
    // pair_stats:   (w, h, step, 0)
    // est_global:   (w, h, step, radius)
    // est_pick:     (w, h, step, radius)
    // est_settle:   (w, h, grid_w, grid_h)
    a: vec4<u32>,
    // extract_luma: (crop_x, crop_y, scale, flags: bit0=write_b)
    // est_down:     (src_off, dst_off, mask: bit0=a bit1=b, 0)
    // est_global:   (pyr_off, level, flags: bit1=coarse_still, cands_per_wg)
    // est_pick:     (pyr_off, level, flags: bit1=coarse_still, 0)
    // est_settle:   (0, 0, 0, 0)
    b: vec4<u32>,
}

var<immediate> pc: Params;

@group(0) @binding(0) var src_y: texture_2d<f32>;
@group(0) @binding(1) var<storage, read_write> sa: array<f32>;
@group(0) @binding(2) var<storage, read_write> sb: array<f32>;
// out layout (u32 words):
//   [0] cam_x_l0 (bitcast f32, level-0 pixels, A -> B)
//   [1] cam_y_l0 (bitcast f32, level-0 pixels, A -> B)
//   [2] pair_stats quantized abs diff sum (sum * 4096)
//   [3] pair_stats sample count
//   [4] est_settle follow votes
//   [5] est_settle still votes
//   [6] rejected-to-still flag (1 if snapped to 0)
//   [16..] candidate SAD sums (sum * 4096)
@group(0) @binding(3) var<storage, read_write> out: array<atomic<u32>>;

const OUT_CAM_X: u32 = 0u;
const OUT_CAM_Y: u32 = 1u;
const OUT_DIFF_SUM: u32 = 2u;
const OUT_DIFF_COUNT: u32 = 3u;
const OUT_FOLLOW: u32 = 4u;
const OUT_STILL: u32 = 5u;
const OUT_REJECTED: u32 = 6u;
const OUT_SUMS: u32 = 16u;

const EST_CLIP: f32 = 0.15;
const EST_FLAT: f32 = 0.5;
const EST_STILL_GAIN: f32 = 0.90;

fn est_at(img: u32, q: vec2<i32>, size: vec2<i32>, off: u32) -> f32 {
    let c = clamp(q, vec2<i32>(0), size - 1);
    let idx = off + u32(c.y) * u32(size.x) + u32(c.x);
    if (img == 0u) {
        return sa[idx];
    }
    return sb[idx];
}

fn est_inside(p: vec2<i32>, size: vec2<i32>) -> bool {
    return all(p >= vec2<i32>(0)) && all(p < size);
}

fn est_centre(level: u32, coarse: bool) -> vec2<i32> {
    if (coarse) {
        return vec2<i32>(0);
    }
    let cx = bitcast<f32>(atomicLoad(&out[OUT_CAM_X]));
    let cy = bitcast<f32>(atomicLoad(&out[OUT_CAM_Y]));
    let div = f32(1u << level);
    return vec2<i32>(round(vec2<f32>(cx, cy) / div));
}

@compute @workgroup_size(8, 8)
fn extract_luma(@builtin(global_invocation_id) id: vec3<u32>) {
    let vis = vec2<i32>(i32(pc.a.x), i32(pc.a.y));
    let dst = vec2<u32>(pc.a.z, pc.a.w);
    if (id.x >= dst.x || id.y >= dst.y) {
        return;
    }
    let crop = vec2<i32>(i32(pc.b.x), i32(pc.b.y));
    let scale = max(pc.b.z, 1u);
    let base = vec2<i32>(id.xy * scale);
    var sum = 0.0;
    let inv = 1.0 / f32(scale * scale);
    for (var j = 0u; j < scale; j++) {
        for (var i = 0u; i < scale; i++) {
            let p = clamp(base + vec2<i32>(i32(i), i32(j)), vec2<i32>(0), vis - 1);
            sum += textureLoad(src_y, crop + p, 0).x;
        }
    }
    let v = sum * inv;
    let idx = id.y * dst.x + id.x;
    if ((pc.b.w & 1u) != 0u) {
        sb[idx] = v;
    } else {
        sa[idx] = v;
    }
}

@compute @workgroup_size(8, 8)
fn est_down(@builtin(global_invocation_id) id: vec3<u32>) {
    let src = vec2<i32>(i32(pc.a.x), i32(pc.a.y));
    let dst = vec2<u32>(pc.a.z, pc.a.w);
    if (id.x >= dst.x || id.y >= dst.y) {
        return;
    }
    let src_off = pc.b.x;
    let dst_off = pc.b.y;
    let mask = pc.b.z;
    let p = vec2<i32>(id.xy) * 2;
    let out_idx = dst_off + id.y * dst.x + id.x;
    if ((mask & 1u) != 0u) {
        let s = est_at(0u, p, src, src_off)
            + est_at(0u, p + vec2<i32>(1, 0), src, src_off)
            + est_at(0u, p + vec2<i32>(0, 1), src, src_off)
            + est_at(0u, p + vec2<i32>(1, 1), src, src_off);
        sa[out_idx] = s * 0.25;
    }
    if ((mask & 2u) != 0u) {
        let s = est_at(1u, p, src, src_off)
            + est_at(1u, p + vec2<i32>(1, 0), src, src_off)
            + est_at(1u, p + vec2<i32>(0, 1), src, src_off)
            + est_at(1u, p + vec2<i32>(1, 1), src, src_off);
        sb[out_idx] = s * 0.25;
    }
}

var<workgroup> ps_sum: array<f32, 256>;
var<workgroup> ps_cnt: array<u32, 256>;

@compute @workgroup_size(256)
fn pair_stats(@builtin(workgroup_id) wg: vec3<u32>, @builtin(local_invocation_index) li: u32) {
    let w = pc.a.x;
    let h = pc.a.y;
    let step = max(pc.a.z, 1u);
    let cols = max((w + step - 1u) / step, 1u);
    let rows = max((h + step - 1u) / step, 1u);
    let total = cols * rows;
    var local_sum = 0.0;
    var local_cnt = 0u;
    for (var i = wg.x * 256u + li; i < total; i += 64u * 256u) {
        let x = (i % cols) * step;
        let y = (i / cols) * step;
        if (x < w && y < h) {
            let idx = y * w + x;
            local_sum += abs(sa[idx] - sb[idx]);
            local_cnt += 1u;
        }
    }
    ps_sum[li] = local_sum;
    ps_cnt[li] = local_cnt;
    workgroupBarrier();
    for (var stride = 128u; stride > 0u; stride >>= 1u) {
        if (li < stride) {
            ps_sum[li] += ps_sum[li + stride];
            ps_cnt[li] += ps_cnt[li + stride];
        }
        workgroupBarrier();
    }
    if (li == 0u && ps_cnt[0] > 0u) {
        let q = u32(round(ps_sum[0] * 4096.0));
        if (q > 0u) {
            atomicAdd(&out[OUT_DIFF_SUM], q);
        }
        atomicAdd(&out[OUT_DIFF_COUNT], ps_cnt[0]);
    }
}

var<workgroup> global_tile_b: array<f32, 1600>;
var<workgroup> wg_sums: array<vec4<f32>, 256>;

@compute @workgroup_size(256)
fn est_global(@builtin(workgroup_id) wg: vec3<u32>, @builtin(local_invocation_index) li: u32) {
    let size = vec2<i32>(i32(pc.a.x), i32(pc.a.y));
    let step = max(i32(pc.a.z), 1);
    let r = i32(pc.a.w);
    let side = 2 * r + 1;
    let num_cands = u32(side * side);
    let off = pc.b.x;
    let level = pc.b.y;
    let coarse = (pc.b.z & 2u) != 0u;
    let lo = size / 10;
    let cols = max((size.x * 8 / 10) / step, 1);
    let rows = max((size.y * 8 / 10) / step, 1);
    let clip = EST_CLIP;
    let centre = est_centre(level, coarse);

    let lx = li % 16u;
    let ly = li / 16u;
    let gx = i32(wg.x * 16u + lx);
    let gy = i32(wg.y * 16u + ly);
    let span = 15 * step + 1;
    let tile = lo + vec2<i32>(wg.xy) * 16 * step;
    let offset = vec2<i32>(i32(lx), i32(ly)) * step;
    let p = tile + offset;
    let in_bounds = gx < cols && gy < rows;
    let a_val = select(0.0, est_at(0u, p, size, off), in_bounds);

    let halo = r;
    let b_origin = tile + centre - halo;
    let bw = span + 2 * halo;
    let b_total = u32(bw * bw);
    for (var idx = li; idx < b_total; idx += 256u) {
        let bx = i32(idx) % bw;
        let by = i32(idx) / bw;
        global_tile_b[idx] = est_at(1u, b_origin + vec2<i32>(bx, by), size, off);
    }
    workgroupBarrier();

    let cands_per_wg = max(pc.b.w, 16u);
    let wg_base = wg.z * cands_per_wg;
    let wg_end = min(wg_base + cands_per_wg, num_cands);
    for (var base_c = wg_base; base_c < wg_end; base_c += 4u) {
        var v = vec4<f32>(0.0);
        if (in_bounds) {
            for (var k = 0u; k < 4u; k++) {
                let c = base_c + k;
                if (c < wg_end) {
                    let ox = i32(c) % side - r;
                    let oy = i32(c) / side - r;
                    let b_val = global_tile_b[(offset.y + oy + halo) * bw + (offset.x + ox + halo)];
                    let d = min(abs(a_val - b_val), clip);
                    v[k] = d * d;
                }
            }
        }
        wg_sums[li] = v;
        workgroupBarrier();
        for (var stride = 128u; stride > 0u; stride >>= 1u) {
            if (li < stride) {
                wg_sums[li] += wg_sums[li + stride];
            }
            workgroupBarrier();
        }
        if (li < 4u) {
            let cand = base_c + li;
            if (cand < wg_end) {
                let q = u32(round(wg_sums[0u][li] * 65536.0));
                if (q > 0u) {
                    atomicAdd(&out[OUT_SUMS + cand], q);
                }
            }
        }
        workgroupBarrier();
    }
}

fn est_mean(side: i32, q: vec2<i32>, n: f32) -> f32 {
    return f32(atomicLoad(&out[OUT_SUMS + u32(q.y * side + q.x)])) / (65536.0 * n);
}

fn est_fit(l: f32, c: f32, r: f32) -> f32 {
    return clamp(0.5 * (l - r) / max(l - 2.0 * c + r, 1e-6), -0.5, 0.5);
}

// Closed-form 2D quadratic fit over the 3x3 neighborhood around `best`, removing diagonal coupling.
fn est_fit_2d(side: i32, best: vec2<i32>, n: f32) -> vec2<f32> {
    let s00 = est_mean(side, best + vec2<i32>(-1, -1), n);
    let s10 = est_mean(side, best + vec2<i32>( 0, -1), n);
    let s20 = est_mean(side, best + vec2<i32>( 1, -1), n);
    let s01 = est_mean(side, best + vec2<i32>(-1,  0), n);
    let s11 = est_mean(side, best,                     n);
    let s21 = est_mean(side, best + vec2<i32>( 1,  0), n);
    let s02 = est_mean(side, best + vec2<i32>(-1,  1), n);
    let s12 = est_mean(side, best + vec2<i32>( 0,  1), n);
    let s22 = est_mean(side, best + vec2<i32>( 1,  1), n);
    let gx = (s20 + s21 + s22 - s00 - s01 - s02) / 6.0;
    let gy = (s02 + s12 + s22 - s00 - s10 - s20) / 6.0;
    let hxx = (s00 + s01 + s02 - 2.0 * (s10 + s11 + s12) + s20 + s21 + s22) / 3.0;
    let hyy = (s00 + s10 + s20 - 2.0 * (s01 + s11 + s21) + s02 + s12 + s22) / 3.0;
    let hxy = (s22 - s20 - s02 + s00) / 4.0;
    let det = hxx * hyy - hxy * hxy;
    if (hxx > 1e-8 && hyy > 1e-8 && det > 1e-14) {
        let dx = (-gx * hyy + hxy * gy) / det;
        let dy = (-hxx * gy + hxy * gx) / det;
        return clamp(vec2<f32>(dx, dy), vec2<f32>(-0.5), vec2<f32>(0.5));
    }
    return vec2<f32>(est_fit(s01, s11, s21), est_fit(s10, s11, s12));
}

var<workgroup> ep_val: array<u32, 64>;
var<workgroup> ep_idx: array<u32, 64>;

@compute @workgroup_size(64)
fn est_pick(@builtin(local_invocation_index) li: u32) {
    let size = vec2<i32>(i32(pc.a.x), i32(pc.a.y));
    let step = max(i32(pc.a.z), 1);
    let r = i32(pc.a.w);
    let side = 2 * r + 1;
    let total = u32(side * side);
    let level = pc.b.y;
    let coarse = (pc.b.z & 2u) != 0u;
    let n = f32(max((size.x * 8 / 10) / step, 1) * max((size.y * 8 / 10) / step, 1));

    var my_val = 0xffffffffu;
    var my_idx = 0u;
    for (var i = li; i < total; i += 64u) {
        let v = atomicLoad(&out[OUT_SUMS + i]);
        if (v < my_val) {
            my_val = v;
            my_idx = i;
        }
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
        let centre_idx = total / 2u;
        let centre_val = atomicLoad(&out[OUT_SUMS + centre_idx]);
        let best_i = select(i32(ep_idx[0]), i32(centre_idx), centre_val == ep_val[0]);
        let best = vec2<i32>(best_i % side, best_i / side);
        let lowest = f32(ep_val[0]) / (65536.0 * n);
        var f = vec2<f32>(best - r);
        if (best.x > 0 && best.x < side - 1 && best.y > 0 && best.y < side - 1) {
            f += est_fit_2d(side, best, n);
        } else {
            if (best.x > 0 && best.x < side - 1) {
                f.x += est_fit(
                    est_mean(side, best - vec2<i32>(1, 0), n),
                    lowest,
                    est_mean(side, best + vec2<i32>(1, 0), n),
                );
            }
            if (best.y > 0 && best.y < side - 1) {
                f.y += est_fit(
                    est_mean(side, best - vec2<i32>(0, 1), n),
                    lowest,
                    est_mean(side, best + vec2<i32>(0, 1), n),
                );
            }
        }
        let centre = est_centre(level, coarse);
        var camera = (vec2<f32>(centre) + f) * f32(1u << level);
        let moved = any(centre + best - r != vec2<i32>(0));
        if (coarse && moved) {
            let still_mean = f32(centre_val) / (65536.0 * n);
            if (lowest >= EST_STILL_GAIN * EST_STILL_GAIN * still_mean) {
                camera = vec2<f32>(0.0);
                atomicStore(&out[OUT_REJECTED], 1u);
            }
        }
        atomicStore(&out[OUT_CAM_X], bitcast<u32>(camera.x));
        atomicStore(&out[OUT_CAM_Y], bitcast<u32>(camera.y));
    }
    workgroupBarrier();
    for (var i = li; i < total; i += 64u) {
        atomicStore(&out[OUT_SUMS + i], 0u);
    }
}

fn est_sad_pair(origin: vec2<i32>, size: vec2<i32>, v: vec2<i32>) -> vec2<f32> {
    var sum_m = 0.0;
    var n_m = 0.0;
    var sum_s = 0.0;
    var n_s = 0.0;
    for (var j = -2; j < 6; j++) {
        for (var i = -2; i < 6; i++) {
            let p = origin + vec2<i32>(i, j);
            if (est_inside(p, size)) {
                let va = est_at(0u, p, size, 0u);
                sum_s += abs(va - est_at(1u, p, size, 0u));
                n_s += 1.0;
                if (est_inside(p + v, size)) {
                    sum_m += abs(va - est_at(1u, p + v, size, 0u));
                    n_m += 1.0;
                }
            }
        }
    }
    let moved = select(1e9, sum_m * 64.0 / n_m, n_m >= 16.0);
    let stays = select(1e9, sum_s * 64.0 / n_s, n_s >= 16.0);
    return vec2<f32>(moved, stays);
}

var<workgroup> settle_votes: array<atomic<u32>, 2>;

@compute @workgroup_size(256)
fn est_settle(@builtin(workgroup_id) wg: vec3<u32>, @builtin(local_invocation_index) li: u32) {
    let cam_f = vec2<f32>(
        bitcast<f32>(atomicLoad(&out[OUT_CAM_X])),
        bitcast<f32>(atomicLoad(&out[OUT_CAM_Y])),
    );
    let camera = vec2<i32>(round(cam_f));
    if (all(camera == vec2<i32>(0))) {
        return;
    }
    if (li < 2u) {
        atomicStore(&settle_votes[li], 0u);
    }
    workgroupBarrier();
    let size = vec2<i32>(i32(pc.a.x), i32(pc.a.y));
    let grid = vec2<u32>(pc.a.z, pc.a.w);
    let total = grid.x * grid.y;
    var follow = 0u;
    var still = 0u;
    for (var i = wg.x * 256u + li; i < total; i += 64u * 256u) {
        let tile = vec2<u32>(i % grid.x, i / grid.x);
        let origin = vec2<i32>(tile * 12u);
        let ps = est_sad_pair(origin, size, camera);
        let moved = ps.x;
        let stays = ps.y;
        let clear = max(min(moved, stays), EST_FLAT);
        let counts = max(moved, stays) < 1e8;
        follow += select(0u, 1u, counts && stays > 1.5 * clear && moved < stays);
        still += select(0u, 1u, counts && moved > 1.5 * clear && stays < moved);
    }
    atomicAdd(&settle_votes[0], follow);
    atomicAdd(&settle_votes[1], still);
    workgroupBarrier();
    if (li < 2u) {
        let votes = atomicLoad(&settle_votes[li]);
        if (votes > 0u) {
            atomicAdd(&out[OUT_FOLLOW + li], votes);
        }
    }
}

@compute @workgroup_size(1)
fn est_settle_finish() {
    let cam_f = vec2<f32>(
        bitcast<f32>(atomicLoad(&out[OUT_CAM_X])),
        bitcast<f32>(atomicLoad(&out[OUT_CAM_Y])),
    );
    let camera = vec2<i32>(round(cam_f));
    if (any(camera != vec2<i32>(0))) {
        let follow = atomicLoad(&out[OUT_FOLLOW]);
        let still = atomicLoad(&out[OUT_STILL]);
        if (still > 2u * follow) {
            atomicStore(&out[OUT_CAM_X], bitcast<u32>(0.0));
            atomicStore(&out[OUT_CAM_Y], bitcast<u32>(0.0));
            atomicStore(&out[OUT_REJECTED], 1u);
        }
    }
}
