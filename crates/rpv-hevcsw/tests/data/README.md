# Generated HEVC fixture

Four 64x64 YUV420p frames with B-picture reordering and an IDR in the sequence.
Generated locally using the CPU-only system FFmpeg/libx265 encoder:

```sh
/usr/bin/ffmpeg -v error -f lavfi -i testsrc2=size=64x64:rate=24 -frames:v 4 -c:v libx265 -threads 1 -x265-params pools=none:frame-threads=1:bframes=2:keyint=3:log-level=error -f hevc -y tiny.hevc
/usr/bin/ffmpeg -v error -i tiny.hevc -f framemd5 -
```

SHA-256: 4b28a995fbbe29202eddc63ff46924294066b9747a4e07ac7b3b72ace0a2ce5c (6448 bytes).

Literal FFmpeg frame hashes are asserted by both the complete Annex-B packet
and streamed-access-unit normal tests. No external corpus is read by normal
software-decoder tests. Full FATE and mutation tests are opt-in and require the
pinned files in `scripts/conformance.sha256`; see `docs/testing-external-corpora.md`.
