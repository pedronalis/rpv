# Generated AV1 fixture

Ten 192x128 8-bit 4:2:0 frames, one keyframe, libaom with lag (hidden
alt-ref frames), CDEF and loop restoration. Generated locally with the CPU
FFmpeg encoder:

```sh
/usr/bin/ffmpeg -v error -f lavfi -i testsrc2=size=192x128:rate=24 -frames:v 10 -c:v libaom-av1 -threads 1 -cpu-used 6 -crf 40 -g 10 -lag-in-frames 8 -enable-restoration 1 -y tiny.ivf
```

SHA-256: f61e0537ea22b9dd802e5fa63cec1f87917ce31d3d04b455905a633ae896152a (4393 bytes).

Literal frame hashes come from `/usr/bin/ffmpeg -c:v libdav1d -i tiny.ivf -f framemd5 -`; no external corpus is read by normal tests.
