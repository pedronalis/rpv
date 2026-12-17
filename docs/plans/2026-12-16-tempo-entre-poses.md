# Time between poses in Completa (rife2x)

Goal: a character drawn on 2s or 3s glides through the whole time a pose is held instead of standing
still ~105 ms and jumping in ~21 ms. Completa only; Câmera stays camera-only. No new training.

Origin: Pedro, 16/12 17:50, "Ta tudo tremendo". Measured by Astra in `~/.cache/astra-rpv-1612/deep`
(`cadence.py`, `pace.py`, `cadence.txt`): Orb walk 94.3–96.4 s, drawing on 3s, 13 px per 125 ms.
Today's rule puts the one invented picture in the last half of the last repeated frame: longest wait
92.5 ms. Spreading the same advance over the pose: 20.2 ms (17.9 ms reusing the same frames).

## Contracts

- `crates/rpv/src/interp.rs`
  - `pub fn want_2x(span: Option<Span2x>, repeats: bool, t_ns: i64, held: bool) -> Want2x` keeps its
    signature; `Span2x` gains the start of a's held run:
    `pose_ns: i64` = the time a's drawing first appeared (the first frame of its run of
    `PairVerdict::Duplicate` pairs), `== before_b_ns` when a is not repeated.
  - The invented window becomes `b - d/2 <= t < b` with `d = b_ns - pose_ns` only when the next pose
    `b` was decoded and its pair built by `pose_ns + d/2`; otherwise `d = b_ns - before_b_ns`
    (today's rule, audio never waits).
  - Cadence tolerance: 125 and 126 ms (1001/1000 rounding) count as the same run.
  - `pose_ns` resets on seek, cut, scene change (`SCENE_CHANGE_DIFF`) and pause.
  - Unchanged: blink, mouth, pause and disocclusion handling; `Want2x::settle`.
- `crates/rpv-vkvideo/tests/motion_gpu.rs`: new ignored test `rife2x_walk_glides_through_the_pose`
  on the Orb walk fixture: longest still stretch and largest jump of the character's path.

## Steps

- [ ] 1. Red tests for `want_2x` with a held run (3s, 2s, 125/126 ms, next pose late, after seek).
  Proof: `python3 scripts/cpu-proof-guard.py --heavy -- cargo test --release -p rpv --lib interp::`
  fails on the new tests only. Cost: ~4 min CPU, PC free.
- [ ] 2. `pose_ns` in `Span2x` from the run of duplicates, readiness check against `pics.get(1)` and
  its link. Proof: step 1 green; whole player in `hypr-isolado` at 165 Hz on a copy of the build,
  Orb 94.3–96.4 s, Completa, `deep/pace.py`: longest still ≤ 35 ms, largest jump ≤ 3 px, no missed
  presents. Cost: ~10 min machine, PC free (isolated Hyprland).
- [ ] 3. Only if step 2 misses 35 ms or 3 px: 3 and 7 advances per pose from the pair's own flow,
  without running the network per refresh. Proof: `rife2x_walk_glides_through_the_pose` through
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
