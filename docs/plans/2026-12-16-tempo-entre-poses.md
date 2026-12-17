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
- [ ] 3. Only if step 2 misses 35 ms or 3 px: 3 and 7 advances per pose from the pair's own flow,
  without running the network per refresh. Found 16/12: RIFE costs 3.36 ms a run at 1080p, and its
  timestep is the literal `"0.5"` of the generated input pass (`rife_wgsl.rs`; int8 code 64 = 128 t,
  so t = k/8 is exact): re-running blocks 0-4 at t = 1/4 and 3/4 per pair is affordable. It needs a
  third frame ahead in the scheduler (on threes the 1/4 picture is due before `b` is two ahead) and
  one pool frame per phase. Proof: `rife2x_walk_glides_through_the_pose` through
  `phase7-offscreen-guard.py`, then step 2's run. Cost: ~15 min machine.
- [ ] 4. Cross-check: another episode with 2s and 3s drawing and a pan under it; no double outline,
  grain kept, still background still. Frame budget 6.06 ms at 165 Hz with restoration on
  (`timing.py`); if it does not fit, fewer interpolation phases, restoration stays.
  Cost: ~15 min machine. 🔍 `/code-review low` (engine timing).
- [ ] 5. Install over the installed base (copy-then-rename, rollback in
  `target/installed-before-pose-time/`, `warm-shader-cache.sh`, `handoff.md`).

## Risks

- Lookahead: the next pose may not be decoded in time; the rule falls back to today's.
- A dramatic pause (held drawing that is not a walk) must not start gliding: the window only opens
  inside a run whose length matches the cadence of the pairs before it.
- Seek or cut mid-run: stale `pose_ns` would open the window too early; reset on both.

## Decisions

- Câmera stays camera-only: moving characters there changes every anime (rejected).
- Time first, then more phases: the time fix alone took the longest wait from 92.5 to 20.2 ms.
- RIFE as a teacher (Part 3) only if this leaves motion defects; it never ships in the player.
