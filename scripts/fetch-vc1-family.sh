#!/usr/bin/env bash
# Downloads the public VC-1 samples the rpv-vc1 streaming decoder is compared with FFmpeg on
# into test-data/vc1-family (ignored) and checks them against the pinned
# scripts/vc1-family.sha256: Advanced-profile progressive (I/P/B), frame-interlaced and
# field-interlaced streams in m2ts, mkv, wmv, avi, evo and elementary .vc1 from
# samples.ffmpeg.org. The 76 MB FlightSimX file is cut to its first 16 MiB.
# Compare one file: RPV_VC1_FILE=<file> cargo test --release -p rpv-vc1 --test external \
#   -- --ignored --nocapture
set -euo pipefail
root=$(cd "$(dirname "$0")/.." && pwd)
dest=$root/test-data/vc1-family
low='nice -n 10 ionice -c 3'
mkdir -p "$dest"
cd "$dest"

samples=(wvc1-interlaced-bframes.m2ts=V-codecs/WVC1/vc1-interlaced-bframes.m2ts
         wvc1-interlaced-1080i60-artifacts.mkv=V-codecs/WVC1/VC1_interlaced_1080i60_with_artifacts_crashes.mkv
         wvc1-1440x576.wmv=V-codecs/WVC1/Test_1440x576_WVC1_6Mbps.wmv
         wvc1-glitch.avi=V-codecs/WVC1/glitch-ffvc1.avi
         wmv9-480i30-wvc1.wmv=V-codecs/WMV9/interlaced/480i30__codec_WVC1__mode_2__framerate_29.970__type_2__preproc_17.wmv
         issue948-planet-bframe.mkv=ffmpeg-bugs/roundup/issue948/planet-vc1-bframe-bitexact.mkv
         issue948-saylent.mkv=ffmpeg-bugs/roundup/issue948/saylent-vc1-bitexact.mkv
         ticket5274-advanced.vc1=ffmpeg-bugs/trac/ticket5274/advanced_profile.vc1
         ticket5274-advanced-2.vc1=ffmpeg-bugs/trac/ticket5274/advanced_profile_2.vc1
         truehd-vc1.m2ts=A-codecs/TrueHD/vc1-with-truehd.m2ts
         bluray-wrong-size.m2ts=bluray/wrong-size-vc1.m2ts
         ticket2993.wmv=ffmpeg-bugs/trac/ticket2993/vc1.wmv
         ticket1827-cut.m2ts=ffmpeg-bugs/trac/ticket1827/vc1_dts_mplayerAudioProblem_sb41_cut.m2ts
         ticket259-pulldown.evo=ffmpeg-bugs/trac/ticket259/JerkyVC1Pulldown.EVO
         artifacts1.vc1=archive/all/vc1%2Bvc1%2B%2B%2Bartifacts1.vc1
         artifacts5.vc1=archive/all/vc1%2Bvc1%2B%2B%2Bartifacts5.vc1
         black-screen.mkv=archive/all/matroska%2Bvc1%2B%2B%2Bblack_screen-001.mkv
         salxxos.evo=archive/all/mpeg%2Bvc1%2B%2B%2Bsalxxos.evo)

for entry in "${samples[@]}"; do
    out=${entry%%=*}
    [[ -f $out ]] || $low curl -sSfo "$out" "https://samples.ffmpeg.org/${entry#*=}"
done
[[ -f wvc1-flightsimx-head16m.wmv ]] || $low curl -sSf -r 0-16777215 -o wvc1-flightsimx-head16m.wmv \
    "https://samples.ffmpeg.org/V-codecs/WVC1/FlightSimX_720p60_51_15Mbps.wmv"
sha256sum --quiet --check "$root/scripts/vc1-family.sha256"
echo "vc1-family: $(wc -l < "$root/scripts/vc1-family.sha256") files verified in $dest"
