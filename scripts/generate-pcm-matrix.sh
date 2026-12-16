#!/bin/bash
# Uncompressed-sound matrix: every PCM layout FFmpeg can write into every container the player
# reads natively, plus one >2^24-sample track per container for sample-count limits.
# Combinations the FFmpeg muxer itself refuses are listed in refused.txt, not generated.
# Usage: scripts/generate-pcm-matrix.sh [output dir] (default: target/pcm-matrix)
#        scripts/generate-pcm-matrix.sh --fixtures (the committed regression files, 20 ms each)
set -uo pipefail
script_dir=$(cd "$(dirname "$0")" && pwd)
ff() { nice -n 19 ionice -c3 ffmpeg -v error -y -threads 2 "$@"; }
if [[ ${1:-} == --fixtures ]]; then
  set -e
  mkdir -p "$script_dir/../crates/rpv/tests/fixtures/pcm"
  cd "$script_dir/../crates/rpv/tests/fixtures/pcm"
  src=(-f lavfi -i anoisesrc=color=pink:amplitude=0.6:sample_rate=48000:seed=7 -t 0.02)
  ff "${src[@]}" -ac 1 -c:a pcm_s24le avi-s24le.avi
  # 64 bit stays stereo: the test's mono-to-stereo mix rounds differently from FFmpeg's double mix.
  ff "${src[@]}" -ac 2 -c:a pcm_f64le asf-f64le.asf
  ff "${src[@]}" -ac 2 -c:a pcm_s64le asf-s64le.asf
  ff "${src[@]}" -ac 2 -c:a pcm_s64le mkv-s64le.mkv
  ff "${src[@]}" -ac 1 -c:a pcm_alaw mkv-alaw.mkv
  ff "${src[@]}" -ac 1 -c:a pcm_mulaw mov-mulaw.mov
  # 5.1 without a stated speaker layout (Matroska) and with the Blu-ray header's layout.
  ff "${src[@]}" -ac 6 -c:a pcm_s16le mkv-s16le-6ch.mkv
  ff "${src[@]}" -ac 6 -c:a pcm_bluray -f mpegts -mpegts_m2ts_mode 1 m2ts-bluray-6ch.m2ts
  ff "${src[@]}" -ac 2 -c:a pcm_dvd -sample_fmt s16 -f vob vob-dvd-s16-2ch.vob
  ff "${src[@]}" -ac 6 -c:a pcm_dvd -sample_fmt s32 -f vob vob-dvd-s24-6ch.vob
  ff "${src[@]}" -ac 2 -c:a pcm_dvd -sample_fmt s32 -f vob vob-dvd-s24-2ch.vob
  python3 "$script_dir/pcm-dvd-20bit.py" vob-dvd-s24-2ch.vob vob-dvd-20bit-2ch.vob
  rm vob-dvd-s24-2ch.vob
  sha256sum -- *.avi *.asf *.mkv *.m2ts *.mov *.vob >SHA256SUMS
  exit
fi
out=${1:-"$script_dir/../target/pcm-matrix"}
mkdir -p "$out"
cd "$out"
: >refused.txt
codecs=(u8 s8 u16le u16be s16le s16be u24le u24be s24le s24be u32le u32be s32le s32be
  s64le s64be f32le f32be f64le f64be alaw mulaw)
# ext:muxer:rate. FLV only stores 5.5/11/22/44.1 kHz PCM and 8 kHz G.711.
containers=(mov:mov:48000 mp4:mp4:48000 mkv:matroska:48000 avi:avi:48000 wav:wav:48000
  asf:asf:48000 flv:flv:44100)
noise() { echo "anoisesrc=color=pink:amplitude=0.6:sample_rate=$1:seed=7"; }
try() { # name, then ffmpeg arguments
  local name=$1
  shift
  ff "$@" "$name" 2>/dev/null || { rm -f "$name"; echo "$name" >>refused.txt; }
}
for entry in "${containers[@]}"; do
  IFS=: read -r ext muxer rate <<<"$entry"
  for codec in "${codecs[@]}"; do
    r=$rate
    [[ $ext == flv && ($codec == alaw || $codec == mulaw) ]] && r=8000
    try "$ext-$codec-2ch.$ext" -f lavfi -i "$(noise $r)" -t 0.5 -ac 2 -c:a pcm_$codec -f $muxer
  done
  # 5.1 in the deepest common layouts.
  for codec in s16le s24le f32le s24be; do
    try "$ext-$codec-6ch.$ext" -f lavfi -i "$(noise $rate)" -t 0.5 -ac 6 -c:a pcm_$codec -f $muxer
  done
done
# RF64 for WAV.
try wav-rf64-s16le-2ch.wav -f lavfi -i "$(noise 48000)" -t 0.5 -ac 2 -c:a pcm_s16le -rf64 always -f wav
# Blu-ray LPCM in M2TS and DVD LPCM in MPEG-PS/VOB, in the depths and layouts their encoders take.
for fmt in s16 s32; do
  for ch in 1 2 6; do
    try "m2ts-bluray-$fmt-${ch}ch.m2ts" -f lavfi -i "$(noise 48000)" -t 0.5 -ac $ch -sample_fmt $fmt \
      -c:a pcm_bluray -f mpegts -mpegts_m2ts_mode 1
  done
  for ch in 1 2 6; do
    try "vob-dvd-$fmt-${ch}ch.vob" -f lavfi -i "$(noise 48000)" -t 0.5 -ac $ch -sample_fmt $fmt \
      -c:a pcm_dvd -f vob
    try "mpg-dvd-$fmt-${ch}ch.mpg" -f lavfi -i "$(noise 48000)" -t 0.5 -ac $ch -sample_fmt $fmt \
      -c:a pcm_dvd -f mpeg
  done
done
for fmt in s16 s32; do
  try "m2ts-bluray-$fmt-8ch.m2ts" -f lavfi -i "$(noise 48000)" -t 0.5 -ac 8 -sample_fmt $fmt \
    -c:a pcm_bluray -f mpegts -mpegts_m2ts_mode 1
  try "vob-dvd-$fmt-8ch.vob" -f lavfi -i "$(noise 48000)" -t 0.5 -ac 8 -sample_fmt $fmt -c:a pcm_dvd -f vob
done
# FFmpeg's DVD encoder never writes 20 bit: relabel 24 bit packets as 20 bit (same bytes, other
# grouping) so both decoders parse the 20 bit layout from identical input.
for ch in 1 2 6; do
  python3 "$script_dir/pcm-dvd-20bit.py" "vob-dvd-s32-${ch}ch.vob" "vob-dvd-20bit-${ch}ch.vob" ||
    echo "vob-dvd-20bit-${ch}ch.vob" >>refused.txt
done
for codec in s16be alaw mulaw; do
  try "mpg-$codec-2ch.mpg" -f lavfi -i "$(noise 48000)" -t 0.5 -ac 2 -c:a pcm_$codec -f mpeg
done
# Long tracks: 6 min 10 s of 8-bit mono at 48 kHz is 17.76 M samples, above 2^24.
long() { # name, codec, muxer, rate, extra
  local name=$1 codec=$2 muxer=$3 rate=$4
  shift 4
  try "long-$name" -f lavfi -i "$(noise $rate)" -t 370 -ac 1 -c:a "$codec" "$@" -f "$muxer"
}
long mov-u8.mov pcm_u8 mov 48000
long mp4-s16be.mp4 pcm_s16be mp4 48000
long mkv-u8.mkv pcm_u8 matroska 48000
long avi-u8.avi pcm_u8 avi 48000
long wav-u8.wav pcm_u8 wav 48000
long asf-u8.asf pcm_u8 asf 48000
long flv-u8.flv pcm_u8 flv 44100 -t 390
long m2ts-bluray.m2ts pcm_bluray mpegts 48000 -sample_fmt s16 -mpegts_m2ts_mode 1
long vob-dvd.vob pcm_dvd vob 48000 -sample_fmt s16
echo "generated $(ls | grep -vc refused.txt) files in $out; refused: $(wc -l <refused.txt)"
