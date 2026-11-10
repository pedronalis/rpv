# Non-zero start fixtures

Written by `generate.py` with `/usr/bin/ffmpeg` 8.1.3 from synthetic signals and the
player's own PGS fixture (`nice -n 19 taskset -c 0-3 python3 generate.py <empty directory>`,
then copy the files here). `SHA256SUMS` pins the committed bytes; Matroska UIDs may differ
on regeneration.

| File | Clock starts at | Content (10 s) |
|---|---|---|
| start-600.m2ts | 601.394667 s (audio), 601.4 s (video and PGS) | 64x48 H.264 at 24 fps with a keyframe every second, mono AC-3, PGS from `../subtitles.mkv` (images at 0-5 s and 7-9 s of the picture) |
| start-10.mkv | 10 s | 64x48 H.264 at 24 fps with a keyframe every second, AAC, ASS lines "um" at 1-3 s and "dois" at 6-8 s |

The M2TS uses 192-byte packets like a Blu-ray stream. FFmpeg's MPEG-TS muxer adds its
usual 1.4 s delay to the requested 600 s offset.
