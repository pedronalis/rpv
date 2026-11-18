# Stutter and stalls in 1080p: the full restoration does not fit the 165 Hz refresh

**Symptom (18/11):** "a tela voltou a dar aquelas flickadas de ficar se movendo e também está
travando depois de um tempo", on a 1080p HEVC episode with `interp=camera` and all nine image
keys on. Not the direct-scanout flashes (`tela-pisca-preto-scanout-direto.md`): no modeset in the
Hyprland log during the session.

**Cause (measured in the isolated Hyprland, 2560x1440 at 165 Hz, byte copies of the installed
builds, same episode from 0 s):** per-source-frame image work holds the presentation.

- `image-edge-upscale` at 1080p costs about 14 ms of GPU per source frame and loses 2.4 refreshes
  per source frame in every interpolation mode: 100 to 110 presents/s instead of 166.
- Without it, `interp=camera` plus the level-2 stages still loses one refresh per source frame
  (130 to 145 presents/s) and gets worse after about 90 s. `interp=steady` holds: 163 to 165/s.
- With only `image-deband`, `camera` is clean (166/s, 4 refreshes without a new frame in 144 s).

**Why it shipped:** the whole-player rhythm proof of the edge upscale (16/11) only used 720p
files. Bokurano 18 and Kurozuka 03 are 1280x720; the handoff called Bokurano "1080p". A cost
proof must name the resolution it ran at, read from the file (`ffprobe`), not from memory.

**Remedy applied:** the `image-edge-upscale=yes` line removed from Pedro's `rpv.conf`; he moved
to `interp=steady` himself. The binary is unchanged.

**Check:** `bash target/trava-18nov/run.sh <tag> <off|steady|camera> 150 0 <image keys>` then
`python3 target/trava-18nov/analyse.py <tag>`; healthy is about 166 presents/s and single-digit
"atualizações sem quadro novo". One missed refresh is a 12.1 ms gap, so count the checker's
missed refreshes, not gaps above 12.5 ms.

**Open:** (1) code fix: image work must not hold the present, or a stage switches itself off when
it does not fit the refresh interval; until then the edge upscale is proven only for 720p;
(2) which level-2 stage costs the refresh per source frame in `camera`; (3) a second complaint
the same evening ("travou nos primeiros segundos") coincided with load 55 to 76 on 20 threads and
exhausted swap from other projects; under that load the isolated copy took 15 s to leave the
first picture. The player has no pipeline cache of its own and no log of Pedro's own sessions,
so his real start-up time could not be read back.
Evidence: `target/trava-18nov/`.
