# Test data

Normal tests are self-contained; external oracle commands are documented in `docs/testing-external-corpora.md`.

This directory pins the external FATE corpus and vendors the small progressive excerpts below. Normal tests never read the external corpus. The low-level conformance suite also covers interlaced VC-1; the streaming adapter decodes interlaced field/frame pictures and Advanced B natively and returns `Unsupported` only for the guarded gaps (interlaced overlap smoothing, Main DQUANT/RANGEREDFRM/X8/multires, field-picture slices).


The streaming adapter tests also vendor these small progressive FATE excerpts:

- `SA00040.vc1` and `SA00050.vc1`: complete FATE vectors, unchanged, 15 and 30 frames.
- `main-b.rcv`: the first eight complete packets of FATE `SMM0015.rcv`; only the three-byte declared frame count is changed to eight. The payload includes Main-profile B pictures.
- Corresponding `.md5` files contain literal display-order plane hashes from `/usr/bin/ffmpeg` 8.1.3, with the default loop filter. Regenerate with `ffmpeg -v error -i <fixture> -f framemd5 -` and retain the last comma-separated column of every non-comment row. No external data or process is needed by normal tests.

The original external corpus hashes are in `fate-manifest.sha256`; fixture hashes are recorded below. Total vendored video payload is 762,647 bytes.

- `SA00040.vc1`: SHA-256 `898035e63cfe0ddb1cc2c8749d7dafdfcc1b12fe5dac7e5b65941e6c4e41c860`.
- `SA00050.vc1`: SHA-256 `29cf8bebc87be73a1b7a6169aff4c1c36d8891a20c200da7676560fefe3e461c`.
- `main-b.rcv`: SHA-256 `16d2ecc13ed4c1b35cd060815788df2859e41a777a00bd4d3e8d0d4222b57099`.
- `main-4mv-376.rcv`: SHA-256 `998de1e8eeaeada18289f20436a399d45fbe1ca7a79cad7fe00fa5767566287d`. The first five packets (I + 4MV P, 704x376, not a multiple of 16) of a real WMV3 Main file, remuxed with `ffmpeg -c copy -f rcv`; regression for references kept at the tiled size and the 1MV clamp.
- `main-p-intra-ac.bin`: SHA-256 `0b90f3cf0c9f94ee2bb1f4fa31b34f34a4545c47ef7a73fae46856013144db95`. Packet 50 of the same file: a P picture with intra macroblocks whose luma uses the picture AC table (the "bitstream ended" failure). Sequence header `4b f9 0a 01`.
- `advanced-bilinear-b.vc1`: SHA-256 `adfe3b7b6407775e89c243fe754e5be14aac384d8bb6e7930105b79afb2cfb53`. The first seven frame units of `ticket5274-advanced-2.vc1` (`scripts/fetch-vc1-family.sh`): I, five half-pel bilinear B, P.
- `field-480i.mkv`: SHA-256 `f47f2874f0f268996cb11856f40b1541af5aab242df544c58d741a0f6621b6a7`. The first eight field-pair frames of `wmv9-480i30-wvc1.wmv`, `ffmpeg -map 0:v -c copy -frames:v 8` into Matroska, so the media worker sees a millisecond clock.
