# Native player audio fixtures

Generated locally with `/usr/bin/ffmpeg` 8.1.3, from synthetic signals only. No
episode, FATE input or external data is needed by the normal player tests.
`SHA256SUMS` pins the committed bytes; Matroska UIDs may differ on regeneration.
All fixtures under the parent `fixtures` directory together remain below 1 MiB.

Run generation with `quiet-run`, absolute niceness 19 and four CPUs. Each FFmpeg
command also uses `-threads 1 -filter_threads 1`; write into a temporary directory
before replacing a fixture. The common source is:

```sh
/usr/bin/ffmpeg -v error -threads 1 -filter_threads 1 \
  -f lavfi -i sine=frequency=440:sample_rate=48000:duration=0.12 \
  -ac 2 -c:a CODEC -threads 1 OUTPUT
```

| Output | CODEC / additional output options |
|---|---|
| aac.mka | aac |
| ac3.mka, eac3.mka | ac3, eac3 |
| flac.mka | flac |
| mp3.mka, mp2.mka | libmp3lame, mp2 |
| vorbis.mka | libvorbis |
| opus.mka, opus.ogg | libopus |
| pcm.mka | pcm_s24le |
| alac.m4a | alac |
| dts.mka | dca -strict -2 |
| truehd.mka | truehd -strict -2 |
| mono.mka | flac, replace -ac 2 with -ac 1 |

Additional signals use the same FFmpeg invocation:

- `fallback.wav`: sine duration 0.06, mono, `pcm_s16le`.
- `unsupported.spx`: sine duration 0.12, sample rate 16000, mono, `libspeex`.
- `center51.mka`: `aevalsrc=0|0|0.125|0|0|0:s=48000:d=0.04:c=5.1`, FLAC.
- `center30.mka`: `aevalsrc=0|0|0.125:s=48000:d=0.032:c=3.0`, AC-3.
- `lfe21.mka`: the same signal, layout `2.1`, AC-3. Joining its compressed frame
  after `center30` detects a speaker-layout change without a channel-count change.

Container probes add `-f lavfi -i color=c=black:s=64x48:r=24:d=0.25` and the
same 0.25-second sine, with six video frames and mono audio:

| Output | Video / audio / explicit muxer |
|---|---|
| container.ts | mpeg2video / mp2 / mpegts |
| container.vob | mpeg2video / mp2 / mpeg |
| container.avi | mpeg4 / libmp3lame / avi |
| container.flv | flv / libmp3lame / flv |
| container.asf | wmv2 / wmav2 / asf |
| container.ogg | libtheora / libvorbis / ogg |

`player.mkv` uses the black source for two seconds, `libx264 -preset ultrafast
-g 12`, and maps the two-second stereo sine three times, encoded as AAC, FLAC and
Opus. It exercises opening, saved positions, seek and changing audio tracks without
a GPU or an audio device.

The three edit-list fixtures retain exactly the `mdat` of `alac.m4a`. MP4 sizes
and chunk offsets remain valid because `moov` follows `mdat`:

- `alac-timescale.m4a`: media timescale 96000, media duration 11520, `stts`
  durations 8192 and 3328; edit `media_time=9600`, movie duration 20 at scale
  1000. Thus the head cut is 4800 samples, leaving 960. `mvhd` and `tkhd`
  durations are 20. This exact timescale avoids rounding at packet boundaries.
- `alac-tail.m4a`: original timescale 48000; edit `media_time=0`, duration 60
  movie ticks. The exclusive end cuts the first ALAC frame at 2880 samples.
- `alac-leading-tail.m4a`: insert an empty edit of 20 movie ticks before that
  60-tick edit; increase `elst`, `edts`, `trak`, `moov` sizes by 12 and entry count
  to two. Audio starts at PTS 960 and ends at 3840, retaining 2880 samples.

The test for the non-unit audio timescale decodes with
`-ignore_editlist 1 -af atrim=start_sample=4800`: FFmpeg 8 and 9's MOV edit path
uses media ticks directly as a skip-sample count. The payload oracle is still
exact; it does not copy this units error. See FFmpeg `libavformat/mov.c`
(`packet_skip_samples = edit_list_media_time - curr_cts`) and ISO/IEC 14496-12
8.6.6.3 (`media_time` uses the media timescale).

Check committed data without FFmpeg:

```sh
cd crates/rpv/tests/fixtures/audio
sha256sum --check SHA256SUMS
```

`truehd-short-tail.mka` uses the same synthetic TrueHD command with duration0.121 (5808 samples/channel). The shortened final access unit carries EOS; its valid last PCM frame must retain its speaker layout after stream parameters become invalid.

`wma.avi` and `wma.mka` remux the synthetic WMA stream of `container.asf`,
without recoding. These test fallback PCM and transport of WAVEFORMATEX block
alignment/bitrate in ASF, AVI and Matroska A_MS/ACM. Generate each with:

```sh
/usr/bin/ffmpeg -nostdin -v error -threads 1 -i container.asf \
  -map 0:a:0 -c:a copy -f avi -n wma.avi
/usr/bin/ffmpeg -nostdin -v error -threads 1 -i container.asf \
  -map 0:a:0 -c:a copy -f matroska -n wma.mka
```

ADPCM and MPEG Layer I fixtures (FFmpeg 8.1.3, synthetic chirps, 44.1 kHz stereo
0.12 s / 22.05 kHz mono 0.15 s, `-threads 1`):

```sh
f() { /usr/bin/ffmpeg -v error -nostdin -threads 1 -y "$@"; }
CH2="aevalsrc=0.6*sin(2*PI*(300+900*t)*t)|0.5*sin(2*PI*(200+1500*t)*t):s=44100:d=0.12:c=stereo"
CH1="aevalsrc=0.6*sin(2*PI*(300+900*t)*t)+0.3*sin(2*PI*3100*t):s=22050:d=0.15"
f -f lavfi -i "$CH1" -c:a adpcm_ima_wav -block_size 256 adpcm-ima.wav
f -f lavfi -i "$CH1" -c:a adpcm_ms -block_size 256 adpcm-ms.wav
f -f lavfi -i "$CH2" -c:a adpcm_ima_wav adpcm-ima.avi   # and adpcm-ima.mka
f -f lavfi -i "$CH2" -c:a adpcm_ms adpcm-ms.avi         # and adpcm-ms.mka
f -i adpcm-ms.avi -c:a copy -f asf adpcm-ms.asf
f -i ../../../../rpv-mp3/tests/data/layer12/synth.mp1 -c:a copy mp1.mka
cp ../../../../rpv-mp3/tests/data/layer12/synth.mp1 mp1.mp1
```

`tta-*.tta` are copies of `crates/rpv-tta/tests/data/{mono8,stereo16,stereo24,surround16}.tta`
(FFmpeg's TTA encoder; see `generate.sh` there). Surround stays on the bridge.

`wma-lsp-reservoir.asf` and `wmav1-lsp-reservoir.asf` remux, without recoding, two
synthetic WMA streams written by `crates/rpv-wma/tests/common/synth.rs` (FFmpeg's WMA
encoder never emits LSP exponents, variable block lengths or the bit reservoir). The v2
stream uses LSP exponents, five block sizes, noise coding and mid/side stereo; the v1 stream
is mono LSP with the reservoir. Generate each with:

```sh
D=../../../../rpv-wma/tests/data
/usr/bin/ffmpeg -nostdin -v error -threads 1 -i $D/synth-v2-lsp-var-res-44k-stereo.wav \
  -c:a copy -f asf -n wma-lsp-reservoir.asf
/usr/bin/ffmpeg -nostdin -v error -threads 1 -i $D/synth-v1-lsp-res-16k-mono.wav \
  -c:a copy -f asf -n wmav1-lsp-reservoir.asf
```
