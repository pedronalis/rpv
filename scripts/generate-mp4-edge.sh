#!/bin/bash
# ISO BMFF layouts the main fixtures miss: ALAC, and QuickTime v2 sound descriptions (AAC 5.1 in .mov).
set -euo pipefail
cd "$(dirname "$0")/../test-data"
ff() { nice -n 10 ffmpeg -v error -y -threads 4 "$@"; }
ff -f lavfi -i testsrc2=size=320x180:rate=24000/1001 -f lavfi -i sine=frequency=440:sample_rate=44100 -t 3 \
  -c:v libx264 -preset veryfast -c:a alac -sample_fmt s16p mp4-alac.mp4
ff -f lavfi -i testsrc2=size=320x180:rate=24000/1001 -f lavfi -i sine=frequency=440:sample_rate=48000 -t 3 \
  -c:v libx264 -preset veryfast -c:a aac -ac 6 mov-aac51.mov
# QuickTime PCM: `in24`/`in32`/`fl32` with `wave`/`enda` 1 are little-endian; `in24` without it is big-endian.
for codec in s24le s24be s32le f32le; do
  ff -f lavfi -i sine=frequency=440:sample_rate=48000 -t 0.25 -ac 2 -c:a pcm_$codec -f mov mov-pcm-$codec.mov
done
