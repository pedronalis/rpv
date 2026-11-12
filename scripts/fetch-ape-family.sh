#!/usr/bin/env bash
# Downloads the public Monkey's Audio samples the rpv-ape oracles compare with FFmpeg into
# test-data/ape-family (ignored) and checks them against the pinned scripts/ape-family.sha256:
# FFmpeg's FATE luckynight files from Monkey's Audio 3.80 to 3.94 (normal and extra high),
# two 3.97 files and the 3.99 samples of samples.ffmpeg.org. FATE files keep a "fate-"
# prefix. The 3.97 "Sandra" file is 244 MB; only its first 4 MiB are fetched.
# Usage: scripts/fetch-ape-family.sh [--fixtures]
#   --fixtures also rewrites the committed cuts in crates/rpv-ape/tests/data/old and the
#   SHA-256 of FFmpeg's decode of each one in its expected.sha256. Cuts before version 3.93
#   end on the last word of a frame (those versions decode a frame in one step), which may
#   leave the start of the next one, as FFmpeg decodes it too; the others end inside their
#   first frame, whose completed 4608 block steps FFmpeg still outputs.
set -euo pipefail
root=$(cd "$(dirname "$0")/.." && pwd)
dest=$root/test-data/ape-family
low='nice -n 10 ionice -c 3'
mkdir -p "$dest"
cd "$dest"

fate=(NoLegacy-cut luckynight-partial
      luckynight-mac380-c2000 luckynight-mac380-c4000 luckynight-mac388-c2000
      luckynight-mac388-c4000 luckynight-mac389b1-c2000 luckynight-mac389b1-c4000
      luckynight-mac391b1-c2000 luckynight-mac391b1-c4000 luckynight-mac392b2-c2000
      luckynight-mac392b2-c4000 luckynight-mac394b1-c2000 luckynight-mac394b1-c4000)
samples=(luckynight.ape=A-codecs/lossless/luckynight.ape
         monkeyaudio-sh3.ape=monkeyaudio/sh3.ape
         issue1555-crash.ape=ffmpeg-bugs/roundup/issue1555/crash.ape
         issue2480-ape_crash_invalid_malloc.ape=ffmpeg-bugs/roundup/issue2480/ape_crash_invalid_malloc.ape
         ticket1662-test.ape=ffmpeg-bugs/trac/ticket1662/test.ape
         ticket1675-test_2.ape=ffmpeg-bugs/trac/ticket1675/test_2.ape)

for name in "${fate[@]}"; do
    out=fate-$name.ape
    [[ -f $out ]] || $low rsync -t "rsync://fate-suite.ffmpeg.org/fate-suite/lossless-audio/$name.ape" "$out"
done
for entry in "${samples[@]}"; do
    out=${entry%%=*}
    [[ -f $out ]] || $low curl -sSfo "$out" "https://samples.ffmpeg.org/${entry#*=}"
done
[[ -f sandra-head4m.ape ]] || $low curl -sSf -r 0-4194303 -o sandra-head4m.ape \
    "https://samples.ffmpeg.org/archive/all/ape++ape++Sandra-1999-My%20Favourites%20(CD1)%20%5BRemixes%5D.ape"
sha256sum --quiet --check "$root/scripts/ape-family.sha256"
echo "ape-family: $(wc -l < "$root/scripts/ape-family.sha256") files verified in $dest"

if [[ ${1:-} == --fixtures ]]; then
    data=$root/crates/rpv-ape/tests/data/old
    mkdir -p "$data"
    trim() { head -c "$2" "$1" > "$data/$3.ape"; }
    trim fate-luckynight-mac380-c2000.ape 34150 v3800-c2000   # two frames
    trim fate-luckynight-mac380-c4000.ape 138245 v3800-c4000  # one frame
    trim fate-luckynight-mac388-c4000.ape 137228 v3880-c4000  # one frame, rounded to its last word
    trim fate-luckynight-mac389b1-c2000.ape 33880 v3890-c2000  # two frames, rounded to the last word
    trim fate-luckynight-mac391b1-c2000.ape 140300 v3910-c2000 # one frame, rounded to its last word
    trim fate-luckynight-mac394b1-c4000.ape 40000 v3940-c4000
    trim monkeyaudio-sh3.ape 40000 v3970-c2000
    trim sandra-head4m.ape 40000 v3970-c3000
    f() { $low /usr/bin/ffmpeg -v error -nostdin -threads 1 "$@"; }
    : > "$data/expected.sha256"
    for file in "$data"/*.ape; do
        echo "$(basename "${file%.ape}") s16le $(f -i "$file" -f s16le - | sha256sum | cut -d' ' -f1)" \
            >> "$data/expected.sha256"
    done
fi
