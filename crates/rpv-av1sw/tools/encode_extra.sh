#!/bin/sh
# Encodes short synthetic AV1 clips with the system libaom for formats the
# pinned corpus lacks (4:4:4, 4:2:2, 12 bit, 4:4:4 film grain) plus resize,
# superres and slow-preset tool coverage. Run through the CPU guard:
#   python3 scripts/cpu-proof-guard.py --heavy -- crates/rpv-av1sw/tools/encode_extra.sh <outdir>
# then: RPV_AV1SW_EXTRA=<outdir> cargo test -p rpv-av1sw --test conformance -- --ignored
set -e
out=${1:?output directory}
mkdir -p "$out"
pan="scroll=horizontal=0.004:vertical=0.002"
ff() { name=$1; pix=$2; shift 2
  /usr/bin/ffmpeg -v error -nostdin -y -f lavfi -i "testsrc2=size=208x120:rate=30,$pan,format=$pix" -frames:v 24 \
    -c:v libaom-av1 -threads 4 -cpu-used 5 -crf 32 -g 12 "$@" "$out/$name.ivf"; }
aom() { name=$1; src=$2; shift 2
  /usr/bin/ffmpeg -v error -nostdin -y -f lavfi -i "$src" -frames:v 24 -f yuv4mpegpipe -strict -1 - |
    /usr/bin/aomenc --quiet --ivf --passes=1 --threads=4 --end-usage=q --kf-max-dist=24 "$@" -o "$out/$name.ivf" -; }
ff fmt-444p8 yuv444p
ff fmt-422p10 yuv422p10le
ff fmt-444p12 yuv444p12le
ff fmt-420p12 yuv420p12le
ff grain-444p10 yuv444p10le -aom-params film-grain-test=1
ff tools-420p8 yuv420p
aom resize-420p8 "testsrc2=size=208x120:rate=30,$pan,format=yuv420p" --cpu-used=5 --cq-level=32 --resize-mode=2
aom superres-420p8 "testsrc2=size=208x120:rate=30,$pan,format=yuv420p" --cpu-used=5 --cq-level=32 --superres-mode=2
aom superres-420p10 "testsrc2=size=208x120:rate=30,$pan,format=yuv420p10le" --cpu-used=5 --cq-level=32 \
  --bit-depth=10 --input-bit-depth=10 --superres-mode=2
aom slow-420p8 "testsrc2=size=208x120:rate=30,$pan,format=yuv420p" --cpu-used=0 --cq-level=24 --lag-in-frames=19
aom slow-mandel-420p8 "mandelbrot=size=208x120:rate=30,format=yuv420p" --cpu-used=1 --cq-level=20 --lag-in-frames=19
