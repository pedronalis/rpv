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

- `silk-fec.opus` — 3 s of a 440 Hz tone at 16 kbit/s with `-application voip`,
  `-fec 1` and `-packet_loss 30`, so some packets carry a SILK LBRR copy of the previous frame.
  `tests/plc.rs` uses the first such packet to compare `Decoder::send_fec` with
  `opus_decode(..., decode_fec: 1)`; the recovered frame matches libopus sample for sample.

- `silk-fec-40.opus` / `silk-fec-60.opus` — synthetic 3 s mono 440 Hz tones,
  generated locally for the 40/60 ms internal-SILK FEC regression. Each is below
  8 KiB; no external corpus is required by the normal tests. Generation (system
  FFmpeg, both commands under the CPU/priority limits used by the project):

  ```sh
  ffmpeg -v error -f lavfi -i sine=frequency=440:sample_rate=48000:duration=3 -ac 1 -c:a libopus -b:a 16000 -application voip -fec 1 -packet_loss 30 -frame_duration 40 -y silk-fec-40.opus
  ffmpeg -v error -f lavfi -i sine=frequency=440:sample_rate=48000:duration=3 -ac 1 -c:a libopus -b:a 16000 -application voip -fec 1 -packet_loss 30 -frame_duration 60 -y silk-fec-60.opus
  ```

  SHA-256 (Ogg serials make newly generated files differ bytewise):
  `225e4140a02ff2dfc0293c293c77a4a653bb61e49f2a8af8785b7e5c5d511b0f`
  (40 ms), `5f211b0ea45bd84c8288316012424d075822ecf1b09c6a691ee217d47e83293e`
  (60 ms), `b73b2eb5360d21ce8265d2749bd612f71af358060db5c8fd3e31a10336a9a90f`
  (original 20 ms fixture). Optional `plc` tests require a C compiler,
  pkg-config and libopus development headers; they check full decoded lengths,
  finite PCM, initial FEC with pre-skip disabled and post-loss windows against
  each corresponding clean baseline. Sustained clean SILK tones already drift;
  the full streams are not bit-exact (see docs/testing-external-corpora.md).
