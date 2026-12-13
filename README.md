<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/design/logo/rpv-wordmark.svg">
    <img alt="rpv" src="docs/design/logo/rpv-wordmark-light.svg" width="300">
  </picture>
</p>

<p align="center">A video player for anime that cleans compression damage off the picture, on your graphics card.</p>

<p align="center"><b>English</b> · <a href="README.pt-BR.md">Português</a> · <a href="README.zh-CN.md">简体中文</a> · <a href="README.ja.md">日本語</a></p>

<p align="center">
  <a href="https://github.com/pedronalis/rpv/releases/latest"><img alt="Latest release" src="https://img.shields.io/github/v/release/pedronalis/rpv?style=flat-square&logo=github&logoColor=ecb86e&label=Release&labelColor=0b0b0c&color=27272a"></a>
  <a href="#built-from-scratch-no-ffmpeg"><img alt="Rust — no FFmpeg" src="https://img.shields.io/badge/Rust-no%20FFmpeg-27272a?style=flat-square&logo=rust&logoColor=ecb86e&labelColor=0b0b0c"></a>
  <a href="#requirements"><img alt="Vulkan 1.3" src="https://img.shields.io/badge/Vulkan-1.3-27272a?style=flat-square&logo=vulkan&logoColor=ecb86e&labelColor=0b0b0c"></a>
  <a href="LICENSE"><img alt="GPL-3.0 license" src="https://img.shields.io/badge/License-GPLv3-27272a?style=flat-square&labelColor=0b0b0c"></a>
  <a href="https://ko-fi.com/pedronalis"><img alt="Support rpv on Ko-fi" src="https://img.shields.io/badge/Ko--fi-Support%20rpv-ecb86e?style=flat-square&logo=ko-fi&logoColor=ecb86e&labelColor=0b0b0c"></a>
</p>

<p align="center">
  <a href="https://github.com/pedronalis/rpv/releases/latest/download/rpv-setup.exe"><img alt="Download for Windows" src="https://img.shields.io/badge/Windows-rpv--setup.exe-ecb86e?style=for-the-badge&labelColor=0b0b0c"></a>
  <a href="https://github.com/pedronalis/rpv/releases/latest/download/rpv-x86_64.AppImage"><img alt="Download for Linux" src="https://img.shields.io/badge/Linux-AppImage-ecb86e?style=for-the-badge&labelColor=0b0b0c"></a>
</p>

<p align="center"><img alt="Before and after comparison showing 480p and 720p anime restoration on GPU" src="docs/readme/before-after.png" width="900"></p>

<p align="center"><a href="https://pedronalis.github.io/rpv/">Interactive 1440p before/after slider</a> · Captured from rpv's 1440p GPU output for demonstration.</p>

https://github.com/user-attachments/assets/54205dc0-38c2-45b1-9b82-9be3327b5637

<p align="center"><sub>Camera motion mode: Original (24 fps) vs rpv Camera mode (60 fps) on a continuous pan.</sub></p>

## What it does

- **Plays nearly everything, with no FFmpeg.** Native Rust demuxers and decoders handle modern and legacy containers, video, and audio without bundling FFmpeg.
- **Decodes on the graphics card.** Uses Vulkan Video hardware decoding when available, falling back automatically to rpv's own software decoders.
- **Restores anime.** Its own neural networks remove blocks, banding and ringing from compressed episodes, keep the grain, and can redraw the picture at twice the size.
- **Smooth pans without warped drawings.** The Camera motion mode moves only what follows the camera between frames; the drawings still change at their own time.
- **Subtitles drawn by rpv.** ASS/SSA with their styles, SRT, WebVTT, PGS, VobSub and DVB.
- **Four languages.** English, Português, 简体中文 and 日本語, chosen in the installer and in the settings.

## Built from scratch, no FFmpeg

- **Pure-Rust demuxers and software decoders:** MKV, WebM, MP4, AVI, TS, VOB, WMV, FLV, Ogg; H.264 (including 10-bit Hi10p), HEVC, AV1, VP9, MPEG-2, DivX/Xvid; AAC, AC-3, DTS, TrueHD, FLAC, Opus, and more.
- **Vulkan Video hardware decode:** H.264, HEVC, AV1, and VP9 decode through `ash` / Vulkan Video, falling back seamlessly to Rust software decoders when needed.
- **In-house WGSL/SPIR-V neural pipeline:** `Restore1xAnime` and `Restore2xAnime` run directly in a linear `rgba16f` Vulkan pipeline (with INT8 cooperative-matrix acceleration when supported), sharing refresh budgets cooperatively with motion interpolation.
- **Own subtitle & UI stack:** custom ASS/SSA, SRT, WebVTT, PGS, VobSub, and DVB rendering directly into GPU overlays.

## Requirements

- Windows 10 or 11, 64-bit, or Linux with glibc 2.35 or newer (Ubuntu 22.04, Debian 12, Fedora 36 and later).
- A graphics card with Vulkan 1.3.

## Install

**Windows:** download `rpv-setup.exe` and open it, or install via Winget:

```powershell
winget install pedronalis.rpv
```

Because the installer isn't Authenticode-signed yet, SmartScreen warns on first launch: click **More info**, then **Run anyway**.

<p align="center"><img alt="rpv's installer" src="docs/readme/setup-en.png" width="560"></p>

**Linux:** download `rpv-x86_64.AppImage`, or install `rpv-bin` from the AUR on Arch Linux (`yay -S rpv-bin`):

```sh
chmod +x rpv-x86_64.AppImage
./rpv-x86_64.AppImage
```

The first run starts with restoration on, as on Windows. The settings live in `~/.config/rpv/rpv.conf`.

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

The network files aren't in the repository: extract `usr/share/rpv/models` from the AppImage (`./rpv-x86_64.AppImage --appimage-extract`) and point `RPV_MODELS_DIR` at that folder. `scripts/install.sh` installs a build in `~/.local`; `scripts/build-windows-zip.sh`, `packaging/windows/build.sh`, and `packaging/linux/build-appimage.sh` make the release files.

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
- **Film compression cleanup:** a dedicated in-house restoration model (`rpv-restore1x-film`) for live-action movies and series without scrubbing real film grain or skin detail.
- **Instant seek and stability:** keyframe preview while decoding long-GOP seeks, DVD and 4K HDR pacing tuning, tighter-VRAM fallback, and Windows signing/hardware validation.

Full list in [ROADMAP.md](ROADMAP.md).

## Support

`rpv` is free and open-source software built independently. If it makes your anime look better, you can support development on [Ko-fi](https://ko-fi.com/pedronalis).

<a href="https://ko-fi.com/pedronalis"><img alt="Support rpv on Ko-fi" src="https://img.shields.io/badge/Ko--fi-Support%20rpv-ecb86e?style=for-the-badge&logo=ko-fi&logoColor=ecb86e&labelColor=0b0b0c"></a>

## Credits

- The Full motion mode runs the weights of [RIFE 4.26](https://github.com/hzwer/Practical-RIFE) (MIT) on rpv's own GPU code.
- The interface uses the [Newsreader](https://github.com/productiontype/Newsreader) typeface (SIL Open Font License).

## License and contributing

`rpv` (including its Rust engine, WGSL shaders, and restoration model weights distributed in releases) is free and open-source software licensed under the **GNU General Public License v3.0 or later** ([LICENSE](LICENSE), `GPL-3.0-or-later`), Copyright (c) 2026 Pedro Guina Saltareli. Third-party components listed in Credits remain under their respective licenses (`RIFE 4.26` under MIT, `Newsreader` typeface under SIL Open Font License 1.1). Bug reports and Pull Requests are governed by [CONTRIBUTING.md](CONTRIBUTING.md).
