# Black flashes in fullscreen: Hyprland direct scanout refused by NVIDIA

**Symptom (16/11):** short black flashes during playback, more at abrupt picture changes and with
the interface showing, with interpolation on or off and with image quality off.

**Cause (measured up to the compositor):** since e2e91e5 (12/11) the player tags its surface as
game content (`crates/rpv/src/content_type.rs`). With `render.direct_scanout = 2` Hyprland then
tries to scan the player's buffer out directly; the NVIDIA driver refuses it ("Buffer failed to
import to KMS", 3 per process, one per swapchain image), the rollback marks the format changed
and the next frame goes out as a modeset ("Modesetting DP-4"): 264,775 lines in one session,
72/s paced and 165/s with interpolation, only while the player is open.

**Fix:** `direct_scanout = 0` in `~/.config/hypr/hyprland.lua` (17/11). Nothing is lost: the
direct path never worked on this card. Keep the game tag: it keeps pacing steady while the
cursor moves. Pedro's test after the change: "melhorou"; the modeset count stayed at 264,775
through his test.

**Check:** `grep -c "Modesetting DP-4" <hyprland.log>` must not grow while the player plays.

**Open:** "melhorou" is not "sumiu". If flashes remain, mostly with the interface showing, the
next suspect is VRR brightness flicker on the M32Q (`misc.vrr`), not tested. The isolated
Hyprland has no real panel, so neither cause shows in its grabs (0 black of 1060 there).
Evidence: `target/pisca-diag/` (log copy, run-length counts, `evidence.txt`).
