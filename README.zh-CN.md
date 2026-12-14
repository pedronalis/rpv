<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/design/logo/rpv-wordmark.svg">
    <img alt="rpv" src="docs/design/logo/rpv-wordmark-light.svg" width="300">
  </picture>
</p>

<p align="center">为动画打造的视频播放器，在显卡上清除画面中的压缩损伤。</p>

<p align="center"><a href="README.md">English</a> · <a href="README.pt-BR.md">Português</a> · <b>简体中文</b> · <a href="README.ja.md">日本語</a></p>

<p align="center">
  <a href="https://github.com/pedronalis/rpv/releases/latest"><img alt="最新版本" src="https://img.shields.io/github/v/release/pedronalis/rpv?style=flat-square&logo=github&logoColor=ecb86e&label=Release&labelColor=0b0b0c&color=27272a"></a>
  <a href="#从零构建无-ffmpeg-依赖"><img alt="Rust — 无 FFmpeg" src="https://img.shields.io/badge/Rust-no%20FFmpeg-27272a?style=flat-square&logo=rust&logoColor=ecb86e&labelColor=0b0b0c"></a>
  <a href="#系统要求"><img alt="Vulkan 1.3" src="https://img.shields.io/badge/Vulkan-1.3-27272a?style=flat-square&logo=vulkan&logoColor=ecb86e&labelColor=0b0b0c"></a>
  <a href="LICENSE"><img alt="GPL-3.0 开源协议" src="https://img.shields.io/badge/License-GPLv3-27272a?style=flat-square&labelColor=0b0b0c"></a>
  <a href="https://ko-fi.com/pedronalis"><img alt="在 Ko-fi 上支持 rpv" src="https://img.shields.io/badge/Ko--fi-%E6%94%AF%E6%8C%81%20rpv-ecb86e?style=flat-square&logo=ko-fi&logoColor=ecb86e&labelColor=0b0b0c"></a>
</p>

<p align="center">
  <a href="https://github.com/pedronalis/rpv/releases/latest/download/rpv-setup.exe"><img alt="下载 Windows 版" src="https://img.shields.io/badge/Windows-rpv--setup.exe-ecb86e?style=for-the-badge&labelColor=0b0b0c"></a>
  <a href="https://github.com/pedronalis/rpv/releases/latest/download/rpv-x86_64.AppImage"><img alt="下载 Linux 版" src="https://img.shields.io/badge/Linux-AppImage-ecb86e?style=for-the-badge&labelColor=0b0b0c"></a>
</p>

<p align="center"><img alt="480p 与 720p 动画显卡画质修复前后对比" src="docs/readme/before-after.png" width="900"></p>

<p align="center"><a href="https://pedronalis.github.io/rpv/">1440p 交互式前后对比滑块</a> · 截取自 rpv 1440p GPU 实际输出，仅作演示用途。</p>

https://github.com/user-attachments/assets/54205dc0-38c2-45b1-9b82-9be3327b5637

<p align="center"><sub>运镜模式对比：原片（24 fps）vs rpv 运镜模式（60 fps）连续平移画面。</sub></p>

## 功能

- **几乎什么都能播，不用 FFmpeg。** 原生 Rust 解复用器与解码器无需捆绑 FFmpeg，即可处理主流与早期各类视频封装和音视频编码。
- **在显卡上解码。** 优先使用 Vulkan Video 硬件解码，显卡不支持的片源自动回落到 rpv 自研的软件解码器。
- **修复动画画面。** 自研神经网络去除压缩视频中的色块、色带和振铃，保留颗粒感，还能以两倍尺寸重绘画面。
- **镜头平移流畅，作画不变形。** “运镜”模式在帧与帧之间只移动跟随镜头的部分，作画仍按原本的时间切换。
- **字幕由 rpv 自己绘制。** 支持带样式的 ASS/SSA，以及 SRT、WebVTT、PGS、VobSub 和 DVB。
- **四种语言。** English、Português、简体中文和日本語，可在安装程序和设置中选择。

## 从零构建，无 FFmpeg 依赖

- **纯 Rust 解复用与软件解码器：** 支持 MKV、WebM、MP4、AVI、TS、VOB、WMV、FLV、Ogg；H.264（含 10-bit Hi10p）、HEVC、AV1、VP9、MPEG-2、DivX/Xvid；AAC、AC-3、DTS、TrueHD、FLAC、Opus 等。
- **Vulkan Video 硬件解码：** H.264、HEVC、AV1 与 VP9 通过 Vulkan Video（`ash`）解码，硬件不支持时自动交由 Rust 软件解码器处理。
- **自研 WGSL/SPIR-V 神经网络管线：** `Restore1xAnime` 与 `Restore2xAnime` 直接运行在 Vulkan 线性 `rgba16f` 管线中（支持时启用 INT8 协同矩阵加速），并与插帧模块统一调度每帧 GPU 预算。
- **自研字幕与界面渲染：** 将 ASS/SSA、SRT、WebVTT、PGS、VobSub 与 DVB 直接渲染到 GPU 叠加层。

## 系统要求

- Windows 10 或 11（64 位），或 glibc 2.35 及以上的 Linux（Ubuntu 22.04、Debian 12、Fedora 36 及更新版本）。
- 支持 Vulkan 1.3 的显卡。

## 安装

**Windows：** 下载 `rpv-setup.exe` 并打开，或通过 Winget 安装：

```powershell
winget install pedronalis.rpv
```

安装程序尚未购买 Authenticode 代码签名，因此首次运行时 SmartScreen 会弹出提示：点击 **更多信息**，再点击 **仍要运行**。

<p align="center"><img alt="rpv 安装程序" src="docs/readme/setup-zh.png" width="560"></p>

**Linux：** 下载 `rpv-x86_64.AppImage`，或在 Arch Linux 上通过 AUR 安装 `rpv-bin`（`yay -S rpv-bin`）：

```sh
chmod +x rpv-x86_64.AppImage
./rpv-x86_64.AppImage
```

首次运行即开启画面修复，与 Windows 版相同。设置保存在 `~/.config/rpv/rpv.conf`。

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

神经网络文件位于 `packaging/models` 和 `lab/nn/camflow/bundle`：从源码构建后运行时，将 `RPV_MODELS_DIR` 指向包含这两组文件的文件夹。`scripts/install.sh` 把构建结果安装到 `~/.local`；`scripts/build-windows-zip.sh`、`packaging/windows/build.sh` 和 `packaging/linux/build-appimage.sh` 生成发布文件。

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
- **即时跳转与稳定性：** 长 GOP 跳转时立即显示最近关键帧，完善 DVD 与 4K HDR 节奏、显存不足回退以及 Windows 实机与代码签名支持。

完整计划见 [ROADMAP.md](ROADMAP.md)。

## 支持项目

`rpv` 由个人独立开发，是一款免费开源软件。如果它改善了你的动画观感，欢迎在 [Ko-fi](https://ko-fi.com/pedronalis) 支持后续开发。

<a href="https://ko-fi.com/pedronalis"><img alt="在 Ko-fi 上支持 rpv" src="https://img.shields.io/badge/Ko--fi-%E6%94%AF%E6%8C%81%20rpv-ecb86e?style=for-the-badge&logo=ko-fi&logoColor=ecb86e&labelColor=0b0b0c"></a>

## 致谢

- “完整”运动模式在 rpv 自己的显卡代码上运行 [RIFE 4.26](https://github.com/hzwer/Practical-RIFE) 的权重（MIT）。
- 界面使用 [Newsreader](https://github.com/productiontype/Newsreader) 字体（SIL Open Font License）。

## 许可与贡献

`rpv`（包括 Rust 引擎、WGSL 着色器以及发布包中附带的画质修复模型权重）是基于 **GNU General Public License v3.0 或更高版本**（[LICENSE](LICENSE)，`GPL-3.0-or-later`）发布的自由开源软件，Copyright (c) 2026 Pedro Guina Saltareli。致谢中列出的第三方组件仍适用各自原许可协议（`RIFE 4.26` 为 MIT，`Newsreader` 字体为 SIL Open Font License 1.1）。问题报告与贡献规范见 [CONTRIBUTING.md](CONTRIBUTING.md)。

Windows 版的代码签名政策（谁批准每个版本、文件如何构建、rpv 会连接哪些网络地址）见 [Code signing policy](README.md#code-signing-policy)。
