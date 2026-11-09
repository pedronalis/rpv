# Test data

Normal tests are self-contained; external oracle commands are documented in `docs/testing-external-corpora.md`.

This directory pins the external FATE corpus and vendors the small progressive excerpts below. Normal tests never read the external corpus. The low-level conformance suite also covers interlaced VC-1; the streaming adapter deliberately delegates interlaced pictures and unsupported Advanced B pictures to the bridge.


The streaming adapter tests also vendor these small progressive FATE excerpts:

- `SA00040.vc1` and `SA00050.vc1`: complete FATE vectors, unchanged, 15 and 30 frames.
- `main-b.rcv`: the first eight complete packets of FATE `SMM0015.rcv`; only the three-byte declared frame count is changed to eight. The payload includes Main-profile B pictures.
- Corresponding `.md5` files contain literal display-order plane hashes from `/usr/bin/ffmpeg` 8.1.3, with the default loop filter. Regenerate with `ffmpeg -v error -i <fixture> -f framemd5 -` and retain the last comma-separated column of every non-comment row. No external data or process is needed by normal tests.

The original external corpus hashes are in `fate-manifest.sha256`; fixture hashes are recorded below. Total vendored video payload is 405,535 bytes.

- `SA00040.vc1`: SHA-256 `898035e63cfe0ddb1cc2c8749d7dafdfcc1b12fe5dac7e5b65941e6c4e41c860`.
- `SA00050.vc1`: SHA-256 `29cf8bebc87be73a1b7a6169aff4c1c36d8891a20c200da7676560fefe3e461c`.
- `main-b.rcv`: SHA-256 `16d2ecc13ed4c1b35cd060815788df2859e41a777a00bd4d3e8d0d4222b57099`.
