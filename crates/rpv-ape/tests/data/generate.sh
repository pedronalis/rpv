#!/bin/bash
# Regenerates the Monkey's Audio fixtures from synthetic signals with the MAC 13.46 CLI and
# records the SHA-256 of FFmpeg's decode of each one (u8, s16le or s32le, FFmpeg's own
# output format) in expected.sha256.
#
# MAC: built from https://monkeysaudio.com/files/MAC_1346_SDK.zip (sha256
# 17359c36099b7e1000da40306905f027088ac798fed1cb5e2405c33aaa030f83) with cmake; pass the
# binary as MAC=/path/to/mac. Every file is format version 3.99 (3990).
set -e
cd "$(dirname "$0")"
: "${MAC:?set MAC to the MAC 13.46 command line encoder}"
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
f() { nice -n 19 /usr/bin/ffmpeg -v error -nostdin -threads 1 -filter_threads 1 -y "$@"; }
m() { nice -n 19 "$MAC" "$tmp/$1.wav" "$2.ape" "-c$3" >/dev/null; }
A="0.5*sin(2*PI*(300+900*t)*t)+0.004*random(0)"
B="0.4*sin(2*PI*1000*t)+0.002*random(1)"
src() { # name rate seconds layout codec expr
  f -f lavfi -i "aevalsrc=$6:s=$2:d=$3:c=$4" -c:a "$5" "$tmp/$1.wav"
}
src s16 22050 1 stereo pcm_s16le "$A|$B"
src long16 8000 10 stereo pcm_s16le "$A|$B"
src m16 22050 1 mono pcm_s16le "$A"
src m8 22050 1 mono pcm_u8 "$A"
src s8 22050 0.5 stereo pcm_u8 "$A|$B"
src s24 22050 0.5 stereo pcm_s24le "$A|$B"
src long24 8000 10 stereo pcm_s24le "0.5*sin(2*PI*200*t)|0.4*sin(2*PI*300*t)"
src m24 22050 0.5 mono pcm_s24le "$A"
src same 22050 1 stereo pcm_s16le "$A|$A"
src silence 22050 1 stereo pcm_s16le "0|0"
# Full-scale square waves overflow 32 bit prediction, which switches 24 bit stereo to 64 bit.
src loud24 22050 0.4 stereo pcm_s24le \
  "0.98*sgn(sin(2*PI*5000*t))*(0.5+0.5*random(0))|-0.98*sgn(sin(2*PI*7000*t))"

for c in 1000 2000 3000 4000 5000; do m s16 stereo16-c$c $c; done
m long16 long16-c2000 2000
m m16 mono16-c3000 3000
m m8 mono8-c2000 2000
m s8 stereo8-c4000 4000
for c in 2000 4000 5000; do m s24 stereo24-c$c $c; done
m long24 long24-c3000 3000
m m24 mono24-c4000 4000
m same pseudostereo-c2000 2000
m silence silence-c2000 2000
m loud24 loud24-c1000 1000
m loud24 loud24-c4000 4000

: > expected.sha256
for file in *.ape; do
  case "$(ffprobe -v error -show_entries stream=sample_fmt -of csv=p=0 "$file")" in
    *u8*) format=u8 ;;
    *s16*) format=s16le ;;
    *) format=s32le ;;
  esac
  echo "${file%.ape} $format $(f -i "$file" -f "$format" - | sha256sum | cut -d' ' -f1)" \
    >> expected.sha256
done
