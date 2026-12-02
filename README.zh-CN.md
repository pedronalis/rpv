<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/design/logo/rpv-wordmark.svg">
    <img alt="rpv" src="docs/design/logo/rpv-wordmark-light.svg" width="300">
  </picture>
</p>

<p align="center">为动画打造的视频播放器，在显卡上清除画面中的压缩损伤。</p>

<p align="center"><a href="README.md">English</a> · <a href="README.pt-BR.md">Português</a> · <b>简体中文</b> · <a href="README.ja.md">日本語</a></p>

<p align="center">
  <a href="https://github.com/pedronalis/rpv/releases/latest/download/rpv-setup.exe"><img alt="下载 Windows 版" src="https://img.shields.io/badge/Windows-rpv--setup.exe-ecb86e?style=for-the-badge&labelColor=0b0b0c"></a>
  <a href="https://github.com/pedronalis/rpv/releases/latest/download/rpv-x86_64.AppImage"><img alt="下载 Linux 版" src="https://img.shields.io/badge/Linux-AppImage-ecb86e?style=for-the-badge&labelColor=0b0b0c"></a>
</p>

<p align="center"><img alt="rpv 主界面" src="docs/readme/home-zh.png" width="860"></p>

## 功能

- **几乎什么都能播，不用 FFmpeg。** 每种封装格式和编码都有用 Rust 编写的自有解码器：MKV、WebM、MP4、AVI、TS、VOB、WMV、FLV 和 Ogg；H.264、HEVC、AV1、VP9、MPEG-2、DivX/Xvid 等；AAC、AC-3、DTS、TrueHD、FLAC、Opus 等。
- **在显卡上解码。** H.264、HEVC、AV1 和 VP9 通过 Vulkan Video 解码；显卡不支持的部分交给 rpv 自己的软件解码器。
- **修复动画画面。** 自研神经网络去除压缩视频中的色块、色带和振铃，保留颗粒感，还能以两倍尺寸重绘画面。
- **镜头平移流畅，作画不变形。** “运镜”模式在帧与帧之间只移动跟随镜头的部分，作画仍按原本的时间切换。
- **字幕由 rpv 自己绘制。** 支持带样式的 ASS/SSA，以及 SRT、WebVTT、PGS、VobSub 和 DVB。
- **四种语言。** English、Português、简体中文和日本語，可在安装程序和设置中选择。

## 系统要求

- Windows 10 或 11（64 位），或 glibc 2.35 及以上的 Linux（Ubuntu 22.04、Debian 12、Fedora 36 及更新版本）。
- 支持 Vulkan 1.3 的显卡。

## 安装

**Windows：** 下载 `rpv-setup.exe` 并打开。安装程序没有签名，所以第一次运行时 SmartScreen 会弹出提示：点击 **更多信息**，再点击 **仍要运行**。

<p align="center"><img alt="rpv 安装程序" src="docs/readme/setup-zh.png" width="560"></p>

**Linux：** 下载 `rpv-x86_64.AppImage`，然后运行：

```sh
chmod +x rpv-x86_64.AppImage
./rpv-x86_64.AppImage
```

首次运行即开启画面修复，与 Windows 版相同。设置保存在 `~/.config/rpv/rpv.conf`。

## 从源码构建

需要 Rust 1.98 和 ALSA 开发头文件（`libasound2-dev` 或 `alsa-lib-devel`）。

```sh
cargo build --release -p rpv
./target/release/rpv video.mkv
```

神经网络文件不在仓库中：从 AppImage 中取出 `usr/share/rpv/models`（`./rpv-x86_64.AppImage --appimage-extract`），并将 `RPV_MODELS_DIR` 指向该文件夹。`scripts/install.sh` 把构建结果安装到 `~/.local`；`packaging/windows/build.sh` 和 `packaging/linux/build-appimage.sh` 生成发布文件。

## 致谢

- “完整”运动模式在 rpv 自己的显卡代码上运行 [RIFE 4.26](https://github.com/hzwer/Practical-RIFE) 的权重（MIT）。
- 界面使用 [Newsreader](https://github.com/productiontype/Newsreader) 字体（SIL Open Font License）。
