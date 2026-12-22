<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/design/logo/rpv-wordmark.svg">
    <img alt="rpv" src="docs/design/logo/rpv-wordmark-light.svg" width="300">
  </picture>
</p>

<p align="center">播放电影、剧集和动画的视频播放器，在显卡上清除画面中的压缩损伤。</p>

<p align="center"><a href="README.md">English</a> · <a href="README.pt-BR.md">Português</a> · <b>简体中文</b> · <a href="README.ja.md">日本語</a></p>

<p align="center">
  <a href="https://github.com/pedronalis/rpv/releases/tag/v0.5.0"><img alt="最新版本" src="https://img.shields.io/badge/Release-v0.5.0-27272a?style=flat-square&logo=github&logoColor=ecb86e&label=Release&labelColor=0b0b0c&color=27272a"></a>
  <a href="#从零构建无-ffmpeg-依赖"><img alt="Rust — 无 FFmpeg" src="https://img.shields.io/badge/Rust-no%20FFmpeg-27272a?style=flat-square&logo=rust&logoColor=ecb86e&labelColor=0b0b0c"></a>
  <a href="#系统要求"><img alt="Vulkan 1.3" src="https://img.shields.io/badge/Vulkan-1.3-27272a?style=flat-square&logo=vulkan&logoColor=ecb86e&labelColor=0b0b0c"></a>
  <a href="LICENSE"><img alt="GPL-3.0 开源协议" src="https://img.shields.io/badge/License-GPLv3-27272a?style=flat-square&labelColor=0b0b0c"></a>
  <a href="https://ko-fi.com/pedronalis"><img alt="在 Ko-fi 上支持 rpv" src="https://img.shields.io/badge/Ko--fi-%E6%94%AF%E6%8C%81%20rpv-ecb86e?style=flat-square&logo=ko-fi&logoColor=ecb86e&labelColor=0b0b0c"></a>
</p>

rpv 播放你电脑里已有的视频（电影、剧集、动画、老 DVD 压制版），并用显卡清除压缩造成的损伤。色块、色带和振铃会被去掉，颗粒会保留下来。在动画上它还能更进一步，用我们自己训练的网络把画面重绘到两倍尺寸。运镜模式让平移镜头更流畅，而在动画上，作画依然按原来的节拍变化。

Windows 10/11 只需一个 39.7 MiB 的安装程序（另提供 34.6 MiB 便携版 zip），Linux 是一个 35.9 MiB 的 AppImage，不用自己配置 mpv 着色器。GPL-3.0-or-later 授权，无广告，无遥测。可以从[最新版本](https://github.com/pedronalis/rpv/releases/tag/v0.5.0)下载，也可以先试试[前后对比滑块](https://pedronalis.github.io/rpv/zh-CN/)。

<p align="center">
  <a href="https://github.com/pedronalis/rpv/releases/download/v0.5.0/rpv-setup.exe"><img alt="下载 Windows 版" src="https://img.shields.io/badge/Windows-rpv--setup.exe-ecb86e?style=for-the-badge&labelColor=0b0b0c"></a>
  <a href="https://github.com/pedronalis/rpv/releases/download/v0.5.0/rpv-x86_64.AppImage"><img alt="下载 Linux 版" src="https://img.shields.io/badge/Linux-AppImage-ecb86e?style=for-the-badge&labelColor=0b0b0c"></a>
</p>

<p align="center"><img alt="480p 与 720p 动画显卡画质修复前后对比" src="docs/readme/before-after.png" width="900"></p>

<p align="center"><a href="https://pedronalis.github.io/rpv/zh-CN/">1440p 交互式前后对比滑块</a> · <a href="https://www.youtube.com/watch?v=k862mRyyzOo">YouTube 演示视频</a> · <a href="https://pedronalis.github.io/rpv/zh-CN/guide/480p-anime-1440p-monitor.html">1440p 看 480p 指南</a> · 截取自 rpv 1440p GPU 实际输出，仅作演示用途。</p>

https://github.com/user-attachments/assets/54205dc0-38c2-45b1-9b82-9be3327b5637

<p align="center"><sub>运镜模式对比：原片（24 fps）vs rpv 运镜模式（60 fps）连续平移画面。</sub></p>

## 电影、剧集与动画

rpv 能播放电脑里的任何视频，并会自动判断文件是不是动画，因为有几项功能目前只在动画上运行。

| | 电影、剧集及其他视频 | 动画 |
|---|---|---|
| 播放、字幕与显卡解码 | 支持 | 支持 |
| 着色器清理（色块、色带、振铃，保留颗粒） | 支持 | 支持 |
| 神经网络清理与 2 倍重绘 | 暂不支持，实拍网络已列入[路线图](#路线图) | 支持 |
| 轻度与运镜插帧 | 支持 | 支持 |
| 完整插帧（RIFE 4.26） | 暂不支持，改用运镜模式 | 支持 |

## rpv 与 mpv + Anime4K、SVP、madVR 对比

rpv 是一个完整的播放器，画质 2 倍修复与插帧都内置其中。Anime4K 是一组加载进 mpv 的 GLSL 着色器。SVP 为你已有的播放器加上插帧，madVR 则是一个 DirectShow 渲染器，运行在 MPC-HC 或其他支持它的播放器里。下方是 2026-12-17 在 1440p 下同时间戳截取的实拍对比：原片、`mpv 0.41` + 官方 Anime4K v4 Mode A (HQ) 与 `rpv v0.3.0`，以及 60 fps 中间帧对比：原片 24 fps、完整插帧（RIFE 4.26）与 rpv 运镜模式（`CamFlow v1`）。SVP 与 madVR 未运行实机画面对比，表格中沿用其官方页面文档（查阅于 2026-12-14）。

<p align="center"><img alt="1440p 实拍对比：原片 vs mpv + Anime4K v4 Mode A (HQ) vs rpv v0.3.0 2 倍重绘" src="site/assets/vs-anime4k-1440p.png" width="900"></p>

<p align="center"><sub>压缩 720p（3 倍裁切）与 480p（3.5 倍裁切）动画的 1440p 同帧对比：Anime4K Mode A (HQ) 会抹平皮肤与背景原有的颗粒感，而 rpv v0.3.0 在去色块的同时保留颗粒。<a href="https://pedronalis.github.io/rpv/zh-CN/">体验 1440p Anime4K vs rpv 交互滑块</a>。</sub></p>

<p align="center"><img alt="60 fps 运动对比：原片 24 fps vs RIFE 4.26 手部重影 vs rpv 运镜模式 CamFlow v1" src="site/assets/vs-motion-camera.png" width="900"></p>

<p align="center"><sub>rpv v0.3.0 引擎中间帧（t = 0.5）：完整 RIFE 4.26 会在 12 fps 角色换帧时把手指拉成重影，而运镜模式（CamFlow v1，1080p 热态 0.77 ms / 98 MiB 显存）保持作画清晰，同时让 7.1 px/帧的斜向平移平滑推进。参见 <a href="https://pedronalis.github.io/rpv/vs/svp.html">rpv vs SVP</a> 与 <a href="https://pedronalis.github.io/rpv/vs/lossless-scaling.html">rpv vs Lossless Scaling</a>（英文）。</sub></p>

| | rpv | mpv + Anime4K | SVP 4 | madVR |
|---|---|---|---|---|
| 是什么 | 播放本地文件的独立播放器，内置画质修复与插帧 | mpv 播放器加 Anime4K（一组 GLSL 放大与降噪着色器） | 接入其他播放器使用的插帧工具（RIFE、NVIDIA Optical Flow） | DirectShow 视频渲染器；更新日志列有 NGU 缩放和“reduce compression artifacts”选项 |
| 安装 | 一个安装程序或 AppImage，首次运行即开启画面修复 | 先装 mpv，再按 Anime4K 的 GLSL 说明添加着色器 | 安装 SVP 和一个支持的播放器（Linux 上为 VLC 或 mpv；macOS 上为 VLC、IINA 或 mpv） | 解压，以管理员权限运行 `install.bat`，再在播放器里选择 madVR 作为渲染器 |
| 针对的片源 | 神经网络重绘针对压缩过的动画（演示片段为 480p 和 720p）；着色器清理适用于任何视频 | 原生 1080p 动画；Anime4K 的 README 写明未针对 720p、480p 或 DVD 优化 | 通用视频播放的插帧 | 任何视频 |
| 平台 | Windows 10/11 64 位；glibc 2.35+ 的 Linux x86_64；支持 Vulkan 1.3 的显卡 | mpv：Linux、Windows 10 1607+、macOS 10.15+；mpv.io 还列出 Android 和 BSD。Anime4K 提供 mpv、Plex 和 IINA 的指南 | Windows 10+、macOS 13+、Linux；iOS、Android 和电视应用另售 | Windows（DirectShow）；Direct3D 9 显卡 |
| 价格与授权 | 免费，GPL-3.0-or-later | 免费；mpv 为 GPLv2+，Anime4K 为 MIT | 每台 Windows 或 macOS 电脑终身授权 12.99 美元，可试用 30 天 | 可从 madshi.net 免费下载；个人使用 EULA，不提供源代码 |
| 引擎 | 自研 Rust 解复用器和解码器，不用 FFmpeg；Vulkan 1.3，rgba16f | FFmpeg 和 libplacebo | 配合你选择的播放器运行 | Direct3D；madVR.zip 中的最新版本为 v0.92.17 |

## 什么时候 mpv、SVP 或 madVR 更合适

- **mpv** 能在 macOS、Android 和 BSD 上运行，rpv 在这些系统上没有版本。如果你的文件大多是原生 1080p，也就是 Anime4K 针对的片源，那么在支持的平台上用 mpv 加 Anime4K 更合适，而且 mpv 可以用 `--glsl-shaders` 加载你自己的 GLSL 着色器。
- **SVP** 适合想在电影和实拍内容上用 RIFE 插帧的人（rpv 的完整模式目前还不支持这类内容），也适合在 macOS 上看片，或想通过另售的应用在手机、电视上获得流畅画面的人。它还支持 NVIDIA Optical Flow 和 HDR。
- **madVR** 适合已经在 Windows 上使用 MPC-HC、并依赖它的 HDR 色调映射和显示器校准设置的人。
- **rpv 自身的限制：** 需要支持 Vulkan 1.3 的显卡，没有 macOS 版，Windows 安装程序也还没有 Authenticode 签名，所以首次运行时 SmartScreen 会弹出警告。在 Linux Wayland 下的 RTX 3080 Ti 上，1080p 单次 2 倍修复耗时 4.3 ms（720p 为 1.26 ms，480p 为 0.63 ms），运镜模式（基于 RIFE 4.26 的 `RIFE-Canvas`）1080p 热态每个插帧时刻耗时 1.63 ms（自适应步长最高 165 Hz）。上方展示了与 `mpv + Anime4K Mode A (HQ)` 的同帧 1440p 对比，SVP 与 madVR 仅列官方规格。

## 功能

- **几乎什么都能播，不用 FFmpeg。** 原生 Rust 解复用器与解码器无需捆绑 FFmpeg，即可处理主流与早期各类视频封装和音视频编码。音乐文件也能播放，并显示专辑封面。
- **在显卡上解码。** 优先使用 Vulkan Video 硬件解码，显卡不支持的片源自动回落到 rpv 自研的软件解码器。
- **任何视频都能清理。** 着色器会减轻色块、色带和振铃并保留颗粒，电影、剧集和动画都适用。
- **修复动画画面。** 自研神经网络去除压缩视频中的色块、色带和振铃，保留颗粒感，还能以两倍尺寸重绘画面。
- **镜头平移流畅，作画不变形。** “运镜”模式在帧与帧之间只移动跟随镜头的部分，作画仍按原本的时间切换。
- **常用操作一应俱全。** 章节跳转、0.25 至 4 倍速播放、逐帧步进，以及音频和字幕延迟调整。
- **字幕由 rpv 自己绘制。** 支持带样式的 ASS/SSA，以及 SRT、WebVTT、PGS、VobSub 和 DVB。
- **四种语言。** English、Português、简体中文和日本語，可在安装程序和设置中选择。

## 从零构建，无 FFmpeg 依赖

- **纯 Rust 解复用与软件解码器：** 支持 MKV、WebM、MP4、MOV、AVI、TS/M2TS、VOB、WMV、FLV、Ogg；H.264（含 10-bit Hi10p）、HEVC、AV1、VP9、VP8、MPEG-2、DivX/Xvid、VC-1、ProRes、DNxHD、Theora；AAC、AC-3、DTS、TrueHD、FLAC、Opus、MP3、Vorbis、PCM、ALAC、WMA 等。
- **Vulkan Video 硬件解码：** H.264、HEVC、AV1 与 VP9 通过 Vulkan Video（`ash`）解码，硬件不支持时自动交由 Rust 软件解码器处理。
- **自研 WGSL/SPIR-V 神经网络管线：** `Restore1xAnime`、`Restore2xAnime` 与基于 RIFE 4.26 的 `RIFE-Canvas` 运镜插帧直接运行在 Vulkan 线性 `rgba16f` 管线中（支持时启用 INT8 协同矩阵加速），并与插帧模块统一调度每帧 GPU 预算。
- **自研字幕与界面渲染：** 将 ASS/SSA、SRT、WebVTT、PGS、VobSub 与 DVB 直接渲染到 GPU 叠加层。

## 系统要求

- Windows 10 或 11（64 位），或 glibc 2.35 及以上的 Linux（Ubuntu 22.04、Debian 12、Fedora 36 及更新版本）。
- 支持 Vulkan 1.3 的显卡。

## 安装

**Windows：** 下载 `rpv-setup.exe`（39.7 MiB）并打开，发布页也提供 34.6 MiB 便携版 zip，也可通过 Scoop 安装：

```sh
scoop bucket add pedronalis https://github.com/pedronalis/scoop-bucket
scoop install rpv
```

安装程序尚未购买 Authenticode 代码签名，因此首次运行时 SmartScreen 会弹出提示：点击 **更多信息**，再点击 **仍要运行**。

<p align="center"><img alt="rpv 安装程序" src="docs/readme/setup-zh.png" width="560"></p>

**Linux：** 下载 `rpv-x86_64.AppImage`（35.9 MiB）后运行：

```sh
chmod +x rpv-x86_64.AppImage
./rpv-x86_64.AppImage
```

与 Windows 版相同，第一个视频打开时即开启画面修复。播放时 rpv 还会检测显卡负载，跟不上时自动先降低插帧、再降低画质；你已手动设置过的选项不会被改动。设置保存在 `~/.config/rpv/rpv.conf`。

**校验发布文件：** 每次发布均附带 `SHA256SUMS.txt` 及其 64 字节原始 Ed25519 签名 `SHA256SUMS.txt.sig`。将下方固定公钥保存为 `rpv-release.pub` 后验证签名和哈希：

```sh
cat <<'EOF' > rpv-release.pub
-----BEGIN PUBLIC KEY-----
MCowBQYDK2VwAyEAc8Nx4iWH1BA0Ft6QHx1b8Q4crQyF2TD/KbBuHjAZFuA=
-----END PUBLIC KEY-----
EOF
openssl pkeyutl -verify -pubin -inkey rpv-release.pub -rawin -in SHA256SUMS.txt -sigfile SHA256SUMS.txt.sig
sha256sum -c --ignore-missing SHA256SUMS.txt
```

## 从源码构建

需要 Rust 1.98 和 ALSA 开发头文件（`libasound2-dev` 或 `alsa-lib-devel`）。

```sh
cargo build --release -p rpv
./target/release/rpv video.mkv
```

神经网络文件位于 `packaging/models`（共 9 个文件）：从源码构建后运行时，将 `RPV_MODELS_DIR` 指向该文件夹。`scripts/install.sh` 把构建结果安装到 `~/.local`；`scripts/build-windows-zip.sh`、`packaging/windows/build.sh` 和 `packaging/linux/build-appimage.sh` 生成发布文件。

## 使用指南

带英文界面截图的完整功能说明位于 **[docs/guide/](docs/guide/README.md)**：

- **[画面与修复](docs/guide/image.md)** · 五档画质、颗粒保留与硬件解码。
- **[运动与插帧](docs/guide/motion.md)** · 轻度/运镜/完整模式与画质优先回退。
- **[字幕与样式](docs/guide/subtitles.md)** · 音轨字幕面板（`Tab`）、字体与样式编辑。
- **[快捷键、`rpv.conf` 与自动更新](docs/guide/shortcuts-and-config.md)** · 操作快捷键、配置文件与更新机制。
- **[信息面板（`I`）与排查](docs/guide/troubleshooting.md)** · 状态提示解读与日志路径。

## 路线图

- **运镜插帧优化：** 提升快速横移和镜头与角色同时运动时的追踪稳定性，减少停顿帧抖动，并消除打开或跳转后最初几帧的原图闪烁。
- **动画重绘质量：** 改进高压缩 480p/576p DVD 与 720p 片源的线条重建，同时保留原始颗粒感，避免过度平滑。
- **电影与实拍压缩清理：** 推出自研实拍修复模型（`rpv-restore1x-film`），去除色块、色带和振铃并保留自然胶片颗粒与细节。
- **即时跳转与稳定性：** 长 GOP 跳转时立即显示最近关键帧，完善 DVD 与 4K HDR 节奏以及 Windows 实机与代码签名支持。

完整计划见 [ROADMAP.md](ROADMAP.md)。

## 支持项目

`rpv` 由个人独立开发，是一款免费开源软件。如果它改善了你的观影体验，欢迎在 [Ko-fi](https://ko-fi.com/pedronalis) 支持后续开发。

<a href="https://ko-fi.com/pedronalis"><img alt="在 Ko-fi 上支持 rpv" src="https://img.shields.io/badge/Ko--fi-%E6%94%AF%E6%8C%81%20rpv-ecb86e?style=for-the-badge&logo=ko-fi&logoColor=ecb86e&labelColor=0b0b0c"></a>

## 致谢

- “完整”运动模式在 rpv 自己的显卡代码上运行 [RIFE 4.26](https://github.com/hzwer/Practical-RIFE) 的权重（MIT）。
- 界面使用 [Newsreader](https://github.com/productiontype/Newsreader) 字体（SIL Open Font License）。
- Windows 安装程序使用 [Inno Setup](https://jrsoftware.org/isinfo.php) 编译（Inno Setup License）。

## 许可与贡献

`rpv`（包括 Rust 引擎、WGSL 着色器以及发布包中附带的画质修复模型权重）是基于 **GNU General Public License v3.0 或更高版本**（[LICENSE](LICENSE)，`GPL-3.0-or-later`）发布的自由开源软件，Copyright (c) 2026 Pedro Guina Saltareli。致谢中列出的第三方组件仍适用各自原许可协议（`RIFE 4.26` 为 MIT，`Newsreader` 字体为 SIL Open Font License 1.1）。问题报告与贡献规范见 [CONTRIBUTING.md](CONTRIBUTING.md)。

Windows 版的代码签名政策（谁批准每个版本、文件如何构建、rpv 会连接哪些网络地址）见 [Code signing policy](README.md#code-signing-policy)。

## AI 辅助开发

rpv 的大部分 Rust 代码、WGSL 着色器和测试由 AI 编程代理在人工审查与指导下编写。每个版本发布前都会经过 Vulkan 验证层（`VK_LAYER_KHRONOS_validation`）、CPU/GPU 自动化测试、隔离 Wayland 合成器中的帧节奏检查，以及两阶段人工盲测画面对比（3 倍放大的线条裁切与完整 1440p 画面）。本仓库中的全部代码、着色器和修复权重均以 GPL-3.0-or-later 授权，除致谢中列出的 MIT 授权 RIFE 4.26 权重外，不含任何第三方修复代码或模型。
