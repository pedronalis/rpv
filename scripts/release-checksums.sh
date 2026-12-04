#!/bin/bash
# Writes SHA256SUMS.txt using basenames for release artifacts.
# Usage: scripts/release-checksums.sh <out-file> <artifact>...
set -euo pipefail

out=${1:?output SHA256SUMS.txt path}
shift
if [ "$#" -lt 1 ]; then
    echo "usage: $0 <out-file> <artifact>..." >&2
    exit 2
fi

mkdir -p "$(dirname "$out")"
tmp=$(mktemp "$out.tmp.XXXXXX")
trap 'rm -f "$tmp"' EXIT

for file in "$@"; do
    test -f "$file"
    sum=$(sha256sum "$file" | awk '{print $1}')
    base=$(basename "$file")
    printf '%s  %s\n' "$sum" "$base" >> "$tmp"
done

mv "$tmp" "$out"
cat "$out"
