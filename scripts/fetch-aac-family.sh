#!/usr/bin/env bash
# Downloads the public AAC Main, LTP and ER AAC LD samples the rpv-aac oracles compare
# with FFmpeg into test-data/aac-family (ignored) and checks them against the pinned
# scripts/aac-family.sha256: FFmpeg's FATE conformance vectors am00_88 (Main mono 88.2 kHz),
# am05_44 (Main 5.1), ap05_48 (LTP stereo) and er_ad6000np_44_ep0 (ER AAC LD 5.1), plus
# samples.ffmpeg.org's AAC Main FLV. FATE files keep a "fate-" prefix. (The SSR sample there
# carries an AAC-LC config; the SSR test relabels the committed LC ADTS fixture instead.)
# FFmpeg 8 no longer encodes Main or LTP, so the committed fixtures are stream-copied cuts.
# Usage: scripts/fetch-aac-family.sh [--fixtures]
#   --fixtures also rewrites the committed cuts in crates/rpv-aac/tests/data/family.
set -euo pipefail
root=$(cd "$(dirname "$0")/.." && pwd)
dest=$root/test-data/aac-family
low='nice -n 10 ionice -c 3'
mkdir -p "$dest"
cd "$dest"

for name in am00_88.mp4 am05_44.mp4 ap05_48.mp4 er_ad6000np_44_ep0.mp4; do
    out=fate-$name
    [[ -f $out ]] || $low rsync -t "rsync://fate-suite.ffmpeg.org/fate-suite/aac/$name" "$out"
done
[[ -f hulu-aac-main.flv ]] || $low curl -sSfo hulu-aac-main.flv \
    "https://samples.ffmpeg.org/A-codecs/AAC/hulu-aac-main.flv"
sha256sum --quiet --check "$root/scripts/aac-family.sha256"
echo "aac-family: $(wc -l < "$root/scripts/aac-family.sha256") files verified in $dest"

if [[ ${1:-} == --fixtures ]]; then
    data=$root/crates/rpv-aac/tests/data/family
    mkdir -p "$data"
    f() { $low /usr/bin/ffmpeg -v error -nostdin -y -threads 1 "$@"; }
    cut() { f -i "$1" -map 0:a:0 -c copy -t "$2" "${@:4}" "$data/$3"; }
    m4a=(-use_editlist 0)
    cut fate-am00_88.mp4 1.5 main-mono-88k.m4a "${m4a[@]}"        # Main, one SCE
    cut fate-am05_44.mp4 0.5 main-5.1.m4a "${m4a[@]}"             # Main, CPE and LFE
    cut fate-ap05_48.mp4 2 ltp-stereo.m4a "${m4a[@]}"             # LTP stereo
    cut fate-ap05_48.mp4 0.4 ltp-short.m4a "${m4a[@]}"            # LTP, player tests
    cut fate-er_ad6000np_44_ep0.mp4 0.5 er-ld-5.1.m4a "${m4a[@]}" # ER AAC LD 512, 5.1
    # Main through ADTS (profile 0), from its third second where the music starts.
    f -ss 3 -i hulu-aac-main.flv -map 0:a:0 -c copy -t 1 -f adts "$data/main-hulu.aac"
    # AAC-LC without TNS: the ER AAC LC test strips its element types into ER frames.
    f -f lavfi -i "aevalsrc=0.3*sin(2*PI*220*t)+0.2*sin(2*PI*1760*t)+0.05*random(0):s=44100:d=1" \
        -af atrim=end_sample=10240 -c:a aac -aac_tns 0 -b:a 64k -f adts "$data/lc-mono-notns.aac"
fi
