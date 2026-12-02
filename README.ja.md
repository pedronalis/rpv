<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/design/logo/rpv-wordmark.svg">
    <img alt="rpv" src="docs/design/logo/rpv-wordmark-light.svg" width="300">
  </picture>
</p>

<p align="center">アニメのための動画プレーヤー。圧縮で傷んだ画質を、グラフィックカード上で修復します。</p>

<p align="center"><a href="README.md">English</a> · <a href="README.pt-BR.md">Português</a> · <a href="README.zh-CN.md">简体中文</a> · <b>日本語</b></p>

<p align="center">
  <a href="https://github.com/pedronalis/rpv/releases/latest/download/rpv-setup.exe"><img alt="Windows 版をダウンロード" src="https://img.shields.io/badge/Windows-rpv--setup.exe-ecb86e?style=for-the-badge&labelColor=0b0b0c"></a>
  <a href="https://github.com/pedronalis/rpv/releases/latest/download/rpv-x86_64.AppImage"><img alt="Linux 版をダウンロード" src="https://img.shields.io/badge/Linux-AppImage-ecb86e?style=for-the-badge&labelColor=0b0b0c"></a>
</p>

<p align="center"><img alt="rpv のホーム画面" src="docs/readme/home-ja.png" width="860"></p>

## できること

- **FFmpeg なしで、ほぼ何でも再生。** コンテナとコーデックごとに、Rust で書いた独自のデコーダーを持っています。MKV、WebM、MP4、AVI、TS、VOB、WMV、FLV、Ogg。H.264、HEVC、AV1、VP9、MPEG-2、DivX/Xvid など。AAC、AC-3、DTS、TrueHD、FLAC、Opus など。
- **グラフィックカードでデコード。** H.264、HEVC、AV1、VP9 は Vulkan Video でデコードし、カードが対応しないものは rpv 独自のソフトウェアデコーダーが引き継ぎます。
- **アニメを修復。** 独自のニューラルネットワークが、圧縮された映像のブロックノイズ、バンディング、リンギングを取り除きます。グレインは残したまま、2 倍の大きさで描き直すこともできます。
- **作画を崩さない滑らかなパン。** 「カメラワーク」モードは、フレームの間でカメラに合わせて動く部分だけを動かし、作画は本来のタイミングで切り替わります。
- **字幕も rpv が描画。** スタイル付きの ASS/SSA、SRT、WebVTT、PGS、VobSub、DVB に対応。
- **4 つの言語。** English、Português、简体中文、日本語。インストーラーと設定で選べます。

## 動作環境

- Windows 10 / 11（64 ビット）、または glibc 2.35 以降の Linux（Ubuntu 22.04、Debian 12、Fedora 36 以降）。
- Vulkan 1.3 対応のグラフィックカード。

## インストール

**Windows：** `rpv-setup.exe` をダウンロードして開きます。インストーラーに署名がないため、初回は SmartScreen の警告が出ます。**詳細情報** をクリックしてから **実行** を押してください。

<p align="center"><img alt="rpv のインストーラー" src="docs/readme/setup-ja.png" width="560"></p>

**Linux：** `rpv-x86_64.AppImage` をダウンロードして、次を実行します。

```sh
chmod +x rpv-x86_64.AppImage
./rpv-x86_64.AppImage
```

初回起動から修復が有効です（Windows と同じ）。設定は `~/.config/rpv/rpv.conf` に保存されます。

## ソースからビルド

Rust 1.98 と ALSA の開発用ヘッダー（`libasound2-dev` または `alsa-lib-devel`）が必要です。

```sh
cargo build --release -p rpv
./target/release/rpv video.mkv
```

ネットワークのファイルはリポジトリに含まれていません。AppImage から `usr/share/rpv/models` を取り出し（`./rpv-x86_64.AppImage --appimage-extract`）、`RPV_MODELS_DIR` にそのフォルダーを指定してください。`scripts/install.sh` はビルドを `~/.local` にインストールし、`packaging/windows/build.sh` と `packaging/linux/build-appimage.sh` はリリース用のファイルを作ります。

## クレジット

- 「完全」モーションモードは、[RIFE 4.26](https://github.com/hzwer/Practical-RIFE) の重み（MIT）を rpv 独自の GPU コードで動かしています。
- UI には [Newsreader](https://github.com/productiontype/Newsreader) フォント（SIL Open Font License）を使っています。
