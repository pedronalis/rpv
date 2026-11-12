#!/bin/bash
# One second of 8 kHz silence with two chapter editions (crates/rpv-mkv/tests/data/chapters.xml).
set -euo pipefail
cd "$(dirname "$0")/../crates/rpv-mkv/tests/data"
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
nice -n 10 ffmpeg -v error -y -f lavfi -i anullsrc=r=8000:cl=mono -t 1 -c:a pcm_u8 "$tmp/silence.wav"
nice -n 10 mkvmerge -q --no-date --disable-track-statistics-tags -o chapters.mkv --chapters chapters.xml "$tmp/silence.wav"
