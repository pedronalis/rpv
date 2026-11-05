#!/bin/bash
# Matroska layouts FFmpeg's own muxer never writes: VfW-wrapped video, big-endian and 24-bit PCM, zlib subtitles.
set -euo pipefail
cd "$(dirname "$0")/../test-data"
ff() { nice -n 10 ffmpeg -v error -y -threads 4 "$@"; }
mkv() { nice -n 10 mkvmerge -q "$@"; }
ff -f lavfi -i testsrc2=size=320x180:rate=24000/1001 -f lavfi -i sine=frequency=440:sample_rate=48000 -t 3 \
  -c:v mpeg4 -vtag XVID -q:v 5 -c:a pcm_s16le vfw-source.avi
mkv -o vfw-xvid.mkv vfw-source.avi
ff -f lavfi -i sine=frequency=440:sample_rate=48000 -t 2 -c:a pcm_s24le pcm24.mka
ff -f lavfi -i sine=frequency=440:sample_rate=44100 -t 2 -c:a pcm_s16be pcm16be.mka
mkv -o zlib-subs.mkv h264.mkv --compression 0:zlib sample.ass --compression 0:zlib sample.srt
rm vfw-source.avi
