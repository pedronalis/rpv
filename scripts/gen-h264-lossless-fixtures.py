#!/usr/bin/python3
"""Generate the 4.H4 H.264 fixtures (lossless, 4:2:2 tools, odd 4:4:4) and their oracles.

Run from the checkout through the CPU guard. Uses /usr/bin/ffmpeg (libx264) to encode
and the same binary to hash the decoded frames in the native pixel format. The
`x264old` fixtures encode a lossless stream and rename the x264 build in its SEI from
165 to 150, so FFmpeg decodes it with the pre-151 x264 deviation (unfiltered lossless
Intra_8x8 vertical/horizontal references); the oracle is FFmpeg's output, which must
differ from the decode of the unrenamed stream, without samples the bypass add would
have to clip (FFmpeg wraps them). CABAC 4:4:4 is avoided there: the
pre-151 coded_block_flag contexts would desynchronise the arithmetic decoder.
"""
from pathlib import Path
import hashlib, json, subprocess, sys

FFMPEG = '/usr/bin/ffmpeg'
DATA = Path(__file__).resolve().parents[1] / 'crates/rpv-h264sw/tests/data'
# Odd crop per sampling: 4:2:0 crops in pairs, 4:2:2 crops odd heights, 4:4:4 both.
SIZE = {'yuv420p': '50x38', 'yuv422p': '50x37', 'yuv444p': '49x37'}
DEPTHS = ('', '10le')
VARIANTS = {
    # Lossless (qpprime_y_zero_transform_bypass_flag, QP 0): every macroblock
    # bypasses scaling/transform; intra vertical/horizontal blocks use DPCM.
    'lossless': dict(
        source='testsrc2=size={size}:rate=10:duration=0.6',
        params='qp=0:keyint=3:min-keyint=3:scenecut=0:bframes=1:8x8dct=1:partitions=all',
        pix=[base + d for base in SIZE for d in DEPTHS],
    ),
    # The 4:4:4 tools fixture's settings on 4:2:2 with an odd height crop.
    'tools': dict(
        source='testsrc2=size={size}:rate=10:duration=2,fade=t=in:st=0:d=1',
        params='keyint=10:min-keyint=10:scenecut=0:bframes=3:b-pyramid=normal:direct=temporal'
        ':weightp=2:weightb=1:qp=26:8x8dct=1:slices=3:deblock=-2,1:chroma-qp-offset=3:cqm=jvt',
        pix=['yuv422p', 'yuv422p10le'],
    ),
    # 4:4:4 with odd width and height (crop 15 columns, 11 rows).
    'odd': dict(
        source='testsrc2=size={size}:rate=10:duration=2',
        params='keyint=8:min-keyint=8:scenecut=0:bframes=2:qp=22:8x8dct=1:partitions=all'
        ':chroma-qp-offset=-2',
        pix=['yuv444p', 'yuv444p10le'],
    ),
}
OLD = [('yuv420p10le-cabac-lossless-x264old', 'yuv420p10le', 1,
        'testsrc2=size=128x96:rate=10:duration=0.3'),
       ('yuv444p-cavlc-lossless-x264old', 'yuv444p', 0,
        'testsrc2=size=112x64:rate=10:duration=0.6')]


def oracle(stem):
    out = DATA / f'{stem}.h264'
    md5 = subprocess.run([FFMPEG, '-v', 'error', '-threads', '1', '-i', str(out),
                          '-f', 'framemd5', '-'], check=True, capture_output=True).stdout
    (DATA / f'{stem}.md5').write_bytes(md5)
    frames = sum(1 for line in md5.decode().splitlines() if line and not line.startswith('#'))
    return dict(sha256=hashlib.sha256(out.read_bytes()).hexdigest(), bytes=out.stat().st_size,
                frames=frames, md5=md5)


def main():
    records = []
    for name, variant in VARIANTS.items():
        for pix in variant['pix']:
            size = SIZE[pix.removesuffix('10le')]
            for entropy in ('cavlc', 'cabac'):
                stem = f'{pix}-{entropy}-{name}'
                out = DATA / f'{stem}.h264'
                params = f"cabac={int(entropy == 'cabac')}:{variant['params']}"
                command = [FFMPEG, '-v', 'error', '-f', 'lavfi', '-i',
                           variant['source'].format(size=size), '-vf', f'format={pix}',
                           '-c:v', 'libx264', '-threads', '1', '-x264-params', params,
                           '-f', 'h264', '-y', str(out)]
                subprocess.run(command, check=True)
                record = oracle(stem)
                record.pop('md5')
                records.append(dict(name=stem, command=command, **record))
    for stem, pix, cabac, source in OLD:
        out = DATA / f'{stem}.h264'
        command = [FFMPEG, '-v', 'error', '-f', 'lavfi', '-i', source, '-vf', f'format={pix}',
                   '-c:v', 'libx264', '-threads', '1', '-x264-params',
                   f"cabac={cabac}:{VARIANTS['lossless']['params']}", '-f', 'h264', '-y',
                   str(out)]
        subprocess.run(command, check=True)
        modern = oracle(stem)
        data = out.read_bytes()
        assert data.count(b'x264 - core 165') == 1, stem
        out.write_bytes(data.replace(b'x264 - core 165', b'x264 - core 150'))
        record = oracle(stem)
        assert record.pop('md5') != modern['md5'], 'quirk not exercised'
        records.append(dict(name=stem, command=command + ['then rename SEI core 165 to 150'],
                            **record))
    (DATA / 'lossless-generation.json').write_text(json.dumps(records, indent=2) + '\n')
    json.dump([(r['name'], r['bytes'], r['frames']) for r in records], sys.stdout)


if __name__ == '__main__':
    main()
