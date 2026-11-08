# Test data

Normal tests are self-contained; external oracle commands are documented in `docs/testing-external-corpora.md`.

/usr/bin/ffmpeg -v error -f lavfi -i testsrc2=size=64x48:rate=24 -frames:v 4 -c:v libtheora -threads 1 -g 2 -q:v 5 -y tiny.ogv


```text
28c23ef6a492c7475facf91aa0ae312c46eae5e03e72f05a9a01ed22cf23f2fe  tiny.ogv (5591 bytes)
```
