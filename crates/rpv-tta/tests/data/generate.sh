#!/bin/bash
# Regenerates the TTA fixtures and FFmpeg's reference decode (raw PCM) from synthetic signals.
set -e
cd "$(dirname "$0")"
f() { nice -n 19 /usr/bin/ffmpeg -v error -nostdin -threads 1 -filter_threads 1 -y "$@"; }
CH="0.6*sin(2*PI*(300+900*t)*t)+0.15*random(0)"
f -f lavfi -i "aevalsrc=$CH:s=8000:d=2.3" -c:a tta -sample_fmt s16 mono16.tta
f -f lavfi -i "aevalsrc=$CH|0.4*sin(2*PI*1000*t):s=11025:d=1.2:c=stereo" -c:a tta -sample_fmt s16 stereo16.tta
f -f lavfi -i "aevalsrc=$CH:s=8000:d=1.5" -c:a tta -sample_fmt u8 mono8.tta
f -f lavfi -i "aevalsrc=0.5*sin(2*PI*(300+900*t)*t)|0.4*sin(2*PI*1000*t):s=8000:d=1.2:c=stereo" \
  -c:a tta -sample_fmt s32 -bits_per_raw_sample 24 stereo24.tta
f -f lavfi -i "aevalsrc=$CH|0.3*sin(2*PI*500*t)|0.2*sin(2*PI*700*t)|0.1*sin(2*PI*900*t)|0.3*sin(2*PI*1100*t)|0.25*sin(2*PI*1300*t):s=8000:d=0.6:c=5.1" \
  -c:a tta -sample_fmt s16 surround16.tta
f -i mono16.tta -f s16le mono16.raw
f -i stereo16.tta -f s16le stereo16.raw
f -i mono8.tta -f u8 mono8.raw
f -i stereo24.tta -f s32le stereo24.raw
f -i surround16.tta -f s16le surround16.raw
