#!/usr/bin/env bash
# Downloads the public decoder conformance vectors into test-data/conformance/<codec>/<source>
# and verifies them: FATE by an rsync checksum pass against the server, GCS buckets by the
# server md5, and everything against the pinned scripts/conformance.sha256 once it exists.
# Selected FATE samples outside the conformance sets go to test-data/fate-samples/<codec>.
# Usage: scripts/fetch-conformance.sh [--pin]   (--pin rewrites the sha256 manifest)
set -euo pipefail
root=$(cd "$(dirname "$0")/.." && pwd)
dest=$root/test-data/conformance
manifest=$root/scripts/conformance.sha256
pin=${1:-}
low='nice -n 10 ionice -c 3'

fate=(h264:h264-conformance hevc:hevc-conformance vp9:vp9-test-vectors av1:av1-test-vectors)
# 4:2:2/4:4:4, lossless and format-change samples of FATE's h264 directory (task 4.H4).
samples=(h264:h264/lossless.h264 h264:h264/reinit-small_420_8-to-large_444_10.h264
         h264:h264/reinit-small_422_9-to-small_420_9.h264
         h264:h264/SonyXAVC_LongGOP_green_pixelation_early_Frames.MXF)
gcs=(av1:aom-test-data:av1-1-b8- av1:aom-test-data:av1-1-b10-
     vp9:downloads.webmproject.org:test_data/libvpx/vp90-2-
     vp9:downloads.webmproject.org:test_data/libvpx/vp91-2-
     vp9:downloads.webmproject.org:test_data/libvpx/vp92-2-)

expected=0
for entry in "${fate[@]}"; do
    codec=${entry%%:*} src=${entry#*:}
    out=$dest/$codec/fate
    mkdir -p "$out"
    url=rsync://fate-suite.ffmpeg.org/fate-suite/$src/
    listed=$(rsync -r --list-only "$url" | grep -c '^-')
    $low rsync -rt --delete "$url" "$out/"
    # second pass with checksums: any itemized line means a local file differs from the server
    differ=$(rsync -rcn --itemize-changes "$url" "$out/" | grep -c . || true)
    got=$(find "$out" -type f | wc -l)
    echo "fate $src: listed $listed, local $got, differ $differ"
    [[ $listed == "$got" && $differ == 0 ]] || { echo "FALHA: $src" >&2; exit 1; }
    expected=$((expected + listed))
done

for entry in "${gcs[@]}"; do
    IFS=: read -r codec bucket prefix <<<"$entry"
    source=$([[ $bucket == aom-test-data ]] && echo libaom || echo libvpx)
    out=$dest/$codec/$source
    mkdir -p "$out"
    n=$($low python3 -I - "$bucket" "$prefix" "$out" <<'PY'
import base64, hashlib, json, os, sys, urllib.parse, urllib.request
from concurrent.futures import ThreadPoolExecutor
bucket, prefix, out = sys.argv[1:]
api = f"https://storage.googleapis.com/storage/v1/b/{bucket}/o"
items, token = [], None
while True:
    q = {"prefix": prefix, "fields": "items(name,size,md5Hash),nextPageToken", "maxResults": "1000"}
    if token:
        q["pageToken"] = token
    d = json.load(urllib.request.urlopen(f"{api}?{urllib.parse.urlencode(q)}", timeout=60))
    items += [i for i in d.get("items", []) if i["name"].endswith((".ivf", ".webm", ".mkv", ".obu"))]
    token = d.get("nextPageToken")
    if not token:
        break

def md5(path):
    h = hashlib.md5()
    with open(path, "rb") as f:
        for block in iter(lambda: f.read(1 << 20), b""):
            h.update(block)
    return base64.b64encode(h.digest()).decode()

def fetch(item):
    path = os.path.join(out, os.path.basename(item["name"]))
    if os.path.exists(path) and md5(path) == item["md5Hash"]:
        return
    url = f"https://storage.googleapis.com/{bucket}/{urllib.parse.quote(item['name'])}"
    with urllib.request.urlopen(url, timeout=120) as r, open(path + ".part", "wb") as f:
        while block := r.read(1 << 20):
            f.write(block)
    if md5(path + ".part") != item["md5Hash"]:
        raise SystemExit(f"md5 diferente do servidor: {item['name']}")
    os.replace(path + ".part", path)

with ThreadPoolExecutor(6) as pool:
    list(pool.map(fetch, items))
print(len(items))
PY
)
    got=$(find "$out" -type f -name "${prefix##*/}*" ! -name '*.part' | wc -l)
    echo "$bucket $prefix: listed $n, local $got, md5 ok"
    [[ $n == "$got" ]] || { echo "FALHA: $prefix" >&2; exit 1; }
    expected=$((expected + n))
done

for entry in "${samples[@]}"; do
    codec=${entry%%:*} src=${entry#*:}
    out=$root/test-data/fate-samples/$codec
    mkdir -p "$out"
    url=rsync://fate-suite.ffmpeg.org/fate-suite/$src
    $low rsync -t "$url" "$out/"
    differ=$(rsync -cn --itemize-changes "$url" "$out/" | grep -c . || true)
    echo "fate sample $src: differ $differ"
    [[ $differ == 0 ]] || { echo "FALHA: $src" >&2; exit 1; }
done

total=$(find "$dest" -type f | wc -l)
echo "total: listed $expected, local $total"
[[ $expected == "$total" ]] || { echo "FALHA: arquivos sobrando ou faltando" >&2; exit 1; }

cd "$root"
if [[ $pin == --pin || ! -f $manifest ]]; then
    find test-data/conformance test-data/fate-samples -type f -print0 | sort -z |
        xargs -0 $low sha256sum >"$manifest"
    echo "manifesto gravado: $(wc -l <"$manifest") arquivos"
fi
$low sha256sum --quiet -c "$manifest"
echo "sha256 ok: $(wc -l <"$manifest") arquivos"
