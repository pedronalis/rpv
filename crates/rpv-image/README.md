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
