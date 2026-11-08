# Generated VP8 fixture and approved FATE manifest

`tiny.ivf` is generated locally, with no media collection input: VP8/YUV420,
65×49 pixels, four frames at 5 fps (one keyframe, three interframes), 1,987 bytes.
SHA-256: `7e7a38264df2080ed56bcaa06b2e02684904903f584cc08572393c7a938e2866`.
The normal tests check every visible YUV byte through the four literal FFmpeg
framemd5 hashes, along with PTS, dimensions, output count and flush/recovery.

Generation with `/usr/bin/ffmpeg` 8.1.3 (only when deliberately replacing it):

```sh
quiet-run nice -n 19 taskset -c 0-3 \
python3 -c 'import os,sys; os.setpriority(os.PRIO_PROCESS,0,19); os.execvp(sys.argv[1],sys.argv[1:])' \
/usr/bin/ffmpeg -v error -y -f lavfi -i 'testsrc=size=65x49:rate=5:duration=0.8' \
  -an -c:v libvpx -threads 2 -deadline good -cpu-used 0 -lag-in-frames 0 -g 30 \
  -pix_fmt yuv420p -f ivf crates/rpv-vp8/tests/data/tiny.ivf
```

Reference framemd5 hashes:

```text
6c684ebc4d51c479c32cd2750ac870cf
0ae325e769de210c10f801b6524c1c24
a4181bbb846a814ccf758db94ef01852
248e13c139e76d315972da18189da40c
```

`fate-manifest.tsv` pins the names, file MD5 hashes, IVF packet counts and shown
frame counts of the 17 FATE vectors approved for task 50 in commit
`bb1e7add892695a365486020fd7671c58e2107e2`. Total: 844 packets/shown frames.
Only this small metadata file is versioned; the FATE payload stays external.
External test consumers check the complete files before decoding. Missing,
empty, replaced or truncated corpora cannot pass by comparing a common prefix.
