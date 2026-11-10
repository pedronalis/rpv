#!/bin/bash
set -e
cd "$(dirname "$0")"
f() { nice -n 19 /usr/bin/ffmpeg -v error -nostdin -threads 1 -filter_threads 1 -y "$@"; }
CH1="aevalsrc=0.6*sin(2*PI*(300+900*t)*t)+0.3*sin(2*PI*3100*t):s=22050:d=0.37"
CH2="aevalsrc=0.6*sin(2*PI*(300+900*t)*t)|0.5*sin(2*PI*(200+1500*t)*t):s=44100:d=0.21:c=stereo"
NOI="anoisesrc=d=0.15:a=0.9:r=16000:c=pink"
f -f lavfi -i "$CH1" -c:a adpcm_ima_wav -block_size 256 ima_mono.wav
f -f lavfi -i "$CH2" -c:a adpcm_ima_wav ima_stereo.wav
f -f lavfi -i "$CH2" -c:a adpcm_ima_wav -block_size 512 ima_stereo_512.wav
f -f lavfi -i "$NOI" -ac 1 -c:a adpcm_ima_wav -block_size 128 ima_noise.wav
f -f lavfi -i "$CH1" -c:a adpcm_ms -block_size 256 ms_mono.wav
f -f lavfi -i "$CH2" -c:a adpcm_ms ms_stereo.wav
f -f lavfi -i "$CH2" -c:a adpcm_ms -block_size 512 ms_stereo_512.wav
f -f lavfi -i "$NOI" -ac 1 -c:a adpcm_ms -block_size 128 ms_noise.wav
# Reference output: FFmpeg's own decoder, 16 bit little endian.
for w in *.wav; do
  f -i "$w" -f s16le "${w%.wav}.s16"
done
