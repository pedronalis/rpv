#!/usr/bin/env bash
# Downloads the public MS-MPEG-4 samples the opt-in rpv-mpeg4v test compares
# against FFmpeg into target/fate/msmpeg4 and verifies them against the pinned
# crates/rpv-mpeg4v/tests/data/msmpeg4-samples.sha256.
# Usage: scripts/fetch-msmpeg4-samples.sh [--pin]   (--pin rewrites the manifest)
set -euo pipefail
root=$(cd "$(dirname "$0")/.." && pwd)
dest=$root/target/fate/msmpeg4
manifest=$root/crates/rpv-mpeg4v/tests/data/msmpeg4-samples.sha256
mkdir -p "$dest"
# local-name  url. The archive's DIV3 "Goofy" cut is left out: FFmpeg reads a
# single video packet from it, so it compares nothing.
samples=(
    "fate-mpg4.avi https://fate-suite.ffmpeg.org/msmpeg4v1/mpg4.avi"
    "MPG3-mpg3.avi https://samples.ffmpeg.org/V-codecs/MPG3/mpg3.avi"
    "AP41-AP2_teaser.avi https://samples.ffmpeg.org/V-codecs/AP41/AP2_teaser.avi"
    "COL1-sample.avi https://samples.ffmpeg.org/V-codecs/COL1/sample.avi"
    "DIV5-ayaneshk-test.avi https://samples.ffmpeg.org/V-codecs/DIV5/ayaneshk-test.avi"
    "MP43-Park_auto_no_driver.wmv https://samples.ffmpeg.org/V-codecs/MP43/Park_auto_no_driver.wmv"
    "msmpeg4v2-DA_11758d18afe.avi https://samples.ffmpeg.org/archive/video/msmpeg4v2/avi+msmpeg4v2+mp3++DA_11758d18afe.avi"
)
for entry in "${samples[@]}"; do
    name=${entry%% *} url=${entry#* }
    [[ -s $dest/$name ]] || nice -n 10 curl -sSfL --retry 3 -o "$dest/$name.part" "$url"
    [[ -f $dest/$name.part ]] && mv "$dest/$name.part" "$dest/$name"
done
if [[ ${1:-} == --pin ]]; then
    (cd "$dest" && sha256sum -- $(for e in "${samples[@]}"; do echo "${e%% *}"; done)) > "$manifest"
fi
(cd "$dest" && sha256sum -c --quiet "$manifest")
echo "msmpeg4 samples verified in $dest"
