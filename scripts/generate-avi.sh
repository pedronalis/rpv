#!/bin/sh
# Generate the AVI fixtures compared against the FFmpeg bridge by
# crates/rpv-avi/tests/oracle.rs. FATE samples are fetched separately into target/fate.
set -eu
cd "$(dirname "$0")/.."
mkdir -p test-data
ff() { nice -n 19 ffmpeg -hide_banner -loglevel error -y -threads 2 "$@"; }

ff -f lavfi -i testsrc2=size=320x180:rate=25 -f lavfi -i sine=frequency=440:sample_rate=48000 \
    -t 2 -c:v mpeg4 -vtag XVID -bf 2 -c:a libmp3lame -b:a 128k test-data/gen-mpeg4-mp3.avi
ff -f lavfi -i testsrc2=size=320x180:rate=25 -f lavfi -i sine=frequency=440:sample_rate=48000 \
    -t 2 -c:v mpeg4 -vtag XVID -bf 2 -c:a ac3 -b:a 192k test-data/gen-mpeg4-ac3.avi
ff -f lavfi -i testsrc2=size=320x180:rate=25 -f lavfi -i sine=frequency=440:sample_rate=48000 \
    -t 2 -c:v mpeg4 -vtag XVID -bf 2 -c:a pcm_s16le test-data/gen-mpeg4-pcm.avi
ff -f lavfi -i testsrc2=size=320x180:rate=30000/1001 -f lavfi -i sine=frequency=440:sample_rate=44100 \
    -t 2 -c:v libx264 -preset ultrafast -c:a libmp3lame -q:a 4 test-data/gen-h264-mp3vbr.avi
ff -f lavfi -i testsrc2=size=320x180:rate=25 -f lavfi -i sine=frequency=440:sample_rate=48000 \
    -t 2 -c:v mjpeg -q:v 5 -c:a pcm_s16le test-data/gen-mjpeg-pcm.avi

# OpenDML: two RIFF segments, a super index per stream and ix## chunk indexes.
python3 scripts/avi-opendml.py test-data/gen-mpeg4-mp3.avi test-data/avi-opendml.avi

# Same file with idx1 removed and AVIF_HASINDEX cleared, so both demuxers must scan.
python3 - test-data/gen-mpeg4-mp3.avi test-data/avi-noindex.avi <<'PY'
import struct
import sys

src, dst = sys.argv[1], sys.argv[2]
data = bytearray(open(src, "rb").read())
at = 12
while at + 8 <= len(data):
    tag = bytes(data[at : at + 4])
    size = struct.unpack_from("<I", data, at + 4)[0]
    if tag == b"idx1":
        del data[at : at + 8 + size + (size & 1)]
        struct.pack_into("<I", data, 4, len(data) - 8)
        break
    at += 8 + size + (size & 1)
avih = data.find(b"avih")
flags = struct.unpack_from("<I", data, avih + 20)[0]
struct.pack_into("<I", data, avih + 20, flags & ~0x10)
open(dst, "wb").write(data)
PY

size=$(stat -c%s test-data/avi-noindex.avi)
head -c $((size * 3 / 5)) test-data/avi-noindex.avi > test-data/avi-truncated.avi
