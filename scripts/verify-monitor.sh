#!/usr/bin/env bash
# Run only with Pedro present: this opens the real monitor and plays audible media.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
usage='Usage: verify-monitor.sh <output-substring> <expected-Hz> <episode> [--seconds N] [--exact]'
positional=()
duration=()
exact=()
while (($#)); do
    case $1 in
        --seconds) [[ ${2:-} =~ ^[0-9]+$ ]] || { echo "$usage" >&2; exit 2; }; duration=(--duration "$2"); shift 2 ;;
        --exact) exact=(--exact); shift ;;
        *) positional+=("$1"); shift ;;
    esac
done
[[ ${#positional[@]} == 3 ]] || { echo "$usage" >&2; exit 2; }
monitor=${positional[0]}
expected_hz=${positional[1]}
episode=${positional[2]}
[[ -f $episode ]] || { echo 'Episode not found' >&2; exit 2; }
mkdir -p target
safe_monitor=${monitor//[^a-zA-Z0-9_-]/_}
run_dir=$(mktemp -d "$PWD/target/monitor-${safe_monitor}.XXXXXX")
printf 'Real audio on %s (%s); logs: %s\n' "$monitor" "${duration[1]:-full episode} s" "$run_dir"
env -u RPV_TEST_AUDIO_CLOCK XDG_STATE_HOME="$run_dir/state" nice -n 10 \
    target/release/rpv "$episode" --monitor "$monitor" --log-timing "$run_dir/timing.csv" "${duration[@]}" \
    2> >(tee "$run_dir/player.log" >&2)
if rg -q 'saída de áudio indisponível|erro de áudio' "$run_dir/player.log"; then
    echo 'Real audio failed; this run cannot pass acceptance' >&2
    exit 1
fi
if ((${#exact[@]})) && ! rg -q 'pacing exact=true' "$run_dir/player.log"; then
    echo 'Exact pacing never turned on (no VRR, absolute or monotonic time)' >&2
    exit 1
fi
target/release/rpv-timing-check "$run_dir/timing.csv" --fps 23.976 "${exact[@]}"
nice -n 10 python3 - "$run_dir/timing.csv" "$expected_hz" <<'PY'
import csv, statistics, sys
with open(sys.argv[1]) as stream:
    rows=list(csv.DictReader(stream))
periods=[int(r['refresh_ns']) for r in rows if 0<int(r['refresh_ns'])<2**64-1]
if not periods:
    # The driver did not tell (VRR or unknown): the median interval between presents.
    shown=sorted((int(r['seq']),int(r['actual_ns'])) for r in rows if int(r['actual_ns'])>0)
    periods=[b[1]-a[1] for a,b in zip(shown,shown[1:]) if b[0]==a[0]+1 and b[1]>a[1]]
if not periods:
    raise SystemExit('Missing measured refresh period')
hz=1e9/statistics.median(periods)
expected=float(sys.argv[2])
print(f'Measured refresh: {hz:.3f} Hz; expected: {expected:g} Hz')
if abs(hz-expected)>expected*0.01:
    raise SystemExit('Monitor refresh differs by more than 1%')
PY
printf 'Passed; preserve %s for the plan\n' "$run_dir"
