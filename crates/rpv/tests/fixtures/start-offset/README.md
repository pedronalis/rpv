# Non-zero start fixtures

Written by `generate.py` with `/usr/bin/ffmpeg` 8.1.3 and `/usr/bin/mkvmerge` v103.0 from
synthetic signals and the player's own PGS fixture (`nice -n 19 taskset -c 0-3 python3 generate.py <empty directory>`,
then copy the files here). `SHA256SUMS` pins the committed bytes; Matroska UIDs may differ
on regeneration.

| File | Clock starts at | Content (10 s) |
|---|---|---|
| start-600.m2ts | 601.394667 s (audio), 601.4 s (video and PGS) | 64x48 H.264 at 24 fps with a keyframe every second, mono AC-3, PGS from `../subtitles.mkv` (images at 0-5 s and 7-9 s of the picture) |
| start-10.mkv | 10 s | 64x48 H.264 at 24 fps with a keyframe every second, AAC, ASS lines "um" at 1-3 s and "dois" at 6-8 s; FFmpeg writes `Duration` as the end time (20.021 s) |
| start-10.mp4 | 9.978 s (AAC priming), picture at 10 s | 4 s of the same picture and AAC behind a 10 s empty edit |
| part.mkv | 4 s | `mkvmerge --split parts:00:00:04-00:00:08 --link` of a 10 s file; `Duration` is the length (4.042 s) |
| sync-10.mkv | 10 s | `mkvmerge --sync -1:10000` of the same 10 s file; `Duration` is the length (10.026 s) |

The M2TS uses 192-byte packets like a Blu-ray stream. FFmpeg's MPEG-TS muxer adds its
usual 1.4 s delay to the requested 600 s offset.
