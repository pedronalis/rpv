# Edge-directed 2x luma trial (step 6 of the restoration level 2 plan)

Measures PSNR-Y / SSIM-Y of a per-bucket linear 2x upscaler (RAISR/RAVU-lite, k = 5 and 7) against the
player's scaling filter on held-out anime frames. Output in `target/restauro2/edi-trial/` (not committed):
`report.md`, `report.json`, `weights-k{5,7}.npz`, `crops/`. Frames go to `/media/SSD/IA/rpv-nn/edi-trial/`.

Everything (self-check, frame decode, fit, evaluation, crops) from the checkout root:

    python3 scripts/cpu-proof-guard.py --heavy -- env CUDA_VISIBLE_DEVICES= uv run --offline \
      --project /home/pedro/dev/worktrees/rpv-restauro2-lab/lab/nn python lab/edi/trial.py

One stage only: append `selfcheck`, `frames`, `fit`, `eval` or `crops`.

Baseline proof against the Rust filter (one-off, needs a scratch crate that points its bin at
`lab/edi/polar_ref.rs` and depends on `crates/rpv-image` by path, built with `cargo build --offline --release`):

    python3 scripts/cpu-proof-guard.py --heavy -- uv run --offline --project <lab/nn> \
      python lab/edi/trial.py polarcheck --binary <path to built polarref>

`selfcheck` also compares the numpy separable filters with all 3632 coefficients of
`crates/rpv-image/tests/fixtures/filter.csv`.

Choices: luma only, Y' coded values (the player scales in a gamma 1/2.4 domain, which is the signal
domain for SDR; no extra transfer applied here). "Current" = polar Catmull-Rom with antiringing 1.0 when both
axes grow, separable Lanczos3 when they shrink. Buckets: 24 angles x 3 strengths (quantiles 0.70/0.92 of the
gradient magnitude) x 3 coherences (terciles among the stronger pixels). Fit: ridge towards Catmull-Rom
(1e-3 of the mean diagonal + 1), on patch-mean-subtracted data so flat stays flat; no symmetry sharing.
Fit and compressed-case tiles come from disjoint clips.
