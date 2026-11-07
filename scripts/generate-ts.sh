#!/bin/sh
# Generate the small MPEG-TS/M2TS fixtures compared against the FFmpeg bridge by
# crates/rpv-ts/tests/oracle.rs. FATE samples are fetched separately into target/fate.
set -eu
cd "$(dirname "$0")/.."
mkdir -p test-data
ffmpeg -hide_banner -loglevel error -y \
    -f lavfi -i testsrc2=size=320x180:rate=25 -f lavfi -i sine=frequency=440:sample_rate=48000 \
    -t 3 -c:v libx264 -preset ultrafast -g 25 -c:a aac -b:a 128k \
    -metadata:s:a:0 language=por -f mpegts test-data/ts-h264-aac.ts
ffmpeg -hide_banner -loglevel error -y -i test-data/ts-h264-aac.ts -c copy \
    -mpegts_m2ts_mode 1 -f mpegts test-data/ts-h264-aac.m2ts
ffmpeg -hide_banner -loglevel error -y \
    -f lavfi -i testsrc2=size=320x180:rate=25 -f lavfi -i sine=frequency=330:sample_rate=48000 \
    -t 3 -c:v libx265 -preset ultrafast -x265-params log-level=error -g 25 -c:a ac3 -b:a 192k \
    -metadata:s:a:0 language=eng -f mpegts test-data/ts-hevc-ac3.ts
ffmpeg -hide_banner -loglevel error -y \
    -f lavfi -i testsrc2=size=320x180:rate=25 -f lavfi -i sine=frequency=440:sample_rate=48000 \
    -t 3 -c:v mpeg2video -q:v 4 -g 15 -c:a mp2 -b:a 192k \
    -metadata:s:a:0 language=spa -f mpegts test-data/ts-mpeg2-mp2.ts
ffmpeg -hide_banner -loglevel error -y \
    -f lavfi -i testsrc2=size=320x180:rate=25 -f lavfi -i sine=frequency=550:sample_rate=48000 \
    -t 2 -c:v libx264 -preset ultrafast -g 25 -c:a eac3 -b:a 192k -f mpegts test-data/ts-eac3.ts
ffmpeg -hide_banner -loglevel error -y \
    -f lavfi -i testsrc2=size=320x180:rate=25 -f lavfi -i sine=frequency=600:sample_rate=48000 \
    -t 2 -c:v libx264 -preset ultrafast -g 25 -c:a dca -strict -2 -b:a 768k \
    -f mpegts test-data/ts-dts.ts
for n in 100 1000 5000; do
    head -c $(( $(stat -c%s test-data/ts-h264-aac.ts) - n )) test-data/ts-h264-aac.ts > "test-data/ts-trunc-$n.ts"
done
