#!/usr/bin/env python3
"""CamFlow regression runner: plays the regression scenes in the real player for a candidate and a
baseline build (isolated Hyprland at 165 Hz), judges each scene against the baseline, gives a verdict.

  check   [--candidate BIN] [--candidate-models DIR] [--baseline BIN]
          [--tier quick|full|validation|general|general2|general3]
          [--scenes a,b] [--out DIR] [--keep-dumps]
  run     (same arguments; player runs only)
  analyze RUN_DIR (metrics only)
  timing  [--candidate BIN]   165 Hz intervals of the timing scenes, no dumps

Each scene plays twice per build. The plain pass dumps nothing: its pairs.csv, profile and timing log
give the decisions (verdict, camera step, CamFlow, which pairs got in-betweens), compared over the
union of both builds' pairs. The dumps pass saves the pairs frozen by source time in
scripts/camflow-pairs.json (RPV_INTERP_DUMP_PTS; a build without it dumps every pair it can). The
baseline is the reference: its first plain pass freezes the pair list, and its pictures, camera steps
and CamFlow marks fix every region, mask and control pair both builds are judged by.

Exit: 0 pass, 1 regression, 3 invalid proof (a pair the manifest names or the reference's worst pair
went missing, or a pass did not cover the window), 75 yielded (partial evidence kept; a rerun
resumes), 2 harness error. Scenes live in scripts/camflow-scenes.toml. The baseline defaults to a byte
copy of the installed player and must dump by source time; the candidate to this checkout's dist build.
"""
import argparse
import bisect
import csv
from concurrent.futures import ProcessPoolExecutor
import filecmp
import hashlib
import html
import importlib.util
import json
import math
import mmap
import multiprocessing
import os
from pathlib import Path
import re
import shlex
import shutil
import signal
import subprocess
import sys
import time
import tomllib

import numpy as np

ROOT = Path(__file__).resolve().parents[1]
MAIN = Path('/home/pedro/dev/active/rpv')
SCREEN_GUARD = MAIN / 'scripts/phase3-screen-guard.py'
CPU_GUARD = ROOT / 'scripts/cpu-proof-guard.py'
MANIFEST = ROOT / 'scripts/camflow-scenes.toml'
PAIR_LISTS = ROOT / 'scripts/camflow-pairs.json'
STORE = Path(os.environ.get('RPV_CAMFLOW_REGRESSION_STORE', '/media/SSD/rpv-camflow-regression'))
HOME = Path.home()
INSTALLED = HOME / '.local/bin/rpv'
BUILD_INFO = HOME / '.local/share/rpv/build-info.txt'
MODELS = HOME / '.local/share/rpv/models'
SUB_STYLES = HOME / '.config/rpv/sub-styles.conf'
XID_FILES = (HOME / '.local/share/hypr-isolado/run/XID-ALERT', MAIN / 'target/GPU-XID-STOP')
RECIPE = 2  # bump when the per-scene recipe changes, so cached baseline runs and frozen lists are redone
# --log-timing bypasses rpv.conf. Replay the packaged choices on the same frozen source pairs.
PLAYBACK = ['--cadence-dedup', 'off', '--hwdec', 'auto', '--pacing', 'nearest']
RESTORED = ['--image-quality', '--image-deband', '--image-clean', '--image-grain', '--image-chroma-guided',
            '--image-dering', '--image-denoise', '--image-grain-guard']
PROFILES = {'original': [], 'basic': ['--image-quality'], 'debanded': ['--image-quality', '--image-deband'],
            'restored': RESTORED,
            **{name: [*RESTORED, '--image-neural', key, '--image-edge-upscale']
               for name, key in [('pedro', 'anime'), ('auto', 'auto'), ('film', 'film')]}}
METRICS = {'credits_static', 'credits_roll', 'credits_frame', 'outline', 'holds', 'control', 'invented',
           'timing'}
TIERS = {'quick': {'quick'}, 'full': {'quick', 'full'}, 'validation': {'validation'},
         'general': {'general'}, 'general2': {'general2'}, 'general3': {'general3'}, 'timing': {'timing'}}
REQUIRED = {'name', 'video', 'start', 'duration', 'tracks', 'tier', 'profile', 'metric'}
OPTIONAL = {'step', 'window', 'roi', 'roi_window', 'must', 'worst', 'roll_gy', 'roll_end', 'credit_min',
            'complaint', 'held_pairs', 'source_pairs'}
FRACTIONS = (1024, 2048, 3072)
MS = 1_000_000
PTS_SUPPORT = b'RPV_INTERP_DUMP_PTS'
HELD = {'hold_cut', 'hold_gap', 'hold_dup', 'source'}  # what a pair the player chose to hold shows
ATTEMPTS = 3
# Gate tolerance per counted value: the candidate may pass the baseline by max(abs, rel * baseline).
# Set from proof 1(a), the reference build against itself (19/12): image counts matched to the pixel except
# where timing changed a decision (gnosia_920 stuck +3391 of 4.44 M, orb_opening_credits invented +2 of 606);
# up to 3 pairs flipped built/held or took another analysis; interpolated moved by 1. The complaint
# counts (bad_must, roll_*, motion_*, built_after_end) and the control pixel count stay strict.
FLOORS = {'interpolated': (2, .02), 'moved': (1, 0.), 'invented': (4, .01), 'stuck': (16, .002),
          'flash': (4, .002), 'stroke_lost': (4, .002), 'bad': (4, .002), 'flicker': (2, 0.),
          'less': (2, .01), 'severe': (1, 0.),
          'analysis_changed': (3, 0.), 'display_changed': (3, 0.), 'path_differs': (3, 0.)}
PRIMARY = {'credits_static': 'less', 'credits_roll': 'roll_lost', 'credits_frame': 'pieces', 'outline': 'bad',
           'control': 'changed', 'holds': 'moved', 'invented': 'invented'}
# Primary counts the reference measures per pair: its worst pair must reach the candidate too.
REFERENCE_WORST = {'bad', 'less', 'roll_lost', 'pieces', 'invented'}
NO_MORE = ('flash', 'stuck', 'stroke_lost', 'flicker', 'invented')  # every scene: <= baseline + floor
SCENE_NO_MORE = {'credits_static': ('less', 'severe'), 'outline': ('bad', 'bad_must', 'bad_must_mid'),
                 'credits_roll': ('roll_lost', 'roll_flash', 'motion_unexpected', 'motion_late', 'built_after_end')}
NO_LESS = ('interpolated', 'moved')  # every scene: >= baseline - floor
CONTROL_ZERO = ('changed', 'analysis_changed', 'display_changed', 'path_differs')  # control: <= floor
HZ_SCRIPT = r'''
HI_TOOLS=$HOME/.local/share/hypr-isolado; source "$HI_TOOLS/hypr-isolado.sh"; HI=$(hypr-isolado path)
parent=$(HI_WL= _hi_env env WAYLAND_DISPLAY=wayland-0 wlr-randr --json 2>/dev/null | jq -r '.[0].name')
HI_WL= _hi_env env WAYLAND_DISPLAY=wayland-0 wlr-randr --output "$parent" --custom-mode 2560x1440@165Hz
hypr-isolado monitor WAYLAND-1 2560x1440@165 0x0 1
hypr-isolado ctl -j monitors | jq -r '.[] | "\(.name) \(.width)x\(.height)@\(.refreshRate)"'
'''


class Harness(Exception):
    pass


class Invalid(Exception):
    """The evidence cannot decide: rerun, never read it as a pass or a regression."""


def load_module(name, path):
    spec = importlib.util.spec_from_file_location(name, path)
    assert spec and spec.loader
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def sha256(path):
    h = hashlib.sha256()
    with open(path, 'rb') as f:
        for chunk in iter(lambda: f.read(1 << 20), b''):
            h.update(chunk)
    return h.hexdigest()


def digest(value):
    return hashlib.sha256(json.dumps(value, sort_keys=True).encode()).hexdigest()[:10]


def models_fingerprint(folder):
    h = hashlib.sha256()
    for p in sorted(Path(folder).iterdir()):
        if p.is_file():
            h.update(p.name.encode() + b'\0' + sha256(p).encode() + b'\n')
    return h.hexdigest()


def ns(seconds):
    return round(seconds * 1e9)


# ---------------------------------------------------------------- scenes

def load_scenes(tier=None, names=None, manifest=MANIFEST):
    data = tomllib.loads(Path(manifest).read_text())
    videos = data.get('videos', {})
    scenes = []
    for raw in data['scene']:
        s = dict(raw)
        profiles = s.pop('full_profiles', [])
        s['video'] = videos.get(s['video'], s['video'])
        missing, unknown = REQUIRED - s.keys(), s.keys() - REQUIRED - OPTIONAL
        if s.get('tier') != 'timing' and 'step' not in s:
            missing.add('step')
        if missing or unknown or s['metric'] not in METRICS or s['profile'] not in PROFILES or \
                s['tier'] not in TIERS or len(s['tracks']) != 2:
            raise Harness(f"bad scene {s.get('name')}: missing {sorted(missing)}, unknown {sorted(unknown)} "
                          'or an unknown value')
        if s['metric'] == 'credits_roll' and not {'roll_gy', 'roll_end'} <= s.keys():
            raise Harness(f"{s['name']}: credits_roll needs roll_gy and roll_end")
        counts = [s[k] for k in ('source_pairs', 'held_pairs') if k in s]
        if counts and (s['metric'] != 'control' or len(counts) != 1 or type(counts[0]) is not int or counts[0] <= 0):
            raise Harness(f"{s['name']}: expected a single positive control pair count")
        scenes.append(s)
        for profile in profiles:
            if profile not in PROFILES or profile == s['profile']:
                raise Harness(f"{s['name']}: invalid additional profile {profile}")
            scenes.append(dict(s, name=f"{s['name']}_{profile}", tier='full', profile=profile))
    seen = [s['name'] for s in scenes]
    if len(seen) != len(set(seen)):
        raise Harness('scene names repeat in the manifest')
    if names:
        wanted = names.split(',')
        chosen = [s for s in scenes if s['name'] in wanted]
        if len(chosen) != len(set(wanted)):
            raise Harness(f'unknown scenes: {sorted(set(wanted) - {s["name"] for s in chosen})}')
    else:
        chosen = [s for s in scenes if s['tier'] in TIERS[tier]]
    if not chosen:
        raise Harness(f'no scenes for tier {tier}')
    return chosen


def spec_key(scene):
    """Hash of what changes a player run (not how it is measured)."""
    run = {k: scene[k] for k in ('video', 'start', 'duration', 'tracks', 'profile')}
    run['recipe'] = RECIPE
    return digest(run)


def list_spec(scene):
    """Hash of what the frozen pair list of a scene depends on."""
    return digest({'run': spec_key(scene), **{k: scene.get(k) for k in ('window', 'step', 'must', 'worst')}})


def list_key(entry):
    return digest({k: entry[k] for k in ('pairs', 'must', 'worst', 'window')})


def load_lists(path=None):
    path = Path(path or PAIR_LISTS)
    return json.loads(path.read_text()) if path.is_file() else {}


def save_lists(lists, path=None):
    path = Path(path or PAIR_LISTS)
    body = ',\n'.join(f' {json.dumps(k)}: {json.dumps(v)}' for k, v in sorted(lists.items()))
    path.write_text('{\n' + body + '\n}\n')


def frozen(lists, scene):
    entry = lists.get(scene['name']) or {}
    return entry if entry.get('spec') == list_spec(scene) else None


# ---------------------------------------------------------------- decisions (plain pass)

def read_rows(folder):
    """pairs.csv of a pass, in order, and whether the build marks CamFlow pairs."""
    with open(Path(folder) / 'diag/pairs.csv') as f:
        reader = csv.DictReader(f)
        return list(reader), 'camflow' in (reader.fieldnames or ())


def real_pairs(rows):
    """(a_ns, b_ns, row) of every analysed pair: a is the previous picture that was not a duplicate."""
    out, prev = [], None
    for r in rows:
        if r['verdict'] == 'Duplicate':
            continue
        b = int(r['b_ns'])
        if prev is not None:
            out.append((prev, b, r))
        prev = b
    return out


def timing_boundary(ns):
    # The player writes interpolated instants as ns / 1000 in tim.csv.
    return ns // 1000 * 1000


def shown(folder, window=None):
    """(instant_ns, kind) of every picture shown: an in-between's source instant, a held picture's time."""
    folder = Path(folder)
    with open(folder / 'profile.csv') as f:
        kinds = {r['seq']: (r['kind'], r['alpha_q12']) for r in csv.DictReader(f)}
    with open(folder / 'tim.csv') as f:
        rows, timed = [], set()
        before, after = None, None
        for r in csv.DictReader(f):
            t = int(r['source_pts_us']) * 1000
            kind, phase = kinds.get(r['seq'], (None, None))
            # A final refresh can round up to the next source PTS. Phase 0
            # at the same timestamp belongs to the following pair instead.
            if kind == 'interp' and phase == '4096':
                t -= 1000
            if window:
                seq = int(r['seq'])
                if 0 <= t < timing_boundary(window[0]):
                    before = seq
                elif t >= timing_boundary(window[1]) and after is None:
                    after = seq
                if t >= 0 and kind is not None:
                    timed.add(seq)
            if t >= 0 and kind is not None:
                rows.append((t, kind))
        if window:
            # Bracket both edges. The last few submitted pictures at shutdown
            # can lack presentation times, beyond the measured window.
            first = before + 1 if before is not None else min(map(int, kinds), default=0)
            if after is None or first >= after or any(seq not in timed for seq in range(first, after)):
                raise Invalid('incomplete timing or profile in control window')
        return sorted(rows)


def classify(pairs, shows):
    """built (an in-between shown inside the pair), held (only source or hold pictures) or late."""
    times = [t for t, _ in shows]
    out = {}
    for a, b, _ in pairs:
        start = bisect.bisect_left(times, timing_boundary(a))
        end = bisect.bisect_left(times, timing_boundary(b))
        kinds = {k for _, k in shows[start:end]}
        out[a] = 'built' if 'interp' in kinds else 'held' if kinds and kinds <= HELD else 'late'
    return out


def pair_at(pairs, t):
    """The pair holding source time t in nanoseconds."""
    return next(((a, b) for a, b, _ in pairs if a <= t < b), None)


def derive_list(scene, plain, reference):
    """Freeze the pairs of a scene from the reference's plain pass: every step-th built pair in the
    window, plus the pairs holding the manifest's must and worst times (each one the reference built:
    a held pair has no in-between to dump)."""
    rows, _ = read_rows(plain)
    pairs = real_pairs(rows)
    if not pairs:
        raise Harness(f"{scene['name']}: the reference plain pass analysed no pair")
    built = classify(pairs, shown(plain))
    bs = [int(r['b_ns']) for r in rows]
    w0, w1 = [ns(x) for x in scene['window']] if 'window' in scene else (bs[0] + 300 * MS, bs[-1] - 500 * MS)
    chosen = [(a, b) for a, b, r in pairs if r['verdict'] != 'Cut' and built[a] == 'built' and w0 <= a < w1]
    chosen = chosen[::scene['step']]
    must, worst = [], None
    for t in [*scene.get('must', []), *([scene['worst']] if 'worst' in scene else [])]:
        found = pair_at(pairs, ns(t))
        if not found:
            raise Harness(f"{scene['name']}: no analysed pair holds {t} s")
        if built[found[0]] != 'built':
            raise Harness(f"{scene['name']}: {t} s falls in the pair {found[0] / 1e9:.3f}-{found[1] / 1e9:.3f} s, "
                          f"which the reference {built[found[0]]} and never dumps: name a pair it interpolated")
        must.append(found[0])
        if found not in chosen:
            chosen.append(found)
        if 'worst' in scene and t == scene['worst']:
            worst = found[0]
    return {'spec': list_spec(scene), 'reference': reference, 'window': [w0, w1], 'step': scene['step'],
            'pairs': [list(p) for p in sorted(chosen)], 'must': sorted(set(must)), 'worst': worst}


def same_analysis(x, y, marks):
    return x is not None and y is not None and x['verdict'] == y['verdict'] and \
        abs(float(x['gx']) - float(y['gx'])) <= .25 and abs(float(x['gy']) - float(y['gy'])) <= .25 and \
        (not marks or x['camflow'] == y['camflow'])


def decisions(window, ref, cand):
    """Both builds' decisions over the union of the pairs either analysed in the window: analysis
    (missing on one side, verdict, camera step past 0.25 px, CamFlow) and display (built against held)."""
    w0, w1 = window
    rows = [{b: r for b, r in side.rows.items() if w0 <= b <= w1} for side in (ref, cand)]
    marks = ref.marks and cand.marks
    changed = sum(not same_analysis(rows[0].get(b), rows[1].get(b), marks) for b in rows[0].keys() | rows[1].keys())
    held = [{a: c for a, c in side.shown.items() if w0 <= a < w1} for side in (ref, cand)]
    flips = sum({held[0].get(a), held[1].get(a)} == {'built', 'held'} for a in held[0].keys() | held[1].keys())
    per = [{'interpolated': sum(c == 'built' for c in x.values()), 'late': sum(c == 'late' for c in x.values())}
           for x in held]
    return per[0], per[1], {'analysis_changed': int(changed), 'display_changed': int(flips)}


def roll_motion(rows, roll_gy, roll_end):
    """validate7.py's motion check over every analysed pair, in-betweens or not, to the end: the roll
    must be exactly (0, roll_gy) up to roll_end and still after it."""
    unexpected = late = 0
    for r in rows:
        if r['verdict'] in ('Cut', 'Duplicate'):
            continue
        gx, gy = float(r['gx']), float(r['gy'])
        if int(r['b_ns']) <= roll_end:
            unexpected += abs(gx) > .1 or abs(gy - roll_gy) > .1
        else:
            late += max(abs(gx), abs(gy)) > .125
    return {'motion_unexpected': int(unexpected), 'motion_late': int(late)}


def built_after(shown_pairs, window, end):
    """Pairs from the roll's end on that a side built: the still card needs no in-between, and the
    frozen list (built from a reference that holds them) dumps none to judge."""
    return sum(c == 'built' and max(end, window[0]) <= a < window[1] for a, c in shown_pairs.items())


# ---------------------------------------------------------------- binaries

def dumps_by_time(path):
    """Whether a build reads RPV_INTERP_DUMP_PTS (its name is in the binary)."""
    with open(path, 'rb') as f, mmap.mmap(f.fileno(), 0, access=mmap.ACCESS_READ) as m:
        return m.find(PTS_SUPPORT) >= 0


def stage_binary(src, role):
    """Byte copy under STORE, never named rpv (the guards treat that name as Pedro's player)."""
    src = Path(src)
    if not src.is_file():
        raise Harness(f'no binary at {src}')
    sha = sha256(src)
    dst = STORE / 'bin' / sha[:12] / role
    if not dst.is_file() or sha256(dst) != sha:
        dst.parent.mkdir(parents=True, exist_ok=True)
        tmp = dst.with_name(role + '.tmp')
        shutil.copyfile(src, tmp)
        tmp.chmod(0o755)
        tmp.rename(dst)
    return {'bin': str(dst), 'sha256': sha, 'source': str(src), 'pts': dumps_by_time(dst)}


def installed_baseline():
    expected = BUILD_INFO.read_text().splitlines()[2].split()[0]
    if sha256(INSTALLED) != expected:
        raise Harness('the installed rpv does not match line 3 of build-info.txt')
    return INSTALLED


def default_candidate():
    return load_module('cpu_guard', CPU_GUARD).default_cargo_target(ROOT) / 'dist/rpv'


def side(binary, role, models):
    staged = stage_binary(binary, role)
    staged['models'] = str(Path(models).resolve())
    staged['models_sha256'] = models_fingerprint(models)
    staged['playback'] = PLAYBACK
    staged['ident'] = staged['sha256'][:12] + '-' + staged['models_sha256'][:8] + '-' + digest(PLAYBACK)[:8]
    return staged


def seed_dir(sha):
    return STORE / 'seed' / sha[:12] / 'rpv'


# ---------------------------------------------------------------- player runs

def pass_key(scene, who, kind, entry):
    # The first plain pass selects the list, so only a dump pass can depend on it.
    return {'sha256': who['sha256'], 'models_sha256': who['models_sha256'], 'spec': spec_key(scene),
            **({'playback': who['playback']} if 'playback' in who else {}),
            'pass': kind, 'list': list_key(entry) if kind == 'dumps' else None}


CADENCE_CHANGED = 'cadence changed during playback'


def cadence_changed(log):
    return 'cadence-dedup provisional=yes' in log or 'cadence-dedup verdict=yes' in log


def collected(folder, key):
    folder = Path(folder)
    log = folder / 'log'
    try:
        found = json.loads((folder / 'collected.json').read_text())
    except (FileNotFoundError, ValueError):
        return False
    return (isinstance(found, dict) and all(found.get(k) == v for k, v in key.items())
            and not (folder / 'pruned').exists()
            and log.is_file() and not cadence_changed(log.read_text(errors='replace')))


def done(job):
    if job['pass'] == 'prime':
        return (seed_dir(job['sha256']) / 'vk-pipeline-cache.bin').is_file()
    if not (Path(job['dir']) / 'collected.json').is_file():
        return False
    if not collected(job['dir'], pass_key(job['scene'], job, job['pass'], job['list'])):
        return False
    # A frozen list can add mandatory instants after the original plain pass.
    if job['pass'] == 'plain' and job['scene']['metric'] == 'outline' and job['list']:
        return not any(validate(job))
    return True


def job_for(scene, who, folder, kind, entry=None):
    return {'name': scene['name'], 'dir': str(folder), 'scene': scene, 'bin': who['bin'], 'sha256': who['sha256'],
            'models': who['models'], 'models_sha256': who['models_sha256'], 'pass': kind,
            'pts': who.get('pts', False), 'list': entry, 'playback': who.get('playback', PLAYBACK)}


def prime_job(who):
    scene = {'name': 'prime', 'video': load_scenes(names='hack_hand')[0]['video'], 'start': 117.0,
             'duration': 25.0, 'tracks': [2, 3], 'profile': 'pedro', 'metric': 'timing'}
    return job_for(scene, who, STORE / 'seed' / who['sha256'][:12] / 'prime', 'prime')


def scene_script(job):
    d, s = Path(job['dir']), job['scene']
    env = {'XDG_STATE_HOME': d / 'state', 'XDG_CACHE_HOME': d / 'cache', 'XDG_CONFIG_HOME': d / 'config',
           '__GL_SHADER_DISK_CACHE_PATH': STORE / 'nv', '__GL_SHADER_DISK_CACHE_SKIP_CLEANUP': 1,
           'RPV_MODELS_DIR': job['models'], 'RPV_CAMFLOW_STATS': 1, 'RPV_TEST_AUDIO_CLOCK': 1}
    if job['pass'] in ('plain', 'dumps'):
        env.update(RPV_INTERP_PROFILE=d / 'profile.csv', RPV_INTERP_DEBUG=d / 'diag')
        if job['pass'] == 'plain':
            env['RPV_INTERP_DUMP_EVERY'] = 0
        elif job['pts']:
            env['RPV_INTERP_DUMP_PTS'] = ','.join(f'{a / MS:.6f}' for a, _ in job['list']['pairs'])
        else:
            env['RPV_INTERP_DUMP_EVERY'] = 1  # a build that cannot dump by time: every pair it keeps up with
    args = [job['bin'], '--duration', s['duration'], '--log-timing', d / 'tim.csv', '--interp', 'camera',
            *PROFILES[s['profile']], *job.get('playback', PLAYBACK),
            '--fullscreen', s['video']]
    q = lambda v: shlex.quote(str(v))  # noqa: E731
    log = q(d / 'log')
    return '\n'.join(['set -eu', 'unset RPV_INTERP_DUMP_PTS RPV_INTERP_DUMP_EVERY RPV_INTERP_DUMP_ENCODED '
                       'RPV_INTERP_PROFILE RPV_INTERP_DEBUG', *(f'export {k}={q(v)}' for k, v in env.items()),
                      ' '.join(map(q, args)) + f' >{log} 2>&1', f'echo "rpv exit 0" >>{log}', ''])


def prepare(job):
    d, s = Path(job['dir']), job['scene']
    if d.exists():
        d.rename(d.with_name(f'{d.name}-incomplete-{int(time.time())}'))
    for sub in ('state/rpv', 'config/rpv', 'cache'):
        (d / sub).mkdir(parents=True)
    (STORE / 'nv').mkdir(parents=True, exist_ok=True)
    (d / 'state/rpv/posicoes.tsv').write_text(f"{s['video']}\t{s['start']}\t{s['tracks'][0]}\t{s['tracks'][1]}\n")
    seed = seed_dir(job['sha256'])
    if (seed / 'vk-pipeline-cache.bin').is_file():
        shutil.copytree(seed, d / 'cache/rpv')
    if SUB_STYLES.is_file():
        shutil.copy(SUB_STYLES, d / 'config/rpv/')
    (d / 'run.sh').write_text(scene_script(job))


def dump_index(folder):
    """{(a_ns, q12): row} of the in-betweens dumps.csv lists, and the pairs whose three in-betweens and
    two pictures are all on disk."""
    diag = Path(folder) / 'diag'
    rows = {}
    if (diag / 'dumps.csv').is_file():
        with open(diag / 'dumps.csv') as f:
            for r in csv.DictReader(f):
                if int(r['q12']) in FRACTIONS:
                    rows[(int(r['a_ns']), int(r['q12']))] = r
    names = {p.name for p in diag.glob('*.yuv')} if diag.is_dir() else set()
    whole = {a for a, q in rows if q == FRACTIONS[0] and all((a, x) in rows for x in FRACTIONS)
             and all(f'{a}-{n}.yuv' in names for n in ('a', 'b', *FRACTIONS))}
    return rows, whole


def picture_active(profile, stats):
    mode = 'redrawn' if '--image-neural' in PROFILES[profile] else profile
    active = 'false' if mode == 'original' else 'true'
    return bool(stats and f'image mode={mode} active={active} ' in stats[-1])


def validate(job):
    """(errors, invalid): a run that failed, and evidence that cannot decide (the window not covered,
    a must pair or more than one listed pair in ten missing, at least one allowed: the dumps' own
    stalls can hold a borderline pair next to a dumped one)."""
    d, s = Path(job['dir']), job['scene']
    log = (d / 'log').read_text(errors='replace') if (d / 'log').is_file() else ''
    errors, invalid = [], []
    if 'rpv exit 0' not in log:
        errors.append('incomplete')
    if 'interp camera->camera' not in log:
        errors.append('not camera')
    stats = [line for line in log.splitlines() if 'stats interp ' in line]
    if not stats or 'preparing=true' in stats[-1]:
        errors.append('cold')
    if s.get('must') and not picture_active(s['profile'], stats):
        errors.append('wrong image mode')
    if job['pass'] not in ('plain', 'dumps'):
        return errors, invalid
    if cadence_changed(log):
        invalid.append(CADENCE_CHANGED)
    try:
        rows, _ = read_rows(d)
    except (OSError, csv.Error):
        rows = []
    if not rows:
        return errors + ['missing pairs.csv'], invalid
    if job['pass'] == 'plain':
        errors += [f'missing {n}' for n in ('profile.csv', 'tim.csv') if not (d / n).is_file()]
        if not errors and s.get('metric') == 'outline' and job['list']:
            display = classify(real_pairs(rows), shown(d))
            if any(display.get(a) in (None, 'late') for a in job['list']['must']):
                invalid.append('mandatory outline missing or late in plain pass')
    window = (job['list'] or {}).get('window') or ([ns(x) for x in s['window']] if 'window' in s else None)
    if window and (job['pass'] == 'plain' or job['pts']):
        bs = [int(r['b_ns']) for r in rows]
        if min(bs) > window[0] or max(bs) < window[1]:
            invalid.append(f'pairs {min(bs) / 1e9:.3f}-{max(bs) / 1e9:.3f} s miss the window '
                           f'{window[0] / 1e9:.3f}-{window[1] / 1e9:.3f} s')
    if job['pass'] == 'dumps':
        _, whole = dump_index(d)
        listed, must = {a for a, _ in job['list']['pairs']}, set(job['list']['must'])
        lost = sorted(must - whole)
        if lost:
            invalid.append('must pairs missing: ' + ', '.join(f'{a / 1e9:.3f}' for a in lost))
        rest = listed - must - whole
        if job['pts'] and len(rest) > max(1, len(listed) // 10):
            invalid.append(f'{len(rest)} of {len(listed)} listed pairs missing')
    return errors, invalid


def seed_cadence(job):
    # An asynchronous switch to dedup anchors the new timestamps at a different
    # picture on each play. Replay with this build's own persisted verdict.
    grao = seed_dir(job['sha256']) / 'grao'
    for verdict in (Path(job['dir']) / 'cache/rpv/grao').glob('*.cadence1'):
        grao.mkdir(parents=True, exist_ok=True)
        shutil.copy2(verdict, grao / verdict.name)


def finish(job):
    d = Path(job['dir'])
    cache = d / 'cache/rpv/vk-pipeline-cache.bin'
    seed = seed_dir(job['sha256'])
    seeded = seed / 'vk-pipeline-cache.bin'
    if job['pass'] == 'prime':
        if not cache.is_file():
            raise Harness('the priming run wrote no pipeline cache')
        if seed.exists():
            shutil.rmtree(seed)
        shutil.copytree(d / 'cache/rpv', seed)
    elif cache.is_file() and seeded.is_file() and cache.stat().st_size > seeded.stat().st_size:
        shutil.copy2(cache, seeded)  # keep pipelines a scene compiled late
    key = pass_key(job['scene'], job, job['pass'], job['list'])
    (d / 'collected.json').write_text(json.dumps(dict(key, models=job['models'], finished=time.time())))
    for old in d.parent.glob(d.name + '-*-*'):
        for raw in old.glob('diag/*.yuv'):
            raw.unlink()


def xid_latched():
    if any(p.exists() for p in XID_FILES):
        return True
    out = subprocess.run(['journalctl', '-k', '-b', '--no-pager', '-g', r'NVRM: Xid|Xid \('],
                         capture_output=True, text=True).stdout
    return 'xid' in out.lower()


def gpu_idle():
    out = subprocess.run(['nvidia-smi', '--query-gpu=utilization.gpu', '--format=csv,noheader,nounits'],
                         capture_output=True, text=True).stdout.strip()
    return out.isdigit() and int(out) < 25


def isolated(jobs_file):
    """Inside phase3-screen-guard: one isolated Hyprland at 165 Hz, the pending jobs in order.
    Exit: 0 all collected, 75 yield, 6 Xid, 4 no 165 Hz, 5 hung, 2 failed runs, 7 only invalid evidence."""
    def stop(*_):
        raise KeyboardInterrupt
    signal.signal(signal.SIGTERM, stop)
    jobs = json.loads(Path(jobs_file).read_text())
    if xid_latched():
        return 6
    if subprocess.run(['hypr-isolado', 'status'], capture_output=True).returncode == 0 or not gpu_idle():
        return 75
    up = subprocess.run(['hypr-isolado', 'up', '2560x1440', '--out', str(STORE / 'hi'), '--bind', str(STORE)],
                        env=dict(os.environ, HI_LOCK_WAIT='0'))
    if up.returncode:
        return 75
    failed, invalids = [], []
    try:
        hz = subprocess.run(['bash', '-c', HZ_SCRIPT], capture_output=True, text=True)
        if not re.search(r'2560x1440@16[456]', hz.stdout):
            print('165 Hz not set:', hz.stdout, hz.stderr, flush=True)
            return 4
        for job in jobs:
            if done(job):
                continue
            label = f"{job['name']} {job['pass']} ({Path(job['bin']).name})"
            broke = []
            for _ in range(ATTEMPTS):
                if xid_latched():
                    return 6
                prepare(job)
                timeout = str(int(job['scene']['duration']) + 90)
                ran = subprocess.run(['hypr-isolado', 'exec', '--', 'bash', str(Path(job['dir']) / 'run.sh')],
                                     env=dict(os.environ, HI_EXEC_TIMEOUT=timeout))
                if ran.returncode == 124:
                    print(label, 'hung past --duration', flush=True)
                    return 5  # the teardown below stops the player left inside the isolate
                errors, invalid = validate(job)
                if CADENCE_CHANGED in invalid:
                    seed_cadence(job)
                if not errors and not invalid:
                    finish(job)
                    print(label, 'collected', flush=True)
                    break
                d = Path(job['dir'])
                d.rename(d.with_name(f'{d.name}-invalid-{int(time.time())}'))
                print(label, 'rejected:', ', '.join(errors + invalid), flush=True)
                broke.append(bool(errors))
                time.sleep(2)
            else:
                (failed if any(broke) else invalids).append(label)
            time.sleep(2)
    except KeyboardInterrupt:
        return 75
    finally:
        # Own session: the guard's SIGKILL of this group must not cut the teardown short.
        subprocess.run(['hypr-isolado', 'down'], start_new_session=True)
    if failed:
        print(f'failed {ATTEMPTS} times:', ', '.join(failed), flush=True)
        return 2
    if invalids:
        print(f'invalid {ATTEMPTS} times:', ', '.join(invalids), flush=True)
        return 7
    return 0


SESSION_ERRORS = {6: 'GPU Xid latch: stop and tell Pedro; never clear the alert',
                  2: f'scenes failed in the player {ATTEMPTS} times; see their -invalid- folders',
                  4: 'the isolated Hyprland did not take 2560x1440 at 165 Hz',
                  5: 'the player hung past --duration; see the scene log'}


def collect(jobs, run_dir, deadline):
    """Play the pending jobs, waiting out yields until the deadline. 0 when all are collected, 75 when
    the deadline passed first."""
    while True:
        pending = [j for j in jobs if not done(j)]
        if not pending:
            return 0
        (run_dir / 'jobs.json').write_text(json.dumps(pending))
        code = subprocess.run([sys.executable, str(SCREEN_GUARD), sys.executable, str(Path(__file__).resolve()),
                               '_isolated', str(run_dir / 'jobs.json')], cwd=ROOT).returncode
        if code in SESSION_ERRORS:
            raise Harness(SESSION_ERRORS[code])
        if code == 7:
            raise Invalid(f'passes stayed invalid {ATTEMPTS} times; see their -invalid- folders')
        if code not in (0, 75):
            raise Harness(f'isolated session exited {code}')
        if code == 75:
            if time.time() > deadline:
                return 75
            left = sum(1 for j in jobs if not done(j))
            print(f'yielded; {left} runs left; next try in 2 min', flush=True)
            time.sleep(120)


def baseline_dir(baseline, scene):
    return STORE / 'baseline' / baseline['ident'] / f"{scene['name']}-{spec_key(scene)}"


def plan_runs(scenes, baseline, candidate, run_dir, lists):
    jobs, items = [prime_job(baseline), prime_job(candidate)], []
    for s in scenes:
        entry = frozen(lists, s)
        dumps = f'dumps-{list_key(entry)}' if entry else None
        dirs = {'baseline': baseline_dir(baseline, s), 'candidate': run_dir / 'scenes' / s['name']}
        item = {'scene': s, 'list': entry}
        for role, who in (('baseline', baseline), ('candidate', candidate)):
            item[role] = {'plain': str(dirs[role] / 'plain'), 'dumps': str(dirs[role] / dumps) if dumps else None}
            jobs.append(job_for(s, who, dirs[role] / 'plain', 'plain', entry))
            if entry:
                jobs.append(job_for(s, who, dirs[role] / dumps, 'dumps', entry))
        items.append(item)
    return jobs, items


def gather(args, scenes, deadline):
    """Collect every pass both builds need; freeze missing pair lists from the reference on the way.
    The run folder, or None after a yield past the deadline."""
    baseline = side(args.baseline or installed_baseline(), 'baseline', MODELS)
    if not baseline['pts']:
        raise Harness('the baseline cannot dump pairs by source time (RPV_INTERP_DUMP_PTS): pass --baseline '
                      "with a build that can, such as this branch's dist build")
    candidate = side(args.candidate or default_candidate(), 'candidate', args.candidate_models or MODELS)
    label = 'pick' if args.scenes else args.tier
    run_dir = Path(args.out or STORE / 'runs' / f"{label}-{candidate['ident']}-vs-{baseline['ident']}")
    run_dir.mkdir(parents=True, exist_ok=True)
    print('run:', run_dir, flush=True)
    for _ in range(3):
        lists, fresh = load_lists(), []
        for s in scenes:
            plain = baseline_dir(baseline, s) / 'plain'
            if not frozen(lists, s) and collected(plain, pass_key(s, baseline, 'plain', None)):
                lists[s['name']] = derive_list(s, plain, baseline['sha256'])
                fresh.append(s['name'])
        if fresh:
            save_lists(lists)
            print(f"froze the pairs of {', '.join(fresh)} in {PAIR_LISTS}: commit it", flush=True)
        jobs, items = plan_runs(scenes, baseline, candidate, run_dir, lists)
        if all(i['list'] for i in items) and all(done(j) for j in jobs):
            (run_dir / 'run.json').write_text(json.dumps({'tier': label, 'candidate': candidate,
                                                          'baseline': baseline, 'scenes': items}, indent=1))
            return run_dir
        if collect(jobs, run_dir, deadline) == 75:
            return None
    raise Harness('passes still missing after three rounds')


# ---------------------------------------------------------------- metrics (pure, on luma planes)

def shift(m, dx, dy):
    """out[y, x] = m[y + dy, x + dx], bilinear; wraps at the borders (callers mask them)."""
    x, y = math.floor(dx), math.floor(dy)
    a = np.roll(m, (-y, -x), (0, 1))
    ax = a + (np.roll(a, -1, 1) - a) * (dx - x)
    return ax + (np.roll(ax, -1, 0) - ax) * (dy - y)


def shift_clamped(m, dx, dy):
    """out[y, x] = m[y + dy, x + dx], bilinear, the coordinate clamped to the picture (motion_gpu.rs)."""
    h, w = m.shape
    x = np.clip(np.arange(w, dtype=np.float32) + np.float32(dx), 0, w - 1)
    y = np.clip(np.arange(h, dtype=np.float32) + np.float32(dy), 0, h - 1)
    x0, y0 = x.astype(np.int64), y.astype(np.int64)
    x1, y1 = np.minimum(x0 + 1, w - 1), np.minimum(y0 + 1, h - 1)
    fx, fy = x - x0, (y - y0)[:, None]
    rows = lambda yy: m[yy][:, x0] * (1 - fx) + m[yy][:, x1] * fx  # noqa: E731
    return rows(y0) * (1 - fy) + rows(y1) * fy


def inside(shape, dx, dy):
    """Where out = shift(m, dx, dy) samples inside m, away from the wrapped edge."""
    h, w = shape
    y, x = np.ogrid[:h, :w]
    return (x + dx >= 1) & (x + dx <= w - 2) & (y + dy >= 1) & (y + dy <= h - 2)


def interior(shape):
    h, w = shape
    keep = np.zeros(shape, bool)
    keep[4:h - 4, 12:w - 12] = True
    return keep


def border(shape, margin):
    h, w = shape
    keep = np.zeros(shape, bool)
    keep[margin:h - margin, margin:w - margin] = True
    return keep


def rust_round(x):
    """Rust's f32::round, as motion_gpu.rs uses it: halves away from zero."""
    return int(math.copysign(math.floor(abs(x) + .5), x))


def whole_shift(m, g):
    """out[y, x] = m[y + round(gy), x + round(gx)], wrapping."""
    return np.roll(m, (-rust_round(g[1]), -rust_round(g[0])), (0, 1))


def dilate(mask, r):
    """Box dilation by r pixels each way, clamped at the borders (no wrap)."""
    out = mask.copy()
    for axis in (0, 1):
        src = out.copy()
        n = src.shape[axis]
        for d in range(1, r + 1):
            if axis == 0:
                out[d:] |= src[:n - d]
                out[:n - d] |= src[d:]
            else:
                out[:, d:] |= src[:, :n - d]
                out[:, :n - d] |= src[:, d:]
    return out


def camera_views(a, b, s, g, sh):
    """a and b moved to fraction s by the camera step g plus the path shift sh (screen coordinates of
    the dumped in-between), and their valid area."""
    da, db = (-s * g[0] - sh[0], -s * g[1] - sh[1]), ((1 - s) * g[0] - sh[0], (1 - s) * g[1] - sh[1])
    valid = inside(a.shape, *da) & inside(a.shape, *db) & interior(a.shape)
    return shift(a, *da), shift(b, *db), valid


def roi_mask(shape, roi):
    if not roi:
        return np.ones(shape, bool)
    keep = np.zeros(shape, bool)
    keep[roi[0]:roi[1], roi[2]:roi[3]] = True
    return keep


def outline_count(a, b, v, s, g, sh, roi=None):
    """In-between pixels more than 40 from the nearer of a and b moved by their share of the camera
    (measure.py; screen coordinates, so it matches the Codex's 5,548 and 2,193 on the hand)."""
    l, r, valid = camera_views(a, b, s, g, sh)
    ref = l if s < .5 else r
    return int(((np.abs(v - ref) > 40) & valid & roi_mask(a.shape, roi)).sum())


def invented_count(a, b, v, s, g, sh):
    """Pixels more than 40 from every coherent guess: a or b, still, path-shifted or camera-moved."""
    l, r, valid = camera_views(a, b, s, g, sh)
    guesses = (a, b, shift(a, -sh[0], -sh[1]), shift(b, -sh[0], -sh[1]), l, r)
    error = np.min([np.abs(v - x) for x in guesses], axis=0)
    return int(((error > 40) & valid & inside(a.shape, -sh[0], -sh[1])).sum())


def credit_mask(a, b, g):
    """motion_gpu.rs credit_errors' credits: bright and still in both pictures where the camera does
    not carry a onto b, 16 px or more from the border."""
    return border(a.shape, 16) & (a > 188) & (b > 188) & (np.abs(a - b) < 10) & (np.abs(a - whole_shift(b, g)) > 40)


class Fixed:
    """What the reference fixes for one pair: pictures a and b, camera step g, and every region and mask
    derived from them, in the coordinates of a. A judged build only brings its in-betweens and their
    path shifts."""

    def __init__(self, a, b, g, verdict, frame=False):
        self.a, self.b, self.g = a, b, g
        self.eligible = verdict == 'Motion' and math.hypot(*g) >= 2
        self.credit = credit_mask(a, b, g) if self.eligible else np.zeros(a.shape, bool)
        self.credit_n = int(self.credit.sum())
        self.top_ab = np.maximum(a, b)
        rides = inside(a.shape, *g) & (np.abs(a - shift(b, *g)) < 6) & (np.abs(a - b) >= 15)
        self.views = {}
        for q in FRACTIONS:
            s = q / 4096
            l, r = shift(a, -s * g[0], -s * g[1]), shift(b, (1 - s) * g[0], (1 - s) * g[1])
            valid = inside(a.shape, -s * g[0], -s * g[1]) & inside(a.shape, (1 - s) * g[0], (1 - s) * g[1]) & \
                interior(a.shape)
            m, agree = (l + r) / 2, np.abs(l - r) < 6
            self.views[q] = {'l': l, 'r': r, 'm': m, 'valid': valid,
                             'top': np.maximum(self.top_ab, np.maximum(l, r)),
                             'moving': valid & rides & agree & (np.abs(l - a) >= 15),
                             'decidable': valid & agree & (np.abs(a - m) > 40)}
        if frame and self.credit_n:
            self.near8 = dilate(self.credit, 8)
            self.ghost_area = border(a.shape, 19) & dilate(self.credit, 3) & (a < 160) & (b < 160)
            scenery = border(a.shape, 16) & self.near8 & ~self.credit & (np.abs(a - whole_shift(b, g)) < 6) & \
                (np.abs(a - b) >= 15)
            self.frame_moving = {}
            for q in FRACTIONS:
                s = q / 4096
                cam, cam_b = shift_clamped(a, -s * g[0], -s * g[1]), shift_clamped(b, (1 - s) * g[0], (1 - s) * g[1])
                self.frame_moving[q] = scenery & (np.abs(cam - a) >= 15) & (np.abs(cam - cam_b) < 6)


def motion_counts(fixed, v0s, shifts):
    """Counts every scene shares, in the coordinates of a (v0: the in-between moved back by its path
    shift). flash: lighter by 40 than a, b and both camera views; stuck: scenery the camera carries
    that stays within 5 of a; stroke_lost: a credit stroke 40 off a; flicker: a pixel that stays with a,
    follows the camera, then stays again across 0.25, 0.5 and 0.75 (or the reverse)."""
    a = fixed.a
    out: dict = dict.fromkeys(('flash', 'stuck', 'stroke_lost', 'flicker'), 0)
    classes = []
    for q in FRACTIONS:
        f, v0 = fixed.views[q], v0s[q]
        ok = f['valid'] & inside(a.shape, *shifts[q])
        off_a, off_m = np.abs(v0 - a), np.abs(v0 - f['m'])
        out['flash'] += int((ok & (v0 - f['top'] > 40)).sum())
        out['stuck'] += int((ok & f['moving'] & (off_a <= 5)).sum())
        out['stroke_lost'] += int((fixed.credit & (off_a > 40)).sum())
        dec = ok & f['decidable']
        classes.append((dec & (off_a <= 15) & (off_m > 25), dec & (off_m <= 15) & (off_a > 25)))
    (s1, m1), (s2, m2), (s3, m3) = classes
    out['flicker'] = int(((s1 & m2 & s3) | (m1 & s2 & m3)).sum())
    return out


def credits_frame_counts(fixed, v0s, credit_min=2000):
    """motion_gpu.rs credit_errors on one pair (None when it skips it): err and ghost at 0.5, the most
    stroke pieces and the worst stuck fraction over 0.25, 0.5 and 0.75."""
    if not fixed.eligible or fixed.credit_n < credit_min:
        return None
    a, mid = fixed.a, v0s[2048]
    ghost_n = int(fixed.ghost_area.sum())
    spill = fixed.near8 & ~fixed.credit
    return {'err': float(np.abs(mid - a)[fixed.credit].mean()),
            'ghost': float(np.maximum(mid - fixed.top_ab, 0)[fixed.ghost_area].sum() / max(ghost_n, 1)),
            'pieces': max(int((spill & (v0s[q] - fixed.top_ab > 50)).sum()) for q in FRACTIONS),
            'stuck': max(float((fixed.frame_moving[q] & (np.abs(v0s[q] - a) <= 5)).sum())
                         / max(int(fixed.frame_moving[q].sum()), 1) for q in FRACTIONS)}


def credits_static_counts(a, b, v0, g, roi):
    """Bright points in a and b at the same spot that the camera does not explain (text on screen).
    less: the in-between loses more than 40 levels there; severe: it drops below 100."""
    y0, y1, x0, x1 = roi
    gx, gy = rust_round(g[0]), rust_round(g[1])
    h, w = a.shape
    if y0 + gy < 0 or y1 + gy > h or x0 + gx < 0 or x1 + gx > w:
        return None
    l, r, m = a[y0:y1, x0:x1], b[y0:y1, x0:x1], v0[y0:y1, x0:x1]
    moved = b[y0 + gy:y1 + gy, x0 + gx:x1 + gx]
    kept = (l > 188) & (r > 188) & (np.abs(l - r) < 10) & (np.abs(l - moved) > 40)
    less = kept & (l - m > 40)
    return {'eligible': int(kept.sum()), 'less': int(less.sum()), 'severe': int((less & (m < 100)).sum())}


def credits_roll_counts(a, b, v0, s, g):
    """Credits rolling straight up by k whole pixels a picture (k = 0: a still card): align a and b by
    the roll and check both in-between rows around each point. roll_lost: bright in both, dark in the
    in-between; roll_flash: the opposite. None for pairs that are not such a roll."""
    k = -rust_round(g[1])
    if rust_round(g[0]) != 0 or k < 0 or k > 60 or abs(g[1] + k) > .25:
        return None
    h = a.shape[0]
    lo, hi = math.floor(s * k), math.ceil(s * k)
    l, r = a[k:], b[:h - k]
    y, z = v0[k - hi:h - hi], v0[k - lo:h - lo]
    on, off = (l > 180) & (r > 180), (l < 40) & (r < 40)
    return {'on': int(on.sum()), 'roll_lost': int((on & (y < 100) & (z < 100)).sum()),
            'roll_flash': int((off & (y > 120) & (z > 120)).sum())}


def pair_counts(scene, fixed, views, is_must, in_roi_window):
    """Every count of one build's in-betweens of one pair, judged by what the reference fixed; and the
    scene's primary count per fraction (for the worst pair)."""
    a, b, g = fixed.a, fixed.b, fixed.g
    shifts = {q: sh for q, (_, sh) in views.items()}
    v0s = {q: shift(v, *sh) for q, (v, sh) in views.items()}
    out: dict = motion_counts(fixed, v0s, shifts)
    metric, primary = scene['metric'], {}
    if metric == 'outline':
        primary = {q: outline_count(a, b, v, q / 4096, g, sh, scene.get('roi')) for q, (v, sh) in views.items()}
        out['bad'] = sum(primary.values())
        if is_must:
            out['bad_must'], out['bad_must_mid'] = out['bad'], primary[2048]
    elif metric == 'credits_static' and in_roi_window:
        for q in FRACTIONS:
            found = credits_static_counts(a, b, v0s[q], g, scene['roi']) or {}
            for name, n in found.items():
                out[name] = out.get(name, 0) + n
            primary[q] = found.get('less', 0)
    elif metric == 'credits_roll':
        for q in FRACTIONS:
            found = credits_roll_counts(a, b, v0s[q], q / 4096, g) or {}
            for name, n in found.items():
                out[name] = out.get(name, 0) + n
            primary[q] = found.get('roll_lost', 0)
    elif metric == 'credits_frame':
        out['frame'] = credits_frame_counts(fixed, v0s, scene.get('credit_min', 2000))
        primary = {2048: out['frame']['pieces']} if out['frame'] else {}
    v, sh = views[2048]
    out['invented'] = invented_count(a, b, v, .5, g, sh)
    out['moved'] = int(not (np.array_equal(v, a) or np.array_equal(v, b)))
    if metric == 'invented':
        primary = {2048: out['invented']}
    elif metric == 'holds':
        primary = {2048: -out['moved']}  # an in-between that stopped moving is the worse one
    return out, primary


# ---------------------------------------------------------------- analysis

def luma(path, w, h):
    return np.fromfile(path, 'u1', count=w * h).reshape(h, w).astype(np.float32)


class Side:
    """One build's two passes of a scene, as the analysis reads them."""

    def __init__(self, dirs):
        self.plain, self.dumps = Path(dirs['plain']), Path(dirs['dumps'])
        rows, self.marks = read_rows(self.plain)
        self.ordered = rows
        self.rows = {int(r['b_ns']): r for r in rows}
        self.shown = classify(real_pairs(rows), shown(self.plain))
        drows, self.dump_marks = read_rows(self.dumps)
        self.dump_rows = {int(r['b_ns']): r for r in drows}
        self.diag = self.dumps / 'diag'
        self.dumped, self.recorded = dump_index(self.dumps)

    def plane(self, a, name, w, h):
        return luma(self.diag / f'{a}-{name}.yuv', w, h)

    def views(self, a, w, h):
        return {q: (self.plane(a, q, w, h), (float(self.dumped[(a, q)]['shift_x']),
                                              float(self.dumped[(a, q)]['shift_y']))) for q in FRACTIONS}


def camflow_stats(folder):
    found = re.findall(r'camflow_stats: (.*)', (Path(folder) / 'log').read_text(errors='replace'))
    return dict(re.findall(r'(\w+)=([\d.]+)', found[-1])) if found else {}


def floor_for(name, base):
    absolute, relative = FLOORS.get(name, (0, 0.0))
    return max(absolute, relative * base)


def gate(name, base, cand):
    """Pass when the candidate is no worse than the baseline plus its noise floor."""
    if name in NO_LESS:
        return cand >= base - floor_for(name, base)
    if name in CONTROL_ZERO:
        return cand <= floor_for(name, 0)
    return cand <= base + floor_for(name, base)


def frame_summary(found):
    """motion_gpu.rs credits_hold's aggregates over the pairs with credits."""
    if not found:
        return {'pairs': 0}
    stuck = sorted(p['stuck'] for p in found)
    return {'pairs': len(found), 'err_mean': float(np.mean([p['err'] for p in found])),
            'err_max': max(p['err'] for p in found), 'ghost_mean': float(np.mean([p['ghost'] for p in found])),
            'ghost_max': max(p['ghost'] for p in found), 'pieces_max': max(p['pieces'] for p in found),
            'stuck_median': stuck[len(stuck) // 2]}


def frame_gates(base, cand):
    if not base['pairs'] or not cand['pairs']:
        return {}
    gates = {}
    for k in ('err', 'ghost'):
        gates[k + '_mean'] = {'baseline': base[k + '_mean'], 'candidate': cand[k + '_mean'], 'floor': 1.5,
                              'ok': cand[k + '_mean'] <= base[k + '_mean'] + 1.5}
        gates[k + '_max'] = {'baseline': base[k + '_max'], 'candidate': cand[k + '_max'], 'floor': 2.5,
                             'ok': cand[k + '_max'] <= base[k + '_max'] + 2.5}
    gates['pieces_max'] = {'baseline': base['pieces_max'], 'candidate': cand['pieces_max'], 'floor': 10,
                           'ok': cand['pieces_max'] <= max(10, base['pieces_max'])}
    gates['stuck_median'] = {'baseline': base['stuck_median'], 'candidate': cand['stuck_median'], 'floor': .02,
                             'ok': cand['stuck_median'] <= max(.02, base['stuck_median'])}
    return gates


def analyze_scene(item):
    scene = item['scene']
    result = {'name': scene['name'], 'metric': scene['metric'], 'complaint': scene.get('complaint', '')}
    try:
        return analyze_pairs(item, result, Side(item['baseline']), Side(item['candidate']))
    except Exception as error:  # one broken scene must not hide the others' verdicts
        import traceback
        return dict(result, verdict='error', error=f'{type(error).__name__}: {error}',
                    traceback=traceback.format_exc())


def source_control(scene, entry, ref, cand):
    """For a stationary camera, prove the source decisions even when there is no picture to dump."""
    hold = 'held_pairs' in scene
    count = scene.get('held_pairs', scene.get('source_pairs'))
    lo, hi = entry['window']
    if count <= 0 or hold == bool(entry['pairs']):
        raise Invalid('unexpected control pair list')
    expected = None
    active, built = [], []
    for side in (ref, cand):
        if not side.marks or not side.dump_marks:
            raise Invalid('missing CamFlow trace')
        active.append(0)
        built.append(0)
        for folder, rows in ((side.plain, side.ordered), (side.dumps, side.dump_rows.values())):
            pairs = [(a, b, r) for a, b, r in real_pairs(rows) if lo <= a < hi]
            times = [(a, b) for a, b, _ in pairs]
            if len(times) != count or (expected is not None and times != expected):
                raise Invalid('incomplete or different source timestamps')
            expected = times
            states = classify(pairs, shown(folder, (times[0][0], times[-1][1])))
            if len(states) != count or 'late' in states.values():
                raise Invalid('incomplete display trace')
            active[-1] += sum(r['camflow'] != '0' for _, _, r in pairs)
            built[-1] += sum(v == 'built' for v in states.values())
        # A sampled pair can be held during both dump runs. Only a documented
        # hold on both sides justifies the absence of its three pictures.
        for a, b in entry['pairs']:
            if (a, b) not in times or (a in ref.recorded) != (a in cand.recorded):
                raise Invalid('different control samples')
            if a not in side.recorded and (states[a] != 'held' or any((a, q) in side.dumped for q in FRACTIONS)):
                raise Invalid('missing control picture without a hold')
            if a in side.recorded:
                for q in FRACTIONS:
                    row = side.dumped[a, q]
                    if row.get('camflow') != '0' or int(row['b_ns']) != b:
                        raise Invalid('unexpected control dump path or timestamp')
        if hold and any(lo <= a < hi for a, _ in side.dumped):
            raise Invalid('unexpected dump in hold-only window')
    checks = {'camflow_active': active}
    if hold:
        checks['not_held'] = built
    if any(v[0] for v in checks.values()):
        raise Invalid('reference is not a stationary camera control')
    return {k: dict(baseline=0, candidate=v[1], floor=0, ok=not v[1]) for k, v in checks.items()}


def analyze_pairs(item, result, ref, cand):
    scene, entry = item['scene'], item['list']
    metric, primary_name = scene['metric'], PRIMARY[scene['metric']]
    must = set(entry['must'])
    if entry['worst'] is not None:
        must.add(entry['worst'])
    if not must <= (ref.recorded & cand.recorded):
        return dict(result, verdict='invalid', invalid='mandatory pair missing from dumps')
    if entry['must']:
        for side in (ref, cand):
            for folder in (side.plain, side.dumps):
                stats = [line for line in (folder / 'log').read_text(errors='replace').splitlines()
                         if 'stats interp ' in line]
                if not picture_active(scene['profile'], stats):
                    return dict(result, verdict='invalid', invalid=f"wrong image mode in {folder}")
    gates = {}
    if metric == 'control' and ('held_pairs' in scene or 'source_pairs' in scene):
        try:
            gates = source_control(scene, entry, ref, cand)
        except (Invalid, FileNotFoundError) as error:
            return dict(result, verdict='invalid', invalid=str(error))
        if 'held_pairs' in scene:
            _, _, dec = decisions(entry['window'], ref, cand)
            gates['analysis_changed'] = dict(baseline=0, candidate=dec['analysis_changed'],
                                             floor=0, ok=not dec['analysis_changed'])
            return dict(result, verdict='pass' if all(g['ok'] for g in gates.values()) else 'regression',
                        gates=gates, decisions=dec, held_pairs=scene['held_pairs'], pairs={'both': 0})
    if metric == 'outline' and any(side.shown.get(a) in (None, 'late') for side in (ref, cand) for a in must):
        return dict(result, verdict='invalid', invalid='mandatory outline missing or late in plain pass')
    roi_window = [ns(x) for x in scene['roi_window']] if 'roi_window' in scene else None
    per = {'baseline': {}, 'candidate': {}}
    prim = {'baseline': {}, 'candidate': {}}
    extra = dict.fromkeys(('changed', 'pairs_changed', 'path_differs', 'sh_differs', 'unjudged'), 0)
    changed_at = {}
    for a, b in map(tuple, entry['pairs']):
        if any(side.dumped[a, q].get('b_ns') != str(b)
               for side in (ref, cand) if a in side.recorded for q in FRACTIONS):
            return dict(result, verdict='invalid', invalid=f'different source end timestamp at {a / 1e9:.3f} s')
        if a not in ref.recorded:
            continue
        judge = ref.rows.get(b) or ref.dump_rows.get(b)
        if judge is None:
            extra['unjudged'] += 1
            continue
        row = ref.dumped[(a, 2048)]
        w, h = int(row['w']), int(row['h'])
        g = (float(judge['gx']), float(judge['gy']))
        A, B = ref.plane(a, 'a', w, h), ref.plane(a, 'b', w, h)
        fixed = Fixed(A, B, g, judge['verdict'], frame=metric == 'credits_frame')
        in_roi = roi_window is None or roi_window[0] <= a < roi_window[1]
        sides = [('baseline', ref)]
        if a in cand.recorded:
            if (cand.dumped[(a, 2048)]['w'], cand.dumped[(a, 2048)]['h']) != (row['w'], row['h']) or not all(
                    filecmp.cmp(ref.diag / f'{a}-{n}.yuv', cand.diag / f'{a}-{n}.yuv', shallow=False)
                    for n in ('a', 'b')):
                return dict(result, verdict='error',
                            error=f'the candidate decoded other pictures a and b at {a / 1e9:.3f} s')
            sides.append(('candidate', cand))
        views = {who: s.views(a, w, h) for who, s in sides}
        for who, _ in sides:
            per[who][a], prim[who][a] = pair_counts(scene, fixed, views[who], a in must, in_roi)
        if len(sides) < 2:
            continue
        for q in FRACTIONS:
            dsh = [abs(views['baseline'][q][1][k] - views['candidate'][q][1][k]) for k in (0, 1)]
            extra['sh_differs'] += max(dsh) > .25
        if metric == 'control' and judge.get('camflow', '0') == '0':
            if not same_analysis(ref.dump_rows.get(b), cand.dump_rows.get(b), ref.dump_marks and cand.dump_marks):
                extra['path_differs'] += 1  # the dumped pair took another analysis: no identity to check
                continue
            for q in FRACTIONS:
                rr, rc = ref.dumped[(a, q)], cand.dumped[(a, q)]
                if any(rr[k] != rc[k] for k in ('shift_x', 'shift_y', 'taps_a', 'taps_b')):
                    extra['path_differs'] += 1
                    continue
                n = int((np.abs(views['candidate'][q][0] - views['baseline'][q][0]) > 2).sum())
                changed_at[a] = changed_at.get(a, 0) + n
            extra['changed'] += changed_at.get(a, 0)
            extra['pairs_changed'] += changed_at.get(a, 0) > 0
    if must - per['candidate'].keys():
        return dict(result, verdict='invalid', invalid='mandatory pair not judged')
    both = sorted(per['candidate'])
    result['pairs'] = {'listed': len(entry['pairs']), 'baseline': len(per['baseline']),
                       'candidate': len(both), 'both': len(both)}
    if not both:
        return dict(result, verdict='invalid', invalid='no listed pair reached both builds')
    totals = {}
    for who in per:
        totals[who] = {}
        for a in both:
            for name, n in per[who][a].items():
                if name != 'frame':
                    totals[who][name] = totals[who].get(name, 0) + n
    base_dec, cand_dec, dec = decisions(entry['window'], ref, cand)
    totals['baseline'].update(base_dec)
    totals['candidate'].update(cand_dec)
    if metric == 'credits_roll':
        end = ns(scene['roll_end'])
        for who, side in (('baseline', ref), ('candidate', cand)):
            totals[who].update(roll_motion(side.ordered, scene['roll_gy'], end),
                               built_after_end=built_after(side.shown, entry['window'], end))
    if 'source_pairs' in scene and any(extra[k] for k in ('path_differs', 'sh_differs', 'unjudged')):
        return dict(result, verdict='invalid', invalid='unmatched control picture')
    if metric == 'outline' and must:
        # A gain at one instant cannot pay for a new broken finger at another.
        growth = sum(max(0, prim['candidate'][a][q] - prim['baseline'][a][q]) for a in must for q in FRACTIONS)
        held = sum(ref.shown[a] == 'built' and cand.shown[a] == 'held' for a in must)
        # Pixel equality alone cannot prove Camera actually ran in this picture mode.
        missing = sum(cand.rows.get(b, {}).get('camflow') != '1' or
                      cand.dump_rows.get(b, {}).get('camflow') != '1' or
                      any(cand.dumped[a, q].get('camflow') != '1' for q in FRACTIONS)
                      for a, b in entry['pairs'] if a in entry['must'])
        for name, n in [('bad_must_growth', growth), ('held_must', held), ('camflow_missing', missing)]:
            gates[name] = {'baseline': 0, 'candidate': n, 'floor': 0, 'ok': n == 0}
    for name in dict.fromkeys([*NO_MORE, *SCENE_NO_MORE.get(metric, ()), *NO_LESS]):
        if name in totals['baseline'] or name in totals['candidate']:
            b, c = totals['baseline'].get(name, 0), totals['candidate'].get(name, 0)
            gates[name] = {'baseline': b, 'candidate': c, 'floor': floor_for(name, b), 'ok': gate(name, b, c)}
    if metric == 'control':
        found = dict(extra, **dec)
        for name in CONTROL_ZERO:
            gates[name] = {'baseline': 0, 'candidate': found[name], 'floor': floor_for(name, 0),
                           'ok': gate(name, 0, found[name])}
    frames = {}
    if metric == 'credits_frame':
        frames = {who: frame_summary([per[who][a]['frame'] for a in both if per[who][a]['frame']]) for who in per}
        gates.update(frame_gates(frames['baseline'], frames['candidate']))
    if metric == 'control':
        score = lambda a: changed_at.get(a, 0)  # noqa: E731
    else:
        score = lambda a: sum(prim['candidate'][a].values()) - sum(prim['baseline'][a].values())  # noqa: E731
    worst = max(both, key=score)
    invalid = None
    for who, s in (('reference', ref), ('candidate', cand)):
        bs = list(s.rows) or [0]
        if min(bs) > entry['window'][0] or max(bs) < entry['window'][1]:
            invalid = f"the {who}'s plain pass does not cover the window"
    if metric == 'credits_frame' and frames['baseline']['pairs'] < 5:
        invalid = f"only {frames['baseline']['pairs']} pan pairs with credits (5 needed)"
    if primary_name in REFERENCE_WORST and prim['baseline']:
        top = max(prim['baseline'], key=lambda a: sum(prim['baseline'][a].values()))
        if sum(prim['baseline'][top].values()) > 0 and top not in cand.recorded:
            invalid = f"the reference's worst pair at {top / 1e9:.3f} s is missing in the candidate"
    crops = Path(item['out']) / 'crops'
    crops.mkdir(parents=True, exist_ok=True)
    shown_pairs = [('worst', worst)] + ([('manifest', entry['worst'])] if entry['worst'] in both and
                                         entry['worst'] != worst else [])
    figures = []
    for why, a in shown_pairs:
        q = max(FRACTIONS, key=lambda q: prim['candidate'][a].get(q, 0) - prim['baseline'][a].get(q, 0))
        row = ref.dumped[(a, q)]
        figures.append({'why': why, 'a_ns': a, 'q12': q,
                        'crop': save_crop(scene, a, q, int(row['w']), int(row['h']), cand.diag, ref.diag, crops)})
    regressed = not all(g['ok'] for g in gates.values())
    verdict = 'regression' if regressed else 'invalid' if invalid else 'pass'
    result.update(baseline=totals['baseline'], candidate=totals['candidate'], gates=gates, decisions=dec,
                  extra=extra, frames=frames, verdict=verdict, worst=figures,
                  camflow={'baseline': camflow_stats(ref.plain), 'candidate': camflow_stats(cand.plain)})
    if invalid:
        result['invalid'] = invalid
    return result


def yuv_rgb(path, w, h):
    raw = np.fromfile(path, 'u1')
    cw, ch = (w + 1) // 2, (h + 1) // 2
    y = (raw[:w * h].reshape(h, w).astype(np.float32) - 16) * 1.164
    u, v = ((raw[w * h + i * cw * ch:w * h + (i + 1) * cw * ch].reshape(ch, cw).repeat(2, 0).repeat(2, 1)[:h, :w]
             .astype(np.float32) - 128) for i in (0, 1))
    k = (1.793, .213, .533, 2.112) if h >= 720 else (1.596, .392, .813, 2.017)  # BT.709 or BT.601
    rgb = np.dstack([y + k[0] * v, y - k[1] * u - k[2] * v, y + k[3] * u])
    return np.clip(rgb, 0, 255).astype(np.uint8)


def save_crop(scene, a, q, w, h, cdiag, bdiag, out):
    """a | baseline in-between | candidate in-between | b, around the largest difference, 2x."""
    from PIL import Image
    pics = [yuv_rgb(p, w, h) for p in (bdiag / f'{a}-a.yuv', bdiag / f'{a}-{q}.yuv', cdiag / f'{a}-{q}.yuv',
                                       bdiag / f'{a}-b.yuv')]
    if scene.get('roi'):
        y0, y1, x0, x1 = scene['roi']
    else:
        cw, ch = w // 3, h // 3
        diff = np.abs(pics[1].astype(np.int16) - pics[2]).sum(2)
        blocks = diff[:h // 16 * 16, :w // 16 * 16].reshape(h // 16, 16, w // 16, 16).sum((1, 3))
        by, bx = np.unravel_index(blocks.argmax(), blocks.shape) if blocks.max() else (h // 32, w // 32)
        y0 = min(max(by * 16 + 8 - ch // 2, 0), h - ch)
        x0 = min(max(bx * 16 + 8 - cw // 2, 0), w - cw)
        y1, x1 = y0 + ch, x0 + cw
    gap = np.full((y1 - y0, 4, 3), 255, np.uint8)
    strip = np.hstack([x for p in pics for x in (p[y0:y1, x0:x1], gap)][:-1])
    image = Image.fromarray(strip)
    name = f"{scene['name']}-{a // MS}-{q}.png"
    image.resize((image.width * 2, image.height * 2), Image.Resampling.NEAREST).save(out / name)
    return 'crops/' + name


def timing_counts(folder):
    with open(Path(folder) / 'tim.csv') as f:
        rows = [r for r in csv.DictReader(f) if int(r['source_pts_us']) > 0 and int(r['actual_ns']) > 0]
    t = np.array([int(r['actual_ns']) for r in rows], dtype=np.float64) * 1e-6
    if len(t) < 2:
        return {'intervals': 0, 'over_9ms': 0, 'over_15ms': 0, 'p99_ms': 0.0}
    dt = np.diff(t)
    after = dt[(t[1:] - t[0]) > 1000]
    return {'intervals': int(len(after)), 'over_9ms': int((after > 9).sum()), 'over_15ms': int((after > 15).sum()),
            'p99_ms': round(float(np.percentile(after, 99)), 3) if len(after) else 0.0}


def number(v):
    return f'{v:.2f}' if isinstance(v, float) else str(v)


def page(report, out):
    rows, figures = [], []
    for s in report['scenes']:
        gates = s.get('gates', {})
        cells = ' '.join(f"{n} {number(g['baseline'])}→{number(g['candidate'])}" for n, g in gates.items())
        note = s.get('error') or s.get('invalid') or ''
        rows.append(f"<tr class={s['verdict']}><td>{s['name']}</td><td>{s.get('pairs', {}).get('both', '')}</td>"
                    f"<td>{html.escape(cells)}</td><td>{s['verdict']} {html.escape(note)}</td></tr>")
        for wst in s.get('worst', []):
            figures.append(f"<figure><figcaption>{s['name']} · {wst['a_ns'] / 1e9:.3f} s · q{wst['q12']}"
                           f"</figcaption><a href='{wst['crop']}'><img src='{wst['crop']}'></a></figure>")
    (Path(out) / 'index.html').write_text(f"""<!DOCTYPE html><html lang=pt-BR><meta charset=utf-8>
<title>CamFlow: cenas</title><style>body{{font:15px system-ui;margin:24px;background:#111;color:#eee}}
table{{border-collapse:collapse}}td{{padding:4px 12px;border-bottom:1px solid #333}}
.regression td{{color:#ff8a80}}.error td,.invalid td{{color:#ffd180}}img{{max-width:100%;image-rendering:pixelated}}
figure{{margin:24px 0}}figcaption{{margin-bottom:6px;color:#aaa}}</style>
<h1>{report['verdict']}</h1><p>a · antes · depois · b</p>
<table>{''.join(rows)}</table>{''.join(figures)}</html>""")


VERDICT_ORDER = ('error', 'regression', 'invalid', 'pass')
EXIT = {'pass': 0, 'regression': 1, 'invalid': 3, 'error': 2}


def analyze(run_dir, keep_dumps=False):
    run_dir = Path(run_dir)
    run = json.loads((run_dir / 'run.json').read_text())
    items = [dict(i, out=str(run_dir)) for i in run['scenes']]
    for i in items:
        for role in ('baseline', 'candidate'):
            for kind in ('plain', 'dumps'):
                d = i[role][kind]
                if not d or not collected(d, pass_key(i['scene'], run[role], kind, i['list'])):
                    raise Harness(f'{d} has no matching collection for this run')
    with ProcessPoolExecutor(3, mp_context=multiprocessing.get_context('fork')) as pool:
        scenes = list(pool.map(analyze_scene, items))
    verdicts = {s['verdict'] for s in scenes}
    report = {'tier': run['tier'], 'candidate': {'sha256': run['candidate']['sha256'],
                                                 'models': run['candidate']['models_sha256'],
                                                 'dumps_by_time': run['candidate']['pts']},
              'baseline': {'sha256': run['baseline']['sha256'], 'models': run['baseline']['models_sha256']},
              'scenes': scenes, 'verdict': next(v for v in VERDICT_ORDER if v in verdicts or v == 'pass')}
    (run_dir / 'report.json').write_text(json.dumps(report, indent=1))
    page(report, run_dir)
    if not keep_dumps:
        for i in items:
            d = Path(i['candidate']['dumps'])
            for raw in d.glob('diag/*.yuv'):
                raw.unlink()
            (d / 'pruned').write_text('raw dumps deleted after analysis\n')
    return EXIT[report['verdict']]


def summary(run_dir):
    report = json.loads((Path(run_dir) / 'report.json').read_text())
    for s in report['scenes']:
        cells = ', '.join(f"{n} {number(g['baseline'])}→{number(g['candidate'])}" for n, g in s.get('gates', {}).items()
                          if not g['ok'] or g['baseline'] or g['candidate'])
        note = s.get('error') or s.get('invalid') or ''
        print(f"{s['name']:<30} {s['verdict']:<10} pares {s.get('pairs', {}).get('both', 0):>4}  {cells} {note}")
    print('verdict:', report['verdict'], '·', Path(run_dir) / 'index.html')


def guarded_analyze(run_dir, keep_dumps, deadline):
    while True:
        command = [sys.executable, str(CPU_GUARD), '--heavy', '--', sys.executable, str(Path(__file__).resolve()),
                   'analyze', str(run_dir), *(['--keep-dumps'] if keep_dumps else [])]
        code = subprocess.run(command, cwd=ROOT).returncode
        if code != 75 or time.time() > deadline:
            return code
        print('analysis yielded; next try in 1 min', flush=True)
        time.sleep(60)


def timing(args):
    scenes = load_scenes('timing')
    candidate = side(args.candidate or default_candidate(), 'candidate', args.candidate_models or MODELS)
    run_dir = STORE / 'runs' / f"timing-{candidate['ident']}-{time.strftime('%Y%m%d-%H%M%S')}"
    run_dir.mkdir(parents=True)
    jobs = [prime_job(candidate)] + [job_for(s, candidate, run_dir / 'scenes' / s['name'], 'timing')
                                     for s in scenes]
    if collect(jobs, run_dir, time.time() + args.max_wait * 3600) == 75:
        return 75
    results = [dict(name=s['name'], **timing_counts(run_dir / 'scenes' / s['name'])) for s in scenes]
    for r in results:
        r['verdict'] = 'pass' if r['over_9ms'] == 0 and r['intervals'] > 0 else 'regression'
        print(f"{r['name']:<16} {r['verdict']:<10} intervalos {r['intervals']} acima de 9 ms {r['over_9ms']}"
              f" acima de 15 ms {r['over_15ms']} p99 {r['p99_ms']} ms")
    verdict = 'pass' if all(r['verdict'] == 'pass' for r in results) else 'regression'
    (run_dir / 'report.json').write_text(json.dumps({'candidate': candidate['sha256'], 'scenes': results,
                                                     'verdict': verdict}, indent=1))
    return 0 if verdict == 'pass' else 1


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    sub = parser.add_subparsers(dest='command', required=True)
    for name in ('check', 'run', 'timing'):
        p = sub.add_parser(name)
        p.add_argument('--candidate')
        p.add_argument('--candidate-models')
        p.add_argument('--max-wait', type=float, default=12, help='hours to keep retrying after yields')
        if name != 'timing':
            p.add_argument('--baseline')
            p.add_argument('--tier', choices=tuple(t for t in TIERS if t != 'timing'), default='quick')
            p.add_argument('--scenes')
            p.add_argument('--out')
            p.add_argument('--keep-dumps', action='store_true')
    p = sub.add_parser('analyze')
    p.add_argument('run_dir')
    p.add_argument('--keep-dumps', action='store_true')
    p = sub.add_parser('_isolated')
    p.add_argument('jobs')
    args = parser.parse_args(argv)
    try:
        if args.command == '_isolated':
            return isolated(args.jobs)
        if args.command == 'analyze':
            code = analyze(args.run_dir, args.keep_dumps)
            summary(args.run_dir)
            return code
        if not SCREEN_GUARD.is_file() or not shutil.which('hypr-isolado'):
            raise Harness('phase3-screen-guard.py or hypr-isolado is missing')
        if args.command == 'timing':
            return timing(args)
        scenes = load_scenes(args.tier, args.scenes)
        if any(s['metric'] == 'timing' for s in scenes):
            raise Harness('timing scenes run with the timing command')
        missing = sorted({s['video'] for s in scenes if not Path(s['video']).is_file()})
        if missing:
            raise Harness(f'videos not found: {missing}')
        deadline = time.time() + args.max_wait * 3600
        run_dir = gather(args, scenes, deadline)
        if run_dir is None:
            return 75
        if args.command == 'run':
            return 0
        code = guarded_analyze(run_dir, args.keep_dumps, deadline)
        if (run_dir / 'report.json').is_file() and code in EXIT.values():
            summary(run_dir)
        return code
    except Invalid as error:
        print('camflow-regression: invalid proof:', error, file=sys.stderr)
        return 3
    except Harness as error:
        print('camflow-regression:', error, file=sys.stderr)
        return 2


if __name__ == '__main__':
    sys.exit(main())
