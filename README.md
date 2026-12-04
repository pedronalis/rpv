<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/design/logo/rpv-wordmark.svg">
    <img alt="rpv" src="docs/design/logo/rpv-wordmark-light.svg" width="300">
  </picture>
</p>

<p align="center">A video player for anime that cleans compression damage off the picture, on your graphics card.</p>

<p align="center"><b>English</b> · <a href="README.pt-BR.md">Português</a> · <a href="README.zh-CN.md">简体中文</a> · <a href="README.ja.md">日本語</a></p>

<p align="center">
  <a href="https://github.com/pedronalis/rpv/releases/latest/download/rpv-setup.exe"><img alt="Download for Windows" src="https://img.shields.io/badge/Windows-rpv--setup.exe-ecb86e?style=for-the-badge&labelColor=0b0b0c"></a>
  <a href="https://github.com/pedronalis/rpv/releases/latest/download/rpv-x86_64.AppImage"><img alt="Download for Linux" src="https://img.shields.io/badge/Linux-AppImage-ecb86e?style=for-the-badge&labelColor=0b0b0c"></a>
</p>

<p align="center"><img alt="rpv's home screen" src="docs/readme/home-en.png" width="860"></p>

## What it does

- **Plays nearly everything, with no FFmpeg.** Every container and codec has its own decoder, written in Rust: MKV, WebM, MP4, AVI, TS, VOB, WMV, FLV and Ogg; H.264, HEVC, AV1, VP9, MPEG-2, DivX/Xvid and more; AAC, AC-3, DTS, TrueHD, FLAC, Opus and more.
- **Decodes on the graphics card.** H.264, HEVC, AV1 and VP9 go through Vulkan Video; whatever the card can't do falls back to rpv's own software decoders.
- **Restores anime.** Its own neural networks remove blocks, banding and ringing from compressed episodes, keep the grain, and can redraw the picture at twice the size.
- **Smooth pans without warped drawings.** The Camera motion mode moves only what follows the camera between frames; the drawings still change at their own time.
- **Subtitles drawn by rpv.** ASS/SSA with their styles, SRT, WebVTT, PGS, VobSub and DVB.
- **Four languages.** English, Português, 简体中文 and 日本語, chosen in the installer and in the settings.

## Requirements

- Windows 10 or 11, 64-bit, or Linux with glibc 2.35 or newer (Ubuntu 22.04, Debian 12, Fedora 36 and later).
- A graphics card with Vulkan 1.3.

## Install

**Windows:** download `rpv-setup.exe` and open it. The installer isn't signed, so SmartScreen warns you the first time: click **More info**, then **Run anyway**.

<p align="center"><img alt="rpv's installer" src="docs/readme/setup-en.png" width="560"></p>

**Linux:** download `rpv-x86_64.AppImage`, then:

```sh
chmod +x rpv-x86_64.AppImage
./rpv-x86_64.AppImage
```

The first run starts with restoration on, as on Windows. The settings live in `~/.config/rpv/rpv.conf`.

## Build from source

You need Rust 1.98 and the ALSA headers (`libasound2-dev` or `alsa-lib-devel`).

```sh
cargo build --release -p rpv
./target/release/rpv video.mkv
```

The network files aren't in the repository: extract `usr/share/rpv/models` from the AppImage (`./rpv-x86_64.AppImage --appimage-extract`) and point `RPV_MODELS_DIR` at that folder. `scripts/install.sh` installs a build in `~/.local`; `packaging/windows/build.sh` and `packaging/linux/build-appimage.sh` make the release files.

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

## Credits

- The Full motion mode runs the weights of [RIFE 4.26](https://github.com/hzwer/Practical-RIFE) (MIT) on rpv's own GPU code.
- The interface uses the [Newsreader](https://github.com/productiontype/Newsreader) typeface (SIL Open Font License).

## License and contributing

`rpv` is Source-Available ([LICENSE](LICENSE), All Rights Reserved): you can read the code, run official releases, build locally for personal testing, and submit Pull Requests, while redistribution, commercial use, or derivative players are not permitted without written permission. Bug reports and Pull Requests are welcome under [CONTRIBUTING.md](CONTRIBUTING.md).
