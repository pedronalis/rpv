# `.rpvnn` model file (contract for the Rust parser)

Reference implementation: `lab/nn/rpvnn.py` (writer, reader, interpreter). Test vectors: `lab/nn/vectors.py`.

## Container (little-endian)

| Bytes | Content |
|---|---|
| 0..8 | magic `RPVNN\0\x01\0` |
| 8..12 | `u32` header length `H` |
| 12..12+H | UTF-8 JSON header (padded with trailing spaces; `12 + H` is a multiple of 256) |
| then | weights; every tensor starts at an absolute file offset that is a multiple of 256 |

Reject, before running anything: wrong magic, `12 + H` beyond the file, header not UTF-8 JSON, a missing key,
`domain` other than `ycbcr444-coded`, `scale` not 1 or 2, a tensor that is not `f32`, whose `len` is not
`4 * prod(shape)`, whose `offset` is not a multiple of 256, lies inside the header or the previous tensor, or ends
beyond the file, a duplicate tensor name, an unknown op, an op input that is neither produced earlier nor a tensor,
a wrong weight shape, an unknown `Act` kind. The SHA-256 of the whole file is checked against `models.sha256`
before parsing.

## Header keys

`ops`, `tensors` (`[{name, dtype: "f32", shape, offset, len}]`, `len` in bytes), `inputs` (one name), `outputs`
(one name), `train_manifest_sha256`, `scale` (1 or 2), `domain` (`"ycbcr444-coded"`), `crop_to_scale` (bool,
`true` for every trained model; absent means true).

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

Arithmetic is float32. The player may use int8 or other precisions as long as it passes the tolerances of its step.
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
