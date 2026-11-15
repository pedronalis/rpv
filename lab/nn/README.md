# rpv restoration lab (pilot)

Trains the four small restoration networks (A, B, C, D) of `docs/plans/2026-11-15-restauro-nivel-2.md`.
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
    python3 scripts/phase9-lab.py train C                      # A, B, D likewise

Exit 75 from `phase9-lab.py` means it yielded (a display is lit, the player runs, a timing proof is pending,
the isolated Hyprland is busy, or `target/phase9/lab/PAUSE` exists in the main checkout). Run it again later;
it resumes from the last complete checkpoint. Exit 3 is an Xid latch: stop and read the journal.
The trainer only touches the GPU through `phase9-lab.py`.

## Data

Output under `/media/SSD/IA/rpv-nn/` (ceiling 25 GB), described by `manifest.json`.
Tiles are 8-bit PNG with channel order R=Y', G=Cb, B=Cr (coded values, 4:4:4, chroma upsampled bilinearly
with left siting). Sets: `anime/hr` (512x512 target), `anime/lq1x` (degraded, same size),
`anime/lq2x` (degraded after a 2x downscale, 256x256). Degradation encodes whole 4 s clips with x264
(CRF 20-32) or x265 (CRF 22-34), 30% twice; each clip is rejected if its PSNR against the target is too low
or a shift/neighbour-frame test fits better. Targets are Blu-ray sources with mean quantizer step <= 3.
Held-out for evaluation, never in training: three streaming anime episodes and one film (listed in the manifest).

## Training

Configs `configs/{A,B,C,D}.yml`: 100k iterations, checkpoint every 1000 (model, EMA model and training state,
safetensors). The 1x set pairs with models B and C, the 2x set with A and D (the 2x configs point at `lq2x`).
Losses: Charbonnier + MS-SSIM only. The guard runs the trainer in a user scope at nice 19, 4 CPUs, 10 GB memory,
in 15 minute chunks; a stop sends SIGINT (the trainer finishes the iteration and saves), SIGKILL after 10 s.
A checkpoint cut by a kill is moved to `quarantine/` before the next start, so resume uses the previous one.
