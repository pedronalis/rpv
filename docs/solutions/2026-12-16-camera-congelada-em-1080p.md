# Camera froze every 1080p H.264 pan (16/12/2026)

From 11/12 (db0d7059, hw-sampled classify) to 16/12, Camera showed picture a for every in-between of a 1080p H.264 pan, and CamFlow (added 14/12) never ran on one.

- **Normalised sampling divides by the texture, never by the picture.** A 1080p H.264 picture decodes into 1920x1088 storage (`GpuFrame::extent()`); `pc.w`/`pc.h` are 1920x1080. The classify's `bilinear()` and the chroma `far` sample divided by the picture size, so b was stretched 0.7% (8 px at the bottom). The camera then never explained a pan, the hold measure passed 1.8 on all of them, and `HOLD_CARRY` latched it to the cut. Integer `textureLoad` and anything dividing by `textureDimensions` were right.
- **Exact-extent uploads hide it.** `Motion::upload` makes pictures of the exact size, so every synthetic proof passed. `a_clean_pan_in_padded_storage_is_not_held` decodes real 1080p H.264 (Orb S01E01 at 49.9 s): 18 of 18 pan pairs over the limit before (worst 2.11), 0 after (worst 1.10).
- **Reading it in the player:** `RPV_CAMFLOW_STATS=1` prints `skip_held`; in the Orb opening it was 372 of 372 before, 0 after. An engine dump (`RPV_INTERP_DUMP_ENCODED`) at a pair midpoint that matches source a at shift (0,0) is a held pair.
- **Open, found once CamFlow ran:** big credits over a pan tear. CamFlow's `fixed_stroke` high-pass looks ±3 px, so it only marks 2-4 px strokes; inside a thicker stroke it sees nothing and the stroke rides with the pan. The legacy camera path keeps the same credits clean.
