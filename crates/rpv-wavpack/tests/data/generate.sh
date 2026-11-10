#!/bin/bash
# Regenerates the WavPack fixtures (wavpack 5.9.0 CLI and FFmpeg's encoder, synthetic
# signals) and FFmpeg's reference decode of each one as raw PCM in the decoder's own format.
set -e
cd "$(dirname "$0")"
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
f() { nice -n 19 /usr/bin/ffmpeg -v error -nostdin -threads 1 -filter_threads 1 -y "$@"; }
w() { nice -n 19 wavpack -q -y --threads=1 "$@"; }
A="0.6*sin(2*PI*(300+900*t)*t)+0.15*random(0)"
B="0.4*sin(2*PI*1000*t)+0.05*random(1)"
src() { # name rate seconds layout codec expr
  f -f lavfi -i "aevalsrc=$6:s=$2:d=$3:c=$4" -c:a "$5" "$tmp/$1.wav"
}
src m16 11025 1.5 mono pcm_s16le "$A"
src s16 11025 1.5 stereo pcm_s16le "$A|$B"
src s24 8000 1.2 stereo pcm_s24le "$A|$B"
src m8 8000 1.2 mono pcm_u8 "$A"
src s32 8000 1.0 stereo pcm_s32le "$A|$B"
src sflt 8000 1.0 stereo pcm_f32le "1.3*($A)|$B"
src mflt 8000 1.0 mono pcm_f32le "$A"
src same 8000 1.0 stereo pcm_s16le "$A|$A"
src six 8000 0.8 5.1 pcm_s16le "$A|$B|0.2*sin(2*PI*500*t)|0.1*random(2)|0.3*sin(2*PI*700*t)|0.25*sin(2*PI*1300*t)"
f -i "$tmp/s16.wav" -af "volume=0.5" -c:a pcm_s16le "$tmp/quiet.wav"
# 12 significant bits: the encoder signals the zero low bits as a shift.
f -f lavfi -i "aevalsrc=floor(16*($A))/16|floor(16*($B))/16:s=8000:d=1:c=stereo" -c:a pcm_s16le "$tmp/s12.wav"

w "$tmp/m16.wav" --blocksize=4096 -o mono16.wv
w "$tmp/s16.wav" -o stereo16.wv
w "$tmp/s16.wav" -f -o stereo16-fast.wv
w "$tmp/s16.wav" -h -o stereo16-high.wv
w "$tmp/s16.wav" -hh -o stereo16-vhigh.wv
w "$tmp/s16.wav" -hhx6 --blocksize=4096 -o stereo16-extra.wv
w "$tmp/s24.wav" -h --blocksize=2048 -o stereo24.wv
w "$tmp/m8.wav" --blocksize=2048 -o mono8.wv
w "$tmp/s32.wav" --blocksize=2048 -o stereo32.wv
w "$tmp/sflt.wav" --blocksize=2048 -o stereofloat.wv
w "$tmp/mflt.wav" --blocksize=2048 -o monofloat.wv
w "$tmp/same.wav" --blocksize=2048 -o falsestereo.wv
w "$tmp/six.wav" --blocksize=2048 -o surround16.wv
w "$tmp/s12.wav" --blocksize=2048 -o stereo12.wv
w "$tmp/s16.wav" -b3 --blocksize=4096 -o hybrid16.wv
w "$tmp/quiet.wav" -b2.5 -s0.5 --blocksize=4096 -o hybrid16-shaped.wv
w "$tmp/s24.wav" -b4 -j0 --blocksize=2048 -o hybrid24.wv
w "$tmp/m16.wav" -b2.2 --blocksize=4096 -o hybrid-mono16.wv
w "$tmp/s32.wav" -b5 --blocksize=2048 -o hybrid32.wv
w "$tmp/sflt.wav" -b4 --blocksize=2048 -o hybridfloat.wv
f -i "$tmp/s16.wav" -c:a wavpack -frame_size 2048 ffenc-stereo16.wv
f -i "$tmp/s32.wav" -c:a wavpack -frame_size 2048 ffenc-stereo32.wv
f -i "$tmp/sflt.wav" -c:a wavpack -frame_size 2048 ffenc-stereofloat.wv
f -i "$tmp/m8.wav" -c:a wavpack -frame_size 2048 ffenc-mono8.wv

for wv in *.wv; do
  name=${wv%.wv}
  case $name in
    *float*) format=f32le ;;
    *24*|*32*) format=s32le ;;
    *) format=s16le ;;
  esac
  f -i "$wv" -f $format "$name.raw"
done
