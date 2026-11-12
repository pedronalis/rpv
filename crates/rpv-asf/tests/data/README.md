Generated locally with scripts/generate-flv-asf.sh (FFmpeg WMV2/WMA2 testsrc2 + sine, three seconds); truncated.asf is the first half (152456 bytes) of asf-wmv2-wma2.wmv. The FFmpeg bridge returns 53 packets; final packet: stream 0, PTS/DTS 1126, 1497 bytes, MD5 dab5797dbd5102c228aa901eda82123b. This pins preservation of the available tail of an incomplete media object.

`compressed-payload.asf` and `embedded-stream.asf` are synthetic 16-bit PCM files written by `python3 synthetic.py <name>`. The first has a compressed payload (replicated data size 1) filled exactly by its sub-payload and followed by a regular payload in the same packet, and then a second packet (the FFmpeg bridge returns 3 packets: PTS 100/110/120, 40/60/50 bytes). The second declares stream 1 only through a Stream Properties object embedded in its Extended Stream Properties object (the bridge exposes 2 streams and returns one 30-byte and one 20-byte packet at PTS 100).

SHA-256:

- `truncated.asf`: `527e187dea779dc71849eabd0b11c6e9682815b76f3e1c3fd220806d9867d629`
- `compressed-payload.asf`: `8df24f55e24120d9c88fc278135fc11cf2343265d5f9899b93e2659a37d691db`
- `embedded-stream.asf`: `aa8156212aff6f587e13d76fedd62395e3f0e3aa3963bdd0ca058c70ba5947b1`
