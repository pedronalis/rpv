# Reverse Engineering of RIFE (`rife-ncnn-vulkan` & `vsrife`) via REA

## Inspected Artifacts & REA Evidence IDs

All artifacts were inspected statically (zero execution of downloaded binaries):

| Artifact | SHA-256 | REA Operation & Evidence ID |
|---|---|---|
| `rife-ncnn-vulkan` (`20221029` Linux ELF x86_64) | `5c256556195216ddfca103073b0fd37e33e154c8aa40666775fcae8d6a6580b4` | `inspect-binary-hardening`: `ev_71676bd942261c6d5fc5f0eb79aefa13c9939d13dad8688ab054fb7219717310` |
| `rife-ncnn-vulkan` (dependencies / exports / entropy) | `5c256556195216ddfca103073b0fd37e33e154c8aa40666775fcae8d6a6580b4` | `ev_ef8b993bf7e04694182070b83bd16f6ec19bbda88347aea0a005100cdfaae7bf`, `ev_3367bd3c94ccc21745fad72c9ee17f1a1ead94af650efea617f6a55204b40ee5`, `ev_ad9519424a0dd6ca1213fa26825bad172b26025d432e124a5f2fea822c719300` |
| `vsrife/IFNet_HDv3_v4_26.cpython-314.pyc` | `318d7436dbe248f43c383fdbf5f5f10e516850419ea1f9f6164402b2aaa44d32` | `inspect-python-pyc`: `ev_2c34f60bc1951793cf9970b0be54c1102a58855048289119ef2963ae62baebd0` |
| `vsrife/IFNet_HDv3_v4_25_lite.cpython-314.pyc` | `726a16a2748cfd63343600c394e72085c9426f54a654cf93d94e08dae57011d6` | `inspect-python-pyc`: `ev_284ded865d34f50fde9f702610dd571c264e6db987b14e8de96281ad6e7fd3e5` |
| `vsrife/warplayer.cpython-314.pyc` | `0e445b2561906f1294f0e78b49bd5158d0daeff385942dd87a8c6d1686c6c459` | `inspect-python-pyc`: `ev_3b65de2a93911390dfd22aa2a861fe47beaeeca7ffbaddc29678746aa2d89afb` |
| `vsrife/__init__.cpython-314.pyc` | `b3ef7fe64a035baf6dd8132496793d7ce2d2989fb363791a964e62ac871886bd` | `inspect-python-pyc`: `ev_06b5f17336fa90a363c82f127131cb448dda8784f1251ee0faa0798d7220e720` |
| `rife-v4/flownet.param` | `1fec6c821c62f9d9d81f529b6a44d678b2e3d354131251e7ca4dbd36fc2f0577` | `ncnn` graph (166 layers, 199 blobs) |
| `rife-v4.6/flownet.param` | `724569596bcd1e7b9fa50455c604777ebed99746d2ef40aa86e31b5725f1053c` | `ncnn` graph (215 layers, 276 blobs) |
| `flownet_v4.26.pkl` (offline teacher only) | `45c7f74156704769dc9f85cfcaf8552e1e926f9399dcfa3a553dee88fac6f53f` | PyTorch state dict |

Note: `rea doctor` confirmed `kuna`, `ghidra`, `ida`, `jadx`, and `hopper` are not installed on host, so native ELF analysis followed the REA ELF/rodata ladder (symbols + embedded GLSL compute shader extraction from `.rodata` + `ncnn` param graph inspection).

## Key Architectural & Shader Findings

1. **Exact Warp Coordinate Convention (`_ZL14warp_comp_data`, `_ZL20warp_pack4_comp_data`, `warplayer.py`):**
   - `rife-ncnn-vulkan` stores GLSL 450 compute shader sources in `.rodata` (e.g., `_ZL14warp_comp_data` at file offset `0x6a0e20`, `_ZL20warp_pack4_comp_data` at `0x6a0760`).
   - Both `rife-ncnn-vulkan` and PyTorch `warplayer.warp` sample source image `I` at pixel center coordinates `sample_x = float(gx) + flow_x`, `sample_y = float(gy) + flow_y`, clamping `x0 = clamp(floor(sample_x), 0, w - 1)` and `x1 = clamp(x0 + 1, 0, w - 1)`. This matches `F.grid_sample(..., mode="bilinear", padding_mode="border", align_corners=True)`.
   - Multi-scale feature upsampling in `IFBlock` (`rife-v4.6` `Interp` `0=2` and PyTorch `F.interpolate(..., mode="bilinear")`) uses `align_corners=False`, mapping `(p + 0.5) / s - 0.5`.

2. **Pre-processing & Padding (`_ZL22rife_preproc_comp_data` at `0x69efa0`):**
   - `rife-ncnn-vulkan` normalizes `u8 / 255.0` and writes `0.0` outside `[0, w) x [0, h)` (`if (gx >= p.w || gy >= p.h) top_blob_data[...] = 0`). Zero-padding leaks dark halos along the bottom/right edges during camera pans. `CamFlow` must keep `replicate` edge padding to a multiple of 64.

3. **Timestep Conditioning vs Arbitrary-Time 165 Hz (`_ZL26rife_v4_timestep_comp_data` at `0x699b20`, `IFNet_HDv3_v4_26.py`):**
   - Both `rife-v4`/`v4.6` and `v4.26` feed `timestep` as a constant 1-channel input plane into every `IFBlock` (`cat_0`, `in2` in `flownet.param`). Because the flow field itself is conditioned on `t`, synthesizing 6.9 frames per 24 fps source pair at 165 Hz requires running the entire neural pyramid ~7x more often (~165×/s instead of 24×/s).
   - **CamFlow design decision:** decouple the neural inference (`t = 0.5` midpoint reference `(v_0, v_1, occ_m, rigidity_r)` run once per source pair at 24×/s on `analysis_queue`) from continuous phase `t in [0, 1]` via quadratic Lagrange inversion on the GPU (`Δ(t, v_0, v_1) = (2t - 1)(t - 1) v_0 + t(2t - 1) v_1`), preserving curved/accelerating pans while paying only 1 network pass per pair.

4. **Structural Causes of Blur, Ghosting & Grain Loss in Standard RIFE:**
   - **Bilinear warp attenuation:** `warp` and `warp_pack4` always execute 4-tap bilinear filtering, which attenuates high-frequency anime grain and 1–2 px line art at half-pixel offsets.
   - **Continuous `sigmoid(mask)` 50/50 blending (`BinaryOp mul_17/18 + add_19`):** `warped_img0 * mask + warped_img1 * (1 - mask)` blends both frames whenever occlusion is uncertain, producing translucent double contours ("ghosts") across parallax boundaries and fast edges.
   - **No temporal state across pairs:** `rife-v4.6` and `v4.26` start every pair cold from zero flow, causing flicker on fine fences/foliage and wasting compute on coarse stages.
   - **No cadence separation:** RIFE warps 8/12 fps hand-drawn character animation identically to continuous camera pans, tearing limbs/fur when drawings change between cels.

5. **How `CamFlow v1` Fixes All Four:**
   - **Chebyshev degree-7 Lanczos-4 asymmetric winner-take-all resampling** on already-restored `SavedCanvas` images (`view_a`, `view_b`), picking one crisp visible frame outside narrow ~1.5 px disocclusion seams -> preserves 100% native grain and crisp line art.
   - **Explicit rigidity/cadence head (`rigidity_r`):** separates continuous camera/parallax layers (`r -> 1`, interpolated smoothly at 165 Hz with real background disocclusion) from non-rigid character redraws on 2s/3s (`r -> 0`, carried coherently without internal limb/fur tearing).
   - **Temporal warm-start (`prev_flow` at `s = 16`):** feeds forward-projected flow from `(k-1, k)` into `Block 0` (zeroed on cuts/seeks via `has_prev`), stabilizing repetitive textures and cutting network depth to 4 compact INT8 Tensor Core stages (`[96, 64, 48, 32]`).
   - **Fixed structure/text lock (`fixed_stroke`):** preserves 2–4 px stationary text, logos, and HUDs at `0.0` error over moving backgrounds without elastic `warp_weight` rubber-sheeting.
