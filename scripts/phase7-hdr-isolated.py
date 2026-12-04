#!/usr/bin/env python3
"""Short owned WSI/HDR smoke proof; yields to the protected timing/capture chain."""
import argparse
import csv
import importlib.util
import hashlib
import json
import os
import re
from pathlib import Path
import signal
import subprocess
import sys
import time

ROOT = Path(__file__).resolve().parents[1]


def load(name, filename):
    spec = importlib.util.spec_from_file_location(name, ROOT / 'scripts' / filename)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


guard = load('hdr_gpu_guard', 'phase7-offscreen-guard.py')
process = load('hdr_process_guard', 'phase3-screen-guard.py')
LIBRARY = Path.home() / '.local/share/hypr-isolado/hypr-isolado.sh'
CURRENT = LIBRARY.parent / 'run/current'


def owned_service_group(text):
    group = next((line.split(':', 2)[2] for line in text.splitlines() if line.startswith('0::')), None)
    if group is None or re.fullmatch(r'rpv-phase7-hdr-smoke-[0-9a-f]{32}\.service',group.rsplit('/',1)[-1]) is None:
        raise RuntimeError('HDR proof requires a private systemd .service with KillMode=control-group')
    return group


def same_group(text, expected):
    return any(line.startswith('0::') and (line[3:] == expected or line[3:].startswith(expected + '/'))
               for line in text.splitlines())


def own_isolate(group, current=CURRENT, proc=Path('/proc')):
    try:
        runtime = current.resolve(strict=True)
        if runtime.parent != Path('/tmp') or not runtime.name.startswith('hypr-isolado-'):
            return False
        if not (runtime / 'state.env').is_file() or (runtime / 'down').exists():
            return False
        pid = int((runtime / 'host.pid').read_text().strip())
        return same_group((proc / str(pid) / 'cgroup').read_text(), group)
    except (OSError, ValueError):
        return False


# One shell retains HI; every action is bound to its private sockets, never the CLI's current instance.
SCRIPT = r'''set -eE
trap 'rc=$?; printf "HDR driver failed at line %s (exit %s)\n" "$LINENO" "$rc" >&2' ERR
source "$1"
folder=$2
player=$3
probe=$4
media=$5
project_root=$6
if _hi_load 2>/dev/null; then HI=; exit 75; fi
HI=
cleanup() {
 local prior=$? cleanup_rc=0
 trap - ERR EXIT
 set +e
 if [ -n "${HI:-}" ]; then hi_down; cleanup_rc=$?; fi
 if [ "$cleanup_rc" != 0 ]; then exit "$cleanup_rc"; fi
 exit "$prior"
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM
export HI_OUT_DIR="$folder/shots" HI_BIND="$project_root" HI_TTL=120 HI_LOCK_WAIT=0
# The shared library intentionally uses grep -c with rc1 for zero Xids.
# A conditional call preserves its own explicit error handling under errexit.
if hi_up 2560x1440; then :; else exit 1; fi
printf '%s' "$HI" > "$folder/runtime.txt"
PLAYER_WRAPPER=$(cat <<'CHILD'
folder=$1; name=$2; shift 2
renice -n 0 -p $$ >/dev/null || exit 1
"$@" & pid=$!
python3 - "$pid" "$folder/$name-identity.json" <<'IDENTITY'
import json,sys
from pathlib import Path
pid=int(sys.argv[1]);text=Path(f'/proc/{pid}/stat').read_text()
Path(sys.argv[2]).write_text(json.dumps(dict(pid=pid,start_ticks=int(text[text.rfind(')')+2:].split()[19]))))
IDENTITY
if [ $? != 0 ]; then kill "$pid"; wait "$pid"; exit 1; fi
wait "$pid"; rc=$?
python3 - "$folder/$name-identity.json" "$folder/$name-exit.json" "$rc" <<'RECEIPT'
import json,sys
from pathlib import Path
identity=json.loads(Path(sys.argv[1]).read_text());identity['exit_code']=int(sys.argv[3])
path=Path(sys.argv[2]);tmp=path.with_suffix('.tmp');tmp.write_text(json.dumps(identity));tmp.replace(path)
RECEIPT
exit "$rc"
CHILD
)
run_player() {
 local name=$1 state=$2
 hi_run "$name" bash -c "$PLAYER_WRAPPER" rpv-child "$folder" "$name" env RPV_TEST_AUDIO_CLOCK=1 RPV_VKVIDEO_VALIDATION=1 VK_INSTANCE_LAYERS=VK_LAYER_KHRONOS_validation VK_LAYER_PATH="$project_root/target/vulkan-validation/usr/share/vulkan/explicit_layer.d" LD_LIBRARY_PATH="$project_root/target/vulkan-validation/usr/lib64" XDG_STATE_HOME="$state" "$player" "$media" --hdr --duration 30 --log-timing "$folder/$name.csv"
}
wait_media() {
 local file=$1
 for i in $(seq 150); do
  if [ -f "$file" ] && awk -F, 'NR>1&&$2>0&&$4>0 {n++} END {exit n<3}' "$file"; then return 0; fi
  sleep .05
 done
 return 1
}
wait_exit() {
 local name=$1 expected=$2
 for i in $(seq 150); do
  if [ -f "$folder/$name-exit.json" ]; then
   python3 -c 'import json,sys;assert json.load(open(sys.argv[1]))["exit_code"]==int(sys.argv[2])' "$folder/$name-exit.json" "$expected"
   return
  fi
  sleep .1
 done
 return 1
}
# Wait for compositor state and a presentation newer than that observation.
WINDOW_WAIT_CODE=$(cat <<'WINDOW'
import csv,json,sys,time
from pathlib import Path
folder=Path(sys.argv[1]);name=sys.argv[2];want=int(sys.argv[3])
clients=json.loads((folder/"clients-current.json").read_text())
rows=[row for row in clients if row.get("class")=="rpv"]
assert len(rows)==1
row=rows[0];marker=folder/("window-"+name+"-pending.json")
if row.get("fullscreen")!=want:
    marker.unlink(missing_ok=True);sys.exit(1)
with (folder/"normal.csv").open() as file:
    frames=[r for r in csv.DictReader(file) if all(r.get(k) and r[k].isdigit() for k in ("seq","source_pts_us","actual_ns")) and int(r["source_pts_us"])>0 and int(r["actual_ns"])>0]
if not frames:sys.exit(1)
if not marker.exists():
    marker.write_text(json.dumps(dict(after_seq=int(frames[-1]["seq"]),observed_ns=time.monotonic_ns())));sys.exit(1)
observation=json.loads(marker.read_text());after=observation["after_seq"];observed=observation["observed_ns"];checked=time.monotonic_ns()
if int(frames[-1]["seq"])<=after or not observed<int(frames[-1]["actual_ns"])<=checked:sys.exit(1)
result=dict(class_name=row["class"],fullscreen=row["fullscreen"],size=row["size"],after_seq=after,frame_seq=int(frames[-1]["seq"]),observed_ns=observed,checked_ns=checked,clock="CLOCK_MONOTONIC")
(folder/("window-"+name+".json")).write_text(json.dumps(result))
WINDOW
)
wait_window() {
 local name=$1 expected=$2
 for i in $(seq 150); do
  hi_ctl -j clients > "$folder/clients-current.json"
  if python3 -c "$WINDOW_WAIT_CODE" "$folder" "$name" "$expected"; then return 0; fi
  sleep .05
 done
 return 1
}
hi_ctl -j monitors all > "$folder/monitors-before.json"
hi_exec env XDG_STATE_HOME="$folder/state" "$probe" "$folder/output-before.json"
run_player normal "$folder/state"
hi_wait_class rpv 20
wait_media "$folder/normal.csv"
wait_window initial 2
hi_shot hdr-fullscreen rpv
hi_key -k f
wait_window windowed 0
hi_shot hdr-windowed rpv
hi_key -k f
wait_window fullscreen-again 2
hi_shot hdr-fullscreen-again rpv
hi_key -k q
wait_exit normal 0
hi_wait_gone rpv 15
cat "$HI/logs/normal.log" > "$folder/normal.log"
hi_ctl -j monitors all > "$folder/monitors-after-normal.json"
hi_exec env XDG_STATE_HOME="$folder/state" "$probe" "$folder/output-after-normal.json"
run_player forced "$folder/state2"
hi_wait_class rpv 20
wait_media "$folder/forced.csv"
hi_shot hdr-before-kill rpv
KILL_CODE=$(cat <<'KILL'
import json,os,signal,sys
from pathlib import Path
identity=json.loads(Path(sys.argv[1]).read_text());pid=identity['pid'];text=Path(f'/proc/{pid}/stat').read_text()
assert int(text[text.rfind(')')+2:].split()[19])==identity['start_ticks']
assert Path(f'/proc/{pid}/comm').read_text().strip()=='rpv'
os.kill(pid,signal.SIGKILL);identity['signal']=9;Path(sys.argv[2]).write_text(json.dumps(identity))
KILL
)
hi_exec python3 -c "$KILL_CODE" "$folder/forced-identity.json" "$folder/forced-kill.json"
wait_exit forced 137
hi_wait_gone rpv 15
cat "$HI/logs/forced.log" > "$folder/forced.log"
hi_ctl -j monitors all > "$folder/monitors-after-kill.json"
hi_exec env XDG_STATE_HOME="$folder/state2" "$probe" "$folder/output-after-kill.json"
'''


def monitor_state(rows):
    # Ignore frame/counter/VRR timing fields; compare the actual output color configuration.
    fields = ('name', 'width', 'height', 'disabled', 'dpmsStatus', 'currentFormat', 'colorManagementPreset',
              'sdrBrightness', 'sdrSaturation', 'sdrMinLuminance', 'sdrMaxLuminance', 'minLuminance',
              'maxLuminance', 'maxAvgLuminance')
    assert all(isinstance(row.get('name'),str) and isinstance(row.get('currentFormat'),str) and row['currentFormat'] and row.get('width',0)>0 and row.get('height',0)>0 for row in rows), 'output format evidence is incomplete'
    return sorted([{key: row.get(key) for key in fields} for row in rows], key=lambda row: row['name'])


def timing_rows(path, allow_killed_tail=False):
    text=path.read_text()
    lines=text.splitlines(keepends=True)
    discarded=0
    # SIGKILL can interrupt a buffered write at any byte of the last record.
    # Never accept an incomplete normal exit, a malformed prefix or a middle row.
    if lines and not lines[-1].endswith('\n'):
        tail=lines[-1]
        assert allow_killed_tail and re.fullmatch(r'[0-9]+(?:,[0-9]+){0,5},?',tail), 'invalid or unexpected truncated timing tail'
        lines.pop();discarded=1
    expected=['seq','source_pts_us','target_ns','actual_ns','refresh_ns','audio_clock_ns']
    reader=csv.DictReader(lines)
    assert reader.fieldnames==expected, 'invalid timing header'
    rows=list(reader)
    assert all(set(row)==set(expected) and all(isinstance(row[key],str) and re.fullmatch(r'[0-9]+',row[key]) for key in expected) for row in rows), 'incomplete or malformed timing row'
    return rows,discarded


def check_result(folder):
    before = monitor_state(json.loads((folder / 'monitors-before.json').read_text()))
    assert before
    for suffix in ('normal', 'kill'):
        assert monitor_state(json.loads((folder / f'monitors-after-{suffix}.json').read_text())) == before
    normal = (folder / 'normal.log').read_text()
    forced = (folder / 'forced.log').read_text()
    for text in (normal, forced):
        assert not any(token in text for token in ('VUID-', 'Validation Error', 'Vulkan validation error'))
        assert 'image-quality=linear-float' in text and 'image-quality unsupported' not in text
    hdr = 'HDR surface_active=1' in normal
    if hdr:
        assert 'HDR surface_active=0 restored=1' in normal
    outputs = [json.loads((folder / name).read_text()) for name in ('output-before.json', 'output-after-normal.json', 'output-after-kill.json')]
    assert all(data['connected'] is True for data in outputs),'Wayland observation disconnected'
    protocol=outputs[0]['color_management']
    assert type(protocol) is bool and all(data['color_management']==protocol for data in outputs)
    def color(data):
        if protocol:assert data['outputs'] and all(row['ready'] is True for row in data['outputs'])
        else:assert not data['outputs']
        return sorted([(row['id'], row['primaries'], row['transfer'], row['peak_nits']) for row in data['outputs']])
    assert color(outputs[0]) == color(outputs[1]) == color(outputs[2])
    presentations={}
    normal_frames={}
    discarded_tails={}
    for name,expected in [('normal',0),('forced',137)]:
        identity=json.loads((folder/f'{name}-identity.json').read_text());receipt=json.loads((folder/f'{name}-exit.json').read_text())
        assert identity['pid']>0 and identity['start_ticks']>0
        assert receipt==dict(identity,exit_code=expected),'player exit did not match the owned identity'
        rows,discarded_tails[name]=timing_rows(folder/f'{name}.csv',allow_killed_tail=name=='forced')
        frames=[row for row in rows if int(row['source_pts_us'])>0 and int(row['actual_ns'])>0]
        assert len(frames)>=3 and len({row['source_pts_us'] for row in frames})>=2,'no actual video presentation evidence'
        assert all(int(b['seq'])>int(a['seq']) and int(b['actual_ns'])>int(a['actual_ns']) for a,b in zip(frames,frames[1:]))
        presentations[name]=len(frames)
        if name=='normal':normal_frames={int(row['seq']):row for row in frames}
    window_paths=[folder/f'window-{name}.json' for name in ('initial','windowed','fullscreen-again')]
    transitions=any(path.exists() for path in window_paths)
    if transitions:
        assert len(before)==1, 'window proof needs the pinned single-output isolate'
        full_size=[before[0]['width'],before[0]['height']]
        previous=0
        for path,expected in zip(window_paths,(2,0,2)):
            row=json.loads(path.read_text())
            assert row['class_name']=='rpv' and row['fullscreen']==expected
            if expected:
                assert row['size']==full_size
            else:
                assert len(row['size'])==2 and all(v>0 for v in row['size']) and row['size']!=full_size
            assert row['frame_seq'] in normal_frames and row['frame_seq']>row['after_seq']>=previous
            assert row['clock']=='CLOCK_MONOTONIC' and 0<row['observed_ns']<int(normal_frames[row['frame_seq']]['actual_ns'])<=row['checked_ns']
            previous=row['frame_seq']
    killed=json.loads((folder/'forced-kill.json').read_text())
    assert killed==dict(json.loads((folder/'forced-identity.json').read_text()),signal=9)
    if hdr:
        assert protocol and normal.count('HDR surface_active=1')>=2 and normal.count('HDR surface_active=0 restored=1')>=2
        assert 'HDR surface_active=1' in forced
    return dict(state=('WSI_HDR_REVIEW_REQUIRED' if hdr else 'WSI_SDR_FALLBACK_ONLY') if protocol else 'WSI_PROTOCOL_UNAVAILABLE',hdr_surface_active=hdr,
                physical_hdr=False,forced_process_exit=True,output_configuration_restored=protocol,monitor_configuration_unchanged=True,
                presentations=presentations,fullscreen_transitions_verified=transitions,discarded_csv_tail_records=discarded_tails,protocol_restoration_verified=protocol,
                note='The nested output is a protocol proof, not physical HDR acceptance.')


def finish(child,watch,result,folder):
    errors=[]
    try:
        if child is not None:process.stop_child(child)
    except BaseException as error:
        result.update(state='FAILED',cleanup_error=repr(error),output_configuration_restored=False,protocol_restoration_verified=False);errors.append(error)
    try:watch.check()
    except BaseException as error:
        result.update(state='FAILED',kernel_error=repr(error),output_configuration_restored=False,protocol_restoration_verified=False);errors.append(error)
    if errors:
        guard.latch_fault('HDR isolated cleanup/final kernel observation failed: '+str(errors[-1]))
    (folder/'result.json').write_text(json.dumps(result,indent=2)+'\n')
    if errors:raise errors[-1]


def executed_helpers():
    return {str(ROOT/'scripts'/name) for name in ('phase7-hdr-isolated.py','phase7-offscreen-guard.py','phase3-screen-guard.py','check-phase3-episode.py','real-display.py')} | {str(LIBRARY)}


def verify(manifest):
    assert manifest['files'] and executed_helpers()<=set(manifest['files']), 'executed helper is not pinned'
    for path, expected in manifest['files'].items():
        with Path(path).open('rb') as file:
            assert hashlib.file_digest(file, 'sha256').hexdigest() == expected, path
    assert all(manifest[key] in manifest['files'] for key in ('player', 'probe', 'media'))


def run(manifest,folder):
    verify(manifest)
    player,probe,media=(Path(manifest[key]) for key in ('player','probe','media'))
    group = owned_service_group(Path('/proc/self/cgroup').read_text())
    original_busy = guard.phase3.isolated_busy
    guard.phase3.isolated_busy = lambda: original_busy() and not own_isolate(group)
    folder.mkdir(exist_ok=False)
    (folder / 'state').mkdir()
    (folder / 'state2').mkdir()
    child = None
    cancelled = None
    result = dict(state='RUNNING', physical_hdr=False,candidate=manifest['files'][manifest['player']])
    watch = guard.KernelWatch()
    def cancel(signum, _):
        nonlocal cancelled
        cancelled = signum
    handlers = {sig: signal.signal(sig, cancel) for sig in (signal.SIGINT, signal.SIGTERM)}
    try:
        guard.require_available()
        if cancelled:
            return 128 + cancelled
        child = subprocess.Popen(['bash', '-c', SCRIPT, 'hdr-isolated', str(LIBRARY), str(folder),
                                  str(player), str(probe), str(media), str(ROOT)], start_new_session=True)
        started = time.monotonic()
        while child.poll() is None:
            if cancelled:
                result['state'] = 'INTERRUPTED'
                return 128 + cancelled
            if time.monotonic() - started > 90:
                raise RuntimeError('HDR smoke proof exceeded 90 seconds')
            guard.require_available()
            watch.check()
            time.sleep(.1)
        if child.returncode==75:
            result.update(state='INTERRUPTED',error='foreign isolate won startup admission')
            return 75
        assert child.returncode == 0, child.returncode
        verify(manifest)
        checked=check_result(folder)
        assert checked['fullscreen_transitions_verified'], 'missing compositor/fullscreen presentation receipts'
        result.update(checked)
        return 0
    except guard.phase3.GpuUnavailable as error:
        result.update(state='INTERRUPTED', error=str(error))
        return 75
    except BaseException as error:
        result.update(state='FAILED', error=repr(error))
        raise
    finally:
        try:finish(child,watch,result,folder)
        finally:
            guard.phase3.isolated_busy=original_busy
            for sig,handler in handlers.items():signal.signal(sig,handler)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--run', nargs=2, type=Path, metavar=('MANIFEST','FOLDER'), required=True)
    args = parser.parse_args()
    manifest,folder=args.run
    return run(json.loads(manifest.read_text()),folder.resolve())


if __name__ == '__main__':
    raise SystemExit(main())
