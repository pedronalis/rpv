# Silent sound by format (16/12/2026)

The installed player has no FFmpeg, so any sound the native readers refuse or mistime plays silent.

- **Prove playback, not only decode.** `rpv-pktcmp` and the PCM matrix compare packets and samples; a VOB still went silent after a resume because every audio packet lost its pts. Record the real player on a null sink (`pactl load-module module-null-sink`, `PIPEWIRE_NODE`, `parec`) in `hypr-isolado`, from the start and resumed, and align against `ffmpeg -f f32le` by cross-correlation.
- **PES timestamps belong to the first frame that starts inside the PES.** DVD AC-3 packs 768-byte frames into ~2 KB PES, so after a seek no PES boundary meets a frame start. The PS and TS splitters now carry an `incoming` pts that falls inside a drained frame to the next frame (`shift_incoming`).
- **AudioSpecificConfig order:** AOT, sampling index, channel config, *then* the SBR extension (AOT 5/29). Reading the extension first turned an Instagram HE-AAC into AAC-LTP at 16 kHz.
- **Reference decoders:** compare Opus with `-c:a libopus` (FFmpeg's internal decoder differs on hybrid frames) and MP3 with the ffmpeg CLI (it trims LAME delay; the bridge does not).
- **Open:** VOB/MPG written by FFmpeg's PS muxer (`muxdelay` 0.7 s) puts audio up to 0.7 s behind video in file order; `pump_for` stops at a 16-frame / 0.25 s video reserve, so sound starves after ~1 s. Measure the lag with ffprobe packet order before blaming the decoder.
