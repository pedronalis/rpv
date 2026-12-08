#!/bin/bash
# Writes SHA256SUMS.txt using basenames for release artifacts, and optionally signs it with
# Ed25519 (raw 64-byte RFC 8032 signature -> <out-file>.sig) using OpenSSL pkeyutl.
#
# Usage:
#   scripts/release-checksums.sh [--sign] [--key <signing.pem>] <out-file> <artifact>...
set -euo pipefail

sign=0
version_tag=""
key=${RPV_SIGNING_KEY:-$HOME/.config/rpv-release/signing.pem}

while [ "$#" -gt 0 ]; do
    case "$1" in
        --sign)
            sign=1
            shift
            ;;
        --key)
            key=${2:?--key requires a path}
            shift 2
            ;;
        --version)
            version_tag=${2:?--version requires a value}
            version_tag=${version_tag#v}
            version_tag=${version_tag#V}
            if ! printf '%s' "$version_tag" | grep -qE '^[0-9]+(\.[0-9]+){1,3}$'; then
                echo "error: invalid --version '$version_tag'" >&2
                exit 2
            fi
            shift 2
            ;;
        --)
            shift
            break
            ;;
        -*)
            echo "error: unknown option '$1'" >&2
            echo "usage: $0 [--sign] [--key <signing.pem>] <out-file> <artifact>..." >&2
            exit 2
            ;;
        *)
            break
            ;;
    esac
done

out=${1:?output SHA256SUMS.txt path}
shift
if [ "$#" -lt 1 ]; then
    echo "usage: $0 [--sign] [--key <signing.pem>] <out-file> <artifact>..." >&2
    exit 2
fi

here=$(cd "$(dirname "$0")" && pwd)
root=$(git -C "$here" rev-parse --show-toplevel)

mkdir -p -- "$(dirname -- "$out")"
tmp=$(mktemp -- "$out.tmp.XXXXXX")
sig_tmp=""
pub_tmp=""
cleanup() {
    rm -f -- "$tmp" "$sig_tmp" "$pub_tmp"
}
trap cleanup EXIT

if [ -n "$version_tag" ]; then
    printf '# rpv-version: %s\n' "$version_tag" >> "$tmp"
fi

declare -A seen_bases=()
for file in "$@"; do
    test -f "$file"
    base=$(basename -- "$file")
    if [ -n "${seen_bases[$base]+x}" ]; then
        echo "error: duplicate artifact basename '$base'" >&2
        exit 2
    fi
    seen_bases[$base]=1
    sum=$(sha256sum -- "$file" | awk '{print $1}')
    printf '%s  %s\n' "$sum" "$base" >> "$tmp"
done

if [ "$sign" -eq 1 ]; then
    if [ ! -f "$key" ]; then
        echo "error: Ed25519 signing key not found: $key" >&2
        exit 1
    fi
    mode=$(stat -c '%a' -- "$key")
    if [ "$mode" != "600" ] && [ "$mode" != "400" ]; then
        echo "error: signing key $key must have mode 600 or 400 (got $mode)" >&2
        exit 1
    fi

    pub_der_hex=$(openssl pkey -in "$key" -pubout -outform DER | od -An -tx1 | tr -d ' \n')
    if [ "${#pub_der_hex}" -ne 88 ] || [ "${pub_der_hex:0:24}" != "302a300506032b6570032100" ]; then
        echo "error: signing key $key is not an Ed25519 key (unexpected SPKI DER)" >&2
        exit 1
    fi
    pub_hex=${pub_der_hex:24:64}
    if [ "${RPV_SIGNING_ALLOW_UNPINNED:-0}" != "1" ]; then
        pinned_hex=$(python3 - "$root/crates/rpv/src/update.rs" <<'PY'
import re, sys
from pathlib import Path

src = Path(sys.argv[1]).read_text(encoding="utf-8")
m = re.search(r"pub const RELEASE_SIGNING_PUBKEY:\s*\[u8;\s*32\]\s*=\s*\[([^\]]+)\];", src, re.S)
if not m:
    raise SystemExit("RELEASE_SIGNING_PUBKEY not found in crates/rpv/src/update.rs")
vals = [int(tok, 16) for tok in re.findall(r"0x[0-9a-fA-F]{2}", m.group(1))]
if len(vals) != 32:
    raise SystemExit(f"expected 32 bytes in RELEASE_SIGNING_PUBKEY, got {len(vals)}")
print(bytes(vals).hex())
PY
)
        if [ "$pub_hex" != "$pinned_hex" ]; then
            echo "error: signing key pubkey ($pub_hex) does not match pinned RELEASE_SIGNING_PUBKEY ($pinned_hex)" >&2
            exit 1
        fi
    fi

    sig_out="${out}.sig"
    sig_tmp=$(mktemp -- "$sig_out.tmp.XXXXXX")
    pub_tmp=$(mktemp -- "$sig_out.pub.XXXXXX")
    openssl pkey -in "$key" -pubout -out "$pub_tmp" >/dev/null 2>&1
    openssl pkeyutl -sign -inkey "$key" -rawin -in "$tmp" -out "$sig_tmp"
    sig_size=$(wc -c < "$sig_tmp")
    if [ "$sig_size" -ne 64 ]; then
        echo "error: expected 64-byte Ed25519 signature, got $sig_size bytes" >&2
        exit 1
    fi
    openssl pkeyutl -verify -pubin -inkey "$pub_tmp" -rawin -in "$tmp" -sigfile "$sig_tmp" >/dev/null
    chmod 644 -- "$tmp" "$sig_tmp"
    mv -- "$tmp" "$out"
    tmp=""
    mv -- "$sig_tmp" "$sig_out"
    sig_tmp=""
    cat -- "$out"
    echo "signed: $sig_out (64 bytes, pubkey $pub_hex)" >&2
else
    chmod 644 -- "$tmp"
    mv -- "$tmp" "$out"
    tmp=""
    cat -- "$out"
fi
