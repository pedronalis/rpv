# Synthetic CSS metrics fonts

Generated locally by `uv run generate.py` (FontTools 4.61.1). No external font
data or outlines are included. Both fonts have a 1000-unit EM, an M outline
800 units wide/700 high, and an advance of 1000 units. The primary font maps
U+004D and has a 1250-unit Windows ascender/descender span. The fallback maps
only U+10FFFD (plus space) and has a 1500-unit span. The different spans expose
accidental ASS REAL_DIM scaling and reuse of a primary face's metrics for fallback.

For CSS `font-size:28px`, the EM and nominal advance must be 28px in either face.
ASS `\fs28` uses REAL_DIM instead: nominal advances 22.4px and 18.6667px. The
shaper's fixed 256px hinting and 26.6 rounding account for small measured differences.

Check fixture bytes with `sha256sum --check SHA256SUMS` from this directory.
