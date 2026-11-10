#!/bin/sh
# Regenerates the AMR fixtures with the system's 3GPP reference encoders (libopencore-amrnb,
# libvo-amrwbenc) through ctypes; see generate.py. `sha256sum --check SHA256SUMS` pins the
# committed bytes.
set -e
cd "$(dirname "$0")"
nice -n 19 python3 -I generate.py
