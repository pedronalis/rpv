#!/bin/bash
# Regenerates the FFmpeg-encoded WMA fixtures (ASF) from synthetic signals. FFmpeg's encoder
# writes VLC exponents, fixed 2^n blocks and one frame per superframe; the LSP, variable
# block and bit reservoir syntax comes from synth-*.wav (tests/synth.rs regenerates them).
# `sha256sum --check SHA256SUMS` pins the committed bytes of both.
set -e
cd "$(dirname "$0")"
f() { nice -n 19 /usr/bin/ffmpeg -v error -nostdin -threads 1 -filter_threads 1 -y "$@"; }
# A sweep, a steady tone and white noise: low, mid and high bands all carry energy.
S="0.4*sin(2*PI*(200+3000*t)*t)+0.2*sin(2*PI*1500*t)+0.08*random(0)"
T="0.3*sin(2*PI*440*t)*(1+0.5*sin(2*PI*3*t))+0.1*random(1)"
src() { echo "aevalsrc=$S|$T:s=$1:d=$2:c=stereo"; }
mono() { echo "aevalsrc=$S:s=$1:d=$2"; }
enc() { f -f lavfi -i "$1" -c:a "$2" -b:a "$3" -f asf "$4"; }
enc "$(src 44100 1.5)" wmav2 32k v2-44k-stereo-32k.wma    # noise coding, coefficient table 0
enc "$(src 44100 1.5)" wmav2 48k v2-44k-stereo-48k.wma    # table 1
enc "$(src 44100 1)" wmav2 128k v2-44k-stereo-128k.wma    # table 2
enc "$(mono 48000 1.2)" wmav2 64k v2-48k-mono-64k.wma
enc "$(src 32000 1.5)" wmav2 40k v2-32k-stereo-40k.wma    # 22050 class, noise coding
enc "$(mono 22050 2)" wmav2 24k v2-22k-mono-24k.wma       # 1024 sample frames
enc "$(mono 16000 2)" wmav2 24k v2-16k-mono-24k.wma       # 512 sample frames
enc "$(src 11025 2)" wmav2 32k v2-11k-stereo-32k.wma
enc "$(mono 8000 2)" wmav2 24k v2-8k-mono-24k.wma
enc "$(src 44100 1.5)" wmav1 64k v1-44k-stereo-64k.wma
enc "$(mono 22050 2)" wmav1 32k v1-22k-mono-32k.wma
enc "$(src 32000 1.5)" wmav1 48k v1-32k-stereo-48k.wma    # version 1: 1024 sample frames
# A minute of music-like material: a chord progression with a beat, at a streaming rate.
M="(0.18*sin(2*PI*220*pow(2,floor(mod(t,8)/2)/12)*t)+0.12*sin(2*PI*330*pow(2,floor(mod(t,8)/2)/12)*t)+0.08*sin(2*PI*440*pow(2,floor(mod(t,8)/2)/12)*t))*(0.7+0.3*sin(2*PI*0.25*t))"
B="0.5*exp(-30*mod(t,0.5))*sin(2*PI*60*t)+0.06*exp(-12*mod(t+0.25,0.5))*random(2)"
enc "aevalsrc='$M+$B|$M*0.9+$B+0.04*sin(2*PI*5000*t)':s=44100:d=60:c=stereo" wmav2 32k v2-music-60s.wma
