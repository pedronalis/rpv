#!/usr/bin/env python3
"""Sixty seconds of Bokurano 18 with the interface showing and the mouse moving, timed.

Runs under the screen guard of the main checkout, which owns the phase-3 availability rules:

    python3 /home/pedro/dev/active/rpv/scripts/phase3-screen-guard.py -- \
        python3 scripts/ui-timing.py --binary <rpv>

The isolated Hyprland, its 165 Hz mode and the compositor priorities come from the phase-3
episode proof; the gate is its reference checker (no missed refresh, no wrong cadence, no
missing report). Exit 75 means the display or the isolate was not free: nothing ran.
"""
import argparse
import csv
import importlib.util
import json
import os
import subprocess
import sys
import threading
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
SIZE = '2560x1440'
MAIN = Path(os.environ.get('RPV_MAIN_CHECKOUT', '/home/pedro/dev/active/rpv'))


def load(name, path):
    spec = importlib.util.spec_from_file_location(name, path)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


episode = load('ui_timing_episode', MAIN / 'scripts/check-phase3-episode.py')
CHECKER = MAIN / 'target/phase3-8/startup-final-candidate/reference-checker.py'

START_ISOLATE = r'''source "$1" || exit
_hi_load 2>/dev/null && exit 75
trap '[ -z "${HI:-}" ] || hi_down' EXIT
trap 'exit 130' INT
trap 'exit 143' TERM
export HI_OUT_DIR="$2/shots" HI_BIND="$3" HI_TTL=1800 HI_LOCK_WAIT=0
hi_up "$4" || exit
printf '%s' "$HI" > "$2/runtime.txt" || exit
trap - EXIT INT TERM
'''


def mouse_path(seconds):
    """Pointer moves for `seconds`: along the progress line (each column is a new picture),
    then across the picture (the interface only stays up), alternating every four seconds."""
    steps, x, forward = [], 300, True
    width, height = (int(v) for v in SIZE.split('x'))
    for i in range(int(seconds * 50)):
        if (i // 200) % 2 == 0:
            x += 12 if forward else -12
            if not 200 <= x <= width - 200:
                forward = not forward
            steps += ['move', str(x), str(height - 10)]
        else:
            steps += ['move', str(width // 6 + (i * 37) % (width * 2 // 3)),
                      str(height // 3 + (i * 23) % (height // 3))]
        steps += ['pause', '20']
    return steps


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument('--binary', type=Path, required=True)
    parser.add_argument('--seconds', type=float, default=60)
    parser.add_argument('--no-mouse', action='store_true')
    parser.add_argument('--out', type=Path, default=ROOT / 'target/ui/scale')
    parser.add_argument('--cost-only', action='store_true',
                        help='measure the overlay cost with the screens dark; not a timing proof')
    parser.add_argument('--size', default='2560x1440',
                        help='another size measures the cost only, at the isolate\'s own rate')
    parser.add_argument('--pacing', choices=['auto', 'nearest', 'exact'],
                        help='passed to the player; exact also runs the exact-pacing check')
    parser.add_argument('--file', type=Path, help='another media file instead of the episode')
    parser.add_argument('--interp', choices=['off', 'steady', 'camera', 'all'],
                        help='in-between pictures on; checks them instead of the source cadence '
                             '(steady builds none: the source cadence and no late pair)')
    parser.add_argument('--start', type=float, default=0.0,
                        help='media seconds to start from (1200 is the 20:00 pan)')
    parser.add_argument('--test-pattern', action='store_true',
                        help='the test pattern instead of the episode (with --pacing exact: '
                             'are the driver\'s target times kept?)')
    args = parser.parse_args()
    global SIZE
    SIZE = args.size
    native = args.size == '2560x1440'
    args.cost_only = args.cost_only or not native
    cpu = load('ui_timing_cpu', MAIN / 'scripts/cpu-proof-guard.py')

    def available(**kwargs):
        if not args.cost_only:
            episode.require_gpu_available(**kwargs)
        elif (cpu.desktop_player_active()
              or (Path.home() / '.local/share/hypr-isolado/run/XID-ALERT').exists()):
            raise episode.GpuUnavailable('player open or Xid')
    try:
        available()
    except episode.GpuUnavailable:
        return 75
    media = next(m for m in json.loads((MAIN / 'target/phase3-8/media.json').read_text())
                 if m['name'] == 'bokurano18')
    binary = args.binary.resolve()
    # The reference checker binds the CSV to the source oracle by its folder's first word.
    folder = args.out.resolve() / ('bokurano18-ui-' + time.strftime('%Y%m%d-%H%M%S'))
    folder.mkdir(parents=True)
    result = dict(state='STARTING', binary=str(binary), seconds=args.seconds,
                  mouse=not args.no_mouse, pacing=args.pacing, test_pattern=args.test_pattern,
                  started=time.strftime('%Y-%m-%dT%H:%M:%S%z'))
    source = (['--test-pattern'] if args.test_pattern
              else [str(args.file)] if args.file else [media['path']])
    pacing = ['--pacing', args.pacing] if args.pacing else []
    # In-between pictures are built for the image graph; deband as in Pedro's rpv.conf.
    pacing += ['--interp', args.interp, '--image-deband'] if args.interp else []
    profile = [f'RPV_INTERP_PROFILE={folder / "interp.csv"}'] if args.interp else []
    save = lambda: (folder / 'result.json').write_text(json.dumps(result, indent=2))
    save()
    owned, runtime, stop = False, None, threading.Event()
    try:
        command = ['env', f'LD_PRELOAD={MAIN}/target/libphase2-compositor-pin.so', 'bash', '-c',
                   START_ISOLATE, 'ui-isolate', str(episode.ISOLATE_LIBRARY), str(folder),
                   str(args.out.resolve()), args.size]
        started = subprocess.run(command, capture_output=True, text=True)
        if started.returncode == 75:
            result.update(state='INTERRUPTED', error='isolate busy')
            return 75
        started.check_returncode()
        owned = True
        runtime = Path((folder / 'runtime.txt').read_text())
        sid = (runtime / 'host.pid').read_text().strip()
        episode.configure_compositors(sid, folder)
        if native:
            episode.highrate_mode(folder)
        available(owns_isolate=True)
        state = folder / 'state'
        (state / 'rpv').mkdir(parents=True)
        (state / 'rpv/posicoes.tsv').write_text(
            f"{media['path']}\t{args.start:.6f}\t{media['audio']}\t{media['subtitle']}\n")
        exit_file = folder / 'player-exit.txt'
        wrapper = ('import subprocess,sys,pathlib; r=subprocess.run(sys.argv[2:]); '
                   'p=pathlib.Path(sys.argv[1]); t=p.with_suffix(".tmp"); '
                   't.write_text(str(r.returncode)); t.replace(p); sys.exit(r.returncode)')
        episode.run('hypr-isolado', 'run', 'phase3', '--', 'sh', '-c',
                    'sleep 1; renice -n 0 -p $$ >/dev/null || exit; exec "$@"', 'rpv-proof',
                    'env', 'RPV_TEST_AUDIO_CLOCK=1', f'XDG_STATE_HOME={state}', *profile,
                    'python3', '-c', wrapper, exit_file, binary, *source, *pacing,
                    '--log-timing', folder / 'timing.csv', '--duration', str(args.seconds))
        episode.run('hypr-isolado', 'wait', 'rpv', '25')
        result.update(state='RUNNING')
        save()

        def wiggle():
            while not stop.is_set() and not exit_file.exists():
                subprocess.run(['hypr-isolado', 'ptr', *mouse_path(8)], capture_output=True)
        mover = None if args.no_mouse else threading.Thread(target=wiggle, daemon=True)
        if mover:
            mover.start()
        deadline = time.monotonic() + args.seconds + 60
        while not exit_file.exists():
            available(owns_isolate=True)
            if time.monotonic() > deadline:
                raise RuntimeError('player did not stop in time')
            time.sleep(1)
        stop.set()
        if mover:
            mover.join(timeout=15)
        log = episode.run('hypr-isolado', 'logs', 'phase3').stdout
        (folder / 'player.log').write_text(log)
        assert exit_file.read_text() == '0', exit_file.read_text()
        with (folder / 'timing.csv').open() as stream:
            rows = list(csv.DictReader(stream))
        actual = [int(row['actual_ns']) for row in rows]
        if native and args.pacing == 'exact':
            # Paced presents run at the source's own rate, not the screen's.
            shown = [b - a for a, b in zip(actual, actual[1:]) if b > a > 0]
            result['measured_hz'] = 1e9 / sorted(shown)[len(shown) // 2]
        elif native:
            result['measured_hz'] = episode.validate_refresh(actual)
        if args.pacing == 'exact':
            exact = subprocess.run([str(binary.parent / 'rpv-timing-check'), str(folder / 'timing.csv'),
                                    '--fps', str(24000 / 1001), '--exact'],
                                   capture_output=True, text=True)
            (folder / 'exact-check.log').write_text(exact.stdout + exact.stderr)
            result['exact_checker'] = exact.stdout.strip()
            refresh = 1e9 / result.get('measured_hz', 165)
            errors = [int(r['actual_ns']) - int(r['target_ns']) for r in rows
                      if int(r['actual_ns']) > 0 and int(r['target_ns']) > 0]
            # On a fixed refresh the driver can only round up to the next refresh.
            result['targets'] = dict(
                presents=len(errors), early=sum(e < 0 for e in errors),
                over_one_refresh=sum(e > refresh for e in errors),
                min_ms=min(errors) / 1e6 if errors else None,
                max_ms=max(errors) / 1e6 if errors else None)
        if args.test_pattern:
            t = result.get('targets', {})
            ok = bool(t.get('presents')) and t['early'] == 0 and t['over_one_refresh'] == 0
            result.update(state='PASSED' if ok else 'FAILED')
            print(json.dumps(t), flush=True)
            return 0 if ok else 1
        # In-between pictures change the shown instant at every refresh: no source cadence.
        builds = args.interp in ('camera', 'all')
        command = ([str(binary.parent / 'rpv-timing-check'), str(folder / 'timing.csv'),
                    '--interp', str(folder / 'interp.csv')] if builds
                   else [str(CHECKER), str(folder / 'timing.csv'), '--fps', str(24000 / 1001)])
        check = subprocess.run(command, capture_output=True, text=True)
        if args.interp == 'steady':
            kinds = [line.split(',')[1] for line in (folder / 'interp.csv').read_text().splitlines()[1:]]
            result['interp_kinds'] = {k: kinds.count(k) for k in sorted(set(kinds))}
            # As the interpolation checker: a pair counts late once one was in use.
            started = next((i for i, k in enumerate(kinds)
                            if k in ('interp', 'source', 'hold_cut', 'hold_gap')), len(kinds))
            kinds = kinds[started:]
            if kinds.count('late_pair'):
                check = subprocess.CompletedProcess(check.args, 1, check.stdout +
                                                    f"\npares atrasados: {kinds.count('late_pair')}\n",
                                                    check.stderr)
        (folder / 'timing-check.log').write_text(check.stdout + check.stderr)
        verdict = 'PASSED' if check.returncode == 0 else 'FAILED'
        result.update(state=('COST_ONLY_' + verdict) if args.cost_only else verdict,
                      checker_exit=check.returncode, checker=check.stdout.strip(),
                      overlay=[line for line in log.splitlines() if 'overlay packs=' in line])
        print(check.stdout, flush=True)
        return check.returncode
    except episode.GpuUnavailable as error:
        result.update(state='INTERRUPTED', error=repr(error))
        return 75
    except BaseException as error:
        result.update(state='ERROR', error=repr(error))
        raise
    finally:
        stop.set()
        save()
        if owned:
            try:
                for path in (runtime / 'logs').glob('*.log'):
                    (folder / ('raw-' + path.name)).write_bytes(path.read_bytes())
            finally:
                episode.run('bash', '-c', 'source "$1" || exit; [ -f "$2/state.env" ] || exit 0; '
                            'source "$2/state.env" || exit; [ "$HI" = "$2" ] || exit 1; hi_down',
                            'ui-cleanup', episode.ISOLATE_LIBRARY, runtime)


if __name__ == '__main__':
    sys.exit(main())
