#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
mkdir -p test-data
for entry in 'h264 libx264 yuv420p' 'hevc libx265 yuv420p10le' 'av1 libsvtav1 yuv420p'; do
    read -r name encoder pixel <<< "$entry"
    args=()
    case "$encoder" in
        libx264) args=(-preset ultrafast);;
        libx265) args=(-preset ultrafast -x265-params pools=4:frame-threads=2);;
        libsvtav1) args=(-preset 12 -svtav1-params lp=4);;
    esac
    nice -n 10 ffmpeg -v error -y -threads 4 -f lavfi -i 'testsrc2=size=320x180:rate=24000/1001:duration=2' -c:v "$encoder" "${args[@]}" -threads 4 -pix_fmt "$pixel" "test-data/$name.mkv"
done
for codec in aac ac3 eac3 libopus flac; do
    nice -n 10 ffmpeg -v error -y -threads 4 -f lavfi -i 'sine=frequency=440:sample_rate=48000:duration=2' -c:a "$codec" -threads 4 "test-data/$codec.mka"
done

nice -n 10 ffmpeg -v error -y -threads 4 -f lavfi -i 'aevalsrc=0|0|0.2*sin(2*PI*440*t)|0|0|0:s=48000:d=0.1:c=5.1' -c:a flac -threads 4 test-data/center.mka
