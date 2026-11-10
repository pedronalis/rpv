# H.264 native decoder regression fixtures

These compressed streams and native-format FFmpeg framemd5 files make the
ordinary test suite self-contained. Total compressed input is below 1 MiB.
Pixel reconstruction always uses rpv-h264sw; the bridge only demuxes packets.

## Synthetic fixtures

Generated locally with /usr/bin/ffmpeg and libx264, two encoder threads,
64x48 testsrc2 at 24 fps. Synthetic high fixtures allow 8x8 syntax but the
encoder selected 4x4 blocks; actual 8x8 coverage comes from the FATE fixtures.

Common generation command (replace parameters and output for each row):

```sh
/usr/bin/ffmpeg -v error -f lavfi -i testsrc2=size=64x48:rate=24 \
  -frames:v 4 -pix_fmt yuv420p10le -c:v libx264 -preset medium -threads 2 \
  -x264-params cabac=1:8x8dct=0:bframes=0:keyint=3:qp=14 \
  -f h264 hi10-cabac-4x4.h264
```

- `hi10-cabac-4x4`: command above.
- `synth-high8-cabac`, `synth-high10-cabac`, `synth-high8-cavlc`: native
  8/10-bit pixel format, cabac 1/1/0, 8x8dct=1, bframes=1, keyint=3,
  qp=24, partitions=i8x8,p8x8,b8x8.
- `hi10-weighted-fade`: 12 frames, filter
  `fade=t=in:st=0:d=1,format=yuv420p10le`, cabac=1, 8x8dct=0,
  weightp=2, bframes=0, keyint=24, qp=20. Exercises scaled Hi10 offsets.

## FATE extracts

Inputs originate from the pinned corpus in `scripts/conformance.sha256`.
`high8-intra8-cabac` is the first frame of HCAFR1_HHI.264;
`high8-intra8-cavlc` is the first frame of FRExt1_Panasonic.avc.
`high8-inter-cabac` and `high8-inter-cavlc` preserve those complete streams.
`direct-noinfer-HCAFR2_HHI.264` and `direct-noinfer-Freh1_B.264` preserve
five frames from the named streams. Extracts use FFmpeg `-c:v copy`,
`-frames:v 1` or `-frames:v 5`, and `-f h264`, without transcoding.

Oracle files were generated with native pixel format, no conversion:

```sh
/usr/bin/ffmpeg -v error -threads 2 -i INPUT -map 0:v:0 -f framemd5 OUTPUT.md5
```

## 4:2:2, 4:4:4 and lossless fixtures

The `yuv422p*`, `yuv444p*` and `yuv420p*-cqm` streams carry their exact
generation command, SHA-256, size and frame count in `chroma-generation.json`
and `chroma444-generation.json`. The lossless (`*-lossless*`), 4:2:2 `*-tools`
and 4:4:4 `*-odd` streams added in 4.H4 are recorded the same way in
`lossless-generation.json`, written by `scripts/gen-h264-lossless-fixtures.py`
(byte-reproducible with /usr/bin/ffmpeg 9.0.2, x264 core 165). The two
`*-x264old` streams rename the SEI encoder version to core 150 so the
pre-151 x264 decoding deviations are exercised; their oracle is FFmpeg's
decode of the renamed stream.

## Table provenance

Entropy tables and generation scripts originate from quarantined GLM commit
43cae4e. `scripts/gen-cabac-tables.py` extracts normative CABAC constants
from FFmpeg 7.1.1 source; `scripts/gen-cavlc-tables.py` reads the ITU H.264
text tables. They generate constants, not decoder implementations. The
current investigation uses the 2024 normative PDF/text pinned in
`target/h264-software-20261109/baseline-origin.json`; do not regenerate
against a different text layout without reviewing the emitted constants.

## SHA-256

- `7db88bd06f1b49c4f704bd40a2aea63959b2452a5b9af77c029fd507831974bb` `direct-noinfer-Freh1_B.264`
- `094a660cb77c6b58799f3a938c6e039a074b976b4af6f9d55ba867cbe4005053` `direct-noinfer-Freh1_B.264.md5`
- `2355865913fe889e4364d65bb2d5261f27ea1d0226e516d54fd55161000e0b15` `direct-noinfer-HCAFR2_HHI.264`
- `e7af6d01c562c877e680acfa00a44682b2908664bddc6cd614e083529ad802e8` `direct-noinfer-HCAFR2_HHI.264.md5`
- `ba1fe451f160d14e8a70ac48da78902431ea2788371016417be664d3ff18f13c` `hi10-cabac-4x4.h264`
- `5947f5e2d4aefe4fd7549723cbd5b81bdb9c3d239266df44cf0e129133d918d2` `hi10-cabac-4x4.md5`
- `0226fe58accf7c08354b2e8df8705ce4b37ed0532aa8dc9b2e15d4041362665b` `hi10-weighted-fade.h264`
- `7e5843f9ec59c1577a2f7eaf338aa5558e0620d6efc54cd9d8f91a66e2516c5d` `hi10-weighted-fade.md5`
- `bc6b6fe1d3860c88eb6564125c20c3cd272240bf6a22b4fb93876c64cb1b6e83` `high8-inter-cabac.h264`
- `9cfe53b4d6b5e50190f8ba402482ee8d4f13a7b00a25524717b3943afbee4005` `high8-inter-cabac.md5`
- `13a40fa31692f5c2a96a7dfcd5786df1a1c41e3234268a017e9d53364e21c5fc` `high8-inter-cavlc.h264`
- `ff63ebd89394f5b300d086955d57e19ff0e5214c5c9d12d5caa6ec126babe034` `high8-inter-cavlc.md5`
- `1ddc8bb7a23ccffe66c0b5da433a84d9703260c6d2adce04412307bd84fcb15e` `high8-intra8-cabac.h264`
- `3c2b858c2fa9921564994dd2bc51c32edf6991e9aa0b99b1e9530d09ea2fc311` `high8-intra8-cabac.md5`
- `5d8dab1ae129651f24bd3c0b41601d305c2ffede2a88d2754c1a411966ac067b` `high8-intra8-cavlc.h264`
- `bd009b3f8b10d079c50811f30114a86b8b9791126d3aad680f5db459ed82d52b` `high8-intra8-cavlc.md5`
- `fe1a079539bf06aeb2af59d6b5732f412a8727ed0b4b0725fdb1247f28c04793` `synth-high10-cabac.h264`
- `fb71c304e15231845297bc7d713b277752b9599dbb917d1c48aa4703e0e5ee11` `synth-high10-cabac.md5`
- `65eccee9619a22de0dabdd2faeca67645a7fa9db7b94ac3b8468ff6f2ac7c54f` `synth-high8-cabac.h264`
- `6e88e4520f33526f5a5169c76f53de4467f391fae9d2f7798ff4832bb4b98973` `synth-high8-cabac.md5`
- `5f01d5aa488a0b8eccfc5f3b47eaf9605e14b60ad346633855204560c4b8be42` `synth-high8-cavlc.h264`
- `af2f364cbc82aee8edbf3b626607f3e615e143ad5264a4f1b5db2e75a8a0f134` `synth-high8-cavlc.md5`
