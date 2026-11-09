Generated locally with scripts/generate-flv-asf.sh (FFmpeg libx264/AAC testsrc2 + sine, three seconds); truncated.flv is the first two thirds of flv-h264-aac.flv. The FFmpeg bridge returns 135 packets; the final AVC packet (PTS 2080/DTS 2000, 2614 bytes) is not a keyframe because its length-prefixed NAL is incomplete.

SHA-256:

- `truncated.flv`: `3ea0f01d99fb72d26f1b00e5df467273e43d882b56fc10add599669adc21f8e0`

`audio48000.flv` was generated for the player audio fixtures and copied from `crates/rpv/tests/fixtures/audio/container.flv`: mono MP3 at 48000 Hz, despite the FLV rate hint of 44100 Hz. SHA-256: `459a7470a46ae01b776821acc47a0ee1dc802445ac118d7e703a0763116ee406`.
