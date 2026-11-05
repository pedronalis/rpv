#!/usr/bin/env bash
# Run only with Pedro present: this opens the real monitor and plays audible media.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
[[ $# == 3 ]] || { echo 'Usage: verify-monitor.sh <output-substring> <expected-Hz> <episode>' >&2; exit 2; }
monitor=$1
expected_hz=$2
episode=$3
[[ -f $episode ]] || { echo 'Episode not found' >&2; exit 2; }
mkdir -p target
safe_monitor=${monitor//[^a-zA-Z0-9_-]/_}
run_dir=$(mktemp -d "$PWD/target/monitor-${safe_monitor}.XXXXXX")
printf 'Full episode with real audio on %s; logs: %s\n' "$monitor" "$run_dir"
env -u RPV_TEST_AUDIO_CLOCK XDG_STATE_HOME="$run_dir/state" nice -n 10 \
    target/release/rpv "$episode" --monitor "$monitor" --log-timing "$run_dir/timing.csv" \
    2> >(tee "$run_dir/player.log" >&2)
if rg -q 'saída de áudio indisponível|erro de áudio' "$run_dir/player.log"; then
    echo 'Real audio failed; this run cannot pass acceptance' >&2
    exit 1
fi
target/release/rpv-timing-check "$run_dir/timing.csv" --fps 23.976
nice -n 10 python3 - "$run_dir/timing.csv" "$expected_hz" <<'PY'
import csv, statistics, sys
with open(sys.argv[1]) as stream:
    periods=[int(r['refresh_ns']) for r in csv.DictReader(stream) if 0<int(r['refresh_ns'])<2**64-1]
if not periods:
    raise SystemExit('Missing measured refresh period')
hz=1e9/statistics.median(periods)
expected=float(sys.argv[2])
print(f'Measured refresh: {hz:.3f} Hz; expected: {expected:g} Hz')
if abs(hz-expected)>expected*0.01:
    raise SystemExit('Monitor refresh differs by more than 1%')
PY
printf 'Passed; preserve %s for the plan\n' "$run_dir"
