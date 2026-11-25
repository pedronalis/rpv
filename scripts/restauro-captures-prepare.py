#!/usr/bin/env python3
"""Decode exact native-probe PTS from read-only media for the GPU capture oracle.

Run through cpu.sh. Private paths, raw pictures and manifests stay in target/.
"""
import csv
from fractions import Fraction
import json
from pathlib import Path
import re
import subprocess
import sys

FFMPEG = '/home/linuxbrew/.linuxbrew/bin/ffmpeg'
FFPROBE = '/home/linuxbrew/.linuxbrew/bin/ffprobe'


def contour(path, seconds, slug, crop_x, crop_y, grain=None):
    """Decode one frame of any file at `seconds` for the contour off/on engine dump.

    Writes target/restauro2/contour/<slug>.yuv and appends to manifest.json there.
    Run through cpu.sh, never while Pedro is watching.
    """
    out = Path('target/restauro2/contour')
    out.mkdir(parents=True, exist_ok=True)
    info = json.loads(subprocess.check_output([
        FFPROBE, '-v', 'error', '-select_streams', 'v:0',
        '-show_entries', 'stream=width,height,pix_fmt', '-of', 'json', path], text=True))['streams'][0]
    assert info['pix_fmt'] in ['yuv420p', 'yuv420p10le'], info['pix_fmt']
    depth = 10 if info['pix_fmt'] == 'yuv420p10le' else 8
    width, height = info['width'], info['height']
    raw = out / (slug + '.yuv')
    subprocess.run([FFMPEG, '-v', 'error', '-y', '-threads', '2', '-ss', str(seconds), '-i', path,
                    '-map', '0:v:0', '-frames:v', '1', '-pix_fmt', 'p010le' if depth == 10 else 'nv12',
                    '-f', 'rawvideo', str(raw)], check=True)
    assert raw.stat().st_size == (width*height + 2*((width+1)//2)*((height+1)//2))*(1 if depth == 8 else 2)
    manifest = out / 'manifest.json'
    entries = [e for e in (json.loads(manifest.read_text()) if manifest.exists() else []) if e['slug'] != slug]
    entries.append(dict(slug=slug, seconds=seconds, width=width, height=height, depth=depth, raw=str(raw),
                        crop=[crop_x, crop_y], grain_model=grain))
    manifest.write_text(json.dumps(entries, indent=2)+'\n')


def main():
    root = Path('target/restauro')
    out = root / 'candidates'
    out.mkdir(exist_ok=True)
    manifest = []
    for item in json.loads((root / 'library/summary.json').read_text()):
        if item['label'] not in ['Arion', 'Videodrome', 'The Third Man (remux)']:
            continue
        slug = {'Arion': 'arion', 'Videodrome': 'videodrome', 'The Third Man (remux)': 'the-third-man'}[item['label']]
        info = json.loads(subprocess.check_output([
            FFPROBE, '-v', 'error', '-select_streams', 'v:0',
            '-show_entries', 'stream=width,height,pix_fmt,time_base,r_frame_rate,color_space,color_transfer,color_primaries,chroma_location',
            '-of', 'json', item['path']], text=True))['streams'][0]
        assert info['pix_fmt'] in ['yuv420p', 'yuv420p10le']
        depth = 10 if info['pix_fmt'] == 'yuv420p10le' else 8
        timebase = Fraction(info['time_base'])
        rows = list(csv.DictReader((root / 'library' / item['csv']).open()))
        for window in range(1, 8):
            row = next(r for r in rows if int(r['window']) == window)
            pts = int(row['pts'])
            seconds = float(pts * timebase)
            name = f'{slug}-{window}'
            raw = out / (name + '.yuv')
            log = out / (name + '.log')
            args = [FFMPEG, '-v', 'info', '-y', '-threads', '2',
                    '-ss', str(max(0.0, seconds - 2.0)), '-copyts', '-i', item['path'], '-map', '0:v:0',
                    '-vf', f'select=gte(t\\,{seconds - 0.00001:.9f}),showinfo', '-frames:v', '1',
                    '-pix_fmt', 'p010le' if depth == 10 else 'nv12', '-f', 'rawvideo', str(raw)]
            result = subprocess.run(args, capture_output=True, text=True)
            log.write_text(result.stderr)
            result.check_returncode()
            shown = re.search(r'n:\s*0\s+pts:\s*(-?\d+)\s+pts_time:', result.stderr)
            assert shown and int(shown[1]) == pts, (name, 'decode/probe PTS mismatch')
            width, height = info['width'], info['height']
            assert raw.stat().st_size == (width*height + 2*((width+1)//2)*((height+1)//2))*(1 if depth == 8 else 2)
            subprocess.run([FFMPEG, '-v', 'error', '-y', '-threads', '1',
                            '-f', 'rawvideo', '-pixel_format', 'p010le' if depth == 10 else 'nv12',
                            '-video_size', f'{width}x{height}', '-i', str(raw), '-frames:v', '1',
                            '-vf', 'scale=512:-1', str(out / (name + '.png'))], check=True)
            entry = dict(film=item['label'], slug=slug, window=window, seconds=seconds, pts=pts,
                         frame_index=round(pts*timebase*Fraction(info['r_frame_rate'])), time_base=info['time_base'],
                         width=width, height=height, depth=depth, step=float(row['step']),
                         codec=item['codec'], smoothed_force=float(row['smoothed_force']), raw=str(raw),
                         software_decoder='FFmpeg, no hwaccel', metadata=info,
                         grain_model=({'arion': 'target/restauro/grain/0.grain', 'videodrome':'target/restauro/grain/1.grain'}.get(slug)))
            manifest.append(entry)
            print(name, seconds, 'step', entry['step'], 'force', entry['smoothed_force'], flush=True)
            (out / 'manifest.json').write_text(json.dumps(manifest, indent=2)+'\n')


if __name__ == '__main__':
    if sys.argv[1:2] == ['--contour']:
        # --contour FILE SECONDS SLUG [CROP_X CROP_Y [GRAIN_MODEL]]
        a = sys.argv[2:]
        contour(a[0], float(a[1]), a[2], int(a[3]) if len(a) > 3 else 960, int(a[4]) if len(a) > 4 else 540,
                a[5] if len(a) > 5 else None)
    else:
        main()
