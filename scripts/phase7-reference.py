#!/usr/bin/env python3
"""Freeze CPU references and dispatch guarded windowless numerical GPU proofs."""
import sys
import argparse
import datetime
import hashlib
import json
import re
from pathlib import Path
import struct
import subprocess

ROOT = Path(__file__).resolve().parents[1]
OUT = ROOT / 'target/phase7'
PATTERNS = ('bars', 'ramp', 'impulse', 'texture', 'chroma-shift')
PRESET = ['--no-config', '--vo=gpu-next', '--gpu-api=vulkan', '--gpu-context=waylandvk',
          '--hwdec=no', '--audio=no', '--sub=no', '--osc=no', '--osd-level=0',
          '--scale=catmull_rom', '--cscale=catmull_rom', '--dscale=lanczos',
          '--scale-antiring=1', '--cscale-antiring=1', '--dscale-antiring=1',
          '--sigmoid-upscaling=no', '--linear-downscaling=yes', '--correct-downscaling=yes',
          '--deband=no', '--dither-depth=no', '--temporal-dither=no',
          '--hdr-compute-peak=no', '--tone-mapping=bt.2390', '--gamut-mapping-mode=clip',
          '--target-peak=203', '--target-prim=bt.709', '--target-trc=bt.1886',
          '--target-colorspace-hint=no']
BUDGET = dict(intermediate_bytes=256*1024*1024, gpu_ms_per_refresh=2.0, refresh_hz=166.0)


def cases():
    rows = []
    for depth in (8, 10, 12):
        for i, pattern in enumerate(PATTERNS):
            matrix = ('bt709', 'smpte170m', 'bt2020nc')[i % 3]
            rows.append(dict(id=f'{pattern}-{depth}', pattern=pattern, depth=depth,
                             width=65, height=49, sampling=('420','422','444')[i % 3],
                             matrix=matrix, primaries={'bt709':'bt709','smpte170m':'smpte170m','bt2020nc':'bt2020'}[matrix],
                             transfer='bt709', range=('tv','pc')[i % 2], chroma_location='left',
                             crop=[1,1,63,47]))
        for transfer in ('smpte2084', 'arib-std-b67'):
            rows.append(dict(id=f'{transfer}-{depth}', pattern='ramp', depth=depth, width=127,
                             height=73, sampling='420', matrix='bt2020nc', primaries='bt2020',
                             transfer=transfer, range='tv', chroma_location='topleft', crop=[0,0,127,73]))
        rows.append(dict(id=f'single-{depth}', pattern='impulse', depth=depth, width=1, height=1,
                         sampling='444', matrix='bt709', primaries='bt709', transfer='bt709',
                         range='pc', chroma_location='center', crop=[0,0,1,1]))
    return rows


def samples(spec):
    width, height, depth = spec['width'], spec['height'], spec['depth']
    factor = 1 << (depth-8)
    lo, hi = (16*factor, 235*factor) if spec['range']=='tv' else (0, (1<<depth)-1)
    mid = 128*factor
    sx, sy = {'420':(2,2), '422':(2,1), '444':(1,1)}[spec['sampling']]
    values = []
    for plane in range(3):
        w, h = (width,height) if plane==0 else ((width+sx-1)//sx,(height+sy-1)//sy)
        for y in range(h):
            for x in range(w):
                pattern = spec['pattern']
                if plane and w*h == 1: value = mid
                elif plane:
                    sign=1 if plane==1 else -1
                    if pattern=='bars': offset=(min(7,x*8//w)-3)*8
                    elif pattern=='ramp': offset=(2*x-(w-1))*32//max(1,w-1)
                    elif pattern=='impulse': offset=64 if (x,y)==(w//2,h//2) else 0
                    elif pattern=='texture': offset=((x*37+y*101)^(x*y*13))%65-32
                    else: offset=32 if (x+1)%8<4 else -32
                    value=mid+sign*offset*factor
                elif pattern == 'bars': value = lo+(hi-lo)*min(7,x*8//w)//7
                elif pattern == 'ramp': value = lo+(hi-lo)*x//max(1,w-1)
                elif pattern == 'impulse': value = hi if (x,y)==(w//2,h//2) else lo
                elif pattern == 'texture': value = lo+((x*37+y*101)^(x*y*13))%(hi-lo+1)
                else:
                    # Deliberately shift chroma by one sample relative to the luma edge.
                    value = hi if (x+(1 if plane else 0))%8 < 4 else lo
                values.append(value)
    return bytes(values) if depth==8 else struct.pack('<'+'H'*len(values),*values)


def sha(path):
    with path.open('rb') as file: return hashlib.file_digest(file,'sha256').hexdigest()


def verify_manifest(data, directory):
    assert data['schema']==1 and data['preset']==PRESET and data['budget']==BUDGET
    assert [row['spec'] for row in data['cases']]==cases(), 'incomplete, duplicated or relabelled corpus'
    assert set(data['versions'])=={'mpv','ffmpeg','libplacebo','compositor','driver'}
    assert all(isinstance(v,str) and v.strip() for v in data['versions'].values())
    for row in data['cases']:
        for field in ('raw','wrapped'):
            entry=row[field];path=(directory/entry['path']).resolve()
            assert path.is_relative_to(directory.resolve()), 'artifact escapes manifest directory'
            assert path.stat().st_size <= 2*1024*1024, 'small synthetic input exceeds its budget'
            assert sha(path)==entry['sha256'], f'changed {path}'
        assert (directory/row['raw']['path']).read_bytes()==samples(row['spec']), 'raw pattern differs from declared input'
    return data


def reference_files(directory):
    files=[directory/'manifest.json',Path('/usr/bin/mpv'),Path('/usr/bin/ffmpeg'),
           Path('/usr/bin/ffprobe'),Path('/usr/bin/Hyprland'),
           Path('/usr/share/man/man1/mpv.1.gz'),Path('/usr/include/libplacebo/options.h'),
           Path('/usr/include/libplacebo/colorspace.h'),
           Path('/usr/share/wayland-protocols/staging/color-management/color-management-v1.xml')]
    for executable in ('/usr/bin/mpv','/usr/bin/ffmpeg','/usr/bin/ffprobe','/usr/bin/Hyprland'):
        dependencies=run('ldd',executable)
        assert 'not found' not in dependencies, 'reference runtime dependency missing'
        for line in dependencies.splitlines():
            match=re.search(r'(?:=>\s+|^\s*)(/[^\s]+)',line)
            if match:files.append(Path(match[1]))
    descriptor=Path('/usr/share/vulkan/icd.d/nvidia_icd.x86_64.json')
    files += [descriptor,Path(json.loads(descriptor.read_text())['ICD']['library_path'])]
    return set(path.resolve() for path in files)


def freeze_lock(directory):
    lock=directory/'reference-lock.json'
    assert not lock.exists(), 'never replace the reference lock'
    data=dict(created=datetime.datetime.now(datetime.timezone.utc).isoformat(),
              generator_sha256=sha(Path(__file__)),
              files={str(path):sha(path) for path in sorted(reference_files(directory))},
              references=['https://mpv.io/manual/stable/','https://libplacebo.org/options/'],
              note='Installed editions, executable bytes, ELF dependency closures and Vulkan ICD are pinned; web links are context only.')
    lock.write_text(json.dumps(data,indent=2)+'\n')


def verify_lock(directory):
    data=json.loads((directory/'reference-lock.json').read_text())
    assert set(data['files'])=={str(path) for path in reference_files(directory)}, 'incomplete executable/document/runtime lock'
    for name,expected in data['files'].items():assert sha(Path(name))==expected, f'reference changed: {name}'


def run(*args):
    return subprocess.run(list(args),text=True,capture_output=True,check=True,timeout=30).stdout



def pixel_format(spec):
    return 'yuv'+spec['sampling']+'p'+('' if spec['depth']==8 else str(spec['depth'])+'le')


def verify_media(spec, raw, wrapped):
    pixel=pixel_format(spec)
    decoded=subprocess.run(['/usr/bin/ffmpeg','-v','error','-threads','1','-i',str(wrapped),
                            '-frames:v','1','-f','rawvideo','-pix_fmt',pixel,'-'],capture_output=True,check=True,timeout=30).stdout
    assert decoded==raw.read_bytes(), f'FFV1 round trip differs: {spec["id"]}'
    probe=json.loads(run('/usr/bin/ffprobe','-v','error','-show_streams','-of','json',str(wrapped)))['streams'][0]
    assert probe['codec_name']=='ffv1'
    assert (probe['width'],probe['height'],probe['pix_fmt'])==(spec['width'],spec['height'],pixel)
    assert all(probe.get(key)==spec[field] for key,field in [('color_space','matrix'),('color_primaries','primaries'),('color_transfer','transfer'),('color_range','range'),('chroma_location','chroma_location')])
    return probe


def prepare(directory):
    directory.mkdir(parents=True,exist_ok=True)
    assert not (directory/'manifest.json').exists(), 'never overwrite a frozen reference'
    versions=dict(mpv=run('/usr/bin/mpv','--version'),ffmpeg=run('/usr/bin/ffmpeg','-version'),
                  libplacebo=run('pkg-config','--modversion','libplacebo'),
                  compositor=run('/usr/bin/Hyprland','--version'),
                  driver=run('nvidia-smi','--query-gpu=name,driver_version','--format=csv,noheader'))
    rows=[]
    for spec in cases():
        raw=directory/(spec['id']+'.yuv');raw.write_bytes(samples(spec))
        wrapped=directory/(spec['id']+'.mkv')
        pixel=pixel_format(spec)
        command=['/usr/bin/ffmpeg','-v','error','-nostdin','-threads','1','-f','rawvideo',
                 '-pixel_format',pixel,'-video_size',f'{spec["width"]}x{spec["height"]}',
                 '-framerate','24','-i',str(raw),'-frames:v','1',
                 '-vf',f'setparams=range={"limited" if spec["range"]=="tv" else "full"}:color_primaries={spec["primaries"]}:color_trc={spec["transfer"]}:colorspace={spec["matrix"]}',
                 '-c:v','ffv1','-level','3','-threads','1',
                 '-colorspace',spec['matrix'],'-color_primaries',spec['primaries'],
                 '-color_trc',spec['transfer'],'-color_range',spec['range'],
                 '-chroma_sample_location',spec['chroma_location'],'-n',str(wrapped)]
        run(*command)
        probe=verify_media(spec,raw,wrapped)
        rows.append(dict(spec=spec,command=command,raw=dict(path=raw.name,sha256=sha(raw)),
                         wrapped=dict(path=wrapped.name,sha256=sha(wrapped)),probe=probe))
    data=dict(schema=1,preset=PRESET,budget=BUDGET,versions=versions,cases=rows,
              reference_status='CPU inputs verified; GPU captures and numeric effect references pending',
              compatibility_reference='scripts/check-planar-video.py; FFmpeg nearest chroma, bilinear output; PSNR >=45dB')
    verify_manifest(data,directory)
    (directory/'manifest.json').write_text(json.dumps(data,indent=2)+'\n')
    freeze_lock(directory)
    print(f'{len(rows)} lossless CPU inputs frozen; no GPU or presentation proof')


def main():
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--directory',type=Path,default=OUT)
    action=parser.add_mutually_exclusive_group(required=True)
    action.add_argument('--prepare',action='store_true')
    action.add_argument('--verify-manifest',action='store_true')
    action.add_argument('--check',choices=['croma-scale','tone-noise'])
    parser.add_argument('--report',type=Path)
    args=parser.parse_args()
    if args.check:
        import uuid
        report=args.report or args.directory/('gpu-'+args.check+'-'+uuid.uuid4().hex+'.json')
        command=[sys.executable,str(ROOT/'scripts/phase7-offscreen-guard.py'),'--',str(ROOT/'target/fase3-build/debug/rpv-image-check'),args.check,'--output',str(report)]
        raise SystemExit(subprocess.run(command,check=False).returncode)
    if args.prepare: prepare(args.directory)
    else:
        verify_lock(args.directory)
        data=verify_manifest(json.loads((args.directory/'manifest.json').read_text()),args.directory)
        assert run('nvidia-smi','--query-gpu=name,driver_version','--format=csv,noheader')==data['versions']['driver']
        assert run('pkg-config','--modversion','libplacebo')==data['versions']['libplacebo']
        for row in data['cases']:
            assert verify_media(row['spec'],args.directory/row['raw']['path'],args.directory/row['wrapped']['path'])==row['probe']
        print(f'{len(data["cases"])} lossless CPU inputs and reference settings verified; GPU captures and numeric effect references pending')


if __name__=='__main__':main()
