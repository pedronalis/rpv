# CPU image references

No normal dependencies; no Vulkan or FFmpeg calls. These are reference math and
bounded GPU parameters, not a CPU video processing path.

## Color contract

`ColorSpec` retains raw H.273 codes. Unknown/unspecified/reserved codes return
`Unsupported` instead of guessing from resolution or bit depth. Supported matrix
codes: RGB0,7091,6015/6,2020-NCL9; primaries:7091,470BG5,170M6,20209,P3-D6512;
transfers:7091/6/14/15, gamma4/5,linear8,sRGB13,PQ16,HLG18. Other codes remain
representable. Constant-luminance2020, ICtCp and non-D65 adaptation are unsupported.

`ycbcr_to_rgb` consumes integer sample codes (RGB order for matrix0, not planar
GBR order), applies range and matrix, and preserves overshoot. `decode_rgb`
consumes nonlinear RGB and emits target-primary linear RGB in cd/m². Transfer13
with a non-RGB matrix uses the signed sYCC extension, preserving negative and
superwhite values; RGB transfer domains are otherwise clipped. Gamut
conversion preserves negative components. `encode_rgb` consumes target-linear
RGB and clips to the output transfer domain; it performs no tone/gamut mapping.
Nonfinite pixel input becomes black; invalid configuration returns an error.

`Reference` explicitly defaults SDR white to203cd/m² and HLG source peak1000nits.
It can be changed independently of the target. Source709 uses the **inverse
OETF**, with exact H.273§8.2 continuity constants. Output BT.1886 is a separate
typed selection, including nonzero display black. HLG uses the RGB-coupled OOTF,
BT.2100 table5, gamma1.2+.42log10(peak/1000). Only400–2000nits, zero black are
implemented; extended gamma and black lift are rejected, not silently ignored.
PQ is absolute10000nit, including when the target is SDR.

`FrameMetadata` is an additive typed transport contract, preserving `None`, zero
and container/bitstream/preset provenance. It is not yet connected to core/player
producers; CPU success does not certify metadata propagation.

## Independent oracle

`python3 scripts/phase7-color-vectors.py` regenerates888 checked-in CSV vectors
using Python Decimal80-digit equations and independently solved chromaticities.
H.273 alpha/beta are solved for value/slope continuity, not copied from Rust.
Tolerance: max(1e-8nits,2e-11 relative); matrix/range samples also1e-8 absolute.
Test gate: at least888 equal vectors and zero different. Extra literal PQ anchors,
colored HLG, unclipped round trips and invalid parameters are mandatory.

Editions/URLs/SHA256 are fixed in `tests/fixtures/reference-sources.json`.
Normative PDFs are retained locally in `target/phase7/normative`, not versioned.
The BT.2390/libplacebo entries reserve the sources for the later tone reference;
their presence alone does not certify that module.

```sh
quiet-run cargo test -j4 -p rpv-image --test color_reference -- --nocapture
quiet-run cargo clippy -j4 -p rpv-image --all-targets -- -D warnings
```

## Filter contract

`filter::weights` uses pixel-center geometry and offsets in source sample units.
The edge extension is clamp; downscaling widens the entire kernel before
normalizing. Rows hold unique, sorted source indices. Dimensions are bounded
at32768, total kernel evaluations at1048576 (before allocation), offset at32768.
Antiringing is a0–1 interpolation toward the central-pair range, enabled only
when upscaling with negative-lobe filters; applying it to reduction destroys DC
antialiasing on odd alternating patterns and is explicitly tested.

`chroma_weights` reconstructs the true subsampling lattice using `ChromaLocation`
and `Axis`. Odd33→65 uses virtual33→66 then crops the last output, maintaining
step1/2 rather than33/65. To crop a scaled image, select rows of the complete
scaled domain; do not change its geometry by substituting the cropped length.

`scripts/phase7-filter-vectors.c` calls the independent libplacebo7.360.1 CPU
filter evaluator, then records normalized clamp-extended weights. The suite
requires3632 coefficients from72 filter/size/offset combinations, tolerance
2e-12 absolute, no differences or extra nonzero coefficients. Separate literal
ramp/impulse tests check chroma centers; DC, alias, antiring and limits are checked
outside that oracle. `tests/fixtures/filter-oracle.json` pins the generator,
header, shared library and CSV. No GPU is initialized to regenerate it:

```sh
cc scripts/phase7-filter-vectors.c -o target/phase7/filter-oracle -lplacebo -lm -Wall -Wextra -Werror
target/phase7/filter-oracle > crates/rpv-image/tests/fixtures/filter.csv
quiet-run cargo test -j4 -p rpv-image --test filter_reference -- --nocapture
```

## Tone and dynamic peak contract

`ToneMap::Bt2390` uses **BT.2390-8(02/2020)§5.4.1**, normalized in PQ with
source black explicitly assumed0nit, knee1.5*maxLum−.5 and tapered black lift.
The2025 edition no longer includes this EETF; it is retained for other context,
not substituted as the equation source. Output is clipped to target black and
min(source,target) white. Target white>=100nits/black<=0.1nit; no inverse tone
mapping. Source peak is0.001–10000nits, strictly above target black.

Very dark measured source peaks use a continuous monotone extension of the
black-lift exponent, `min(4,1/minLum)` (4when minLum=0). The normative practical
domain remains exponent4. This prevents negative slope without switching black
treatment at an arbitrary source100nit boundary. Missing peak metadata uses an
explicit caller-provided preset via `Curve::from_hint`; invalid metadata errors.

`ToneMap::Spline` means **RPV PCHIP shoulder v1**, not libplacebo's different
single-pivot spline. It is a monotone C1 piecewise cubic in absolute nits with
knots0,0.75*min(source,target),source and values black,
black+0.75*(min(source,target)−black),min(source,target). Slopes use the weighted
harmonic PCHIP rule and one-sided bounded endpoints. This choice is not the
BT.2390 compatibility preset.

`PeakState` takes bounded PQ-luminance histograms (2–4096bins,1–268435456pixels),
using the selected bin's upper edge. Defaults:256bins,99.8th percentile,
rise0.2s/fall1s exponential smoothing in **media time**, cut ratio4. Repeated PTS
does not advance state; backward PTS, discontinuity and cuts reset immediately.
The measured peak is floored at1nit; both raw and smoothed values are exposed.
Invalid updates leave history intact; `i128` PTS differences prevent overflow.

`scripts/phase7-tone-vectors.py` uses Decimal80 equations and **SciPy1.17.1**
PchipInterpolator independently of Rust.5190 luminances, at least that many equal
and zero different, max(1e-7nit,2e-10relative). `tone-oracle.json` pins the report,
generator, fixture, spline identity and tolerance. Extra tests cover continuity,
monotonicity, no expansion, PQ/HLG input and deterministic state transitions.

```sh
OPENBLAS_NUM_THREADS=1 python3 scripts/phase7-tone-vectors.py
quiet-run cargo test -j4 -p rpv-image --test tone_reference -- --nocapture
```

## Noise and deband contract

`noise::dither` is a stateless rectangular PCG RXS-M-XS32 reference. Counter
packing v1 hashes x/y, then both halves of `source_id` with32-bit wrapping
arithmetic. The ID identifies the source frame, never the refresh number. Noise
is in normalized encoded units, open interval±0.5/(2^depth−1), expected mean0.
Depths8–16 are supported; invalid depth returns0. `quantize` rejects invalid
depth/nonfinite values and clips input/output to the code range.

**RPV monotone-cross deband v1** operates on normalized encoded RGB **after
output transfer, before dither/quantization**. Default disabled. An enabled
sample averages a five-point cross only when all channels are below the local
range threshold and the center is between both neighbors in each axis. This
rejects local texture extrema. Borders are preserved exactly, since truncated
neighbors would misclassify corner texture. Strength mixes the average with the
original; no in-place feedback or frame history. Radius1–16, threshold0–0.05,
strength0–1, axes<=32768, total<=16777216pixels. All parameters/finite normalized
samples are validated before copying. Each RGB-f64 reference buffer is bounded
at384MiB; this function must **not** enter the production per-frame CPU path.

`scripts/phase7-noise-vectors.py` computes independent integer/Fraction vectors.
384noise values must match bitwise;1433deband samples have1e-15 tolerance.
Minimum1817 equal/zero different. Generator/CSV/paper hashes are fixed in
`noise-oracle.json`. Normal tests have no external dependencies. Separate fixed
seed statistics over1048576samples check mean<0.001LSB, variance within0.001 of
1/12,16-bin occupancy within0.00125absolute and amplitude<0.5LSB. Quantization
bias for8/10bit interior samples is limited to0.01LSB.

The test corpus preserves512edge pixels and512sub-threshold checker pixels
bitwise; a256pixel banded ramp changes84pixels, at most0.1LSB8bit, zero mean.
These are bounded CPU pattern proofs, **not** a real-image texture proof or an
aesthetic comparison with mpv. Deband stays disabled until the GPU/reference
and real-texture checks in7.6/7.8 pass.

```sh
python3 scripts/phase7-noise-vectors.py
quiet-run cargo test -j4 -p rpv-image --test noise_reference -- --nocapture
```
