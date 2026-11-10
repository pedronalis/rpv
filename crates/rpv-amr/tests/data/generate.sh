#!/bin/sh
# Regenerates the AMR fixtures with the system's 3GPP reference encoders (libopencore-amrnb,
# libvo-amrwbenc) through ctypes; see generate.py. `sha256sum --check SHA256SUMS` pins the
# committed bytes.
#
# The NB comfort noise levels (nb-dtx.ref) need the opencore-amr 0.1.6 decoder built from
# source: set OPENCORE_SRC to the unpacked opencore-amr-0.1.6 tarball (sourceforge).
set -e
cd "$(dirname "$0")"
if [ -n "$OPENCORE_SRC" ]; then
    lib=$(mktemp -d)/libamrnb-ref.so
    (
        cd "$OPENCORE_SRC"
        n=opencore/codecs_v2/audio/gsm_amr/amr_nb
        # The decoder half of the library's own source list.
        sources=$(python3 -I -c '
import sys
text = open("amrnb/Makefile.am").read().replace("\\\n", " ")
names = [w for line in text.splitlines() if "libopencore_amrnb_la_SOURCES" in line
         for w in line.split("=", 1)[1].split() if w.endswith(".cpp") and "ENC_SRC" not in w]
dirs = {"$(DEC_SRC_DIR)": sys.argv[1] + "/dec/src", "$(COMMON_SRC_DIR)": sys.argv[1] + "/common/src"}
for k, v in dirs.items():
    names = [w.replace(k, v) for w in names]
print(" ".join(dict.fromkeys("amrnb/" + w if w == "wrapper.cpp" else w for w in names)))
' $n)
        nice -n 19 g++ -O2 -w -shared -fPIC -DDISABLE_AMRNB_ENCODER -I amrnb -I oscl \
            -I $n/common/include -I $n/dec/include -I $n/dec/src \
            -I opencore/codecs_v2/audio/gsm_amr/common/dec/include -I $n/enc/src \
            $sources -o "$lib"
    )
    export AMRNB_DECODER="$lib"
else
    echo "OPENCORE_SRC unset: nb-dtx.ref comes from the packaged libopencore-amrnb" >&2
fi
nice -n 19 python3 -I generate.py
