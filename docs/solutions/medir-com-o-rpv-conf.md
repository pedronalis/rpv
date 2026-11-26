# Timing proofs ran without Pedro's image options

**Symptom (26/11):** proofs reported the player smooth at 1080p while Pedro saw stutter and the
1x restoration switching itself off.

**Cause:** any of `--log-timing`, `--duration`, `--dump-frame`, `--ui-test`, `--text-test` or
`--test-pattern` makes the run "automated", and an automated run ignores `rpv.conf` except the
track languages (`Opts::automated`, `run_settings` in `main.rs`). Every timing proof so far ran
with no image stages beyond what its own flags named.

**Remedy:** the camera harness (`~/.cache/rpv-camera/harness/run.sh`) passes Pedro's options as
flags (`PEDRO=` overrides them; `NOLOG=1` drops `--log-timing` so the copied `rpv.conf` is read).
`sub-style` has no switch: a flag run draws subtitles in the default style.

**Check (26/11, 1080p Steady, 165 Hz):** flags versus `rpv.conf` gave the same chain cost
(6.23 against 6.74 ms median per new frame) and the same network (1x on). The final step is
0.12 against 0.47 ms at p95, the gap being the Crunchyroll subtitle style.

**Second trap, same day:** a run where the network fell off measures a different player. The
1080p chain costs 6.2 ms with the 1x network and 19.2 ms without it; 12.9 ms of that is the edge
stage running at source size again (19.23 ms against 6.33 ms with the edge key off). Every timing table must say whether the network stayed on; grep the log
for `network off at` and `could not keep up` (the line `rpv-restore1x-film-v1.rpvnn: not listed`
is harmless and always present).

**Third trap:** another project's `llama-server` holding 7 GB of the 12 GB card turned three of
four runs into `ERROR_OUT_OF_DEVICE_MEMORY` with interpolation and the network off. The harness
gate now also waits for less than 6.5 GB of VRAM in use.

**Fourth trap:** a 40 s run without a long pan proves nothing about the network staying on. The
network fell off 37 s into a 120 s run, after a pan: invented pictures carry their own ids, had
no network run, and each counted as late until the give-up rule fired at 48 (fixed in 7573886:
only a frame whose own run is in flight is late). A 1080p rhythm proof with the network includes
a pan longer than 2 s and reports the time of any `network off` line; `RPV_RIFE2X_TRACE=1` prints
one `nn classic` line per picture shown without the network.
