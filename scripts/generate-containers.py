#!/usr/bin/env python3
"""Build the small deterministic container matrix; never touch user media."""
from pathlib import Path
import subprocess
root=Path(__file__).resolve().parents[1]
data=root/'test-data'
(data/'sample.srt').write_text('1\n00:00:00,000 --> 00:00:01,500\nAção e vídeo\n\n2\n00:00:01,000 --> 00:00:02,000\n日本語の字幕\n')
(data/'sample.ass').write_text('[Script Info]\nScriptType: v4.00+\n[V4+ Styles]\nFormat: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, OutlineColour, BackColour, Bold, Italic, Underline, StrikeOut, ScaleX, ScaleY, Spacing, Angle, BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV, Encoding\nStyle: Default,Arial,40,&H00FFFFFF,&H000000FF,&H00000000,&H00000000,0,0,0,0,100,100,0,0,1,2,2,2,10,10,10,1\n[Events]\nFormat: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\nDialogue: 0,0:00:00.00,0:00:02.00,Default,,0,0,0,,{\\an8}مرحبا بالعالم\n')
font=next(Path('/usr/share/fonts').rglob('arial.ttf'))
for video in ['h264','hevc','av1']:
    for audio in ['aac','ac3','eac3','libopus','flac']:
        out=data/f'matrix-{video}-{audio}.mkv'
        subprocess.run(['nice','-n','10','ffmpeg','-v','error','-y','-threads','4','-i',str(data/f'{video}.mkv'),'-i',str(data/f'{audio}.mka'),'-i',str(data/'sample.srt'),'-i',str(data/'sample.ass'),'-map','0:v','-map','1:a','-map','2:s','-map','3:s','-c','copy','-metadata:s:a:0','language=jpn','-metadata:s:s:0','language=por','-metadata:s:s:1','language=ara','-attach',str(font),'-metadata:s:t:0','mimetype=application/x-truetype-font','-metadata:s:t:0','filename=arial.ttf',str(out)],check=True)
# Both regular and fragmented MP4, with nonzero video composition offsets and AAC edit lists.
for video in ['h264','hevc','av1']:
    for fragmented in [False,True]:
        out=data/f'{video}{"-fragmented" if fragmented else ""}.mp4'
        args=['nice','-n','10','ffmpeg','-v','error','-y','-threads','4','-i',str(data/f'{video}.mkv'),'-i',str(data/'aac.mka'),'-map','0:v','-map','1:a','-c','copy']
        if fragmented: args += ['-movflags','frag_keyframe+empty_moov+default_base_moof']
        subprocess.run(args+[str(out)],check=True)
for extension in ['mkv','mp4']:
    source=data/('matrix-h264-aac.mkv' if extension=='mkv' else 'h264.mp4')
    (data/f'truncated.{extension}').write_bytes(source.read_bytes()[:source.stat().st_size//2])

subprocess.run(['nice','-n','10','ffmpeg','-v','error','-y','-threads','4','-i',str(data/'h264.mkv'),'-c','copy','-live','1',str(data/'no-duration.mkv')],check=True)
subprocess.run(['nice','-n','10','ffmpeg','-v','error','-y','-threads','4','-i',str(data/'h264.mkv'),'-f','lavfi','-i','sine=sample_rate=48000:duration=3','-c:v','copy','-c:a','aac','-threads','4','-live','1',str(data/'audio-tail.mkv')],check=True)
