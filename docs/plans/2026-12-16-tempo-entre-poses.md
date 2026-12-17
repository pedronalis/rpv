# Time between poses in Completa (rife2x)

Goal: a character drawn on 2s or 3s glides through the whole time a pose is held instead of standing
still ~105 ms and jumping in ~21 ms. Completa only; Câmera stays camera-only. No new training.

Origin: Pedro, 16/12 17:50, "Ta tudo tremendo". Measured by Astra in `~/.cache/astra-rpv-1612/deep`
(`cadence.py`, `pace.py`, `cadence.txt`): Orb walk 94.3–96.4 s, drawing on 3s, 13 px per 125 ms.
Today's rule puts the one invented picture in the last half of the last repeated frame: longest wait
92.5 ms. Spreading the same advance over the pose: 20.2 ms (17.9 ms reusing the same frames).

## Contracts

- `crates/rpv/src/interp.rs`
  - `want_2x(span, repeats, t_ns, held)` keeps its signature and `Span2x` its fields: `pics` holds
    distinct drawings only (repeats go to `dups`), so `a_ns` already is the time a's drawing first
    appeared; no `pose_ns` field. A seek or cut resets `pics`, so there is no stale pose time.
  - `d = b_ns - a_ns` when `round((b_ns - a_ns) / (b_ns - before_b_ns))` is 2 or 3 (on twos or
    threes; 125 and 126 ms round the same), else `d = b_ns - before_b_ns` (today's rule: no repeat,
    or a pause of 4+ frames). Window `b - d/2 <= t < b`.
  - `pub fn rule_pair_2x(ahead: [Option<u64>; 2], repeat_ahead: bool, b: Option<u64>) -> bool`;
    `pub fn pair_2x(want: Want2x, rule_pair: bool) -> Want2x`. On threes the window opens while a
    repeat of a is on screen with another repeat ahead and then `b`.
- `crates/rpv/src/neural_slices.rs`, `PairedScheduler::frame_inner`: with a `Duplicate` ahead, the
  ready pair is `(ahead[0], ahead[1])`; that ask adopts the picture but is not counted (the pair is
  counted once, when its own first frame is on screen, as before: no new late pairs toward
  `SETTLE_AFTER_LATE_PAIRS`).
- `crates/rpv/src/gpu_quality.rs`, `PairFrames::shown(on_screen, ahead, ahead_kind)`: the same pair.
- One invented picture per pose: on threes the longest still stretch becomes half the pose (62.5 ms),
  on twos 41.7 ms. The 35 ms target needs step 3.
- `crates/rpv-vkvideo/tests/motion_gpu.rs`: new ignored test `rife2x_walk_glides_through_the_pose`
  on the Orb walk fixture (step 3): longest still stretch and largest jump of the character's path.

## Steps

- [x] 1. Red tests for `want_2x` with a held run (3s, 2s, 125/126 ms, next pose late, after seek).
  Done in `820e8456` with step 2's code: rule, repeat chain in the scheduler and pair frames
  (101 lib tests and the player's `rife2x` test pass).
  Proof: `python3 scripts/cpu-proof-guard.py --heavy -- cargo test --release -p rpv --lib interp::`
  fails on the new tests only. Cost: ~4 min CPU, PC free.
- [x] 2. The pose window, the repeat chain in the scheduler and in the pair frames (`820e8456`,
  installed from `integra/onda2-stroke-still-1612` `f9535f4e`). Player in `hypr-isolado` at 165 Hz,
  Orb 94.3–96.4 s, Completa: invented runs of 10 refreshes starting ~65 ms into the pose (were 3 at
  ~107 ms), longest still ~68 ms (was ~110), 0 missed presents, 0 late refreshes; Completa pan
  50.5–56 s unchanged (913 presents, 0 missed). Misses 35 ms and 3 px by construction (one picture
  per pose): step 3 follows. `/code-review low`: no findings.
- [x] 3. Three advances per held pose: RIFE itself at t = 1/4, 1/2, 3/4 of the pair (decided 16/12:
  scaling the t = 0.5 flow to other instants draws the character's outline ahead of it, a double
  outline, by up to a quarter of the step; the network at its own t does not). Longest still P/4
  (31 ms on threes, 21 ms on twos), jump 13/4 px on the Orb walk; 7 advances (t = k/8) only if the
  3.25 px jump shows. Split in three, each committed with its proof:
  - [x] 3a. `rpv-nn`: the block input passes read `t` from the push constants (`P.t: f32`, byte 40,
    `PUSH_BYTES` 44) instead of the literal `"0.5"`; `Rife::set_timestep(t)` takes `k/8`, `k` 1..=7
    (exact int8 codes 16 k), default 1/2; `Rife::replay(generation, cb, steps)` records the pair's
    steps again for another `t` (the cache's replay rule). Proof: offscreen test at t = 1/2
    bit-identical to today's output, t = 1/4 and 3/4 between the two pictures on a moving square
    (centroid at 1/4 and 3/4 of the path, ±1 px). Cost: ~5 min CPU + 2 min GPU.
    Done (`3f977e00`): 9 rife lib tests; offscreen `rife_timestep_moves_a_square_through_the_pair`
    green (centroid x 836.62 at 1/4, 843.54 at 1/2, 850.51 at 3/4, replay identical) and the three
    parity tests green. The network itself is not bit-stable between runs (≤ 0.0092 on 5298 px
    between two runs of the old build), so "bit-identical" was checked as within that noise.
  - [x] 3b. Player: the scheduler looks three frames ahead (`[Option<u64>; 3]`), the pair skips any
    leading repeats (`(last repeat, next drawing)`), a run is `(id, phase)` with phases 2 and 3 as
    replays of the pair's steps plus an output step, `Ready` per phase, one pool frame per phase;
    `want_2x` on a held pose opens at `a + P/4` and names phase `floor(4 (t - a) / P)`; a late phase
    shows the latest ready one (never a later phase early, never the source back). Counted once per
    pair as today. Proof: lib tests (scheduler, pair frames, rule) through the CPU guard.
    Done: instants 2/4/6 eighths (`HELD_INSTANTS`) for a drawing held 2..=3 frames, counted from
    its first frame's time; beside a restoration network every pair keeps only the middle one
    (`Invented::phased`, `Want2x::middle_only`, exactly step 2). Counted once per pair at its first
    asking refresh, including across a repeat. `cargo test -p rpv --lib` 721 ok, `--bin rpv` 79 ok,
    clippy `-D warnings` and fmt clean.
  - [x] 3c. Player run in `hypr-isolado`, Orb 94.3–96.4 s, Completa: invented runs start ~31 ms into
    the pose, three phases in order, longest still ≤ 35 ms, 0 missed presents, 0 late refreshes; pan
    50.5–56 s unchanged. Cost: ~15 min machine, PC free.
    Done (`integra/onda2-stroke-still-1612` `a6eb8407`): onset median 33.8 ms (was 65.0), 15 of 18
    runs show 2/4/6 eighths in order (the rest are the walk's edges), 15 presents per run (was 10);
    longest same picture 36.1 ms, p95 36.1, median 30.1 (was 66.4/60.5/42.3). 36.4 ms is the floor
    for three instants at 165 Hz: a 20.65-refresh pose cannot split into four stretches of 5.
    349 presents, 0 missed, 0 over 9 ms, 0 late. Pan 913 presents, 0 missed, max 6.09 ms.
- [x] 4. Cross-check: another episode with 2s and 3s drawing and a pan under it; no double outline,
  grain kept, still background still. Frame budget 6.06 ms at 165 Hz with restoration on
  (`timing.py`); if it does not fit, fewer interpolation phases, restoration stays.
  Cost: ~15 min machine. 🔍 `/code-review low` (engine timing).
  So far (GNOSIA E01, three instants before the fix, `hypr-isolado` 2560x1440@165): threes longest
  36.2 ms (pose 66.4), twos median 18.1 / p95 24.1 (pose 42.1/48.2), mixed p95 36.1 (66.2), pan
  unchanged; 0 missed, 0 over 9 ms, the 6.06 ms budget held. The dump showed two pairs of eyes at
  2/8 and 6/8 on a 60 px head turn (670.5 s, 672.7 s): the bad-fit hold measured at those instants
  (the far warp misfits on its own) pasted picture a over a face the network had right; without the
  hold the int8 reference matches the original RIFE 4.26 (p99 4-9). Fixed in `65c573e0`: the middle
  runs first and replays skip the fit and hold passes. Reference with the middle's maps reused:
  p99 vs the original 21 -> 7 and 28 -> 11 on the bad pair, single face in the sheet; offscreen
  timestep and hold-bounds tests green; `/code-review low` over `cfaf3f10..65c573e0`: no findings.
  Armed: the player rerun with the fix (`$S/q/mid.sh`: g3, g2, gmix timing + d3, dmix dumps), which
  waits for the displays to wake (the screen guard yields while they sleep).
  The rerun with `65c573e0` showed a second fault: on a fast zoom (673.5 s, 673.2 s) the middle's
  hold map has a hole over the face, so all three instants showed two faces. Fixed in `495cbc0e`:
  a close pass (dilate then erode, 4 texels) fills holes in the middle's hold before the final
  pass; nothing held is released. Reference: face hold 0.387 -> 0.438 and 0.228 -> 0.253, the slow
  walk (672.7 s) unchanged. Offscreen: the close pass equals the CPU close (2792 filled texel
  channels, 0 wrong, padding untouched), timestep and hold-bounds tests green; `cargo test -p rpv
  --lib` 730 ok, `-p rpv-nn --lib` 57 ok, clippy and fmt clean. Player (`hypr-isolado`
  2560x1440@165, build `ee1032ea`): engine dump vs the closed reference p99 2-11 on the zoom pairs
  (the previous build 15-77), one face at 2/8, 4/8 and 6/8 (`$S/sheets/engclose.png`); threes p95
  36.1 ms, max 42.2 (the first instant after the start); mixed p95 30.1, 0 missed, frame max
  6.13 ms; 0 Xids. Grain and still backgrounds: the close pass only widens where picture a is held,
  so it cannot drop grain or move a still background. Done 17/12.
- [x] 5. Install over the installed base (copy-then-rename, rollback in
  `target/installed-before-pose-time/`, `warm-shader-cache.sh`, `handoff.md`).
  Done 17/12 ~00:50 BRT: `integra/onda2-stroke-still-1612` `c70b6610` (= merge of `65c573e0`),
  SHA-256 `3915f740…d3ae3c`, rollback `target/installed-before-three-instants/rpv` (`034a8187…`,
  step 2); warm-shader-cache exit 0 (12 kinds of video).
  Reinstalled 17/12 ~11:28 BRT with the close pass: `ee1032ea` (= merge of `495cbc0e`), SHA-256
  `be9f3e31…ee902919`, rollback `target/installed-before-hold-close/rpv` (`3915f740…`);
  warm-shader-cache exit 0 (12 kinds of video).

## Risks

- Lookahead: the next pose may not be decoded in time; the rule falls back to today's.
- A dramatic pause (held drawing that is not a walk) must not start gliding: the window only opens
  inside a run whose length matches the cadence of the pairs before it.
- Seek or cut mid-run: stale `pose_ns` would open the window too early; reset on both.

## Decisions

- Câmera stays camera-only: moving characters there changes every anime (rejected).
- Time first, then more phases: the time fix alone took the longest wait from 92.5 to 20.2 ms.
- RIFE as a teacher (Part 3) only if this leaves motion defects; it never ships in the player.
