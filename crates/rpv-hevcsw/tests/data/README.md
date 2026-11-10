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

# Capacity fixtures

Two-frame streams just above the software decoder's capacity, used by the
player to prove that such valid HEVC is reported as Unsupported and replayed
into the bridge instead of being treated as corruption:

```sh
/usr/bin/ffmpeg -v error -f lavfi -i "color=c=0x4080c0:size=8192x2064:rate=24" -frames:v 2 -c:v libx265 -preset ultrafast -threads 1 -x265-params pools=none:frame-threads=1:keyint=2:log-level=error -f hevc -y area-8192x2064.hevc
/usr/bin/ffmpeg -v error -f lavfi -i "color=c=0x4080c0:size=4096x2752:rate=24" -frames:v 2 -pix_fmt yuv444p10le -c:v libx265 -preset ultrafast -threads 1 -x265-params pools=none:frame-threads=1:keyint=2:log-level=error -f hevc -y rext444-4096x2752.hevc
```

- `area-8192x2064.hevc`: Main 4:2:0 8 bit, 16,908,288 luma samples (limit 16,777,216).
  SHA-256 ba9702478fb9f0150405e980c4918da6404b3267add9f56171ada5f6942ab2a9 (6496 bytes).
- `rext444-4096x2752.hevc`: RExt 4:4:4 10 bit, 67,633,152 retained bytes per
  picture (limit 64 MiB). SHA-256 385263a8900bc987239d1c7da71b9477fd2f7e31bc7546fee226156b56e10101 (5094 bytes).
