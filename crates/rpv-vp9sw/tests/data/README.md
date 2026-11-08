# Generated VP9 fixture

Four 512x144 frames, two tile columns, a keyframe after three pictures. Generated locally with the CPU FFmpeg encoder:

```sh
/usr/bin/ffmpeg -v error -f lavfi -i testsrc2=size=512x144:rate=24 -frames:v 4 -c:v libvpx-vp9 -threads 1 -tile-columns 1 -g 3 -row-mt 0 -y tiny.webm
```

SHA-256: 77e9ebab1b0592e1d1879fbe7e43926570233c2f62dfdc06434fc036d9a2c225 (15441 bytes).

Literal frame hashes come from `/usr/bin/ffmpeg -cpuflags 0 -i tiny.webm -f framemd5 -`; no external corpus is read by normal tests.
