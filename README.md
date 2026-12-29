<p align="right"><picture><source media="(prefers-color-scheme: light)" srcset="docs/readme/logo-light.svg"><img alt="rpv" src="docs/readme/logo.svg" width="76" align="left"></picture><b>English</b> · <a href="README.pt-BR.md">Português</a> · <a href="README.zh-CN.md">中⁠文</a>&nbsp;·&nbsp;<a href="README.ja.md">日⁠本⁠語</a></p>

<p align="center">
  <img alt="rpv, a video player with GPU upscaling and frame interpolation. Same file, better picture: the same frame of an old anime DVD with a line sweeping across it, the DVD on the left and rpv on the right" src="docs/readme/en/hero.svg" width="100%">
</p>

<p align="center">
  <a href="https://apps.microsoft.com/detail/9NGRKFDMGC6B"><picture><source media="(prefers-color-scheme: light)" srcset="docs/readme/en/get-store-light.svg"><img alt="Get rpv from the Microsoft Store, for Windows 10 and 11" src="docs/readme/en/get-store.svg" width="268"></picture></a>&nbsp;
  <a href="https://github.com/pedronalis/rpv/releases/download/v1.0.2/rpv-setup.exe"><picture><source media="(prefers-color-scheme: light)" srcset="docs/readme/en/get-windows-light.svg"><img alt="Download the Windows installer, rpv-setup.exe" src="docs/readme/en/get-windows.svg" width="268"></picture></a>&nbsp;
  <a href="https://github.com/pedronalis/rpv/releases/download/v1.0.2/rpv-x86_64.AppImage"><picture><source media="(prefers-color-scheme: light)" srcset="docs/readme/get-linux-light.svg"><img alt="Download the Linux AppImage" src="docs/readme/get-linux.svg" width="268"></picture></a>&nbsp;
</p>

<p align="center">
  rpv plays the movies, series and anime already on your computer.<br>As they play, it cleans up the blocks, banding and halos left by compression.
</p>

<p align="center">
  <a href="https://github.com/pedronalis/rpv/releases/tag/v1.0.2">Version 1.0.2</a>, 27 MB. Free and open source, with no ads and no telemetry.<br><br>
</p>

<p align="center">
  <img alt="Close-up of a character in a 720p file, as it comes" src="docs/readme/en/close-original.svg" width="50%"><img alt="The same close-up with rpv, with cleaner lines around the eyes and glasses" src="docs/readme/close-rpv.svg" width="50%">
</p>

<p align="center">
  On anime, a small network made for rpv redraws every frame at twice the size.<br>On films and series, rpv removes the blocks and banding and keeps the grain.
</p>

<p align="center">
  <a href="https://pedronalis.github.io/rpv/">Drag the slider yourself on the site</a><br><br>
</p>

<p align="center">
  <img alt="rpv's start screen, with the last video ready to resume" src="docs/readme/en/home.webp" width="100%">
</p>

<p align="center">
  <picture><source media="(prefers-color-scheme: light)" srcset="docs/readme/en/h-pans-light.svg"><img alt="Smooth pans, untouched drawings" src="docs/readme/en/h-pans.svg" width="622"></picture>
</p>

<p align="center">
  <img alt="A camera pan in slow motion, with the original 24 fps on the left and rpv on the right" src="docs/readme/motion.webp" width="100%">
</p>

<p align="center">
  When the camera moves, rpv fills in the missing frames. The characters keep their own timing.<br>Shown in slow motion.
</p>

<p align="center">
  <picture><source media="(prefers-color-scheme: light)" srcset="docs/readme/en/h-ready-light.svg"><img alt="Ready on the first video" src="docs/readme/en/h-ready.svg" width="622"></picture>
</p>

<p align="center">
  <img alt="A film playing in rpv, with the title above and the controls below" src="docs/readme/en/play.webp" width="100%">
</p>

<p align="center">
  Restoration is already on when you open a file. Press <kbd>Shift</kbd> <kbd>B</kbd> to compare with the original.
</p>

<p align="center">
  <picture><source media="(prefers-color-scheme: light)" srcset="docs/readme/en/h-settings-light.svg"><img alt="Settings without leaving the film" src="docs/readme/en/h-settings.svg" width="622"></picture>
</p>

<p align="center">
  <img alt="The settings screen over a paused film: picture, motion, subtitles and languages" src="docs/readme/en/settings.webp" width="100%">
</p>

<p align="center">
  <picture><source media="(prefers-color-scheme: light)" srcset="docs/readme/en/h-formats-light.svg"><img alt="It opens what you already have" src="docs/readme/en/h-formats.svg" width="622"></picture>
</p>

<p align="center">
  MKV, MP4, AVI, MOV, WMV, the VOB files of a DVD and 37 other extensions, music included.<br>Subtitles in ASS, SRT, WebVTT, PGS, VobSub and DVB. The decoders are written in Rust, with no FFmpeg.
</p>

<p align="center">
  <a name="install"></a><picture><source media="(prefers-color-scheme: light)" srcset="docs/readme/en/h-install-light.svg"><img alt="Get rpv" src="docs/readme/en/h-install.svg" width="622"></picture>
</p>

<p align="center">
  <a href="https://apps.microsoft.com/detail/9NGRKFDMGC6B"><picture><source media="(prefers-color-scheme: light)" srcset="docs/readme/en/get-store-light.svg"><img alt="Get rpv from the Microsoft Store, for Windows 10 and 11" src="docs/readme/en/get-store.svg" width="268"></picture></a>&nbsp;
  <a href="https://github.com/pedronalis/rpv/releases/download/v1.0.2/rpv-setup.exe"><picture><source media="(prefers-color-scheme: light)" srcset="docs/readme/en/get-windows-light.svg"><img alt="Download the Windows installer, rpv-setup.exe" src="docs/readme/en/get-windows.svg" width="268"></picture></a>&nbsp;
  <a href="https://github.com/pedronalis/rpv/releases/download/v1.0.2/rpv-x86_64.AppImage"><picture><source media="(prefers-color-scheme: light)" srcset="docs/readme/get-linux-light.svg"><img alt="Download the Linux AppImage" src="docs/readme/get-linux.svg" width="268"></picture></a>&nbsp;
</p>

Needs Windows 10 or 11, or Linux with glibc 2.35 or newer, and a graphics card with Vulkan 1.3. The Windows installer isn't signed yet, so SmartScreen warns the first time: click **More info**, then **Run anyway**. The Microsoft Store version doesn't show that warning.

With [Scoop](https://scoop.sh):

```sh
scoop bucket add pedronalis https://github.com/pedronalis/scoop-bucket
scoop install rpv
```

On Linux, let the AppImage run and open it:

```sh
chmod +x rpv-x86_64.AppImage
./rpv-x86_64.AppImage
```

<details>
<summary><b>How it compares with mpv + Anime4K, SVP and madVR</b></summary>
<br>

<p align="center"><img alt="1440p comparison of Original 720p and 480p anime vs mpv + Anime4K v4 Mode A (HQ) vs rpv v0.3.0 Redrawn 2x" src="site/assets/vs-anime4k-1440p.png" width="900"></p>

<p align="center"><sub>Aligned 1440p captures on compressed 720p (3x crop) and 480p (3.5x crop) anime: Anime4K Mode A (HQ) smooths out native skin and wall grain, while rpv v0.3.0 removes blocks and keeps grain intact. <a href="https://pedronalis.github.io/rpv/">Drag the full 1440p Anime4K vs rpv slider</a> or read the <a href="https://pedronalis.github.io/rpv/vs/anime4k.html">full Anime4K comparison</a>. See also <a href="https://pedronalis.github.io/rpv/vs/svp.html">rpv vs SVP</a> and <a href="https://pedronalis.github.io/rpv/vs/lossless-scaling.html">rpv vs Lossless Scaling</a>.</sub></p>

| | rpv | mpv + Anime4K | SVP 4 | madVR |
|---|---|---|---|---|
| What it is | Standalone player for local files, with restoration and motion interpolation inside | mpv player plus Anime4K, a set of GLSL upscaling and denoising shaders | Frame interpolation (RIFE, NVIDIA Optical Flow) that plugs into other players | DirectShow video renderer; its changelog lists NGU scaling and a "reduce compression artifacts" option |
| Setup | One installer or AppImage, restoration on at first run | Install mpv, then add the shaders by following Anime4K's GLSL instructions | Install SVP plus a supported player (VLC or mpv on Linux; VLC, IINA or mpv on macOS) | Unzip, run `install.bat` with admin rights, select madVR as the renderer in the player |
| Source it is tuned for | Compressed anime for the neural redraw (the demo scenes are 480p and 720p); the shader cleanup runs on any video | Native 1080p anime; Anime4K's README says it is not optimized for 720p, 480p or DVD | Frame interpolation for general video playback | Any video |
| Platforms | Windows 10/11 64-bit; Linux x86_64 with glibc 2.35+; Vulkan 1.3 GPU | mpv: Linux, Windows 10 1607+, macOS 10.15+; mpv.io also lists Android and BSDs. Anime4K has guides for mpv, Plex and IINA | Windows 10+, macOS 13+, Linux; iOS, Android and TV apps sold separately | Windows (DirectShow); Direct3D 9 GPU |
| Price and license | Free, GPL-3.0-or-later | Free; mpv GPLv2+, Anime4K MIT | US$ 12.99 lifetime license per Windows or macOS computer, 30-day trial | Free download from madshi.net; personal-use EULA, no source code |
| Engine | Own Rust demuxers and decoders, no FFmpeg; Vulkan 1.3 in rgba16f | FFmpeg and libplacebo | Works next to the player you choose | Direct3D; the latest build in madVR.zip is v0.92.17 |

- **mpv** runs on macOS, Android and BSDs, where rpv has no build. If most of your files are native 1080p, the source Anime4K is built for, mpv with Anime4K where supported is the closer fit, and mpv lets you load your own GLSL shaders with `--glsl-shaders`.
- **SVP** fits if you want RIFE interpolation on movies and live action, where rpv's Full mode doesn't run yet, if you watch on macOS, or if you want motion smoothing on a phone or TV through its separately sold apps. It also offers NVIDIA Optical Flow and HDR support.
- **madVR** fits if you already run MPC-HC on Windows and rely on its HDR tone mapping and display calibration settings.
- **rpv's own limits:** it needs a Vulkan 1.3 graphics card, there is no macOS build, and the Windows installer is not Authenticode-signed yet, so SmartScreen warns on first launch. On an RTX 3080 Ti under Linux Wayland we measured 4.3 ms per 2x restoration pass at 1080p (1.26 ms at 720p, 0.63 ms at 480p) and 2.12 ms warm per interpolated instant at 1080p for Camera mode (`RIFE-Canvas` on RIFE 4.26, adaptive stride up to 165 Hz). Above we captured aligned 1440p frames against `mpv + Anime4K Mode A (HQ)`; SVP and madVR remain documented-spec comparisons only.

</details>

<details>
<summary><b>Speed, codecs and how it works inside</b></summary>
<br>

| Pass / Build | 480p | 720p | 1080p | Notes |
| --- | ---: | ---: | ---: | --- |
| `Redrawn 2x` (317 KB neural) | 0.63&nbsp;ms | 1.26&nbsp;ms | 4.30&nbsp;ms | RTX 3080 Ti, Vulkan `rgba16f`, grain kept |
| `Camera` (`RIFE-Canvas` 4.26) | - | - | 2.12&nbsp;ms | Warm GPU, skips 12 fps character steps |
| Cold-to-warm launch | - | - | 0.6 to 1.0&nbsp;s | Shader cache warm, zero FFmpeg deps |
| Binaries (`v1.0.2`) | - | - | 26.1 / 27.0 MiB | Linux AppImage / Windows setup, Ed25519-signed |

- **Pure-Rust demuxers and software decoders:** MKV, WebM, MP4, MOV, AVI, TS/M2TS, VOB, WMV, FLV, Ogg; H.264 (including 10-bit Hi10p), HEVC, AV1, VP9, VP8, MPEG-2, DivX/Xvid, VC-1, ProRes, DNxHD, Theora; AAC, AC-3, DTS, TrueHD, FLAC, Opus, MP3, Vorbis, PCM, ALAC, WMA, and more.
- **Vulkan Video hardware decode:** H.264, HEVC, AV1, and VP9 decode through `ash` / Vulkan Video, falling back automatically to Rust software decoders when needed.
- **Own WGSL/SPIR-V neural pipeline:** `Restore1xAnime`, `Restore2xAnime` and `RIFE-Canvas` camera interpolation (on RIFE 4.26) run directly in a linear `rgba16f` Vulkan pipeline (with INT8 cooperative-matrix acceleration when supported), sharing refresh budgets cooperatively with motion interpolation.
- **Slower graphics cards:** while a video plays, rpv checks how busy the graphics card is and, if the card can't keep up, steps motion and then picture down on its own.
- **Own subtitle & UI stack:** custom ASS/SSA, SRT, WebVTT, PGS, VobSub, and DVB rendering directly into GPU overlays.

</details>

<details>
<summary><b>Check the signature of a download</b></summary>
<br>

Every release publishes `SHA256SUMS.txt` and its raw 64-byte Ed25519 signature `SHA256SUMS.txt.sig`. Save the pinned public key below as `rpv-release.pub` and verify before checking hashes:

```sh
cat <<'EOF' > rpv-release.pub
-----BEGIN PUBLIC KEY-----
MCowBQYDK2VwAyEAc8Nx4iWH1BA0Ft6QHx1b8Q4crQyF2TD/KbBuHjAZFuA=
-----END PUBLIC KEY-----
EOF
openssl pkeyutl -verify -pubin -inkey rpv-release.pub -rawin -in SHA256SUMS.txt -sigfile SHA256SUMS.txt.sig
sha256sum -c --ignore-missing SHA256SUMS.txt
```

</details>

<details>
<summary><b>Build it from source</b></summary>
<br>

You need Rust 1.98 and the ALSA headers (`libasound2-dev` or `alsa-lib-devel`).

```sh
cargo build --release -p rpv
./target/release/rpv video.mkv
```

The network files live in `packaging/models` (9 files): point `RPV_MODELS_DIR` at that folder to run a build from source. `scripts/install.sh` installs a build in `~/.local`; `scripts/build-windows-zip.sh`, `packaging/windows/build.sh`, and `packaging/linux/build-appimage.sh` make the release files.

</details>

<details>
<summary><b>Credits and license</b></summary>
<br>

- The Full motion mode runs the weights of [RIFE 4.26](https://github.com/hzwer/Practical-RIFE) (MIT) on rpv's own GPU code.
- The `rpv-restore2x-anime-v3` weights are trained in-house using synthetic degradations and [Real-ESRGAN](https://github.com/xinntao/Real-ESRGAN) (`realesr-animevideov3.pth`, BSD-3-Clause) as the sole offline teacher. Neither the teacher's code nor weights are shipped with rpv.
- The interface uses the [Newsreader](https://github.com/productiontype/Newsreader) typeface (SIL Open Font License 1.1).
- The Windows installer is compiled with [Inno Setup](https://jrsoftware.org/isinfo.php) (Inno Setup License).
- mpv, Anime4K, SVP, madVR, MPC-HC, VLC and IINA are trademarks or projects of their respective owners and are named here only for comparison.

`rpv`'s Rust engine, WGSL shaders, and documentation are free and open-source software licensed under the **GNU General Public License v3.0 or later** ([LICENSE](LICENSE), `GPL-3.0-or-later`), Copyright (c) 2026 Pedro Guina Saltareli. Model weights and third-party components have distinct provenance documented in [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md): `RIFE 4.26` is MIT, `Newsreader` is SIL OFL 1.1, and `rpv-restore2x-anime-v3` was trained offline with BSD-3-Clause teacher outputs and synthetic degradations. Bug reports and Pull Requests are governed by [CONTRIBUTING.md](CONTRIBUTING.md).

</details>

<details>
<summary><b>AI-assisted development</b></summary>
<br>

Large parts of rpv's Rust code, WGSL shaders, and tests were written with AI coding agents under human review and direction. Every shipped build is verified against Vulkan validation layers (`VK_LAYER_KHRONOS_validation`), automated CPU/GPU test suites, isolated Wayland compositor frame-pacing checks, and manual two-stage blind visual comparisons (3x zoomed line crops and full 1440p frames) before release. All shipped code and WGSL shaders are in-house Rust/WGSL licensed under GPL-3.0-or-later; model weights and offline training provenance are listed in [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md).

</details>

<p align="center">
  <a href="docs/guide/README.md">Guide</a> · <a href="docs/guide/shortcuts-and-config.md">Shortcuts</a> · <a href="docs/guide/troubleshooting.md">Troubleshooting</a> · <a href="ROADMAP.md">Roadmap</a> · <a href="CONTRIBUTING.md">Contributing</a> · <a name="code-signing-policy"></a><a href="docs/code-signing-policy.md">Code signing policy</a> · <a href="https://ko-fi.com/pedronalis">Support rpv on Ko-fi</a>
</p>
