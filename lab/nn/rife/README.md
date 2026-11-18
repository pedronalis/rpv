# RIFE 4.26 bundle

The player's form of RIFE 4.26 (scale 1.0, t = 0.5): `head.rpvnn`, `block0..4.rpvnn` and the manifest `rife426.json`.
The passes between the files are engine code, defined in `../FORMAT.md`, "RIFE bundle", and by `rife_ref.py`.

Weights: `flownet_v4.26.pkl` from Practical-RIFE 4.26 (`target/completa-anime/rife/dl/`), SHA-256
`45c7f74156704769dc9f85cfcaf8552e1e926f9399dcfa3a553dee88fac6f53f` (checked by the exporter).

Calibrations (copies, the exporter reads these):

- `calib/act-s1.0.json`: activation maxima of every quantised convolution at scale 1.0, from
  `target/completa-anime/planes/q8/calib-s1.0.json` (SHA-256 `866b53a8...`; written by `planes/q8` on the
  calibration pairs of that step). Activation scale = `max / 127` in float32.
- `calib/input-s1.0.json`: per-channel maxima of each block's input, from
  `target/completa-anime/planes/q8b/calib-input.json` (SHA-256 `67f07f99...`). Quad scale = largest
  `max x gain` of the quad's 4 channels / 127.

Regenerate (CPU is enough; the lab interpreter is `rpv-restauro2-lab/lab/nn/.venv/bin/python -I`):

    python rife_export.py <flownet_v4.26.pkl> <out_dir>                  # mask gain pow2 (the bundle)
    python rife_vectors.py write <out_dir> <vectors_dir>                 # CPU, about 3 minutes (4 threads)
    python rife_vectors.py check <out_dir> <vectors_dir>                 # exact re-run, about 1.5 minutes
    python rife_ref.py proof2 <out_dir> <out.txt>                        # GPU: float bundle vs the PyTorch net
    python rife_ref.py proof1 <out_dir> <out.tsv>                        # GPU: six clips vs planes/q8b/pi.py

`RIFE_REF_CPU=1` runs the proofs on the CPU (proof 2 about 3 minutes; proof 1 needs the GPU). Run heavy CPU work through `scripts/cpu-proof-guard.py --heavy --` and GPU work through `phase3-screen-guard.py`.
The export is deterministic: the same pickle and calibrations give the same bytes.
