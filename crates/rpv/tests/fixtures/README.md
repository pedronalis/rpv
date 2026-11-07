# Player subtitle fixtures

`subtitles.mkv` contains 60.06 seconds of black H.264 (1280×720, 24000/1001), ASS, PGS, VobSub, DVB, WebVTT and an attached Liberation Sans font. The font is distributed under the accompanying `font-license.txt` (SIL OFL). All subtitle/video payloads are generated locally. No media corpus is needed by the normal tests.

PGS contains an image at 0 s, a clear at 5 s, another image at 7 s, a clear at 9 s, an image at 12 s and a palette update without new object data at 20 s. VobSub and DVB contain generated coloured rectangles; ASS covers styles, positioning, italics, outlines and a translucent drawing. These tracks stay active across video keyframes to exercise seeking and track changes.

Rebuild from the repository root (requires FFmpeg with libx264 and the installed OFL Liberation Sans font):

```sh
nice -n 19 ffmpeg -v error -f lavfi -i color=c=black:s=1280x720:r=24000/1001:d=20.02 -i crates/rpv/tests/fixtures/source.ass -map 0:v -map 1:s -c:v libx264 -preset ultrafast -threads 2 -c:s copy -t 20.02 -y target/subtitle-source.mkv
python3 scripts/subtitle-fixtures.py target/subtitle-source.mkv crates/rpv/tests/fixtures/subtitles.mkv
```

`vtt-matroska.mkv` and `vtt-webm.mkv` are tiny hand-built EBML examples for the two distinct WebVTT packet layouts. `white.pgs` is a 2×2 generated PGS display set used by the CPU tests.
