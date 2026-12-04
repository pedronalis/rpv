# Upscaled-master mark: calibration

The background scan measures, on the luma of each keyframe it decodes, the horizontal spectrum
energy at 0.9-1.0 of Nyquist relative to 0.3-0.4, in dB (`rpv_image::master::high_band_db`).
The file value is the median over the measurable keyframes (6 positions, 10% to 90% of the
duration). `upscaled` = median below `UPSCALED_BELOW_DB` = **-19.1 dB**.

## Calibration: 23 library files (read-only, real scan, 6 keyframes each)

| File | Size | Median dB | Marked |
|---|---|---|---|
| Guin Saga S01E14 (BD) | 1920x1080 | -25.7 | yes |
| Arion (BD) | 1920x1080 | -23.0 | yes |
| Videodrome 1983 | 1918x1036 | -21.3 | yes |
| Mushoku Tensei S01E01 (BD) | 1920x1080 | -20.8 | yes |
| Summer Wars (WEB) | 1920x1080 | -20.6 | yes |
| Bokurano 18 | 1280x720 | -20.5 | yes |
| Venus Wars (BD) | 1920x1080 | -20.0 | yes |
| The Boy and the Heron | 1920x1036 | -18.2 | no |
| The Fly 1986 | 1916x1040 | -18.2 | no |
| Takt Op. Destiny E01 | 1920x1080 | -17.0 | no |
| Kino no Tabi 01 (SD) | 704x480 | -16.8 | no |
| Seppuku 1962 | 1920x794 | -15.7 | no |
| Black Clover 001 (BD) | 1920x1080 | -14.9 | no |
| TO BE HERO X E13 | 1920x1080 | -14.6 | no |
| Solo Leveling E07 | 1920x1080 | -13.3 | no |
| Double Indemnity | 1920x1080 | -13.2 | no |
| Demon Slayer Infinity Castle | 1920x1080 | -13.2 | no |
| Ghost in the Shell SAC 2nd GIG E25 | 1920x1080 | -12.2 | no |
| GNOSIA E11 | 1920x1080 | -11.3 | no |
| Dragonslayer | 1920x800 | -11.0 | no |
| The Third Man | 1920x1080 | -10.4 | no |
| Captain Harlock TV 10 | 1440x1080 | -10.4 | no |
| Evangelion NGE 16 | 1440x1080 | -8.2 | no |

Kite (MPEG-2) is not supported by the scan and was skipped.

## Threshold

Widest gap in the sorted list: Venus Wars -20.0 to Heron/Fly -18.2 (1.8 dB). Threshold in the
middle, -19.1. Next gaps are 1.25 dB (-18.2 to -17.0) and 1.05 dB (-16.8 to -15.7).

Files within 1.5 dB of the threshold: Venus Wars (-20.0, marked), The Boy and the Heron (-18.2,
not marked), The Fly (-18.2, not marked). Mushoku Tensei, Summer Wars and Bokurano sit at
-20.5 to -20.8, 1.4 to 1.7 dB below it.

## Where this disagrees with the earlier research values

The brief's anchors were pooled by power across frames at 20-80% of the duration. A frame with
strong texture dominates that pool. The scan takes the median of per-frame dB values instead,
which resists a single textured frame. Checked on the same frames with an independent numpy
implementation (Venus Wars at 620.8 s: -19.61 vs -19.66 dB), so the measurement itself agrees.

- Bokurano 18: -20.1 (research) vs -20.5 (scan). Marked in both.
- Arion: research -13.7, scan -23.0. Per keyframe: -12.2, -23.7, -25.8, -20.7, -24.5, -22.4. Five
  of six frames are far below the threshold; the first one is the outlier. Marked.
- Venus Wars: research -11.8, scan -20.0. Per keyframe -19.7 to -21.4; a frame at 1000 s reads
  -12.6, so frame choice decides. Marked.
- Black Clover: the brief quotes episode 03 (-17.8); the library holds episode 001, which
  scans at -14.9 (per keyframe -12.7 to -18.2) and is not marked.
- GNOSIA -11.3 and The Third Man -10.4 match the anchors and are not marked.

Consequence: a false mark only enables the edge-directed enlargement for any enlargement
instead of at least 1.5x, which is still the filter that measured better than the player's
scaler. A missed mark leaves the file on the normal rule.
