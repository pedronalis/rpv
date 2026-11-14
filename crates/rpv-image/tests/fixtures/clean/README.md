# Tiny real x265 cleanup oracle

Generated locally through:

```sh
bash /home/pedro/dev/despachos/rpv-restauro/cpu.sh python3 scripts/restauro-clean-fixture.py
```

192×96, one YUV420P frame: one-pixel diagonal/vertical strokes, flat field,
two-pixel woven texture. x265 medium, QP40, `ipratio=1:pbratio=1:aq-mode=0`,
one frame thread, no thread pools. The generator verifies SliceQPY=40 from
the encoded headers (`26 + init_qp_minus26 + slice_qp_delta = 26 + 0 + 14`).
FFmpeg 9.0.2, libx265 4.3+1-e9b8812. The test reads the source and decoded Y8 planes,
so it needs neither ffmpeg nor a decoder dependency. The bitstream is 2,946 bytes.

SHA-256:

- source.y8: `1f7208d3f39db653acebdd00ea65a0abb02fc805550365669d2aee25e9ae19b6`
- qp40.hevc: `49b27830c18e2452b393f4ef64fc86cf3e4a6ed6a2fa3db86b74d0950dfd4b3e`
- decoded.y8: `c25388873fd2659120af591493e0f21c5a8b6232618dcdc7d21f33c79513768d`
