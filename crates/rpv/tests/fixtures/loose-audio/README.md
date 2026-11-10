# Loose audio fixtures

Raw FLAC, MPEG audio and WAV files read by the native demuxers, written by
`generate.py` with `/usr/bin/ffmpeg` 8.1.3, libFLAC 1.5.0 (`flac`, `metaflac`) and
LAME from synthetic chords (`nice -n 19 taskset -c 0-3 python3 generate.py <empty
directory>`, then copy the files here). `SHA256SUMS` pins the committed bytes.
Covers are the 32x32 four-quadrant `cover.png` of `../audio-only`.

`playback_loose_audio_tests.rs` checks every file against FFmpeg: the player's
decoded samples, the duration `ffprobe` states, seeks and the cover bytes.

| File | Content |
|---|---|
| flac-cover-seektable.flac | 1 s, 44.1 kHz stereo 16 bit, block 1152, seek point every 0.25 s, front cover `PICTURE`, Vorbis comment |
| flac-24bit-noseektable.flac | 0.6 s, 48 kHz stereo 24 bit, block 1000 (16 bit block size code), no seek table |
| flac-8bit-block100.flac | 0.5 s, 22.05 kHz mono 8 bit, block 100 (8 bit block size code) |
| flac-variable-blocking.flac | 1 s, 32 kHz mono, block 4608, headers rewritten to variable blocking (sample numbers) |
| flac-51.flac | 0.15 s, 48 kHz 5.1, FFmpeg's encoder |
| flac-id3-apic.flac | 0.6 s, 22.05 kHz stereo, an ID3v2.3 tag with an `APIC` front cover in front of `fLaC` |
| flac-comment-picture.flac | the same audio, cover as a `METADATA_BLOCK_PICTURE` Vorbis comment |
