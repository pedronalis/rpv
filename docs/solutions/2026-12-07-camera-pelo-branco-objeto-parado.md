# Camera mode: fur redrawn on a pan taken for a fixed object

Symptom (07/12, S01E04 of Mushoku Tensei, 57-61 s, vertical tilt): the white coat and fur collar
"glitch" for a frame during the pan in Camera mode.

Cause: `match_bits` in `motion.wgsl` seeded fixed-object evidence wherever `a` did not match `b` one
camera step on. Fur and white cloth are redrawn or boil 15-19 levels every frame while riding the
camera, so they failed that match, the warp mask grew around them and `warp_weight` froze the patch
at frame `a`: torn fur tips in the in-between (worst local error 36 levels on the coat).

Fix (`b7e2612`): a unit is evidence only when it also differs from `b` in place less than it differs
from `b` one step on (`stayed < moved`). A drawing that changes while riding the camera explains
neither and travels; a fixed object stays.

Margins measured: 0.5, 0.75 and 1.0 all clean the coat (local 0.2). Fixed thin strokes over a
textured pan tear 80 / 25 / 20 of 8184 px (test limit 40), so 1.0 was kept. Bokurano 18 robot
unchanged at 1.0.

How it was measured, cheaply:
- Simulate the seeds in numpy first (3x3 mean of `a - shift(b, step)` against `a - b`, 7x7 count
  >= 14) on decoded frames; it ranks margins in seconds without a build.
- Engine on raw yuv420p10le pairs: `camera_pairs_from_files` with `RPV_CAMERA_PAIRS`; error of the
  mid against `a` shifted by half the step, on the bright coat mask, local 25x25 max per pair.
- Running all ignored GPU tests in one process loses the Vulkan Video device after ~13 tests (same
  with the old binary): run each GPU test in its own process with `--exact`.
