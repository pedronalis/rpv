# Audio-only and cover-art fixtures

Written by `generate.py` with `/usr/bin/ffmpeg` 8.1.3 from synthetic signals only
(`nice -n 19 taskset -c 0-3 python3 generate.py <empty directory>`, then copy the
files here). `SHA256SUMS` pins the committed bytes; Matroska UIDs may differ on
regeneration.

`cover.png` is a 32x32 RGB picture with four solid quadrants: red and green on
top, blue and white below. Every cover below embeds exactly these bytes.

| File | Audio (0.3 s, 440 Hz) | Cover |
|---|---|---|
| cover.mp3 | MP3 | ID3v2.3 `APIC` (bridge demuxer, attached-picture stream) |
| cover.flac | FLAC | `PICTURE` block (bridge demuxer, attached-picture stream) |
| cover.m4a | AAC | iTunes `covr` (native MP4 demuxer, attachment) |
| cover.mka | Opus | Matroska attachment `cover.png` |
| cover.opus | Opus | `METADATA_BLOCK_PICTURE` comment (native Ogg demuxer, attached-picture stream) |
| video-cover.mkv | AAC, with 64x48 H.264 video | Matroska attachment `cover.png` |
| video-cover.mp4 | AAC, with 64x48 H.264 video | `covr` (attached-picture stream through FFmpeg) |
