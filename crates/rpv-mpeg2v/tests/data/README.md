# MPEG video fixtures

The synthetic 64×64 MPEG-2 I-picture and its packed YUV420 reference were generated for task 26 and are versioned together. `syn.yuv` is the independent FFmpeg output (6,144 bytes); the normal test compares every byte. No collection media is included.

- `syn.m2v`: 2748 bytes, SHA-256 `5be1a7a05912e9463f1a548a52937b7fd650043f31510b038baf405d64513ea9`.
- `syn.yuv`: 6144 bytes, SHA-256 `7ddfe1610d62c7b243782781502fb3c02aa1af004db439d5b5f02be8cd703a71`.

Regenerate the raw reference with `/usr/bin/ffmpeg -v error -threads 1 -i syn.m2v -frames:v 1 -pix_fmt yuv420p -f rawvideo syn.yuv`.

`fate-manifest.tsv` contains only metadata: the nine approved FATE filenames, complete SHA-256 digests, and decoded frame counts (444 total). Payloads stay outside the repository. The opt-in 60-second interlaced sample is pinned by digest and 1,501 frames in `tests/framemd5.rs`; its source and commands are documented in `docs/testing-external-corpora.md`.

Additional integration regressions are generated locally, without collection media:

```sh
ffmpeg -v error -y -f lavfi -i 'testsrc2=size=64x64:rate=25' -frames:v 4 -c:v mpeg1video -threads 1 -g 12 -bf 2 -q:v 3 -f mpeg1video tiny.m1v
ffmpeg -v error -y -threads 1 -i tiny.m1v -fps_mode passthrough -f rawvideo tiny-mpeg1.yuv
ffmpeg -v error -y -f lavfi -i 'testsrc2=size=16x2816:rate=25' -frames:v 1 -c:v mpeg2video -threads 1 -q:v 3 -f mpeg2video tall.m2v
ffmpeg -v error -y -threads 1 -i tall.m2v -frames:v 1 -f rawvideo tall.yuv
```

The MPEG-1 sequence covers I/P/B pictures, escape coding and oddification; the tall picture covers both zero and nonzero slice vertical extensions. All reference pixels are compared exactly.

- `tiny.m1v`: 5805 bytes, SHA-256 `803b47855f6cd1e50c9bd79ba1ea46ba3586662d9349d6157f05c144d5942eab`.
- `tiny-mpeg1.yuv`: 24576 bytes, SHA-256 `bf7cbbca9d9d77a9b46fe630de5d8bba9a213987427823424ea2a96bd51a6e58`.
- `tall.m2v`: 16977 bytes, SHA-256 `6b081e94f3702817dc374b31685d572ed0366f40f628baa52fe14bb1355d3a2e`.
- `tall.yuv`: 67584 bytes, SHA-256 `760169342186597658fb2902e25c5d70fa3ccfa85be1a3fa21a63cb812716620`.
