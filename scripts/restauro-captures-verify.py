#!/usr/bin/env python3
"""Verify all real shader crops, exact output coordinates, PTS and model metadata.

Run through cpu.sh after placa.sh run. No library file is modified or exported.
"""
import hashlib
import html
import json
from pathlib import Path
import re
import struct
import zlib


def rgba_png(path):
    data = path.read_bytes()
    assert data[:8] == b'\x89PNG\r\n\x1a\n', path
    pos = 8
    compressed = b''
    dimensions = None
    ended = False
    while pos < len(data):
        size = struct.unpack_from('>I', data, pos)[0]
        kind = data[pos+4:pos+8]
        body = data[pos+8:pos+8+size]
        crc = struct.unpack_from('>I', data, pos+8+size)[0]
        assert zlib.crc32(kind+body) == crc, (path, 'CRC', kind)
        if kind == b'IHDR':
            dimensions = struct.unpack('>IIBBBBB', body)
            assert dimensions == (640, 360, 8, 6, 0, 0, 0), (path, dimensions)
        if kind == b'IDAT':
            compressed += body
        if kind == b'IEND':
            assert size == 0
            ended = True
        pos += size + 12
    assert ended and dimensions and pos == len(data), path
    scan = zlib.decompress(compressed)
    stride = 640*4+1
    assert len(scan) == stride*360, path
    assert all(scan[y*stride] == 0 for y in range(360)), (path, 'unexpected PNG filter')
    return b''.join(scan[y*stride+1:(y+1)*stride] for y in range(360))


def main():
    root = Path('target/restauro')
    folder = root / 'capturas'
    scenes = json.loads((folder / 'indice.json').read_text())
    assert len(scenes) == 9
    assert {(r['slug'], r['scene']) for r in scenes} == {(f, s) for f in ['arion', 'videodrome', 'the-third-man'] for s in ['escura', 'borda', 'textura']}
    expected = set()
    report = []
    for row in scenes:
        assert row['output'] == [2560, 1440] and row['crop_size'] == [640, 360]
        assert row['software_decoder'] == 'FFmpeg, no hwaccel'
        assert row['depth'] in (8, 10) and row['step'] > 0
        assert row['grain_ramp'] == 1.0 and 'grain_measured' in row
        assert row['metadata'].get('color_transfer', 'unknown') not in ('smpte2084', 'arib-std-b67')
        raw = Path(row['raw'])
        log = raw.with_suffix('.log').read_text()
        pts = re.search(r'n:\s*0\s+pts:\s*(-?\d+)\s+pts_time:', log)
        assert pts and int(pts[1]) == row['pts']
        assert 'restore_gpu production Vulkan shader' in row['renderer']
        x, y = row['crop']
        pair = []
        hashes = {}
        for version in row['versions']:
            mode = 'ligado' if version['on'] else 'desligado'
            name = f"{row['slug']}-{row['scene']}-{mode}.png"
            assert version['file'] == name
            expected.add(name)
            pixels = rgba_png(folder / name)
            full = (root / 'full' / name.replace('.png', '.rgba')).read_bytes()
            assert len(full) == 2560*1440*4
            crop = b''.join(full[(v*2560+x)*4:(v*2560+x+640)*4] for v in range(y, y+360))
            assert pixels == crop, (name, 'not an exact 1:1 output crop')
            assert all(pixels[i] == 255 for i in range(3, len(pixels), 4))
            if row['slug'] == 'the-third-man':
                assert row['smoothed_force'] == 0.0 and version['clean_strength'] == 0.0
            elif version['on']:
                assert version['clean_strength'] > 0.0
            pair.append(pixels)
            hashes[name] = hashlib.sha256((folder / name).read_bytes()).hexdigest()
        assert len(pair) == 2
        differences = [abs(a-b) for a,b in zip(*pair)]
        report.append(dict(film=row['slug'], scene=row['scene'], pts=row['pts'], seconds=row['seconds'],
                           step=row['step'], force=row['smoothed_force'], crop=row['crop'],
                           changed_pixels=sum(pair[0][i:i+4] != pair[1][i:i+4] for i in range(0,len(pair[0]),4)),
                           max_code_difference=max(differences), mean_code_difference=sum(differences)/(640*360*3),
                           input_sha256=hashlib.sha256(raw.read_bytes()).hexdigest(), png_sha256=hashes))
    assert {p.name for p in folder.glob('*.png')} == expected and len(expected) == 18
    cost = json.loads((root / 'custo.json').read_text())
    assert '3080 Ti' in cost['gpu'] and cost['units'] == 'ms'
    for extent, row in zip([[1920,1080],[3840,2160]],cost['measurements'],strict=True):
        assert row['source'] == extent
        assert set(row['fronts']) == {'baseline','clean','deband','grain','chroma_guided','all'}
        assert len(row['fronts']['all']['samples']) == 40
        assert row['fronts']['all']['after_idle_2s']['added_restore_ms'] > 0
    assert cost['measurements'][0]['fronts']['all']['added_restore_ms'] <= 3.0
    (root / 'verification.json').write_text(json.dumps(report,indent=2)+'\n')
    pairs = []
    for row in scenes:
        stem = f"{row['slug']}-{row['scene']}"
        label = html.escape(f"{row['film']} · {row['scene']} · {row['seconds']:.3f} s")
        pairs.append(f'<section><h2>{label}</h2><div class="pair">'
                     f'<img src="{stem}-desligado.png" width="640" height="360" alt="Desligado">'
                     f'<img src="{stem}-ligado.png" width="640" height="360" alt="Ligado">'
                     '</div></section>')
    gallery = ('<!doctype html><html lang="pt-BR"><meta charset="utf-8">'
               '<meta name="viewport" content="width=device-width, initial-scale=1">'
               '<title>Restauro — comparação</title><style>'
               'body{margin:24px;background:#181818;color:#eee;font:16px system-ui}'
               'main{width:1280px;margin:auto}h1{font-size:24px}h2{font-size:16px;margin:24px 0 8px}'
               '.pair,.labels{display:grid;grid-template-columns:640px 640px}'
               'img{display:block}header{position:sticky;top:0;background:#181818;padding:8px 0}'
               '</style><main><header><h1>Restauro · 1440p · recortes 1:1</h1>'
               '<div class="labels"><span>Desligado</span><span>Ligado</span></div></header>'
               + ''.join(pairs) + '</main></html>')
    (folder / 'comparar.html').write_text(gallery)
    for row in report:
        print(row['film'],row['scene'],'changed',row['changed_pixels'],'max',row['max_code_difference'],'force',row['force'])
    print('PASS: 18 exact 640x360 PNG shader crops; 9 software PTS; all models/cost cases present; remux clean=0')


if __name__ == '__main__':
    main()
