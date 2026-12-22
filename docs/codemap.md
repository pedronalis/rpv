# RPV code map

Navigation aid, not documentation. Generated 2026-11-14 from `main` at commit 720282a, using `code-map` and module doc comments. Paths are relative to `crates/`. Refresh with `code-map <crate>` after structural changes.

Conventions: every codec/demuxer crate is a native Rust decoder with no device access, plugged into the traits in `rpv-core`. No FFmpeg is linked by default (`rpv-bridge` is the feature-gated last resort).

## rpv (player binary and library)
The player: window, Vulkan presentation, playback pipeline, pacing, interpolation, subtitles, UI. `rpv/src/main.rs` is the app (`Opts`, `App`, `Home`, `main`).
- `rpv/src/playback.rs` (+ `playback_video*.rs`, `playback_audio*.rs`, `playback_source.rs`, `playback_buffered.rs`): demux, decode and hand out frames. Know `Playback`, `Frame`, `seconds`, `picture_at`, `duration_of`.
- `rpv/src/pacing.rs`: exact pacing, each source frame on N equally spaced presents, VRR handling. Know `Mode`, `slots`, `VrrSeen`, `PresentCaps`.
- `rpv/src/selection.rs`: `SelectionClock`, frame selection locked to the previous vblank phase.
- `rpv/src/interp.rs`: in-between pictures on the GPU (`--interp`, `u` key). Know `Mode`, `Kind`, `Interp`.
- `rpv/src/camera_rife.rs`: unified `RIFE-Canvas` `Mode::Camera` engine over shared RIFE 4.26 (`SharedRife`, planar uploads, `SavedCanvas` + `final_yuv`, 165 Hz adaptive stride handover).
- `rpv/src/motion_path.rs`: `CameraPath`, the camera's even path through measured picture positions.
- `rpv/src/gpu.rs` (+ `gpu_video`, `gpu_swapchain`, `gpu_osd`, `gpu_subtitle`, `gpu_output`, `gpu_hdr`, `gpu_profile`, `gpu_quality`, `gpu_resources`): Vulkan renderer. Know `Gpu`; shaders are `video.wgsl`, `osd.wgsl`, `subtitle.wgsl`.
- `rpv/src/hdr_output.rs`, `rpv/src/hdr_wayland.rs`, `rpv/src/hypr_vrr.rs`: per-surface HDR transactions (`OutputKey`, `SupportCache`) and Hyprland VRR detection (`VrrWatch`).
- `rpv/src/audio.rs`: device-paced audio and the silent clock fallback. Know `Audio`, `AudioControl`.
- `rpv/src/subtitle*.rs`, `rpv/src/rich_subtitle.rs`, `rpv/src/subtitle_vtt/`, `rpv/src/overlay.rs`: subtitle decode, layout and OSD text. Know `Overlay`, `TextRenderer`.
- `rpv/src/ui/` (`home.rs`, `episode.rs`, `card.rs`, `layout.rs`, `draw.rs`, `icons.rs`, `data.rs`): home screen and episode list.
- `rpv/src/settings.rs`, `rpv/src/tracks.rs`, `rpv/src/controls.rs`, `rpv/src/dnd.rs`: `rpv.conf` (`Settings`, `Key`), track choice (`choose`, `Preferences`), episode siblings (`siblings`, `natural_cmp`), Wayland drag and drop.
- `rpv/src/timing.rs`, `rpv/src/bin/rpv-timing-check.rs`: per-frame CSV timing log and its analysis (`Row`, `Report`, `analyze`). `rpv-pktcmp.rs` compares packet streams.
- `rpv/src/image_quality.rs`, `rpv/src/planar.rs`, `rpv/src/ffmpeg.rs`: image-quality cache, tight planar uploads (`Upload`), FFmpeg-or-Unsupported stubs.

## rpv-core
Shared types and traits for every other crate; `rpv-core/src/lib.rs` holds almost all of it.
- Know `Demuxer`, `VideoDecoder`, `AudioDecoder` (traits), `Packet`, `StreamInfo`, `Codec`, `VideoFrame`, `AudioFrame`, `PixelFormat`, `ColorInfo`, `Error`, `Rational`.
- `rpv-core/src/bits.rs` (`BitReader`, `nal_units`), `container.rs` (`Input`, EBML helpers), `best_effort.rs`, `clock.rs` (`monotonic_ns`), `cover.rs`, `hdr.rs`, `md5.rs`, `video_metadata.rs`.

## GPU video and image
- `rpv-vkvideo`: Vulkan Video device context and hardware decoders, plus motion. `lib.rs` (`DeviceContext`, `CodecCaps`), `decoder.rs` (`H264Decoder`, `VkDecoder`), `hevc_decoder.rs`, `av1_decoder.rs`, `vp9_decoder.rs`, `frame.rs` (`GpuFrame`, `Lease`), `video_session.rs`, `recovery.rs`, `grain.rs` (AV1 grain), `pan_detect.rs` (4-DOF/6-DOF flow-space pan detector), `motion.rs` + `motion.wgsl` (optical flow fallback for `Steady`/`Light`/non-INT8, `Motion`, `Pair`, `PairVerdict`). Bins: `rpv-vkprobe`, `rpv-vkbench`, `rpv-vkmd5`, `rpv-motion-bench`.
- `rpv-image-vk`: windowless Vulkan image kernels behind a guarded lease (`Engine`, `Context`, `Precision`; `graph.rs`, `production.rs`). Bins: `rpv-image-check`, `rpv-image-probe`, `rpv-image-production-check`.
- `rpv-image`: CPU-only image references and GPU parameter generation (`color.rs`, `filter.rs`, `noise.rs`, `tone.rs`, `metadata.rs`).
- `rpv-still`: JPEG and PNG cover-art decoding. `rpv-text`: font catalog, shaping and glyph outlines (`catalog.rs`, `shape.rs`, `outline.rs`).

## Bitstream parsers (no device access)
`rpv-h264`, `rpv-hevc`, `rpv-av1`, `rpv-vp9`: syntax and reference management (`Parser`, `Header`), used by `rpv-vkvideo` and the software decoders. `rpv-probe`: bounded elementary-stream probing for TS/PS.

## Software video decoders (each exposes `Decoder` implementing `VideoDecoder`)
`rpv-h264sw`, `rpv-hevcsw`, `rpv-av1sw`, `rpv-vp8`, `rpv-vp9sw`, `rpv-vc1`, `rpv-mpeg2v`, `rpv-mpeg4v` (DivX/Xvid/MSMPEG4), `rpv-theora`, `rpv-prores`, `rpv-dnxhd`.

## Audio decoders (each exposes `Decoder` implementing `AudioDecoder`)
Lossy: `rpv-aac`, `rpv-ac3` (AC-3/E-AC-3), `rpv-dts`, `rpv-mp3` (MP1/2/3), `rpv-opus`, `rpv-vorbis`, `rpv-wma`, `rpv-speex`, `rpv-amr`.
Lossless and PCM: `rpv-flac`, `rpv-alac`, `rpv-ape`, `rpv-tta`, `rpv-wavpack`, `rpv-truehd`, `rpv-dsd` (DSD to PCM), `rpv-pcm`, `rpv-adpcm`.
Shared DSP: `rpv-dsp` (FFT, IMDCT), `rpv-resample` (sample-rate conversion and remixing).

## Demuxers (each exposes a `*Demuxer` implementing `Demuxer`)
`rpv-mkv` (`MkvDemuxer`), `rpv-mp4` (`Mp4Demuxer`), `rpv-ts` (`TsDemuxer`, M2TS), `rpv-ps` (`PsDemuxer`, VOB), `rpv-avi`, `rpv-asf` (WMV/WMA), `rpv-flv`, `rpv-ogg`; audio containers live in their codec crates (`rpv-flac`, `rpv-mp3`, `rpv-ape`, `rpv-wavpack`, `rpv-pcm`, `rpv-amr`, `rpv-dsd`). `rpv-bridge`: temporary FFmpeg demux/codec bridge, feature-gated.

## Subtitles
`rpv-ass` (ASS/SSA parsing), `rpv-assrender` (`LayoutEngine`, CPU layout and rasterization), `rpv-webvtt`, `rpv-pgs`, `rpv-vobsub`, `rpv-dvbsub`.

## scripts/ (only what AGENTS.md names)
- `scripts/cpu-proof-guard.py`: runs every CPU build, test, fuzz and oracle (`--heavy -- <command>`); exit 75 means it yielded.
- `scripts/phase3-screen-guard.py`: timing proofs, drains owned CPU work before starting the player.
- `scripts/phase7-offscreen-guard.py`: GPU/offscreen proof guard (shared GPU lock and display guards).
- Other proof scripts: `scripts/phase7-production-suite.py`, `scripts/phase7-timing.py`, `scripts/run-phase3-episodes.py`, `scripts/ui-timing.py`; each has a `test_*.py` beside it.
