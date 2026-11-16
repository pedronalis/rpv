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
