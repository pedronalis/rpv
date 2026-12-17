# `.rpvnn` model file (contract for the Rust parser)

Reference implementation: `lab/nn/rpvnn.py` (writer, reader, interpreter). Test vectors: `lab/nn/vectors.py`.

## Container (little-endian)

| Bytes | Content |
|---|---|
| 0..8 | magic `RPVNN\0\x01\0` |
| 8..12 | `u32` header length `H` |
| 12..12+H | UTF-8 JSON header (padded with trailing spaces; `12 + H` is a multiple of 256) |
| then | weights; every tensor starts at an absolute file offset that is a multiple of 256 |

Reject, before running anything (each line has a test in `test_partb.py` and an invalid file in
`vectors/reject/`, listed with its reason in `index.json`):

- wrong magic, `12 + H` beyond the file, header not UTF-8 JSON, a missing key, `domain` other than
  `ycbcr444-coded`;
- `scale` that is not the integer 1 or 2 (a JSON `true` or `1.0` is not an integer);
- more or fewer than one entry in `inputs` or in `outputs`;
- a tensor that is not `f32`, whose `len` is not `4 * prod(shape)`, whose `offset` is not a multiple of 256, lies
  inside the header or the previous tensor, or ends beyond the file; a duplicate tensor name;
- any byte after the end of the last tensor (the file ends exactly there);
- an unknown op, an unknown `Act` kind, a wrong weight or bias shape;
- an `int8` key that is not the `out` of a `Conv2d`; a `Conv2d` whose input is quantised (see "Int8 execution") with
  no `int8` key; an `int8` scale that is not a finite number above 0;
- an op `out` name that is used twice, or equals a tensor name or the input name;
- an op input that is neither produced earlier nor a tensor; a tensor used as an op input anywhere except as the
  second operand of `Add` or `Mul`;
- the model output name read as an input by a later op;
- a `Conv2d` whose `cin % groups` or `cout % groups` is not 0, or whose `cin` differs from the real channel count
  of its input (the channel count is followed through every op: the model input has `input_channels`, default 3;
  `PixelShuffle` needs `C` divisible by `r*r`; `Concat` adds channels; `Add`/`Mul` operands must agree, a constant
  being `[1]` or `[C]`).

The SHA-256 of the whole file is checked against `models.sha256` before parsing.

## Header keys

`ops`, `tensors` (`[{name, dtype: "f32", shape, offset, len}]`, `len` in bytes), `inputs` (one name), `outputs`
(one name), `train_manifest_sha256`, `scale` (1 or 2), `domain` (`"ycbcr444-coded"`), `crop_to_scale` (bool,
`true` for every trained model; absent means true), `input_channels` (int; absent means 3, always 3 for a
trained model; the op-level test vectors use other values), `int8` (object, optional; see "Int8 execution").

Domain: the input is `(1, 3, H, W)` with channels Y', Cb, Cr as 4:4:4 coded values divided by 255, in [0, 1]
(limited range as coded, no range expansion). The output is the same layout at `scale` times the size, unclamped.
When `crop_to_scale` is true the final output is cropped (top-left) to `(scale * H, scale * W)`; this undoes the
padding of `PixelUnshuffle`. When false the output has the size the ops produce.

## Ops

`ops` is the list in execution order. Each entry is `{"op", "in": [names], "out": name, ...params}`. A name is
either an activation (the model input or an earlier `out`) or a constant tensor from `tensors`. Activations are
`(N, C, H, W)` float32.

| op | params | semantics |
|---|---|---|
| `Conv2d` | `cin, cout, k, stride, pad, dilation, groups, weight, bias` | zero padding, weight OIHW `[cout, cin/groups, k, k]`, `bias` a tensor name `[cout]` or `null` (none) |
| `PixelShuffle` | `r` | torch `pixel_shuffle`: `(C r², H, W)` to `(C, H r, W r)`, input channel `c r² + i r + j` goes to output `(c, y r + i, x r + j)` |
| `PixelUnshuffle` | `r` | first pad the input on the right and the bottom by reflection (edge not repeated) to a multiple of `r`, then torch `pixel_unshuffle`: output channel `c r² + i r + j` takes input `(c, y r + i, x r + j)`. Each dimension must be larger than its pad (the torch rule; real frames always are) |
| `Act` | `kind`: `"relu"` or `"tanh"` | element-wise |
| `Add`, `Mul` | none; two inputs | either two activations of equal shape, or an activation first and a constant tensor second, of shape `[C]` (per channel) or `[1]` |
| `Concat` | none; two or more inputs | channel axis |

Arithmetic is float32. The player may use int8 (exactly as in "Int8 execution") or other precisions as long as it passes the tolerances of its step.
Activations are not clamped between layers.

## Exact rewrites used by the exporter (no op outside the list is ever emitted)

- SPANF3 (`spanf3`): every `Conv3XC` is its merged 3x3 (`eval_conv`); attention is `Conv2d` 1x1, `Act tanh`, `Mul`;
  the head of an unshuffle model is `PixelUnshuffle` then the merged 3x3; the tail is `PixelShuffle r=4`
  (`scale` 2 uses `PixelUnshuffle r=2`, `scale` 1 uses `r=4`).
- Compact (`compact`, PReLU): `prelu(x) = relu(x) + relu(-x) * (-a)` = `Mul` by constant `[-1]`, `Act relu`,
  `Mul` by constant `-a` of shape `[C]`, `Add` with `Act relu` of `x`. Exact in float32 (the product of two
  negations is the product).
- Compact residual (nearest-neighbour upsampled input added to the output): for `scale` 1 a plain `Add` with the
  input; for `scale` 2 a constant `Conv2d` 1x1 (3 to 12 channels, weight 1 where output channel `4c + k` reads
  input `c`, no bias) followed by `PixelShuffle r=2`, then `Add`. Exact (one term is 1 x value, the others 0 x value).
- `sigmoid(x) - 0.5` would be `0.5 tanh(x/2)` (`Mul` by constant `[0.5]`, `Act tanh`, `Mul` by `[0.5]`); not needed by
  the current architectures. SiLU is not expressible; an architecture using it cannot be exported.

## Int8 execution

What the lab's int8 simulation (`rpvnn.run(..., act_scales=...)`, the `-int8` rows of `eval.py`) computes; the
engine implements exactly this and nothing more. Every vector whose model has the `int8` header key also has
`output-int8.f32`, the simulation's output on `input.f32` (listed as `output_int8` in `index.json`).

- Header key `int8` (optional): an object mapping the `out` name of every `Conv2d` whose input is quantised (see
  "which convolutions") to its activation scale, a finite number above 0 that is exactly representable as float32.
  Absent key = the file has no int8 form. Weight scales are never stored; the engine derives them as below.
  `export.py` writes the scales calibrated on 32 training tiles (the `lq` folder matching `scale`, picked with seed 7,
  `max |input of that convolution| / 127`, `1.0` when that maximum is 0); the vectors use the maximum on the
  vector's own input.
- Only `Conv2d` is quantised. Everything else (`Act`, `Add`, `Mul`, `Concat`, `PixelShuffle`, `PixelUnshuffle`,
  biases, the graph input and every activation between convolutions) stays float32.
- Quantiser: symmetric, zero point 0, `q = clamp(roundeven(x / s), -127, 127)` (round half to even; `x / s` in
  float32), dequantised as `q * s`.
- Weights: one scale per output channel, `s_c = max |w[c, :, :, :]| / 127` in float32 (`1.0` for an all-zero
  channel), `qw = clamp(roundeven(w / s_c), -127, 127)`.
- Which convolutions (in graph order, `int8_plan` in `rpvnn.py`):
  - the constant residual-copy convolution (1x1, no bias, every weight 0 or 1; the scale 2 Compact exporter emits
    it) stays entirely float32, so the nearest-neighbour residual is exact; it has no `int8` key and does not count
    as the first convolution;
  - the first other `Conv2d` quantises its weights but not its input (the graph input is the picture itself and is
    not bounded like a ReLU output): float32 input times the dequantised weights, float32 accumulation;
  - every later `Conv2d` quantises input (with the scale from `int8`, one per convolution, clamping what falls
    outside) and weights, and has an `int8` key.
- Quantised convolution: `acc = sum(qx * qw)` over the receptive field, exact in int32 (zero padding is `q = 0`);
  the result is `float32(acc) * float32(s_a * s_c)`, then the float32 `bias` is added (one float32 multiply and one
  float32 add, no fused multiply-add). Everything after is float32. The simulation computes `acc` in float64 on the
  integer codes (exact), so an engine that follows this line agrees with `output-int8.f32` except where a float32
  operation outside the quantised convolutions (the first convolution, `tanh`) rounds differently and flips one
  requantisation: one quantum on a few values.

## RIFE bundle

RIFE 4.26 (scale 1.0, t = 0.5) as six files plus a manifest, written by `rife/rife_export.py`; `rife/rife_ref.py` is the
reference of everything below and `rife/rife_vectors.py` writes its vectors. `rife426.json` holds the file names and
SHA-256, the block grids `s` (16, 8, 4, 2, 1), each block's input channel order and quad scales, the timestep code and
the block output order. Pictures have 801 to 1088 lines; every size (`W`, `H`) is padded on the right and the bottom
(the picture's last column and row repeated, see the colour pass) to `ph = ceil(H / 64) 64`, `pw = ceil(W / 64) 64`. Nothing assumes 1920 x 1088.

Per pair (k, k + 1), in this order; every value is float32 unless it is a code:

1. Colour pass: the restored picture (`ycbcr444-coded`, unclamped) to RGB clamped to [0, 1]:
   `y = (Y 255 - 16) / 219`, `cb = (Cb 255 - 128) / 224`, `cr = (Cr 255 - 128) / 224`, `r = y + 1.5748 cr`,
   `g = y - 0.187324 cb - 0.468124 cr`, `b = y + 1.8556 cb`, then padding to (pw, ph) by repeating the edge of the
   W x H picture: pixel (y, x) outside it takes the value at (min(y, H - 1), min(x, W - 1)) (`replicate`; the corner
   from the corner pixel). Zero padding darkened and smeared the invented picture's last rows on moving pairs.
2. Head (`head.rpvnn`) on each picture; picture k + 1's output is kept for the next pair. Output: k2 form, 16 channels,
   `(ph / 2 + 1) x (pw / 2 + 1)`. Feature `c` (0-3) at full-size pixel (y, x) is channel `4 P + c` of texel
   (`(y >> 1) + (y & 1)`, `(x >> 1) + (x & 1)`), `P = 2 (y & 1) + (x & 1)`.
3. For each block i = 0..4: the input pass writes int8 codes, then `block{i}.rpvnn` runs on them. Output: k2 form, 208
   channels, `(h / 4 + 1) x (w / 4 + 1)` for the block grid `h = ph / s`, `w = pw / s`. The block's 13 values (0-3 flow,
   4 mask, 5-12 features) at block-grid pixel (y, x): `i = y & 1`, `a = (y >> 1) & 1`, row `(y >> 2) + a` (columns alike
   with `j`, `b`), `P = 2 a + b`, `sub = 2 i + j`, channel `52 P + 4 sub + ch` for flow, `52 P + 16 + sub` for the mask,
   `52 P + 20 + 8 sub + (ch - 5)` for the features (`block_output_order` lists the 208 channels). So each phase holds a
   flow quad per sub-pixel and one mask quad.
4. Final pass, at full size (W x H, not padded).

Sampling (`bil`): bilinear in pixel coordinates with the border rule: `x = clamp(x, 0, W' - 1)`, `y` alike (W', H' the
size of the sampled plane), `x0 = floor(x)`, `fx = x - x0`, `x1 = min(x0 + 1, W' - 1)`; `mix(a, b, t) = a (1 - t) + b t`;
`mix(mix(v00, v01, fx), mix(v10, v11, fx), fy)` (horizontal first). This is `grid_sample(align_corners=True, border)`
written out; the network's upsampling `up_j(p) = bil(block j's values, (p + 0.5) / s_j - 0.5)` is
`interpolate(bilinear, align_corners=False)`.

Block input pass, block i at block-grid pixel (X, Y):

- Points: s = 1 uses the pixel itself; s >= 2 averages four full-size points
  `(s X + s/2 - 1 + ox, s Y + s/2 - 1 + oy)`, (oy, ox) in the order (0,0), (0,1), (1,0), (1,1), `acc += 0.25 v`.
- Block 0 reads, at each point, the colour-pass pictures and the head features directly (the points are integer).
- Blocks 1-4: flow `F(p) = sum over j < i, increasing, of s_j up_j(flow)`; mask and features `up_{i-1}`; `wf0`/`img0`
  are `bil(feat0 / picture k, p + F[0:2])`, `wf1`/`img1` `bil(..., p + F[2:4])`; the flow channels are `F / s_i`.
- Channels: the manifest's `channels` list (`n` the position, `kind`, `src` the network's channel, `gain`); each quad of
  4 holds one kind of value. `timestep` is 0.5, `zero` is 0. Code `q = clamp(roundeven((x gain) / s_quad), -127, 127)`
  in float32, `s_quad` the quad's `scale`. The mask shares a quad with a picture; its gain (1/16 for blocks 1-3, 1/32
  for block 4, a power of two) brings its range to the pictures'. The timestep's code is `timestep_code`.
- The flow used for the warps (here and in the final pass) is the float sum above, never the codes.

Block file: `input_form` "int8-codes" (the input tensor holds the codes; `conv0.0` has int8 scale 1.0, so its read is the
codes themselves; the inverse quad scales, the gains and the channel order are folded into its weights, then quantised
per output channel like every weight). `conv0.0` and `conv0.1` are 3x3 stride 2, then eight residual convolutions
`h = lrelu(conv(h) beta + h)` (beta folded into weight and bias), then `last`: Conv2d k = 2, pad 1, float output, no
shuffle (the transposed 4x4 stride 2 convolution rewritten: `W[P n + c, ic, ty, tx] = Wt[ic, c, 3 - a - 2 ty, 3 - b - 2 tx]`,
bias repeated per phase, transposed output (2m + a, 2q + b) at k2 texel (m + a, q + b)). The head has the same tail
(n = 4); its `cnn0` is the first convolution of the file: float RGB input, quantised weights, stride 2.

Header keys of a bundle part (any other file keeps the rules above): `domain` "bundle-part" (scale 1, `crop_to_scale`
false, input and output are whatever the manifest says); `input_form` "float" or "int8-codes" (int8 needs the `int8`
key and `input_channels` a multiple of 4; no convolution then counts as the first); `residual_skip` "float" or "int8".
`Act` also takes `kind` "lrelu" with `slope` (0.2): `x > 0 ? x : x float32(slope)`.

Residual tail with the int8 skip: selected by the header key `residual_skip` "int8" only (no environment switch). It
applies to `Add(y, h)` where `y` is the output of a quantised `Conv2d` whose input is `h` (either operand order). The
skip is then `q_h s_a`: the same codes `q_h = clamp(roundeven(h / s_a), -127, 127)` that convolution read, with that
convolution's activation scale `s_a`, not the float `h`. In order: `y = float32(acc) float32(s_a s_c) + bias`;
`z = y + q_h s_a`; `out = lrelu(z)`; the next convolution packs `clamp(roundeven(out / s_next), -127, 127)`. The
activation sits before the pack and after the skip add. The engine's fused tail has only ReLU, PReLU and attention
epilogues: leaky ReLU is engine work, and so is the int8 skip in the generic path.

Final pass, after the fit, hold and close passes, at full-size pixel (x, y): `F = sum over the five blocks, increasing, of s_j up_j(flow)`, mask
`up_4(mask)`; `w0 = bil(picture k, (x, y) + F[0:2])`, `w1 = bil(picture k + 1, (x, y) + F[2:4])` on the padded
colour-pass pictures (a warp that leaves the picture at the bottom or the right reads the repeated edge rows
and columns, clamped at ph - 1 / pw - 1); `m = 1 / (1 + exp(-mask))`, `rife = w0 m + w1 (1 - m)`. Guard: `d` is the largest of the three
channel differences `|L(k) - L(k + 1)|` on rounded 8-bit levels `L = roundeven(clamp(rgb, 0, 1) 255)` of the
colour-pass pictures, then the 3x3 maximum clipped at the picture edge (W x H, outside pixels ignored);
`t = clamp((d - 1) / 2, 0, 1)`; the guard is also released where the network's flow moves something through the
pixel: `v = sqrt(max(F[0]^2 + F[1]^2, F[2]^2 + F[3]^2))`, the longer of the two flow vectors in pixels,
`u = clamp((v - 1) / 2, 0, 1)`; `wg = (1 - t t (3 - 2 t)) (1 - u u (3 - 2 u))` (= `(1 - smoothstep(1, 3, d))
(1 - smoothstep(1, 3, v))`); `out = rife (1 - wg) + 0.5 (rgb_k + rgb_{k+1}) wg`. Then picture k as it is, through
two smooth weights from the fit and hold passes: `(E, Q)` = the quadratic B-spline of the fit cells' two sums and
`(Fa, Fr)` = the one of the closed hold texels (close pass), at the pixel; `lock = clamp((E - 1) / 2, 0, 1) clamp(Q / 4, 0, 1) clamp(8 v - 0.5, 0, 1)` (off where the flow is still: the
blend is right there, also through a fade); `p` = the pixel's stroke weight from its fit cell, `n` = the 7x7 sum of
`p` (0 outside the picture); `fr = clamp((n - 6) / 12, 0, 1) lock`, `out = out (1 - fr) + 0.5 (rgb_k + rgb_{k+1}) fr` (the blend, not picture k:
the background between the strokes has light that may move, and picture k there is a halo around every letter);
`h = max(clamp(10 (Fa - 0.34), 0, 1), clamp(8 (Fr - 0.32), 0, 1))`;
`out = out (1 - h) + rgb_k h` (with the hold switched off, `RPV_RIFE_HOLD=0`, the hold pass does not run and `h = 0`). Another instant of the
same pair (the engine's replay) runs none of the fit, hold and close passes again: the hold measured at the middle holds.
The spline of a plane with one value per `c` pixels: `u = (x + 0.5) / c - 0.5`,
`i = floor(u + 0.5)`, `t = u - i`, weights `(0.5 - t)^2 / 2, 0.75 - t^2, (0.5 + t)^2 / 2` on cells `i - 1, i,
i + 1` (the last cells that overlap the W x H picture repeated; cells wholly in the padding are never read),
added left to right; rows first, then columns.

Fit pass, one cell per 8x8 pixels of the padded size, sixteen values. At the cell's 16 even pixels, row-major:
`F`, `w0`, `w1`, `m` as in the final pass; `d = 255 (w0 - w1)` per channel, `c = 4 m (1 - m)`,
`g = 255 (r + g + b)` of `w0 + w1`. Sums in that order: `(mr, mg, mb, cm)` = the means of `d` and `c`;
`dev = sum of (|dr - mr| + |dg - mg|) + |db - mb|`; `tex = sum of |g - mean g|`. Structure lock, for static strokes
over a moving background (also translucent ones), which get the background's flow: `g = L_r + 2 L_g + L_b` of each
picture, `h = 25 g - (5x5 sum of g)` with the picture's edge repeated, `h0` and `h1` for pictures k and k + 1;
`s = min(|h0|, |h1|)` where `h0 h1 > 0`, else 0; `e = floor(256 clamp((s - 400) / 512, 0, 1) (1 - clamp((|h0 - h1|
- 0.25 s - 400) / 512, 0, 1))) / 256`; `q = 2 e - clamp((max(|h0|, |h1|) - 400) / 512, 0, 1)`, matched structure
against unmatched (a moving line that crosses its other position matches there and nowhere around); `E`, `Q` = the
sums of `e` and `q` over the cell's pixels inside the W x H picture (`E` a multiple of 2^-8, `Q` of 2^-9, exact). Stroke weight of a pixel:
`p = floor(3 min(2 e, 1) + 0.5)`, 0..3 (0 outside the picture); a row of the cell is `sum of p(x) 4^x` over its
eight pixels, an exact integer. The cell is `(mr, mg, mb, cm, dev, tex, E, Q, row 0 .. row 7)`.

Hold pass, one texel per 4x4 cells. Only the cells that overlap the W x H picture count, `ceil(W / 8)` by
`ceil(H / 8)` (the padded ones hold warps of the repeated edge rows and columns, which a tilt misfits). `mu` = the
mean of `(mr, mg, mb)` over the cells `(4 Y + 2, 4 X + 2)` among them, each row left to right, then the rows' sums
top to bottom: what the whole frame changes by (a flash, a dissolve), which is not misfit. Per cell:
`sa = clamp((cm ((|mr - mu_r| + |mg - mu_g|) + |mb - mu_b|) - 18) / 16, 0, 1)`, warps apart by more than the frame
is; `sr = clamp(5 dev / (tex + 192) - 1, 0, 1)`, warps apart in structure relative to their own texture. The texel
is `(Fa, Fr)` = the sums of `sa` and `sr` over the 32x32 cells (a 256 px window) from `(4 Y - 14, 4 X - 14)` that
overlap the picture (each row of cells left to right, then the rows top to bottom), over their count, 0 with no
such cell (a warp that leaves the picture misfits along that edge; repeated edge cells would hold the border of
every pan). Neither reads the size of the motion. Known limits, measured on real pairs (2026-12-05): a change of
light over part of a textured frame reads as `sa` (leaving it out releases the glow of scene 5), and grain that
shares nothing between the two pictures reads as `sr` from about 1.5 levels per pixel (the grainiest source measured
sits near 0.5).

Close pass, on the hold texels inside the picture, `ceil(W / 32)` by `ceil(H / 32)`, each of `Fa` and `Fr` on its
own, `R = 4`: `D` = the largest texel within `R` texels in x and in y (a (2R+1)^2 square; outside texels count 0),
then the texel = the smallest `D` within `R` texels (outside ones count 1). A hole up to `2 R` texels wide inside a
held region fills (a face that fits inside a body that does not would show both pictures); nothing held is
released. Exact (largest and smallest only). The padded texels are not read.

Back to Y'CbCr coded / 255: `y = 0.2126 r + 0.7152 g + 0.0722 b`,
`(16 + 219 y, 128 + 224 (b - y) / 1.8556, 128 + 224 (r - y) / 1.5748) / 255`, unclamped.

Proofs and engine tolerances are in `target/completa-anime/motor/HANDOFF-4b1.md`.
