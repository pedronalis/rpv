#!/usr/bin/env python3
"""Compare native glyph coverage against independent unhinted FreeType output."""
from pathlib import Path
import subprocess
root = Path(__file__).resolve().parents[1]
for name, font, text in [
    ('latin','/usr/share/fonts/msttcore/arial.ttf','Ação e vídeo'),
    ('japanese','/usr/share/fonts/google-noto-sans-cjk-vf-fonts/NotoSansCJK-VF.ttc','日本語の字幕'),
    ('arabic','/usr/share/fonts/msttcore/arial.ttf','مرحبا بالعالم'),
]:
    out = root/'target'/f'text-{name}.pgm'
    oracle = root/'target'/f'text-{name}-freetype.pgm'
    subprocess.run([str(root/'target/debug/examples/text-proof'),font,text,str(out)],check=True)
    subprocess.run([str(root/'target/text-oracle'),font,text,str(oracle)],check=True)
    a = out.read_bytes().split(b'\n',3)[3]; b = oracle.read_bytes().split(b'\n',3)[3]
    assert len(a)==len(b)
    ink = sum(x != 0 or y != 0 for x,y in zip(a,b))
    mae = sum(abs(x-y) for x,y in zip(a,b))/ink
    print(f'{name}: mean coverage error {mae:.3f}/255 on {ink} ink pixels',flush=True)
    assert mae < 12, (name,mae)
