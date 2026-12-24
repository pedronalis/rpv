<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/design/logo/rpv-wordmark.svg">
    <img alt="rpv" src="docs/design/logo/rpv-wordmark-light.svg" width="300">
  </picture>
</p>

<p align="center"><b>English</b> · <a href="README.pt-BR.md">Português</a> · <a href="README.zh-CN.md">简体中文</a> · <a href="README.ja.md">日本語</a></p>

<p align="center">
  <a href="https://github.com/pedronalis/rpv/releases/tag/v0.5.0"><img alt="Latest release" src="https://img.shields.io/badge/Release-v0.5.0-27272a?style=flat-square&logo=github&logoColor=ecb86e&label=Release&labelColor=0b0b0c&color=27272a"></a>
  <a href="#built-from-scratch-no-ffmpeg"><img alt="Rust, no FFmpeg" src="https://img.shields.io/badge/Rust-no%20FFmpeg-27272a?style=flat-square&logo=rust&logoColor=ecb86e&labelColor=0b0b0c"></a>
  <a href="#requirements"><img alt="Vulkan 1.3" src="https://img.shields.io/badge/Vulkan-1.3-27272a?style=flat-square&logo=vulkan&logoColor=ecb86e&labelColor=0b0b0c"></a>
  <a href="LICENSE"><img alt="GPL-3.0 license" src="https://img.shields.io/badge/License-GPLv3-27272a?style=flat-square&labelColor=0b0b0c"></a>
  <a href="https://ko-fi.com/pedronalis"><img alt="Support rpv on Ko-fi" src="https://img.shields.io/badge/Ko--fi-Support%20rpv-ecb86e?style=flat-square&logo=ko-fi&logoColor=ecb86e&labelColor=0b0b0c"></a>
</p>

# rpv: video player for movies, series and anime with GPU upscaler and frame interpolation

rpv plays the videos already on your computer (movies, series, anime, old DVD rips) and uses the graphics card to clean up compression damage. Blocks, banding and ringing go away, and the grain stays. On anime it goes further as a real-time 2x GPU upscaler that redraws compressed 480p and 720p frames with a network we trained ourselves. Camera mode handles frame interpolation on continuous pans (`RIFE-Canvas` on RIFE 4.26, 1.63 ms warm per interpolated instant at 1080p) while anime drawings keep their own timing.

It's one 39.7 MiB installer for Windows 10/11 or a 35.9 MiB AppImage for Linux, with no mpv shaders to set up. GPL-3.0-or-later, no ads, no telemetry. Get it from the [latest release](https://github.com/pedronalis/rpv/releases/tag/v0.5.0), or try the [before/after slider](https://pedronalis.github.io/rpv/) first.

| Pass / Build | 480p | 720p | 1080p | Notes |
| --- | ---: | ---: | ---: | --- |
| `Redrawn 2x` (317 KB neural) | 0.63 ms | 1.26 ms | 4.30 ms | RTX 3080 Ti, Vulkan `rgba16f`, grain kept |
| `Camera` (`RIFE-Canvas` 4.26) | - | - | 1.63 ms | Warm GPU, skips 12 fps character steps |
| Cold-to-warm launch | - | - | 0.6 to 1.0 s | Shader cache warm, zero FFmpeg deps |
| Binaries (`v0.5.0`) | - | - | 35.9 / 39.7 MiB | Linux AppImage / Windows setup, Ed25519-signed |

## Download and see it

<p align="center">
  <a href="https://github.com/pedronalis/rpv/releases/download/v0.5.0/rpv-setup.exe"><img alt="Download for Windows" src="https://img.shields.io/badge/Windows-rpv--setup.exe-ecb86e?style=for-the-badge&labelColor=0b0b0c"></a>
  <a href="https://github.com/pedronalis/rpv/releases/download/v0.5.0/rpv-x86_64.AppImage"><img alt="Download for Linux" src="https://img.shields.io/badge/Linux-AppImage-ecb86e?style=for-the-badge&labelColor=0b0b0c"></a>
</p>

<p align="center"><img alt="Before and after comparison showing 480p and 720p anime restoration on GPU" src="docs/readme/before-after.png" width="900"></p>

<p align="center"><a href="https://pedronalis.github.io/rpv/">Interactive 1440p before/after slider</a> · <a href="https://www.youtube.com/watch?v=k862mRyyzOo">Demo video on YouTube</a> · <a href="https://pedronalis.github.io/rpv/guide/480p-anime-on-1440p-monitor.html">480p on 1440p guide</a> · Captured from rpv's 1440p GPU output for demonstration.</p>

https://github.com/user-attachments/assets/54205dc0-38c2-45b1-9b82-9be3327b5637

<p align="center"><sub>Camera motion mode: Original (24 fps) vs rpv Camera mode (60 fps) on a continuous pan.</sub></p>

## Movies, series and anime

rpv plays any video on your computer and checks on its own whether a file is anime, because a few parts only run on anime for now.

| | Movies, series and other video | Anime |
|---|---|---|
| Playback, subtitles and GPU decoding | Yes | Yes |
| Shader cleanup (blocks, banding, ringing, grain kept) | Yes | Yes |
| Neural cleanup and 2x redraw | Not yet, a live-action network is on the [roadmap](#roadmap) | Yes |
| Light and Camera motion | Yes | Yes |
| Full motion (RIFE 4.26) | Not yet, Camera runs instead | Yes |

## rpv vs mpv + Anime4K, SVP and madVR

rpv is a complete player with 2x restoration and frame interpolation built in. Anime4K is a set of GLSL shaders that you load into mpv. SVP adds frame interpolation to a player you already have, and madVR is a DirectShow renderer that runs inside MPC-HC or another player that supports it. Below are aligned 1440p captures from 2026-12-17 comparing Original, `mpv 0.41` + official Anime4K v4 Mode A (HQ), and `rpv v0.3.0`, plus 60 fps midpoint dumps comparing Original 24 fps, Full interpolation (RIFE 4.26), and rpv Camera mode (captured on `v0.3.0` with `CamFlow v1`, while `v0.5.0` unifies Camera mode onto `RIFE-Canvas` on RIFE 4.26). For SVP and madVR we did not run comparative captures, so those columns stick to their official documentation (read on 2026-12-14).

<p align="center"><img alt="1440p comparison of Original 720p and 480p anime vs mpv + Anime4K v4 Mode A (HQ) vs rpv v0.3.0 Redrawn 2x" src="site/assets/vs-anime4k-1440p.png" width="900"></p>

<p align="center"><sub>Aligned 1440p captures on compressed 720p (3x crop) and 480p (3.5x crop) anime: Anime4K Mode A (HQ) smooths out native skin and wall grain, while rpv v0.3.0 removes blocks and keeps grain intact. <a href="https://pedronalis.github.io/rpv/">Drag the full 1440p Anime4K vs rpv slider</a> or read the <a href="https://pedronalis.github.io/rpv/vs/anime4k.html">full Anime4K comparison</a>.</sub></p>

<p align="center"><img alt="60 fps motion comparison of Original 24 fps vs Full RIFE 4.26 smearing 12 fps drawings vs rpv Camera mode CamFlow v1" src="site/assets/vs-motion-camera.png" width="900"></p>

<p align="center"><sub>Engine midpoint dumps (t = 0.5) captured on rpv v0.3.0: Full RIFE 4.26 smears a 12 fps character hand into double ghost fingers, while Camera mode (CamFlow v1 on v0.3.0, 0.77 ms warm / 98 MiB VRAM) keeps drawings crisp and advances a 7.1 px/frame diagonal pan smoothly. Starting in v0.5.0, Camera mode runs on unified RIFE-Canvas (RIFE 4.26, 1.63 ms warm per interpolated instant at 1080p). See <a href="https://pedronalis.github.io/rpv/vs/svp.html">rpv vs SVP</a> and <a href="https://pedronalis.github.io/rpv/vs/lossless-scaling.html">rpv vs Lossless Scaling</a>.</sub></p>

| | rpv | mpv + Anime4K | SVP 4 | madVR |
|---|---|---|---|---|
| What it is | Standalone player for local files, with restoration and motion interpolation inside | mpv player plus Anime4K, a set of GLSL upscaling and denoising shaders | Frame interpolation (RIFE, NVIDIA Optical Flow) that plugs into other players | DirectShow video renderer; its changelog lists NGU scaling and a "reduce compression artifacts" option |
| Setup | One installer or AppImage, restoration on at first run | Install mpv, then add the shaders by following Anime4K's GLSL instructions | Install SVP plus a supported player (VLC or mpv on Linux; VLC, IINA or mpv on macOS) | Unzip, run `install.bat` with admin rights, select madVR as the renderer in the player |
| Source it is tuned for | Compressed anime for the neural redraw (the demo scenes are 480p and 720p); the shader cleanup runs on any video | Native 1080p anime; Anime4K's README says it is not optimized for 720p, 480p or DVD | Frame interpolation for general video playback | Any video |
| Platforms | Windows 10/11 64-bit; Linux x86_64 with glibc 2.35+; Vulkan 1.3 GPU | mpv: Linux, Windows 10 1607+, macOS 10.15+; mpv.io also lists Android and BSDs. Anime4K has guides for mpv, Plex and IINA | Windows 10+, macOS 13+, Linux; iOS, Android and TV apps sold separately | Windows (DirectShow); Direct3D 9 GPU |
| Price and license | Free, GPL-3.0-or-later | Free; mpv GPLv2+, Anime4K MIT | US$ 12.99 lifetime license per Windows or macOS computer, 30-day trial | Free download from madshi.net; personal-use EULA, no source code |
| Engine | Own Rust demuxers and decoders, no FFmpeg; Vulkan 1.3 in rgba16f | FFmpeg and libplacebo | Works next to the player you choose | Direct3D; the latest build in madVR.zip is v0.92.17 |

## When mpv, SVP or madVR is the better choice

- **mpv** runs on macOS, Android and BSDs, where rpv has no build. If most of your files are native 1080p, the source Anime4K is built for, mpv with Anime4K where supported is the closer fit, and mpv lets you load your own GLSL shaders with `--glsl-shaders`.
- **SVP** fits if you want RIFE interpolation on movies and live action, where rpv's Full mode doesn't run yet, if you watch on macOS, or if you want motion smoothing on a phone or TV through its separately sold apps. It also offers NVIDIA Optical Flow and HDR support.
- **madVR** fits if you already run MPC-HC on Windows and rely on its HDR tone mapping and display calibration settings.
- **rpv's own limits:** it needs a Vulkan 1.3 graphics card, there is no macOS build, and the Windows installer is not Authenticode-signed yet, so SmartScreen warns on first launch. On an RTX 3080 Ti under Linux Wayland we measured 4.3 ms per 2x restoration pass at 1080p (1.26 ms at 720p, 0.63 ms at 480p) and 1.63 ms warm per interpolated instant at 1080p for Camera mode (`RIFE-Canvas` on RIFE 4.26, adaptive stride up to 165 Hz). Above we captured aligned 1440p frames against `mpv + Anime4K Mode A (HQ)`; SVP and madVR remain documented-spec comparisons only.

## What it does

- **Plays local video files without FFmpeg.** Native Rust demuxers and decoders handle modern and legacy containers, video and audio, with no FFmpeg bundled. Music files play too, with their cover art.
- **Decodes on the graphics card.** Uses Vulkan Video hardware decoding when available, falling back automatically to rpv's own software decoders.
- **Cleans any video.** Shader passes reduce blocks, banding and ringing and keep the grain, whether it's a movie, a series or anime.
- **Restores anime.** Its own neural networks remove blocks, banding and ringing from compressed episodes, keep the grain, and can redraw the picture at twice the size. One 2x pass takes 4.3 ms on an RTX 3080 Ti, and a warm start takes 0.6 to 1.0 s.
- **Smooth pans without warped drawings.** The Camera motion mode moves only what follows the camera between frames; the drawings still change at their own time. The Full mode runs RIFE 4.26 weights on anime when you want every pixel interpolated.
- **The usual controls.** Chapters, speed from 0.25x to 4x, frame-by-frame stepping, and audio and subtitle delay.
- **Subtitles drawn by rpv.** ASS/SSA with their styles, SRT, WebVTT, PGS, VobSub and DVB.
- **Four languages.** English, Português, 简体中文 and 日本語, chosen in the installer and in the settings.

## Built from scratch, no FFmpeg

- **Pure-Rust demuxers and software decoders:** MKV, WebM, MP4, MOV, AVI, TS/M2TS, VOB, WMV, FLV, Ogg; H.264 (including 10-bit Hi10p), HEVC, AV1, VP9, VP8, MPEG-2, DivX/Xvid, VC-1, ProRes, DNxHD, Theora; AAC, AC-3, DTS, TrueHD, FLAC, Opus, MP3, Vorbis, PCM, ALAC, WMA, and more.
- **Vulkan Video hardware decode:** H.264, HEVC, AV1, and VP9 decode through `ash` / Vulkan Video, falling back automatically to Rust software decoders when needed.
- **Own WGSL/SPIR-V neural pipeline:** `Restore1xAnime`, `Restore2xAnime` and `RIFE-Canvas` camera interpolation (on RIFE 4.26) run directly in a linear `rgba16f` Vulkan pipeline (with INT8 cooperative-matrix acceleration when supported), sharing refresh budgets cooperatively with motion interpolation.
- **Own subtitle & UI stack:** custom ASS/SSA, SRT, WebVTT, PGS, VobSub, and DVB rendering directly into GPU overlays.

## Requirements

- Windows 10 or 11, 64-bit, or Linux with glibc 2.35 or newer (Ubuntu 22.04, Debian 12, Fedora 36 and later).
- A graphics card with Vulkan 1.3.

## Install

**Windows:** download `rpv-setup.exe` (39.7 MiB) and open it. A portable zip (34.6 MiB) is also on the release page, or install via Scoop:

```sh
scoop bucket add pedronalis https://github.com/pedronalis/scoop-bucket
scoop install rpv
```

Because the installer isn't Authenticode-signed yet, SmartScreen warns on first launch: click **More info**, then **Run anyway**.

<p align="center"><img alt="rpv's installer" src="docs/readme/setup-en.png" width="560"></p>

**Linux:** download `rpv-x86_64.AppImage` (35.9 MiB):

```sh
chmod +x rpv-x86_64.AppImage
./rpv-x86_64.AppImage
```

As on Windows, the first video opens with restoration on. While it plays, rpv also checks how busy the graphics card is and, if the card can't keep up, steps motion and then picture down on its own. Settings you already chose are left alone. They live in `~/.config/rpv/rpv.conf`.

**Verify releases:** every release publishes `SHA256SUMS.txt` and its raw 64-byte Ed25519 signature `SHA256SUMS.txt.sig`. Save the pinned public key below as `rpv-release.pub` and verify before checking hashes:

```sh
cat <<'EOF' > rpv-release.pub
-----BEGIN PUBLIC KEY-----
MCowBQYDK2VwAyEAc8Nx4iWH1BA0Ft6QHx1b8Q4crQyF2TD/KbBuHjAZFuA=
-----END PUBLIC KEY-----
EOF
openssl pkeyutl -verify -pubin -inkey rpv-release.pub -rawin -in SHA256SUMS.txt -sigfile SHA256SUMS.txt.sig
sha256sum -c --ignore-missing SHA256SUMS.txt
```

## Build from source

You need Rust 1.98 and the ALSA headers (`libasound2-dev` or `alsa-lib-devel`).

```sh
cargo build --release -p rpv
./target/release/rpv video.mkv
```

The network files live in `packaging/models` (9 files): point `RPV_MODELS_DIR` at that folder to run a build from source. `scripts/install.sh` installs a build in `~/.local`; `scripts/build-windows-zip.sh`, `packaging/windows/build.sh`, and `packaging/linux/build-appimage.sh` make the release files.

## Guide

Detailed walkthroughs with English UI screenshots live in **[docs/guide/](docs/guide/README.md)**:

- **[Picture and restoration](docs/guide/image.md)** · `Original` to `Redrawn`, grain guard, and Vulkan Video decode.
- **[Motion and interpolation](docs/guide/motion.md)** · `Light`, `Camera`, and `Full`, pacing, and quality-first fallback.
- **[Subtitles and styles](docs/guide/subtitles.md)** · Tracks panel (`Tab`), custom fonts, and copying ASS styles.
- **[Shortcuts, config, and auto-update](docs/guide/shortcuts-and-config.md)** · Keybindings, `rpv.conf`, and updates.
- **[Info overlay (`I`) and troubleshooting](docs/guide/troubleshooting.md)** · Status messages and logs.

## Roadmap

- **Camera motion mode:** better tracking on fast pans and mixed camera+character scenes, fewer stutters on held pairs, and zero original-frame flashes right after opening or seeking.
- **Anime redraw:** cleaner contour reconstruction on compressed 480p/576p DVDs and 720p encodes while keeping natural grain and avoiding over-smoothing.
- **Film compression cleanup:** a dedicated restoration model (`rpv-restore1x-film`) for live-action movies and series without scrubbing real film grain or skin detail.
- **Instant seek and stability:** keyframe preview while decoding long-GOP seeks, DVD and 4K HDR pacing tuning, and Windows signing/hardware validation.

Full list in [ROADMAP.md](ROADMAP.md).

## Support

`rpv` is free and open-source software built independently. If it makes your videos look better, you can support development on [Ko-fi](https://ko-fi.com/pedronalis).

<a href="https://ko-fi.com/pedronalis"><img alt="Support rpv on Ko-fi" src="https://img.shields.io/badge/Ko--fi-Support%20rpv-ecb86e?style=for-the-badge&logo=ko-fi&logoColor=ecb86e&labelColor=0b0b0c"></a>

## Credits

- The Full motion mode runs the weights of [RIFE 4.26](https://github.com/hzwer/Practical-RIFE) (MIT) on rpv's own GPU code.
- The interface uses the [Newsreader](https://github.com/productiontype/Newsreader) typeface (SIL Open Font License).
- The Windows installer is compiled with [Inno Setup](https://jrsoftware.org/isinfo.php) (Inno Setup License).
- mpv, Anime4K, SVP, madVR, MPC-HC, VLC and IINA are trademarks or projects of their respective owners and are named here only for comparison.

## License and contributing

`rpv` (including its Rust engine, WGSL shaders, and restoration model weights distributed in releases) is free and open-source software licensed under the **GNU General Public License v3.0 or later** ([LICENSE](LICENSE), `GPL-3.0-or-later`), Copyright (c) 2026 Pedro Guina Saltareli. Third-party components listed in Credits remain under their respective licenses (`RIFE 4.26` under MIT, `Newsreader` typeface under SIL Open Font License 1.1). Bug reports and Pull Requests are governed by [CONTRIBUTING.md](CONTRIBUTING.md).

## AI-assisted development

Large parts of rpv's Rust code, WGSL shaders, and tests were written with AI coding agents under human review and direction. Every shipped build is verified against Vulkan validation layers (`VK_LAYER_KHRONOS_validation`), automated CPU/GPU test suites, isolated Wayland compositor frame-pacing checks, and manual two-stage blind visual comparisons (3x zoomed line crops and full 1440p frames) before release. All code, shaders, and restoration weights in this repository are licensed under GPL-3.0-or-later and contain no third-party restoration code or models beyond the MIT-licensed RIFE 4.26 weights credited above.

## Code signing policy

The Windows files (`rpv-setup.exe`, `rpv-inno.exe` and the `rpv.exe` inside `rpv-windows-x86_64.zip`) are built by the [Windows release workflow](.github/workflows/windows-release.yml) on GitHub Actions, from this repository only: the Rust source, the network weights in `packaging/models`, and Inno Setup from a container image pinned by digest.

Team roles:

- Committers and reviewers: [Pedro Guina Saltareli](https://github.com/pedronalis)
- Approvers: [Pedro Guina Saltareli](https://github.com/pedronalis)

Every release is approved by hand before its files are published.

Privacy: rpv has no telemetry and no account. Its only network connection is the update check, which asks `api.github.com` for this repository's latest release when the player opens (at most once an hour) and when the Settings panel opens. A new version is downloaded only when you choose to install it. Turn off Auto-update in Settings, or set `auto-update=no` in `rpv.conf`, and rpv makes no network connection.

Third-party parts shipped in the Windows files: the [RIFE 4.26](https://github.com/hzwer/Practical-RIFE) weights (MIT) and the [Inno Setup](https://jrsoftware.org/isinfo.php) installer engine (Inno Setup License).
