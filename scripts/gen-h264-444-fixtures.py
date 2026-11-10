#!/usr/bin/python3
"""Generate the extra 4:4:4 H.264 fixtures and their native framemd5 oracles.

Run from the checkout through the CPU guard. Uses /usr/bin/ffmpeg (libx264) to encode
and the same binary to hash the decoded frames in the native pixel format.
"""
from pathlib import Path
import hashlib, json, subprocess, sys

FFMPEG = '/usr/bin/ffmpeg'
DATA = Path(__file__).resolve().parents[1] / 'crates/rpv-h264sw/tests/data'
# Each variant stresses tools the 48x48 fixtures do not: several slices, scaling
# matrices, chroma QP offsets, explicit weights, temporal direct, deblocking offsets,
# odd crop, intra-only 4x4 with constrained intra prediction.
VARIANTS = {
    'tools': dict(
        source='testsrc2=size=50x38:rate=10:duration=2,fade=t=in:st=0:d=1',
        params='keyint=10:min-keyint=10:scenecut=0:bframes=3:b-pyramid=normal:direct=temporal'
        ':weightp=2:weightb=1:qp=26:8x8dct=1:slices=3:deblock=-2,1:chroma-qp-offset=3:cqm=jvt',
    ),
    # x264 --cqm jvt writes an all-absent PPS matrix without an SPS matrix:
    # clause 7.4.2.2 fall-back rule A (defaults), also for 4:2:0 Hi10p.
    'cqm': dict(
        source='testsrc2=size=48x48:rate=10:duration=1',
        params='keyint=5:min-keyint=5:scenecut=0:bframes=2:qp=24:8x8dct=1:cqm=jvt',
        pix=('yuv420p', 'yuv420p10le', 'yuv444p', 'yuv444p10le'),
    ),
    'intra4x4': dict(
        source='testsrc2=size=64x48:rate=10:duration=1',
        params='keyint=4:min-keyint=4:scenecut=0:bframes=0:qp=20:8x8dct=0:constrained-intra=1'
        ':partitions=p8x8,p4x4,i4x4:chroma-qp-offset=-4',
    ),
}


def main():
    records = []
    for name, variant in VARIANTS.items():
        for pix in variant.get('pix', ('yuv444p', 'yuv444p10le')):
            for entropy in ('cavlc', 'cabac'):
                stem = f'{pix}-{entropy}-{name}'
                out = DATA / f'{stem}.h264'
                params = f"cabac={int(entropy == 'cabac')}:{variant['params']}"
                command = [FFMPEG, '-v', 'error', '-f', 'lavfi', '-i', variant['source'], '-vf',
                           f'format={pix}', '-c:v', 'libx264', '-threads', '1', '-x264-params',
                           params, '-f', 'h264', '-y', str(out)]
                subprocess.run(command, check=True)
                md5 = subprocess.run([FFMPEG, '-v', 'error', '-threads', '1', '-i', str(out),
                                      '-f', 'framemd5', '-'], check=True, capture_output=True).stdout
                (DATA / f'{stem}.md5').write_bytes(md5)
                frames = sum(1 for line in md5.decode().splitlines() if line and not line.startswith('#'))
                records.append(dict(name=stem, command=command, sha256=hashlib.sha256(out.read_bytes()).hexdigest(),
                                    bytes=out.stat().st_size, frames=frames))
    (DATA / 'chroma444-generation.json').write_text(json.dumps(records, indent=2) + '\n')
    json.dump([(r['name'], r['bytes'], r['frames']) for r in records], sys.stdout)


if __name__ == '__main__':
    main()
