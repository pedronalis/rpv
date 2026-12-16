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

## Again on 16/12: a paused, unfocused player under VRR

**Symptom:** black blinks in fullscreen that "keep coming back", with the player paused, on the
home screen or opening a file.

**Cause (measured):** with `misc.vrr = 2`, Hyprland 0.57.2 turns VRR on for a monitor while its
shown workspace has a fullscreen window, focus aside (`ensureVRRForDisplay`); `hyprctl monitors`
showed `DP-3 vrr: true` with the player fullscreen there. b9146e0f (04/12) let a paused, home
or loading picture stop presenting once the window lost focus. With `follow_mouse = 1` moving
the mouse to the other monitor unfocuses the player, so the M32Q got no frames, fell to its
48 Hz floor and blinked: the 832ee60 (27/11) bug, back. Every build since 04/12 has it (the
15/12 install did too). Ruled out the same day: the 64 modesets in the session log all come
from the screens sleeping and waking (18 DPMS cycles), 0 KMS import failures, direct scanout
still off, and the player presents black on purpose only at window open and on a resize with
no picture ready.

**Fix:** the hold depends on VRR alone, and the Hyprland watcher counts VRR only while the
player's window is on the monitor's shown workspace (`clients` workspace == `monitors` active
workspace), so a player on a hidden workspace still holds and sleeps.

**Check:** fullscreen on the M32Q, pause, move the mouse to the other monitor for 30 s: no blink.
Do not let focus decide whether a VRR panel gets frames.
