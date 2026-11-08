# rpv-image-vk

Windowless Vulkan capability and numerical proofs for phase7. This crate is not
connected to the player yet. Production integration must preserve decoder leases,
GPU-only pixels and the existing presentation cache.

Normal cargo tests never initialize Vulkan. Standalone tools require the live
lease, inherited global GPU lock and private systemd scope issued by:

```
python3 scripts/phase7-offscreen-guard.py -- target/fase3-build/debug/rpv-image-probe
```

The guard yields when protected proofs start or a physical output lights up;
unknown observations fail closed. It owns only its random scope and never creates
a display/window or modifies another session. A kernel Xid or uncertain cleanup
publishes the shared hypr-isolado stop latch before releasing exclusivity.

Validation is mandatory. Capability flags do not prove numerical precision,
surface presentation, HDR negotiation or a frame-time budget.
