<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/design/logo/rpv-wordmark.svg">
    <img alt="rpv" src="docs/design/logo/rpv-wordmark-light.svg" width="300">
  </picture>
</p>

<p align="center">アニメのための動画プレーヤー。圧縮で傷んだ画質を、グラフィックカード上で修復します。</p>

<p align="center"><a href="README.md">English</a> · <a href="README.pt-BR.md">Português</a> · <a href="README.zh-CN.md">简体中文</a> · <b>日本語</b></p>

<p align="center">
  <a href="https://github.com/pedronalis/rpv/releases/latest"><img alt="最新リリース" src="https://img.shields.io/github/v/release/pedronalis/rpv?style=flat-square&logo=github&logoColor=ecb86e&label=Release&labelColor=0b0b0c&color=27272a"></a>
  <a href="#ffmpeg-なしのゼロベース設計"><img alt="Rust — FFmpeg なし" src="https://img.shields.io/badge/Rust-no%20FFmpeg-27272a?style=flat-square&logo=rust&logoColor=ecb86e&labelColor=0b0b0c"></a>
  <a href="#動作環境"><img alt="Vulkan 1.3" src="https://img.shields.io/badge/Vulkan-1.3-27272a?style=flat-square&logo=vulkan&logoColor=ecb86e&labelColor=0b0b0c"></a>
  <a href="LICENSE"><img alt="GPL-3.0 ライセンス" src="https://img.shields.io/badge/License-GPLv3-27272a?style=flat-square&labelColor=0b0b0c"></a>
  <a href="https://ko-fi.com/pedronalis"><img alt="Ko-fi で rpv を支援する" src="https://img.shields.io/badge/Ko--fi-%E6%94%AF%E6%8F%B4%E3%81%99%E3%82%8B-ecb86e?style=flat-square&logo=ko-fi&logoColor=ecb86e&labelColor=0b0b0c"></a>
</p>

<p align="center">
  <a href="https://github.com/pedronalis/rpv/releases/latest/download/rpv-setup.exe"><img alt="Windows 版をダウンロード" src="https://img.shields.io/badge/Windows-rpv--setup.exe-ecb86e?style=for-the-badge&labelColor=0b0b0c"></a>
  <a href="https://github.com/pedronalis/rpv/releases/latest/download/rpv-x86_64.AppImage"><img alt="Linux 版をダウンロード" src="https://img.shields.io/badge/Linux-AppImage-ecb86e?style=for-the-badge&labelColor=0b0b0c"></a>
</p>

<p align="center"><img alt="480p・720p アニメの GPU 修復ビフォー・アフター比較" src="docs/readme/before-after.png" width="900"></p>

<p align="center"><a href="https://pedronalis.github.io/rpv/">1440p インタラクティブ比較スライダー</a> · デモ用に rpv の 1440p GPU 出力から直接取得しています。</p>

https://github.com/user-attachments/assets/54205dc0-38c2-45b1-9b82-9be3327b5637

<p align="center"><sub>カメラワーク補間：オリジナル（24 fps）vs rpv カメラワーク（60 fps）の連続パン比較。</sub></p>

## できること

- **FFmpeg なしで、ほぼ何でも再生。** 純 Rust 製デマルチプレクサーとデコーダーが、FFmpeg に頼らず現代から旧世代までの各種コンテナ・映像・音声を処理します。
- **グラフィックカードでデコード。** 対応環境では Vulkan Video ハードウェアデコードを使用し、非対応時は独自のソフトウェアデコーダーへ自動で切り替わります。
- **アニメを修復。** 独自のニューラルネットワークが、圧縮された映像のブロックノイズ、バンディング、リンギングを取り除きます。グレインは残したまま、2 倍の大きさで描き直すこともできます。
- **作画を崩さない滑らかなパン。** 「カメラワーク」モードは、フレームの間でカメラに合わせて動く部分だけを動かし、作画は本来のタイミングで切り替わります。
- **字幕も rpv が描画。** スタイル付きの ASS/SSA、SRT、WebVTT、PGS、VobSub、DVB に対応。
- **4 つの言語。** English、Português、简体中文、日本語。インストーラーと設定で選べます。

## FFmpeg なしのゼロベース設計

- **純 Rust 製デマルチプレクサー＆ソフトウェアデコーダー：** MKV、WebM、MP4、AVI、TS、VOB、WMV、FLV、Ogg、H.264（10bit Hi10p 含む）、HEVC、AV1、VP9、MPEG-2、DivX/Xvid、AAC、AC-3、DTS、TrueHD、FLAC、Opus などを自前で処理。
- **Vulkan Video ハードウェアデコード：** H.264、HEVC、AV1、VP9 は Vulkan Video（`ash`）でデコードし、非対応の映像は自動的に Rust ソフトウェアデコーダーへフォールバック。
- **自社開発 WGSL/SPIR-V ニューラルパイプライン：** `Restore1xAnime` と `Restore2xAnime` が Vulkan リニア `rgba16f` パイプライン上で動作（対応 GPU では INT8 協調行列演算を使用）し、フレーム補間と GPU 予算を統合管理。
- **独自字幕＆UI レンダラー：** ASS/SSA、SRT、WebVTT、PGS、VobSub、DVB を GPU オーバーレイへ直接描画。

## 動作環境

- Windows 10 / 11（64 ビット）、または glibc 2.35 以降の Linux（Ubuntu 22.04、Debian 12、Fedora 36 以降）。
- Vulkan 1.3 対応のグラフィックカード。

## インストール

**Windows：** `rpv-setup.exe` をダウンロードして開くか、Winget でインストールします。

```powershell
winget install pedronalis.rpv
```

インストーラーに Authenticode コード署名がないため、初回は SmartScreen の警告が出ます。**詳細情報** をクリックしてから **実行** を押してください。

<p align="center"><img alt="rpv のインストーラー" src="docs/readme/setup-ja.png" width="560"></p>

**Linux：** `rpv-x86_64.AppImage` をダウンロードして実行するか、Arch Linux の AUR から `rpv-bin` をインストールします（`yay -S rpv-bin`）。

```sh
chmod +x rpv-x86_64.AppImage
./rpv-x86_64.AppImage
```

初回起動から修復が有効です（Windows と同じ）。設定は `~/.config/rpv/rpv.conf` に保存されます。

**リリース検証：** 各リリースには `SHA256SUMS.txt` と 64 バイトの Ed25519 署名 `SHA256SUMS.txt.sig` が同梱されています。下の公開鍵を `rpv-release.pub` に保存して署名とハッシュを検証できます。

```sh
cat <<'EOF' > rpv-release.pub
-----BEGIN PUBLIC KEY-----
MCowBQYDK2VwAyEAc8Nx4iWH1BA0Ft6QHx1b8Q4crQyF2TD/KbBuHjAZFuA=
-----END PUBLIC KEY-----
EOF
openssl pkeyutl -verify -pubin -inkey rpv-release.pub -rawin -in SHA256SUMS.txt -sigfile SHA256SUMS.txt.sig
sha256sum -c --ignore-missing SHA256SUMS.txt
```

## ソースからビルド

Rust 1.98 と ALSA の開発用ヘッダー（`libasound2-dev` または `alsa-lib-devel`）が必要です。

```sh
cargo build --release -p rpv
./target/release/rpv video.mkv
```

ネットワークのファイルは `packaging/models` と `lab/nn/camflow/bundle` にあります。ソースからビルドしたものを動かすときは、両方を入れたフォルダーを `RPV_MODELS_DIR` に指定してください。`scripts/install.sh` はビルドを `~/.local` にインストールし、`scripts/build-windows-zip.sh`、`packaging/windows/build.sh`、`packaging/linux/build-appimage.sh` はリリース用のファイルを作ります。

## ガイド

英語 UI スクリーンショット付きの詳細説明は **[docs/guide/](docs/guide/README.md)** にあります：

- **[映像と修復](docs/guide/image.md)** · `Original` から `Redrawn`、グレイン保持、Vulkan Video デコード。
- **[動きとフレーム補間](docs/guide/motion.md)** · `Light` / `Camera` / `Full` モードと画質優先のフォールバック。
- **[字幕とスタイル](docs/guide/subtitles.md)** · トラックパネル（`Tab`）、フォント検索、ASS スタイル複製。
- **[ショートカット・設定・自動更新](docs/guide/shortcuts-and-config.md)** · キー操作、`rpv.conf`、自動アップデート。
- **[情報オーバーレイ（`I`）と診断](docs/guide/troubleshooting.md)** · 各ステータス表示の意味とログの場所。

## ロードマップ

- **カメラワーク補間の改善：** 高速パンやカメラと作画が同時に動く場面での追従性を高め、静止ペアでの引っかかりや再生開始・シーク直後の原画フレーム表示をなくします。
- **アニメ再描画の強化：** 高圧縮な 480p/576p DVD や 720p 映像でも元のグレインを保ったまま、過度な平滑化を避けて輪郭を鮮明に再構成します。
- **実写映画・ドラマの圧縮ノイズ除去：** 実写向け自社修復モデル（`rpv-restore1x-film`）により、自然なフィルムグレインや質感を生かしたままブロック・バンディング・リンギングを抑えます。
- **即応シークと安定性：** 長い GOP のシーク中も最寄りのキーフレームを即座に表示し、DVD や 4K HDR の最適化、VRAM 逼迫時の安全フォールバック、Windows 実機検証とコード署名を進めます。

詳細は [ROADMAP.md](ROADMAP.md) をご覧ください。

## サポート

`rpv` は個人開発の無料のオープンソースソフトウェアです。アニメの画質改善に役立ったら、[Ko-fi](https://ko-fi.com/pedronalis) から開発を支援できます。

<a href="https://ko-fi.com/pedronalis"><img alt="Ko-fi で rpv を支援する" src="https://img.shields.io/badge/Ko--fi-%E6%94%AF%E6%8F%B4%E3%81%99%E3%82%8B-ecb86e?style=for-the-badge&logo=ko-fi&logoColor=ecb86e&labelColor=0b0b0c"></a>

## クレジット

- 「完全」モーションモードは、[RIFE 4.26](https://github.com/hzwer/Practical-RIFE) の重み（MIT）を rpv 独自の GPU コードで動かしています。
- UI には [Newsreader](https://github.com/productiontype/Newsreader) フォント（SIL Open Font License）を使っています。

## ライセンスと貢献

`rpv`（Rust エンジン、WGSL シェーダー、およびリリースに含まれる独自修復モデルの重みを含む）は **GNU General Public License v3.0 以降**（[LICENSE](LICENSE)、`GPL-3.0-or-later`）の自由なオープンソースソフトウェアです（Copyright (c) 2026 Pedro Guina Saltareli）。クレジット記載のサードパーティコンポーネント（`RIFE 4.26` は MIT、`Newsreader` フォントは SIL Open Font License 1.1）はそれぞれのライセンスに従います。バグ報告や貢献手順については [CONTRIBUTING.md](CONTRIBUTING.md) をご確認ください。

Windows 版のコード署名ポリシー（各リリースの承認者、ファイルのビルド方法、rpv のネットワーク接続）は [Code signing policy](README.md#code-signing-policy) をご覧ください。
