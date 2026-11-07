# Opus test data

- `vectors/testvector*.bit` — the 12 official Opus conformance vectors from
  <https://opus-codec.org/static/testvectors/> (RFC 6716 / RFC 8251). Each record is a
  four-byte big-endian packet length, a four-byte final range-coder state, and the packet.
  The companion `.dec` files (not stored here) decode to 48 kHz stereo 16-bit PCM; their
  sample counts are the expected totals checked by `tests/vectors.rs`.
- `trim.opus` / `trim.mkv` — a 1.005 s stereo tone encoded with FFmpeg's libopus wrapper
  (96 kbit/s). The Matroska copy carries the encoder delay/pre-skip and `DiscardPadding`.
  `trim-*-frames.txt` are the decoded frame lists (`pts,nb_samples`) produced by
  `ffprobe -show_frames`, used as the gapless timeline oracle.
- `tones51.opus` — 5.1 Opus tone with a different frequency per input channel
  (300/400/500/600/700/800 Hz). Decoding it with FFmpeg returns those frequencies in the native
  FL,FR,FC,LFE,BL,BR order, which pins the channel reordering checked by `tests/channels.rs`.

- `silk.opus` — 2 s of synthetic speech-like noise encoded at 12 kbit/s with
  `-application voip` (101 SILK frames, narrow band). `tests/silk_ffmpeg.rs` checks it against
  FFmpeg's native decoder and against libopus through `-c:a libopus`.
- `hybrid.opus` — the same signal at 32 kbit/s (101 hybrid frames: SILK below 8 kHz plus
  CELT). Together with `silk.opus` it pins the SILK, hybrid and SILK/CELT transition paths.
