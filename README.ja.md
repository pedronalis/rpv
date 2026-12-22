<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/design/logo/rpv-wordmark.svg">
    <img alt="rpv" src="docs/design/logo/rpv-wordmark-light.svg" width="300">
  </picture>
</p>

<p align="center">映画・ドラマ・アニメのための動画プレーヤー。圧縮で傷んだ画質を、グラフィックカード上で修復します。</p>

<p align="center"><a href="README.md">English</a> · <a href="README.pt-BR.md">Português</a> · <a href="README.zh-CN.md">简体中文</a> · <b>日本語</b></p>

<p align="center">
  <a href="https://github.com/pedronalis/rpv/releases/tag/v0.5.0"><img alt="最新リリース" src="https://img.shields.io/badge/Release-v0.5.0-27272a?style=flat-square&logo=github&logoColor=ecb86e&label=Release&labelColor=0b0b0c&color=27272a"></a>
  <a href="#ffmpeg-なしのゼロベース設計"><img alt="Rust — FFmpeg なし" src="https://img.shields.io/badge/Rust-no%20FFmpeg-27272a?style=flat-square&logo=rust&logoColor=ecb86e&labelColor=0b0b0c"></a>
  <a href="#動作環境"><img alt="Vulkan 1.3" src="https://img.shields.io/badge/Vulkan-1.3-27272a?style=flat-square&logo=vulkan&logoColor=ecb86e&labelColor=0b0b0c"></a>
  <a href="LICENSE"><img alt="GPL-3.0 ライセンス" src="https://img.shields.io/badge/License-GPLv3-27272a?style=flat-square&labelColor=0b0b0c"></a>
  <a href="https://ko-fi.com/pedronalis"><img alt="Ko-fi で rpv を支援する" src="https://img.shields.io/badge/Ko--fi-%E6%94%AF%E6%8F%B4%E3%81%99%E3%82%8B-ecb86e?style=flat-square&logo=ko-fi&logoColor=ecb86e&labelColor=0b0b0c"></a>
</p>

rpv は、パソコンにある動画（映画、ドラマ、アニメ、古い DVD のリッピング）を再生し、圧縮で傷んだ画質をグラフィックカードできれいにします。ブロックノイズ、バンディング、リンギングを取り除き、グレインは残します。アニメではさらに、私たちが自分で学習させたネットワークで、画面を 2 倍のサイズに再描画できます。カメラワークモードはパンを滑らかにし、アニメでは作画が本来のタイミングのまま動きます。

Windows 10/11 向けは 39.7 MiB のインストーラー 1 つ（34.6 MiB のポータブル zip あり）、Linux 向けは 35.9 MiB の AppImage で、mpv のシェーダー設定は要りません。GPL-3.0-or-later、広告なし、テレメトリなし。[最新リリース](https://github.com/pedronalis/rpv/releases/tag/v0.5.0)からダウンロードするか、先に[ビフォー・アフター比較スライダー](https://pedronalis.github.io/rpv/ja/)で確かめてみてください。

<p align="center">
  <a href="https://github.com/pedronalis/rpv/releases/download/v0.5.0/rpv-setup.exe"><img alt="Windows 版をダウンロード" src="https://img.shields.io/badge/Windows-rpv--setup.exe-ecb86e?style=for-the-badge&labelColor=0b0b0c"></a>
  <a href="https://github.com/pedronalis/rpv/releases/download/v0.5.0/rpv-x86_64.AppImage"><img alt="Linux 版をダウンロード" src="https://img.shields.io/badge/Linux-AppImage-ecb86e?style=for-the-badge&labelColor=0b0b0c"></a>
</p>

<p align="center"><img alt="480p・720p アニメの GPU 修復ビフォー・アフター比較" src="docs/readme/before-after.png" width="900"></p>

<p align="center"><a href="https://pedronalis.github.io/rpv/ja/">1440p インタラクティブ比較スライダー</a> · <a href="https://www.youtube.com/watch?v=k862mRyyzOo">YouTube デモ動画</a> · <a href="https://pedronalis.github.io/rpv/ja/guide/480p-anime-1440p-monitor.html">480p を 1440p で見るガイド</a> · デモ用に rpv の 1440p GPU 出力から直接取得しています。</p>

https://github.com/user-attachments/assets/54205dc0-38c2-45b1-9b82-9be3327b5637

<p align="center"><sub>カメラワーク補間：オリジナル（24 fps）vs rpv カメラワーク（60 fps）の連続パン比較。</sub></p>

## 映画・ドラマ・アニメ

rpv はパソコンにあるどんな動画でも再生し、ファイルがアニメかどうかを自動で判別します。一部の機能は、今のところアニメでしか動かないためです。

| | 映画・ドラマ・その他の動画 | アニメ |
|---|---|---|
| 再生・字幕・GPU デコード | 対応 | 対応 |
| シェーダーによる修復（ブロックノイズ・バンディング・リンギング、グレインは保持） | 対応 | 対応 |
| ニューラルネットワークによる修復と 2 倍再描画 | 未対応（実写向けネットワークは[ロードマップ](#ロードマップ)に掲載） | 対応 |
| 軽め・カメラワーク補間 | 対応 | 対応 |
| 完全補間（RIFE 4.26） | 未対応（代わりにカメラワークで動作） | 対応 |

## rpv と mpv + Anime4K、SVP、madVR の比較

rpv は 2 倍修復とフレーム補間を内蔵した、単体で完結するプレーヤーです。Anime4K は mpv に読み込む GLSL シェーダー集です。SVP は手持ちのプレーヤーにフレーム補間を追加するもので、madVR は MPC-HC など対応プレーヤーの中で動く DirectShow レンダラーです。下に 2026-12-17 に同一タイムスタンプの 1440p 出力で撮影した比較（オリジナル、`mpv 0.41` + 公式 Anime4K v4 Mode A (HQ)、`rpv v0.3.0`）と、60 fps 中間フレーム比較（オリジナル 24 fps、完全補間 RIFE 4.26、rpv カメラワークモード `CamFlow v1`）を掲載します。SVP と madVR は実機比較を行っていないため、公式ページとリリースファイル（2026-12-14 確認）の仕様を記載しています。

<p align="center"><img alt="1440p 比較：オリジナル vs mpv + Anime4K v4 Mode A (HQ) vs rpv v0.3.0 2 倍再描画" src="site/assets/vs-anime4k-1440p.png" width="900"></p>

<p align="center"><sub>圧縮された 720p（3 倍切り抜き）と 480p（3.5 倍切り抜き）アニメの 1440p 比較：Anime4K Mode A (HQ) は肌や壁の自然なグレインまで平坦化しますが、rpv v0.3.0 はブロックノイズを除きつつグレインを残します。<a href="https://pedronalis.github.io/rpv/ja/">1440p Anime4K vs rpv スライダーを試す</a>。</sub></p>

<p align="center"><img alt="60 fps 動き比較：オリジナル 24 fps vs RIFE 4.26 の手の残像 vs rpv カメラワークモード CamFlow v1" src="site/assets/vs-motion-camera.png" width="900"></p>

<p align="center"><sub>rpv v0.3.0 エンジンの中間フレーム（t = 0.5）：完全補間 RIFE 4.26 は 12 fps の作画切り替えで指を二重に滲ませますが、カメラワークモード（CamFlow v1、1080p ウォーム時 0.77 ms / VRAM 98 MiB）は作画を鮮明に保ったまま 7.1 px/フレームの斜めパンを滑らかに補間します。<a href="https://pedronalis.github.io/rpv/vs/svp.html">rpv vs SVP</a>、<a href="https://pedronalis.github.io/rpv/vs/lossless-scaling.html">rpv vs Lossless Scaling</a>（英語）。</sub></p>

| | rpv | mpv + Anime4K | SVP 4 | madVR |
|---|---|---|---|---|
| 概要 | ローカルファイル用の単体プレーヤー。修復とフレーム補間を内蔵 | mpv プレーヤーと、GLSL のアップスケール・ノイズ除去シェーダー集 Anime4K の組み合わせ | 他のプレーヤーに組み込んで使うフレーム補間（RIFE、NVIDIA Optical Flow） | DirectShow 動画レンダラー。変更履歴に NGU スケーリングと「reduce compression artifacts」オプションの記載あり |
| 導入 | インストーラーか AppImage 1 つで、初回起動から修復が有効 | mpv を入れてから、Anime4K の GLSL 手順に沿ってシェーダーを追加 | SVP と対応プレーヤーをインストール（Linux は VLC か mpv、macOS は VLC、IINA、mpv） | 解凍し、管理者権限で `install.bat` を実行して、プレーヤーでレンダラーに madVR を選択 |
| 想定ソース | ニューラル再描画は圧縮されたアニメ向け（デモは 480p と 720p）。シェーダーによる修復はどんな動画でも動作 | ネイティブ 1080p のアニメ。Anime4K の README には 720p、480p、DVD 向けには最適化していないとある | 一般的な動画再生のためのフレーム補間 | あらゆる動画 |
| 対応環境 | Windows 10/11 64 ビット、glibc 2.35 以降の Linux x86_64、Vulkan 1.3 対応 GPU | mpv は Linux、Windows 10 1607 以降、macOS 10.15 以降。mpv.io には Android と BSD も記載。Anime4K には mpv、Plex、IINA 向けのガイドあり | Windows 10 以降、macOS 13 以降、Linux。iOS、Android、TV 向けアプリは別売 | Windows（DirectShow）、Direct3D 9 対応 GPU |
| 価格とライセンス | 無料、GPL-3.0-or-later | 無料。mpv は GPLv2+、Anime4K は MIT | Windows または macOS 1 台につき買い切り 12.99 米ドル、30 日間の試用あり | madshi.net から無料でダウンロード。個人利用 EULA、ソースコード非公開 |
| エンジン | Rust 製の独自デマルチプレクサーとデコーダー、FFmpeg なし。Vulkan 1.3、rgba16f | FFmpeg と libplacebo | 選んだプレーヤーと一緒に動作 | Direct3D。madVR.zip の最新ビルドは v0.92.17 |

## mpv、SVP、madVR のほうが向いているケース

- **mpv** は macOS、Android、BSD で動きますが、rpv にはそれらの版がありません。手持ちのファイルの多くが、Anime4K の想定するネイティブ 1080p なら、対応環境で mpv と Anime4K を使うほうが合っています。mpv は `--glsl-shaders` で自分の GLSL シェーダーも読み込めます。
- **SVP** は、rpv の完全モードがまだ動かない映画や実写で RIFE 補間を使いたい場合、macOS で観る場合、別売アプリでスマートフォンやテレビでも動きを滑らかにしたい場合に向いています。NVIDIA Optical Flow と HDR にも対応しています。
- **madVR** は、Windows ですでに MPC-HC を使っていて、その HDR トーンマッピングやディスプレイのキャリブレーション設定に頼っている場合に向いています。
- **rpv 自身の制限：** Vulkan 1.3 対応のグラフィックカードが必要で、macOS 版はなく、Windows インストーラーにはまだ Authenticode 署名がないため、初回起動時に SmartScreen の警告が出ます。Linux Wayland 上の RTX 3080 Ti で 1080p の 2 倍修復は 4.3 ms（720p で 1.26 ms、480p で 0.63 ms）、カメラワークモード（RIFE 4.26 上の `RIFE-Canvas`）は 1080p ウォーム時 1 補間あたり 1.63 ms（最大 165 Hz の適応ステップ）を計測しました。上に `mpv + Anime4K Mode A (HQ)` との同一フレーム 1440p 比較を掲載しており、SVP と madVR は公式仕様の比較にとどめています。

## できること

- **FFmpeg なしで、ほぼ何でも再生。** 純 Rust 製デマルチプレクサーとデコーダーが、FFmpeg に頼らず現代から旧世代までの各種コンテナ・映像・音声を処理します。音楽ファイルもアルバムアートと一緒に再生できます。
- **グラフィックカードでデコード。** 対応環境では Vulkan Video ハードウェアデコードを使用し、非対応時は独自のソフトウェアデコーダーへ自動で切り替わります。
- **どんな動画もきれいに。** シェーダーがブロックノイズ、バンディング、リンギングを抑え、グレインは残します。映画でもドラマでもアニメでも使えます。
- **アニメを修復。** 独自のニューラルネットワークが、圧縮された映像のブロックノイズ、バンディング、リンギングを取り除きます。グレインは残したまま、2 倍の大きさで描き直すこともできます。
- **作画を崩さない滑らかなパン。** 「カメラワーク」モードは、フレームの間でカメラに合わせて動く部分だけを動かし、作画は本来のタイミングで切り替わります。
- **おなじみの操作。** チャプター移動、0.25〜4 倍速再生、コマ送り、音声と字幕の遅延調整。
- **字幕も rpv が描画。** スタイル付きの ASS/SSA、SRT、WebVTT、PGS、VobSub、DVB に対応。
- **4 つの言語。** English、Português、简体中文、日本語。インストーラーと設定で選べます。

## FFmpeg なしのゼロベース設計

- **純 Rust 製デマルチプレクサー＆ソフトウェアデコーダー：** MKV、WebM、MP4、MOV、AVI、TS/M2TS、VOB、WMV、FLV、Ogg、H.264（10bit Hi10p 含む）、HEVC、AV1、VP9、VP8、MPEG-2、DivX/Xvid、VC-1、ProRes、DNxHD、Theora、AAC、AC-3、DTS、TrueHD、FLAC、Opus、MP3、Vorbis、PCM、ALAC、WMA などを自前で処理。
- **Vulkan Video ハードウェアデコード：** H.264、HEVC、AV1、VP9 は Vulkan Video（`ash`）でデコードし、非対応の映像は自動的に Rust ソフトウェアデコーダーへフォールバック。
- **独自開発 WGSL/SPIR-V ニューラルパイプライン：** `Restore1xAnime`、`Restore2xAnime`、RIFE 4.26 上の `RIFE-Canvas` カメラワーク補間が Vulkan リニア `rgba16f` パイプライン上で動作（対応 GPU では INT8 協調行列演算を使用）し、フレーム補間と GPU 予算を統合管理。
- **独自字幕＆UI レンダラー：** ASS/SSA、SRT、WebVTT、PGS、VobSub、DVB を GPU オーバーレイへ直接描画。

## 動作環境

- Windows 10 / 11（64 ビット）、または glibc 2.35 以降の Linux（Ubuntu 22.04、Debian 12、Fedora 36 以降）。
- Vulkan 1.3 対応のグラフィックカード。

## インストール

**Windows：** `rpv-setup.exe`（39.7 MiB）をダウンロードして開きます。リリースページには 34.6 MiB のポータブル zip もあり、Scoop からもインストールできます：

```sh
scoop bucket add pedronalis https://github.com/pedronalis/scoop-bucket
scoop install rpv
```

インストーラーに Authenticode コード署名がないため、初回は SmartScreen の警告が出ます。**詳細情報** をクリックしてから **実行** を押してください。

<p align="center"><img alt="rpv のインストーラー" src="docs/readme/setup-ja.png" width="560"></p>

**Linux：** `rpv-x86_64.AppImage`（35.9 MiB）をダウンロードして実行します。

```sh
chmod +x rpv-x86_64.AppImage
./rpv-x86_64.AppImage
```

Windows と同じく、最初の動画から修復が有効です。その動画の再生中に rpv が GPU の負荷を測り、追いつかない場合は補間、次に画質の順で自動的に下げます。自分で選んだ設定は変更しません。設定は `~/.config/rpv/rpv.conf` に保存されます。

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

ネットワークのファイルは `packaging/models`（9 ファイル）にあります。ソースからビルドしたものを動かすときは、そのフォルダーを `RPV_MODELS_DIR` に指定してください。`scripts/install.sh` はビルドを `~/.local` にインストールし、`scripts/build-windows-zip.sh`、`packaging/windows/build.sh`、`packaging/linux/build-appimage.sh` はリリース用のファイルを作ります。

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
- **即応シークと安定性：** 長い GOP のシーク中も最寄りのキーフレームを即座に表示し、DVD や 4K HDR の最適化、Windows 実機検証とコード署名を進めます。

詳細は [ROADMAP.md](ROADMAP.md) をご覧ください。

## サポート

`rpv` は個人開発の無料のオープンソースソフトウェアです。動画の画質改善に役立ったら、[Ko-fi](https://ko-fi.com/pedronalis) から開発を支援できます。

<a href="https://ko-fi.com/pedronalis"><img alt="Ko-fi で rpv を支援する" src="https://img.shields.io/badge/Ko--fi-%E6%94%AF%E6%8F%B4%E3%81%99%E3%82%8B-ecb86e?style=for-the-badge&logo=ko-fi&logoColor=ecb86e&labelColor=0b0b0c"></a>

## クレジット

- 「完全」モーションモードは、[RIFE 4.26](https://github.com/hzwer/Practical-RIFE) の重み（MIT）を rpv 独自の GPU コードで動かしています。
- UI には [Newsreader](https://github.com/productiontype/Newsreader) フォント（SIL Open Font License）を使っています。
- Windows インストーラーは [Inno Setup](https://jrsoftware.org/isinfo.php) でビルドしています（Inno Setup License）。

## ライセンスと貢献

`rpv`（Rust エンジン、WGSL シェーダー、およびリリースに含まれる独自修復モデルの重みを含む）は **GNU General Public License v3.0 以降**（[LICENSE](LICENSE)、`GPL-3.0-or-later`）の自由なオープンソースソフトウェアです（Copyright (c) 2026 Pedro Guina Saltareli）。クレジット記載のサードパーティコンポーネント（`RIFE 4.26` は MIT、`Newsreader` フォントは SIL Open Font License 1.1）はそれぞれのライセンスに従います。バグ報告や貢献手順については [CONTRIBUTING.md](CONTRIBUTING.md) をご確認ください。

Windows 版のコード署名ポリシー（各リリースの承認者、ファイルのビルド方法、rpv のネットワーク接続）は [Code signing policy](README.md#code-signing-policy) をご覧ください。

## AI を活用した開発

rpv の Rust コード、WGSL シェーダー、テストの多くは、人によるレビューと指示のもとで AI コーディングエージェントが書いています。リリース前には毎回、Vulkan 検証レイヤー（`VK_LAYER_KHRONOS_validation`）、CPU/GPU の自動テスト、隔離した Wayland コンポジターでのフレームペーシング確認、2 段階の目視ブラインド比較（3 倍に拡大した線画の切り抜きと 1440p のフルフレーム）を通しています。このリポジトリのコード、シェーダー、修復モデルの重みはすべて GPL-3.0-or-later で、クレジットに記載した MIT ライセンスの RIFE 4.26 の重みを除き、サードパーティの修復コードやモデルは含みません。
