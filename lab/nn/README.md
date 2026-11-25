# rpv restoration lab (pilot)

Trains the five small restoration networks (A, B, C, D, E) of `docs/plans/2026-11-15-restauro-nivel-2.md`.
Code and configs only. No frame from the media library is ever committed or leaves the machine.

Trainer: traiNNer-redux (Apache-2.0), pinned at `686293190aca3e432a42b6155dbc94ea51c4bf9f`, cloned into the
ignored directory `lab/nn/trainer`. Python 3.12, torch 2.10.0+cu128 through the uv project in this directory
(the trainer declares torch>=2.11 and refuses to start otherwise; `run_trainer.py` skips only that version gate). No wandb, no telemetry (`run_trainer.py`
disables them and caps GPU memory at 6 GiB).

## Commands (from the checkout root)

    lab/nn/setup.sh                                  # clone + pin the trainer, uv sync
    python3 scripts/cpu-proof-guard.py --heavy -- uv run --project lab/nn lab/nn/prep.py
    python3 scripts/cpu-proof-guard.py --heavy -- uv run --project lab/nn lab/nn/prep.py --verify-manifest
    python3 scripts/phase9-lab.py status
    python3 scripts/phase9-lab.py measure C --iterations 500   # writes target/phase9/lab/measure-C.json
    python3 scripts/phase9-lab.py train C                      # A, B, D, E likewise

Exit 75 from `phase9-lab.py` means it yielded (a display is lit, the player runs, a timing proof is pending,
the isolated Hyprland is busy, or `target/phase9/lab/PAUSE` exists in the main checkout). Run it again later;
it resumes from the last complete checkpoint. Exit 3 is an Xid latch: stop and read the journal.
The trainer only touches the GPU through `phase9-lab.py`.

## Data

Output under `/media/SSD/IA/rpv-nn/` (ceiling 25 GB, checked after every clip), described by `manifest.json`.
Tiles are 8-bit PNG with channel order R=Y', G=Cb, B=Cr (coded values, 4:4:4, chroma upsampled bilinearly
with left siting). Sets: `anime/hr` (512x512 target), `anime/lq1x` (degraded, same size),
`anime/lq2x` (degraded after a 2x downscale, 256x256). Degradation encodes whole 4 s clips with x264
(CRF 20-32) or x265 (CRF 22-34), 30% twice; each clip is rejected if its PSNR against the target is too low
or a shift/neighbour-frame test fits better. The training contract is: any source file whose own probed mean quantizer step is <= 3.0 (Blu-ray or
streaming master); every candidate file is probed and those above 3.0 are dropped and listed in the manifest.
The title list lives in `prep.py` (15 titles from the SSD and the LaCie disk, up to about 110 tiles per clip,
no title over 12% of the tiles). 10-bit sources are decoded at 10 bits and reduced by plain rounding
(`(code10 + 2) >> 2`), no dither, limited range kept as coded; the manifest records `bit_depth` per source.
Every clip has a SHA-256 over its tile files, and `--verify-manifest` re-checks all of them.
The 2x set is 1080p -> 540p (the only geometry a scale-2 network allows with 1080p targets; the plan's
"720p" was wrong).
Held-out for evaluation, never in training: three streaming anime episodes and one film (listed in the manifest).

## Training

Configs `configs/{A,B,C,D,E}.yml`: 100k iterations, checkpoint every 1000 (model, EMA model and training state,
safetensors). The 1x set pairs with models B and C, the 2x set with A, D and E (the 2x configs point at `lq2x`).
`Dq` and `Eq` fine-tune the pilot EMA of D and E for 300k iterations with the int8 simulation (`qat.py`): the config's
network type is `compact_qat` / `spanf3_qat`, and the train-mode forward then fake-quantises every convolution as
FORMAT.md's int8 scheme says. Checkpoints are the same files as without it. `F` (compact 1x, 24 x 6) and `G` (16 x 12)
are larger 1x candidates, 100k iterations like the pilot.
Losses: Charbonnier + MS-SSIM only. The guard runs the trainer in a user scope at nice 19, 4 CPUs, 10 GB memory,
in 15 minute chunks; a stop sends SIGINT (the trainer finishes the iteration and saves), SIGKILL after 10 s.
Each chunk gets its own data order (the seed is 1024 plus the iteration it resumes from; the pinned trainer
reseeds the epoch identically on every resume). The trainer never outlives the guard: SIGINT, SIGTERM and SIGHUP
stop it on a checkpoint; the scope has a runtime cap of 16 minutes and the trainer dies with the guard even on
SIGKILL (parent-death signal); any failing check is a stop (exit 75, reason in `target/phase9/lab/<model>-last.json`);
the lock is released only after the trainer scope is confirmed empty.
A checkpoint cut by a kill is moved to `quarantine/` before the next start, so resume uses the previous one.

## Redraw target and the R configs

`teacher.py` writes `anime/hr-redraw`: every `anime/hr` tile redrawn by the public Real-ESRGAN anime network
(`realesr-animevideov3.pth`, SRVGGNetCompact 64 x 16, 4x, BSD-3, in `/media/SSD/IA/rpv-nn/teacher/`), in fp32 on
BT.709 limited-range RGB, clipped, averaged over each 4x4 block back to 512x512 and stored in the layout of `hr`.
Lab only: the teacher never reaches `export.py` or an `.rpvnn`. It skips tiles already written, writes through a
temporary name, stops after the current batch on SIGINT/SIGTERM, refuses to pass the 25 GB ceiling and, once every
tile is there, records folder, count, teacher SHA-256 and recipe under the manifest's `hr_redraw` key (outside
`total_bytes`; `prep.py --verify-manifest` counts the folder against the ceiling and the tiles).

    python3 scripts/phase9-lab.py teacher            # progress and rate in target/phase9/lab/teacher.log
    python3 scripts/phase9-lab.py teacher --verify   # recomputes 10 seeded tiles: at most 1 code value apart
    python3 scripts/cpu-proof-guard.py --heavy -- env CUDA_VISIBLE_DEVICES= uv run --project lab/nn python -m unittest lab/nn/test_teacher.py

`R2`, `R1a`, `R1b` fine-tune the EMA of `Dq` (300k), `C` and `F` (100k) on that target for 100k iterations with the
int8 simulation from the start (`compact_qat`), lr 1e-4, the inputs still `lq2x` / `lq1x`. `measure` reports only
their own measured rate (no FLOPs projection). `target/phase9/lab/redraw.sh` (not tracked) queues teacher, verify,
a 500-iteration R1a smoke run and the three trainings.
