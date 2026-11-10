#!/bin/bash
# Regenerates the WavPack DSD fixtures (wavpack 5.9.0 CLI, from rpv-dsd's synthetic DSF and
# DSDIFF files) and the SHA-256 of FFmpeg's f32le decode of each one, with its sample count.
set -e
cd "$(dirname "$0")"
dsd=../../../rpv-dsd/tests/data
w() { nice -n 19 wavpack -q -y --threads=1 "$@"; }
# Default mode is "fast" (DSD mode 1), -h is "high" (mode 3); noise does not compress, so
# its blocks are stored (mode 0). Small blocks give several packets per file.
w "$dsd/stereo-lsbf.dsf" --blocksize=4096 -o dsd-fast.wv
w "$dsd/stereo-lsbf.dsf" -h --blocksize=4096 -o dsd-high.wv
w "$dsd/noise.dsf" --blocksize=4096 -o dsd-copy.wv
w "$dsd/mono.dff" -h --blocksize=4096 -o dsd-mono-high.wv
w "$dsd/mono.dff" --blocksize=4096 -o dsd-mono-fast.wv
w "$dsd/surround51.dsf" -h --blocksize=4096 -o dsd-surround.wv
for wv in dsd-*.wv; do
  nice -n 19 /usr/bin/ffmpeg -v error -nostdin -threads 1 -i "$wv" -f f32le - > "$wv.f32"
  echo "${wv%.wv} $(sha256sum < "$wv.f32" | cut -c1-64) $(($(stat -c %s "$wv.f32") / 4))"
  rm "$wv.f32"
done > dsd-expected.sha256
