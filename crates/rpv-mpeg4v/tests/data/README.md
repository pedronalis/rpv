# Test data

Normal tests are self-contained; external oracle commands are documented in `docs/testing-external-corpora.md`.

/usr/bin/ffmpeg -v error -f lavfi -i testsrc2=size=64x48:rate=24 -frames:v 5 -c:v mpeg4 -threads 1 -bf 1 -g 4 -q:v 5 -f m4v -y tiny.m4v
/usr/bin/ffmpeg -v error -i tiny.m4v -c:v copy -y tiny.avi


```text
901efa37536459407788ec46018ec52a10c48aa79a8bbf0c06494e9ed322228a  tiny.avi (11560 bytes)
004d4f840f8eb4e44b84444f5d629b6b16212550ff75041cfacfdeef803429b6  tiny.m4v (2747 bytes)
```
