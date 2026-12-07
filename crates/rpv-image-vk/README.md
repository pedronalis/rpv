# rpv-image-vk

Windowless Vulkan capability and numerical proofs for phase7. This crate is not
connected to the player yet. Production integration must preserve decoder leases,
GPU-only pixels and the existing presentation cache.

Normal cargo tests never initialize Vulkan. Standalone tools require the live
lease, inherited global GPU lock and private systemd scope issued by:

```
python3 scripts/phase7-offscreen-guard.py -- target/fase3-build/debug/rpv-image-probe
```

The guard yields (exit 75) while Pedro's player is open, a timing proof holds
the timing intent lock, the isolated Hyprland is busy or an Xid latch exists;
unknown observations fail closed. It owns only its random scope and never creates
a display/window or modifies another session. A kernel Xid or uncertain cleanup
publishes the shared hypr-isolado stop latch before releasing exclusivity.

Validation is mandatory. Capability flags do not prove numerical precision,
surface presentation, HDR negotiation or a frame-time budget.

The `rpv-image-check croma-scale --output <new-path>` numerical proof uses bounded
host-coherent storage buffers and readback. It is not a production image path.
Run through `scripts/phase7-reference.py --check croma-scale`; the wrapper always
enters the same guard. All four coverage families and exact counts are mandatory.
The FP32 gate is relative 1e-4 for magnitude>.01 and absolute 1e-6 at/below .01
in the normalized signal domain. Reports reject non-finite values on either side.

`tone-noise` checks the approved absolute color/tone references, PQ roundtrips,
PQ-bin edges/peak history, exact PCG words, noise values, frame stability,
quantization bias, conservative deband and straight-alpha target-linear overlays.
All 15 families and counts are mandatory. The same relative/absolute gate applies
in each reference's units (nits, encoded signal or noise LSB); quantized codes
have a separate 1 LSB bound and mean dither bias must stay within .01 LSB.

The storage proof writes actual RGBA16F/RGBA32F Vulkan images and transfers them
to readback buffers. On 615.78.08, 32F preserved 16640 component bits; 16F failed the
precision gate in 7111 components. 32F is therefore the measured choice. Actual
production recorder now uses at most two RGBA32F images, a UNORM output and bounded
persistent buffers. Its source/filter arithmetic preserves rounding residuals in
an internal finite alpha carrier; tone restores ordinary alpha before overlays.
All 16 production oracles pass 4,643,851 comparisons under the original gates,
including native multiplanar images, 36 destination configurations and 4K.
Actual production plus oracle allocations peak at 265,157,056 bytes, below 256 MiB.
Run `scripts/phase7-production-suite.py <frozen-manifest>` for this separate gate.
The old packed-buffer blend helper still rejects 4K and is not used by production.

The player integration is opt-in (`--image-quality`). Numerical correctness and
memory bounds do not prove presentation performance or visual acceptance: the
measured 4K downscale still takes 5.705 ms, above the initial 2 ms target. Protected
subtitle/audio timing precedes the queued same-frame mpv captures. See the phase 7
plan for immutable candidates, negative controls and the remaining gates.
