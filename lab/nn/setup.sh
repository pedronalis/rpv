#!/usr/bin/env bash
# Clone the trainer at the pinned commit and sync the Python environment.
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
sha=686293190aca3e432a42b6155dbc94ea51c4bf9f
if [ ! -d "$here/trainer/.git" ]; then
  git clone -q https://github.com/the-database/traiNNer-redux "$here/trainer"
fi
git -C "$here/trainer" checkout -q "$sha"
test "$(git -C "$here/trainer" rev-parse HEAD)" = "$sha"
uv sync --project "$here"
