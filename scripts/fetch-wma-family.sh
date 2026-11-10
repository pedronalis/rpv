#!/usr/bin/env bash
# Downloads the public WMA Pro, Lossless and Voice samples the rpv-wma oracles compare with
# FFmpeg into test-data/wma-family (ignored) and checks them against the pinned
# scripts/wma-family.sha256. FATE files keep a "fate-" prefix; the others come from
# samples.ffmpeg.org/A-codecs/WMA9.
# Usage: scripts/fetch-wma-family.sh [--fixtures]
#   --fixtures also rewrites the committed stream-copied cuts in crates/rpv-wma/tests/data
#   (the FATE 5.1 file is committed whole).
set -euo pipefail
root=$(cd "$(dirname "$0")/.." && pwd)
dest=$root/test-data/wma-family
low='nice -n 10 ionice -c 3'
mkdir -p "$dest"
cd "$dest"

fate=(wmapro/Beethovens_9th-1_small.wma wmapro/latin_192_mulitchannel_cut.wma
      wmavoice/streaming_CBR-7K.wma wmavoice/streaming_CBR-11K.wma wmavoice/streaming_CBR-19K.wma
      lossless-audio/Mega_Weird_Audio_Test_24bit.wma lossless-audio/g2_24bit.wma
      lossless-audio/luckynight-partial.wma lossless-audio/master_audio_2.0_24bit.wma)
samples=(WMA9/8_Channel_ID.wma WMA9/wmapro/Classical_96_24_2_Q75_2_3.wma
         WMA9/wmapro/Classical_48_24_6_Q25_2_3.wma
         WMA9/wmapro/classical_16_16_1_8000_off_0_off_1_29.wma
         WMA9/wmapro/classical_22_16_1_14000_v3c_0_extend_0_29.wma
         WMA9/wmapro/classical_22_16_2_16000_v3c_0_exclusive_0_29.wma
         WMA9/WMAVoice/wmav_8.wma WMA9/WMAVoice/wmv3-wmaspeeech.wmv)

for file in "${fate[@]}"; do
    out=fate-$(basename "$file")
    [[ -f $out ]] || $low rsync -t "rsync://fate-suite.ffmpeg.org/fate-suite/$file" "$out"
done
for file in "${samples[@]}"; do
    out=$(basename "$file")
    [[ -f $out ]] || $low curl -sSfo "$out" "https://samples.ffmpeg.org/A-codecs/$file"
done
sha256sum --quiet --check "$root/scripts/wma-family.sha256"
echo "wma-family: $(wc -l < "$root/scripts/wma-family.sha256") files verified in $dest"

if [[ ${1:-} == --fixtures ]]; then
    data=$root/crates/rpv-wma/tests/data
    cut() { $low /usr/bin/ffmpeg -v error -nostdin -y -i "$1" -map 0:a -c copy -t "$2" -f asf "$data/$3"; }
    cut classical_16_16_1_8000_off_0_off_1_29.wma 4 pro-16k-mono.wma
    cut Classical_96_24_2_Q75_2_3.wma 2 pro-96k-24bit-stereo.wma
    cut 8_Channel_ID.wma 1 pro-48k-7.1.wma
    cut Classical_48_24_6_Q25_2_3.wma 1 pro-48k-5.1-24bit.wma
    cp fate-latin_192_mulitchannel_cut.wma "$data/pro-48k-5.1-latin.wma"
    cut fate-luckynight-partial.wma 0.4 lossless-44k-16bit.wma
    cp fate-Mega_Weird_Audio_Test_24bit.wma "$data/lossless-48k-24bit-mega-weird.wma"
    cut fate-streaming_CBR-7K.wma 4 voice-8k-cbr-7k.wma
fi
