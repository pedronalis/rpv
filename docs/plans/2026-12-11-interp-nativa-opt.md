# Native Interpolation Benchmark & Lossless GPU Optimization

Goal: Make RPV's native motion estimation and interpolation run smoothly at 1080p and 4K / 60 Hz on mid-range GPUs (RTX 2070) without losing image quality, backed by an in-player per-pass benchmark with a quality gate.

## Contracts
- 100% in-house Rust + WGSL shaders; zero third-party models, shaders, or new Cargo dependencies.
- Keep `rife2x` (`Completa` anime neural fallback) and `Restaurada` untouched in this cycle.
- Every optimization preserves or improves quality: `global` within `<= 0.05 px` (or exact), `verdict` identical across all 20 real cuts + scenes, `warp` checksum identical where lossless, `blend`/`synth`/`synth_canvas` PSNR `>= 52 dB` and `max_abs_diff <= 1/255`.
- All builds/CPU tests run via `scripts/cpu-proof-guard.py --heavy -- ...`; offscreen GPU proofs via `scripts/phase7-offscreen-guard.py -- ...`; whole-player timing proofs via `/home/pedro/dev/active/rpv/scripts/phase3-screen-guard.py` inside `hypr-isolado`.
- Base: `main` `6235378` (code identical to installed `v2026.12.9` SHA-256 `49fb19ccf5b5066e4be48bcb1061d0cbc943e9ec4ca88431274efae5b24e85c0`), branch `perf/interp-nativa-opt`, worktree `/home/pedro/dev/worktrees/rpv-interp-opt`. No push/PR until `"publica agora"`.

## Stages

- [x] 0. Per-pass GPU/wall benchmark + quality gate (`rpv-motion-bench` and `rpv --bench-interp` with Windows file output and `--compare`).
  - Proof: `cargo test -p rpv-vkvideo --lib` (51/51), `cargo check --target x86_64-pc-windows-gnu -p rpv` (ok), `phase7-offscreen-guard.py -- ... rpv-motion-bench --native-only --quick` and NVOF baseline (`0` validation errors, `0` Xids).
  - Baseline (RTX 3080 Ti, `validation=true`, p50 GPU / wall):
    - `1080p_nv12`: `analysis_total` `12.08 ms / 15.90 ms` (`est_search 8.10 ms`, `pair 1.78 ms`, `est_settle 1.43 ms`, `est_global 0.39 ms`, `classify_total 0.35 ms`), `blend_total 1.14 ms`, `synth 0.46 ms`, `synth_canvas_camera 0.40 ms`, `synth_canvas_all 1.67 ms`, `upload_pack_cpu 3.32 ms`.
    - `1080p_to_4k`: `analysis_total 11.77 ms / 14.95 ms`, `synth_canvas_camera 1.53 ms`, `synth_canvas_all 5.60 ms` (`7.54 ms` NVOF).
    - `4k_to_4k`: `analysis_total 12.59 ms / 15.65 ms`, `classify_total 0.50 ms`, `synth_canvas_camera 1.54 ms`, `synth_canvas_all 7.10 ms`, `upload_pack_cpu 23.90 ms`.
    - NVOF `1080p_nv12`: `analysis_total 11.06 ms / 13.16 ms` (`nvof 9.58 ms`, `pair 0.97 ms`).
  - Risk: Exceeding 60 s offscreen budget if iterations are too high; mitigated by `--quick` (4 measured iters) and focused synthetic matrix.
- [x] 1. Draw-first submit (`main.rs` + `interp.rs`), single-submit native analysis, 60 Hz lookahead cadence, double-buffered `classify`, `DEVICE_LOCAL` stats without PCIe histogram atomics, mode-tailored `CameraOnly` analysis (L3+L2 cut check) + `est_down` 2-slot cache + tiled `est_global` + early-out/parallel `est_settle` + lazy `blend_scratch`.
  - Proof: `rpv-vkvideo --lib` (51/51), `rpv --lib` (664/664), `clippy -D warnings` (ok), `rpv-motion-bench --compare` (`QUALITY GATE: PASS`, `cam_err=0.000px`, `warp_exact=true`, `PSNR=99.9dB`, `0` validation errors), `real_cuts_are_held` (20/20 cuts, 0/220 false cuts, `RPV_TEST_NO_OPTICAL_FLOW=1`), `pair_diff_classifies_duplicate_pan_and_cut_without_nvof`, `a_pair_the_camera_does_not_explain_is_held`, `a_held_shot_stays_held_to_its_cut` (all ok). Note: `phase3-screen-guard.py` yielded exit 75 (`DP-3` asleep), so whole-player `hypr-isolado` proof is consolidated at Stage 4.
  - Stage 1 gains (RTX 3080 Ti, `validation=true`, p50):
    - `est_settle` `1.43 ms -> 0.026 ms` (55–56×), `pair` `1.78–2.11 ms -> 0.041–0.103 ms` (20–44×), `est_global` `0.389 ms -> 0.174 ms` (2.24×), `stats_read_cpu -> 0.000 ms`, `upload_pack_cpu` 4K `23.90 ms -> 7.95 ms` (3.01×).
    - 60 Hz per-source budget: `1080p_nv12` `steady/camera` `15.89/17.03 ms -> 6.17/6.53 ms` (2.58–2.61×), `all` `15.89 -> 10.08 ms`; `4k_to_4k` `steady/camera` `15.65 -> 5.72/5.69 ms` (2.74–2.75×), `all` `15.65 -> 10.23 ms`.
  - Risk: `CameraOnly` cut detection validated across all 20 real cuts with 0 false cuts.
- [x] 2. Hardware `textureSampleLevel` in `classify`, workgroup `hold` reduction, precomputed `moves_alone` bits 1–2, shared-memory `warp_rows`/`warp_cols`, `stride()` `synth_cost` tracking, precise `COMPUTE_SHADER` barriers, and dedicated low-priority compute queue.
  - Proof: `clippy -D warnings` (ok), `rpv-vkvideo --lib` (51/51), `rpv --lib` (664/664), `rpv-motion-bench --compare` (`QUALITY GATE: PASS`, `warp_exact=true`, `cam_err=0.000px`, `epe=0.000px`, `PSNR=99.9dB`, `max=0.00`, `0` validation errors), `motion_gpu` fixed-object/warp/hold suite (7/7 NVOF + 7/7 native passed).
  - Stage 2 gains (RTX 3080 Ti, `validation=true`, p50):
    - `synth_canvas_all`: `1080p` `1.67 ms -> 0.88 ms` (1.90×), `1080p_to_4k` `5.60 ms -> 2.92 ms` (1.92×), `4k_to_4k` `7.10 ms -> 3.58 ms` (1.98×) via `moves_alone` precomputation.
    - `warp_cols`: `0.056 ms -> 0.031 ms` (1.83–1.90×), `est_down`: `0.026 ms -> 0.014 ms` (1.87×). Note: kept exact `textureLoad` in 4K `luma` downsample to preserve `epe=0.000px` and `max=0.00` on `4k_to_4k`.
  - Risk: Queue family/DPB validated cleanly with 2 queues on Family 0 `[1.0, 0.0]`.
- [x] 3. Shared-memory separable 2D `blend` (`f16` scratch, split luma/chroma) and conflict-free 4K `synth_canvas`/`synth` (`warp` uniformity fast-paths, `17×19` planar tile, trig recurrence, uniform/tile `Completa` paths).
  - Proof: `clippy -D warnings` (ok), `rpv-vkvideo --lib` (51/51), `rpv-motion-bench --compare baseline-native stage3-native` (`QUALITY GATE: PASS`, `cam_err=0.000px`, `warp_exact=true`, `epe=0.000px`, `blend_psnr=99.9dB max=0.00`, `synth_psnr=99.9dB max=0.00`, `canvas_cam_psnr=99.9dB max=0.00`, `canvas_all_psnr=87.3dB max=0.25` on NV12 & P010, `0` validation errors), `motion_gpu` tests (`blend_keeps_a_still_box_over_a_pan`, `blend_keeps_a_colour_the_neighbours_lack`, `blend_of_a_uniform_pan_is_the_centre`, `chroma_follows_a_subpixel_correction`, `synth_canvas_camera_matches_direct_lanczos_and_letterbox` worst diff `2.8e-6`).
  - Stage 3 gains (RTX 3080 Ti, `validation=true`, p50):
    - `blend_align` `0.477 -> 0.188 ms` (2.54×), `blend_mix` `0.493 -> 0.254 ms` (1.94×), `blend_total` `1.139 -> 0.634 ms` (1.79×, scratch shrunk 48→16 B/px).
    - `synth_canvas_camera` `1.535 -> 1.135 ms` (1.35×), `synth_canvas_all`: `1080p` `1.665 -> 0.603 ms` (2.76×), `1080p_to_4k` `5.599 -> 2.014 ms` (2.78×), `4k_to_4k` `7.103 -> 2.429 ms` (2.92×).
  - Risk: `f16` P010 precision verified at `99.9dB` (`blend`) and `87.3dB max=0.25/255` (`canvas_all`).
- [x] 4. Fine `est_search` (`est_search_coarse` `@workgroup_size(4, 4, 16)`, shared-mem tiles `cs_tile_s`/`cs_tile_t` and `es_tile_s`/`es_tile_t`, `O(1)` overlap + bit-exact `+ 1e-4` early-exit, candidate dedup, lossless `f32` pyramid packed in `array<u32>`) + zero-copy CPU `pack_into()`, final CI + atomic install to `~/.local/bin/rpv` (with whole-player `hypr-isolado` deferred by `DP-3` asleep exit 75).
  - Proof:
    - CPU CI: `cargo fmt --check`, `cargo clippy -p rpv-vkvideo -p rpv --lib --bins -- -D warnings`, `cargo check --target x86_64-pc-windows-gnu -p rpv`, `cargo test -p rpv-vkvideo --lib` (51/51), `cargo test -p rpv --lib` (664/664 prior to `f32` pyramid revert; `crates/rpv` runtime code unchanged), release builds, `motion_gpu --no-run` all passed.
    - Benchmarks (`rpv-motion-bench` & CLI `rpv --bench-interp` `.json`/`.txt`): `baseline-native -> final-native` (`QUALITY GATE: PASS`, `cam_err=0.000px`, `epe=0.000px`, `warp_exact=true`, `blend_psnr=99.9dB max=0.00`, `synth_psnr=99.9dB max=0.00`, `canvas_cam_psnr=99.9dB max=0.00`, `canvas_all_psnr=99.9dB max=0.00` on NV12/1080p_to_4k and `87.3dB max=0.25` on P010/`4k_to_4k`, `0` validation errors); `baseline-nvof -> final-nvof` (`QUALITY GATE: PASS`, `0` validation errors).
    - `motion_gpu` functional/cut suites: `real_cuts_are_held` (20/20 cuts, 0/220 false cuts, `RPV_TEST_NO_OPTICAL_FLOW=1`), `pair_diff_classifies_duplicate_pan_and_cut_without_nvof`, `a_pair_the_camera_does_not_explain_is_held`, `a_held_shot_stays_held_to_its_cut` (4/4), fixed-object 7-test suite (7/7 NVOF & 7/7 native), `blend`/`chroma`/`synth_canvas_camera`/`processor_pictures_reach_the_device_unchanged` (6/6; `flow_measures_a_known_pan_and_synth_lands_on_it` skipped/failed on deleted `target/judder-analysis/clips/2.mp4`).
    - Preflight & whole-player proof: `hypr-isolado` down, GPU util `3%`, `0` Xids; `/home/pedro/dev/active/rpv/scripts/phase3-screen-guard.py` yielded exit 75 (`[('DP-3', False, False)]` asleep — never woken/bypassed), deferring whole-player `Bokurano` timing proof.
    - Installed `~/.local/bin/rpv` atomically (`273280440f7108751af182e541f5d031dee7442e84600547b466f820f8ac3089`) with rollback at `target/installed-before-interp-opt-1112/rpv` (`49fb19cc…85c0`).
  - Final Stage 4 gains (`baseline-native` -> `rpv --bench-interp`, RTX 3080 Ti, `validation=true`, p50):
    - `1080p_nv12`: `analysis_total` `12.082 -> 2.903 ms` (4.16×), `est_search` `8.095 -> 2.111 ms` (3.84×), `blend_total` `1.139 -> 0.634 ms` (1.80×), `synth_canvas_all` `1.665 -> 0.604 ms` (2.76×), `upload_pack_cpu` `3.320 -> 0.413 ms` (8.04×); 60 Hz budgets: `steady` `15.89 -> 2.59 ms`, `camera` `17.03 -> 2.31 ms`, `all` `15.89 -> 4.35 ms`.
    - `1080p_p010`: `analysis_total` `12.040 -> 2.966 ms` (4.06×), `upload_pack_cpu` `4.586 -> 0.921 ms` (4.98×); 60 Hz budgets: `steady` `14.41 -> 2.42 ms`, `camera` `15.50 -> 2.54 ms`, `all` `14.41 -> 4.77 ms`.
    - `1080p_to_4k`: `analysis_total` `11.766 -> 2.905 ms` (4.05×), `synth_canvas_camera` `1.532 -> 1.134 ms` (1.35×), `synth_canvas_all` `5.599 -> 2.013 ms` (2.78×); 60 Hz budgets: `steady` `14.95 -> 2.61 ms`, `camera` `16.09 -> 2.43 ms`, `all` `14.95 -> 4.29 ms`.
    - `4k_to_4k`: `analysis_total` `12.594 -> 2.829 ms` (4.45×), `est_search` `8.050 -> 1.862 ms` (4.32×), `synth_canvas_all` `7.103 -> 1.903 ms` (3.73×), `upload_pack_cpu` `23.901 -> 1.936 ms` (12.35×); 60 Hz budgets: `steady` `15.65 -> 2.04 ms`, `camera` `15.65 -> 1.95 ms`, `all` `15.65 -> 4.06 ms`.
  - Risk: `u8` pyramid discarded cleanly; kernel `Xid` latch = 0.

## Decisions & Discarded Approaches
- **Discarded (`u8x4` pyramid):** Packing `Estimator` L1–L3 pyramid levels as `u8` saved only `~0.002 ms` in `est_down` while 3-level 8-bit requantization caused `cam_err=12.649 px` on `4k_to_4k` `cut` and `epe=0.116 px` on `pan_slow` (`QUALITY GATE: FAIL`). Reverted to lossless `f32` stored bit-exact inside `sa`/`sb: array<u32>`.
- **Discarded:** Per-thread Felzenszwalb-Huttenlocher EDT in `warp_cols` (`v[540]+z[541]` = 4.3 KB/thread causes register spill to VRAM). Replaced with 1-WG-per-row / 1-WG-per-col shared-memory EDT.
- **Discarded:** Naive skipping of `hold_cell` in `Mode::All` (`Completa`), because `held_pair()` runs before `pc.local == 0u` check. Instead, skip `hold_cell` only in `Mode::Steady` (`Leve`), and skip `match_bits` + `warp_*` in `Mode::All`.
- **Discarded:** Sharing `match_bits` -> `hold_cell` at `scale == 2` (4K), where `unit/2 = 1` shifts sampling by `(1, 1)` px. Share only when `scale == 1`.
