#!/usr/bin/env bash
# Regenerates the MS-MPEG-4 v2/v3 AVI fixtures of rpv-mpeg4v with FFmpeg's
# encoders, their expected per-frame MD5s, and rewrites their SHA256SUMS. FFmpeg 8.1.3 produced the committed
# files; another encoder build may change the bytes, so the tests verify the
# committed hashes before decoding.
#
# Coverage: P pictures with flip-flop rounding and the skip code (v3), GOP
# lengths 1/12/300, quantizers 1 (escape codes), 4 and 31, mixed content, and a
# picture size that is not a multiple of 16 nor even (the stream headers of a
# 202x138 encode are rewritten to 201x137: same macroblock grid, so the
# decoder must crop to an odd size).
set -euo pipefail
root=$(cd "$(dirname "$0")/.." && pwd)
out=$root/crates/rpv-mpeg4v/tests/data/msmpeg4
mkdir -p "$out"
ff=${RPV_FFMPEG:-/usr/bin/ffmpeg}
enc() {
    local name=$1 codec=$2 src=$3 seconds=$4
    shift 4
    nice -n 19 "$ff" -v error -y -f lavfi -i "$src" -t "$seconds" -c:v "$codec" \
        -fflags +bitexact -flags +bitexact "$@" "$out/$name"
}
for codec in msmpeg4 msmpeg4v2; do
    v=$([[ $codec == msmpeg4 ]] && echo v3 || echo v2)
    enc "$v-motion-q4-g12.avi" "$codec" testsrc2=size=202x138:rate=25 1.2 -q:v 4 -g 12
    enc "$v-texture-q1-g300.avi" "$codec" mandelbrot=size=176x144:rate=25 0.8 -q:v 1 -g 300
    enc "$v-noise-q31-g300.avi" "$codec" "testsrc2=size=160x112:rate=25,noise=alls=40:allf=t" 1 -q:v 31 -g 300
    enc "$v-intra-q12.avi" "$codec" "testsrc2=size=128x96:rate=25,noise=alls=20:allf=t" 0.4 -q:v 12 -g 1
    enc "$v-odd.avi" "$codec" testsrc2=size=202x138:rate=25 0.6 -q:v 6 -g 8
    # Patch every 202x138 width/height pair (avih and the BITMAPINFOHEADER).
    python3 -I - "$out/$v-odd.avi" <<'PY'
import struct, sys
path = sys.argv[1]
data = bytearray(open(path, "rb").read())
old = struct.pack("<II", 202, 138)
count = data.count(old)
assert count >= 2, count
data = data.replace(old, struct.pack("<II", 201, 137))
open(path, "wb").write(data)
PY
done
# What the real DivX ;-) 3.11 rips look like: DIV3 fourcc with MP3 audio.
nice -n 19 "$ff" -v error -y -f lavfi -i testsrc2=size=320x240:rate=25 \
    -f lavfi -i sine=frequency=440:sample_rate=44100 -t 1.2 -c:v msmpeg4 -q:v 10 -g 25 \
    -vtag DIV3 -c:a libmp3lame -b:a 32k -fflags +bitexact -flags +bitexact "$out/v3-div3-mp3.avi"
# Expected frames from FFmpeg's C reference path: without +bitexact its x86
# no-rounding half-pel kernels average approximately (see the test).
for f in "$out"/*.avi; do
    nice -n 19 "$ff" -v error -flags +bitexact -i "$f" -map 0:v:0 -f framemd5 \
        -pix_fmt yuv420p - | grep -v '^#' | awk -F', *' '{print $NF}' > "${f%.avi}.md5"
done
(cd "$out" && sha256sum -- *.avi > SHA256SUMS)
du -ch "$out"/*.avi | tail -1
