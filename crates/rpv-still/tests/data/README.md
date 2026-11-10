# rpv-still fixtures

Written by `generate.py` from synthetic patterns only
(`nice -n 19 taskset -c 0-3 python3 generate.py <empty directory>`, then copy the files here).
`SHA256SUMS` pins the committed bytes. Tools: FFmpeg 8.1.3 (`/usr/bin`), cjpeg/jpegtran from
libjpeg-turbo 3.2.1, ImageMagick 7.1.2-35 on Fedora's libjpeg-turbo 3.1.3, exiftool, Pillow 12.2.

| Fixtures | Made by | Covers |
|---|---|---|
| `baseline-*`, `optimized-420`, `quality100-444`, `gray`, `rgb`, `tiny-*.jpg` | cjpeg | 4:4:4, 4:2:2, 4:2:0, 4:4:0, 4:1:1, grey, Adobe RGB, optimised Huffman, odd and 1x1 sizes |
| `progressive-*`, `restart-*`, `sequential-scans` | cjpeg | progression with successive approximation, restart intervals (sequential and progressive), one scan per component |
| `ffmpeg-420` | FFmpeg mjpeg | FFmpeg's own JPEG encoder |
| `exif-3/6/8.jpg` | exiftool on `baseline-420` | EXIF orientation |
| `cmyk`, `ycck` | Pillow, ImageMagick | Adobe CMYK (transform 0) and YCCK (transform 2) |
| `*.png` | the encoder in `generate.py` | every colour type and depth, palette and key `tRNS`, Adam7, all row filters, stored/fixed/dynamic DEFLATE, split `IDAT`, `eXIf` |

References: `NAME.jpg.planes` (FFmpeg's decoded planes, unconverted), `NAME.EXT.rgba` (JPEG:
libjpeg-turbo through ImageMagick; PNG: FFmpeg `rgba`, except `gray2-trns`, where FFmpeg
ignores a grey key below 8 bits and libpng is used), `NAME.png.rgba64` (16-bit PNG: FFmpeg
`rgba64be`, because FFmpeg dithers when it narrows 16-bit samples to `rgba`).
`formats.txt` lists each JPEG's FFmpeg pixel format.
