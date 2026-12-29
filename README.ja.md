<p align="right"><picture><source media="(prefers-color-scheme: light)" srcset="docs/readme/logo-light.svg"><img alt="rpv" src="docs/readme/logo.svg" width="76" align="left"></picture><a href="README.md">English</a> · <a href="README.pt-BR.md">Português</a> · <a href="README.zh-CN.md">中⁠文</a>&nbsp;·&nbsp;<b>日⁠本⁠語</b></p>

<p align="center">
  <img alt="rpv、GPU 高画質化とフレーム補間に対応した動画プレーヤー。同じ動画が、もっときれいに。古いアニメ DVD の同じフレームの上を線が横切り、左が DVD、右が rpv" src="docs/readme/ja/hero.svg" width="100%">
</p>

<p align="center">
  <a href="https://apps.microsoft.com/detail/9NGRKFDMGC6B"><picture><source media="(prefers-color-scheme: light)" srcset="docs/readme/ja/get-store-light.svg"><img alt="Microsoft Store で rpv を入手（Windows 10 / 11）" src="docs/readme/ja/get-store.svg" width="268"></picture></a>&nbsp;
  <a href="https://github.com/pedronalis/rpv/releases/download/v1.0.2/rpv-setup.exe"><picture><source media="(prefers-color-scheme: light)" srcset="docs/readme/ja/get-windows-light.svg"><img alt="Windows インストーラー rpv-setup.exe をダウンロード" src="docs/readme/ja/get-windows.svg" width="268"></picture></a>&nbsp;
  <a href="https://github.com/pedronalis/rpv/releases/download/v1.0.2/rpv-x86_64.AppImage"><picture><source media="(prefers-color-scheme: light)" srcset="docs/readme/get-linux-light.svg"><img alt="Linux 用 AppImage をダウンロード" src="docs/readme/get-linux.svg" width="268"></picture></a>&nbsp;
</p>

<p align="center">
  rpv は、パソコンにある映画、ドラマ、アニメを再生します。<br>再生しながら、圧縮で生じたブロックノイズ、バンディング、リンギングを取り除きます。
</p>

<p align="center">
  <a href="https://github.com/pedronalis/rpv/releases/tag/v1.0.2">バージョン 1.0.2</a>、27 MB。無料のオープンソースで、広告もテレメトリもありません。<br><br>
</p>

<p align="center">
  <img alt="720p ファイルに映るキャラクターの拡大。元のままの画質" src="docs/readme/ja/close-original.svg" width="50%"><img alt="rpv で再生した同じ部分の拡大。目とメガネのまわりの線がきれいになっている" src="docs/readme/close-rpv.svg" width="50%">
</p>

<p align="center">
  アニメでは、rpv 専用の小さなニューラルネットワークが、全フレームを 2 倍のサイズに描き直します。<br>映画やドラマでは、ブロックノイズとバンディングを取り除き、グレインは残します。
</p>

<p align="center">
  <a href="https://pedronalis.github.io/rpv/ja/">サイトで比較スライダーを動かしてみる</a><br><br>
</p>

<p align="center">
  <img alt="rpv のスタート画面。前回の動画をすぐに再開できる" src="docs/readme/ja/home.webp" width="100%">
</p>

<p align="center">
  <picture><source media="(prefers-color-scheme: light)" srcset="docs/readme/ja/h-pans-light.svg"><img alt="作画を崩さない滑らかなパン" src="docs/readme/ja/h-pans.svg" width="622"></picture>
</p>

<p align="center">
  <img alt="スロー再生したカメラのパン。左が元の 24 fps、右が rpv" src="docs/readme/motion.webp" width="100%">
</p>

<p align="center">
  カメラが動くとき、rpv は足りないフレームを補います。キャラクターの作画は本来のタイミングのままです。<br>スロー再生で表示しています。
</p>

<p align="center">
  <picture><source media="(prefers-color-scheme: light)" srcset="docs/readme/ja/h-ready-light.svg"><img alt="最初の動画からすぐ使える" src="docs/readme/ja/h-ready.svg" width="622"></picture>
</p>

<p align="center">
  <img alt="rpv で再生中の映画。上にタイトル、下に操作バー" src="docs/readme/ja/play.webp" width="100%">
</p>

<p align="center">
  ファイルを開いた時点で修復は有効です。<kbd>Shift</kbd> <kbd>B</kbd> でオリジナルと比較できます。
</p>

<p align="center">
  <picture><source media="(prefers-color-scheme: light)" srcset="docs/readme/ja/h-settings-light.svg"><img alt="映画を見たまま設定" src="docs/readme/ja/h-settings.svg" width="622"></picture>
</p>

<p align="center">
  <img alt="一時停止した映画の上に開いた設定画面。映像、動き、字幕、言語" src="docs/readme/ja/settings.webp" width="100%">
</p>

<p align="center">
  <picture><source media="(prefers-color-scheme: light)" srcset="docs/readme/ja/h-formats-light.svg"><img alt="手持ちのファイルがそのまま開く" src="docs/readme/ja/h-formats.svg" width="622"></picture>
</p>

<p align="center">
  MKV、MP4、AVI、MOV、WMV、DVD の VOB ファイルのほか、音楽を含む 37 の拡張子に対応します。<br>字幕は ASS、SRT、WebVTT、PGS、VobSub、DVB。デコーダーは Rust で書かれ、FFmpeg は使いません。
</p>

<p align="center">
  <a name="install"></a><picture><source media="(prefers-color-scheme: light)" srcset="docs/readme/ja/h-install-light.svg"><img alt="rpv を入手" src="docs/readme/ja/h-install.svg" width="622"></picture>
</p>

<p align="center">
  <a href="https://apps.microsoft.com/detail/9NGRKFDMGC6B"><picture><source media="(prefers-color-scheme: light)" srcset="docs/readme/ja/get-store-light.svg"><img alt="Microsoft Store で rpv を入手（Windows 10 / 11）" src="docs/readme/ja/get-store.svg" width="268"></picture></a>&nbsp;
  <a href="https://github.com/pedronalis/rpv/releases/download/v1.0.2/rpv-setup.exe"><picture><source media="(prefers-color-scheme: light)" srcset="docs/readme/ja/get-windows-light.svg"><img alt="Windows インストーラー rpv-setup.exe をダウンロード" src="docs/readme/ja/get-windows.svg" width="268"></picture></a>&nbsp;
  <a href="https://github.com/pedronalis/rpv/releases/download/v1.0.2/rpv-x86_64.AppImage"><picture><source media="(prefers-color-scheme: light)" srcset="docs/readme/get-linux-light.svg"><img alt="Linux 用 AppImage をダウンロード" src="docs/readme/get-linux.svg" width="268"></picture></a>&nbsp;
</p>

Windows 10 / 11、または glibc 2.35 以降の Linux と、Vulkan 1.3 対応のグラフィックカードが必要です。Windows インストーラーはまだ署名がないため、初回は SmartScreen の警告が出ます。**詳細情報** をクリックしてから **実行** を押してください。Microsoft Store 版ではこの警告は出ません。

[Scoop](https://scoop.sh) の場合：

```sh
scoop bucket add pedronalis https://github.com/pedronalis/scoop-bucket
scoop install rpv
```

Linux では、AppImage に実行権限を付けて起動します。

```sh
chmod +x rpv-x86_64.AppImage
./rpv-x86_64.AppImage
```

<details>
<summary><b>mpv + Anime4K、SVP、madVR との比較</b></summary>
<br>

<p align="center"><img alt="1440p 比較：オリジナル vs mpv + Anime4K v4 Mode A (HQ) vs rpv v0.3.0 2 倍再描画" src="site/assets/vs-anime4k-1440p.png" width="900"></p>

<p align="center"><sub>圧縮された 720p（3 倍切り抜き）と 480p（3.5 倍切り抜き）アニメの 1440p 比較：Anime4K Mode A (HQ) は肌や壁の自然なグレインまで平坦化しますが、rpv v0.3.0 はブロックノイズを除きつつグレインを残します。<a href="https://pedronalis.github.io/rpv/ja/">1440p Anime4K vs rpv スライダーを試す</a>。<a href="https://pedronalis.github.io/rpv/vs/svp.html">rpv vs SVP</a>、<a href="https://pedronalis.github.io/rpv/vs/lossless-scaling.html">rpv vs Lossless Scaling</a>（英語）。</sub></p>

| &nbsp;&nbsp;&nbsp;&nbsp;&nbsp;&nbsp;&nbsp;&nbsp;&nbsp;&nbsp;&nbsp;&nbsp;&nbsp;&nbsp;&nbsp;&nbsp;&nbsp;&nbsp; | rpv | mpv + Anime4K | SVP 4 | madVR |
|---|---|---|---|---|
| 概要 | ローカルファイル用の単体プレーヤー。修復とフレーム補間を内蔵 | mpv プレーヤーと、GLSL のアップスケール・ノイズ除去シェーダー集 Anime4K の組み合わせ | 他のプレーヤーに組み込んで使うフレーム補間（RIFE、NVIDIA Optical Flow） | DirectShow 動画レンダラー。変更履歴に NGU スケーリングと「reduce compression artifacts」オプションの記載あり |
| 導入 | インストーラーか AppImage 1 つで、初回起動から修復が有効 | mpv を入れてから、Anime4K の GLSL 手順に沿ってシェーダーを追加 | SVP と対応プレーヤーをインストール（Linux は VLC か mpv、macOS は VLC、IINA、mpv） | 解凍し、管理者権限で `install.bat` を実行して、プレーヤーでレンダラーに madVR を選択 |
| 想定ソース | ニューラル再描画は圧縮されたアニメ向け（デモは 480p と 720p）。シェーダーによる修復はどんな動画でも動作 | ネイティブ 1080p のアニメ。Anime4K の README には 720p、480p、DVD 向けには最適化していないとある | 一般的な動画再生のためのフレーム補間 | あらゆる動画 |
| 対応環境 | Windows 10/11 64 ビット、glibc 2.35 以降の Linux x86_64、Vulkan 1.3 対応 GPU | mpv は Linux、Windows 10 1607 以降、macOS 10.15 以降。mpv.io には Android と BSD も記載。Anime4K には mpv、Plex、IINA 向けのガイドあり | Windows 10 以降、macOS 13 以降、Linux。iOS、Android、TV 向けアプリは別売 | Windows（DirectShow）、Direct3D 9 対応 GPU |
| 価格とライセンス | 無料、GPL-3.0-or-later | 無料。mpv は GPLv2+、Anime4K は MIT | Windows または macOS 1 台につき買い切り 12.99 米ドル、30 日間の試用あり | madshi.net から無料でダウンロード。個人利用 EULA、ソースコード非公開 |
| エンジン | Rust 製の独自デマルチプレクサーとデコーダー、FFmpeg なし。Vulkan 1.3、rgba16f | FFmpeg と libplacebo | 選んだプレーヤーと一緒に動作 | Direct3D。madVR.zip の最新ビルドは v0.92.17 |

- **mpv** は macOS、Android、BSD で動きますが、rpv にはそれらの版がありません。手持ちのファイルの多くが、Anime4K の想定するネイティブ 1080p なら、対応環境で mpv と Anime4K を使うほうが合っています。mpv は `--glsl-shaders` で自分の GLSL シェーダーも読み込めます。
- **SVP** は、rpv の完全モードがまだ動かない映画や実写で RIFE 補間を使いたい場合、macOS で観る場合、別売アプリでスマートフォンやテレビでも動きを滑らかにしたい場合に向いています。NVIDIA Optical Flow と HDR にも対応しています。
- **madVR** は、Windows ですでに MPC-HC を使っていて、その HDR トーンマッピングやディスプレイのキャリブレーション設定に頼っている場合に向いています。
- **rpv 自身の制限：** Vulkan 1.3 対応のグラフィックカードが必要で、macOS 版はなく、Windows インストーラーにはまだ Authenticode 署名がないため、初回起動時に SmartScreen の警告が出ます。Linux Wayland 上の RTX 3080 Ti で 1080p の 2 倍修復は 4.3 ms（720p で 1.26 ms、480p で 0.63 ms）、カメラワークモード（RIFE 4.26 上の `RIFE-Canvas`）は 1080p ウォーム時 1 補間あたり 2.12 ms（最大 165 Hz の適応ステップ）を計測しました。上に `mpv + Anime4K Mode A (HQ)` との同一フレーム 1440p 比較を掲載しており、SVP と madVR は公式仕様の比較にとどめています。

</details>

<details>
<summary><b>速度、コーデック、内部のしくみ</b></summary>
<br>

| パス / ビルド | 480p | 720p | 1080p | 備考 |
| --- | ---: | ---: | ---: | --- |
| `Redrawn 2x`（317 KB） | 0.63&nbsp;ms | 1.26&nbsp;ms | 4.30&nbsp;ms | RTX 3080 Ti、Vulkan `rgba16f`、グレイン保持 |
| `Camera`（`RIFE-Canvas` 4.26） | - | - | 2.12&nbsp;ms | ウォーム時、12 fps 作画を維持 |
| ウォーム起動 | - | - | 0.6〜1.0&nbsp;s | シェーダーキャッシュ済み、FFmpeg 不要 |

- **純 Rust 製デマルチプレクサー＆ソフトウェアデコーダー：** MKV、WebM、MP4、MOV、AVI、TS/M2TS、VOB、WMV、FLV、Ogg、H.264（10bit Hi10p 含む）、HEVC、AV1、VP9、VP8、MPEG-2、DivX/Xvid、VC-1、ProRes、DNxHD、Theora、AAC、AC-3、DTS、TrueHD、FLAC、Opus、MP3、Vorbis、PCM、ALAC、WMA などを自前で処理。
- **Vulkan Video ハードウェアデコード：** H.264、HEVC、AV1、VP9 は Vulkan Video（`ash`）でデコードし、非対応の映像は自動的に Rust ソフトウェアデコーダーへフォールバック。
- **独自開発 WGSL/SPIR-V ニューラルパイプライン：** `Restore1xAnime`、`Restore2xAnime`、RIFE 4.26 上の `RIFE-Canvas` カメラワーク補間が Vulkan リニア `rgba16f` パイプライン上で動作（対応 GPU では INT8 協調行列演算を使用）し、フレーム補間と GPU 予算を統合管理。
- **性能が控えめな GPU：** 動画の再生中に rpv が GPU の負荷を測り、追いつかない場合は補間、次に画質の順で自動的に下げます。
- **独自字幕＆UI レンダラー：** ASS/SSA、SRT、WebVTT、PGS、VobSub、DVB を GPU オーバーレイへ直接描画。

</details>

<details>
<summary><b>ダウンロードの署名を確認する</b></summary>
<br>

各リリースには `SHA256SUMS.txt` と 64 バイトの Ed25519 署名 `SHA256SUMS.txt.sig` が同梱されています。下の公開鍵を `rpv-release.pub` に保存して署名とハッシュを検証できます。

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
<summary><b>ソースからビルド</b></summary>
<br>

Rust 1.98 と ALSA の開発用ヘッダー（`libasound2-dev` または `alsa-lib-devel`）が必要です。

```sh
cargo build --release -p rpv
./target/release/rpv video.mkv
```

ネットワークのファイルは `packaging/models`（9 ファイル）にあります。ソースからビルドしたものを動かすときは、そのフォルダーを `RPV_MODELS_DIR` に指定してください。`scripts/install.sh` はビルドを `~/.local` にインストールし、`scripts/build-windows-zip.sh`、`packaging/windows/build.sh`、`packaging/linux/build-appimage.sh` はリリース用のファイルを作ります。

</details>

<details>
<summary><b>クレジットとライセンス</b></summary>
<br>

- 「完全」モーションモードは、[RIFE 4.26](https://github.com/hzwer/Practical-RIFE) の重み（MIT）を rpv 独自の GPU コードで動かしています。
- `rpv-restore2x-anime-v3` の重みは独自に学習したもので、合成劣化と [Real-ESRGAN](https://github.com/xinntao/Real-ESRGAN)（`realesr-animevideov3.pth`、BSD-3-Clause）のみをオフライン教師モデルとして使用しました。教師モデルのコードや重みは rpv に同梱していません。
- UI には [Newsreader](https://github.com/productiontype/Newsreader) フォント（SIL Open Font License 1.1）を使っています。
- Windows インストーラーは [Inno Setup](https://jrsoftware.org/isinfo.php) でビルドしています（Inno Setup License）。

`rpv` の Rust エンジン、WGSL シェーダー、ドキュメントは **GNU General Public License v3.0 以降**（[LICENSE](LICENSE)、`GPL-3.0-or-later`）の自由なオープンソースソフトウェアです（Copyright (c) 2026 Pedro Guina Saltareli）。モデルの重みとサードパーティ部品の来歴は [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md) に記載しています（`RIFE 4.26` は MIT、`Newsreader` フォントは SIL OFL 1.1、`rpv-restore2x-anime-v3` は BSD-3-Clause の教師出力と合成劣化を用いたオフライン学習）。バグ報告や貢献手順については [CONTRIBUTING.md](CONTRIBUTING.md) をご確認ください。

</details>

<details>
<summary><b>AI を活用した開発</b></summary>
<br>

rpv の Rust コード、WGSL シェーダー、テストの多くは、人によるレビューと指示のもとで AI コーディングエージェントが書いています。リリース前には毎回、Vulkan 検証レイヤー（`VK_LAYER_KHRONOS_validation`）、CPU/GPU の自動テスト、隔離した Wayland コンポジターでのフレームペーシング確認、2 段階の目視ブラインド比較（3 倍に拡大した線画の切り抜きと 1440p のフルフレーム）を通しています。配布されるコードと WGSL シェーダーはすべて GPL-3.0-or-later の自社製 Rust/WGSL であり、モデルの重みとオフライン学習の来歴は [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md) にまとめています。

</details>

<p align="center">
  <a href="docs/guide/README.md">ガイド</a> · <a href="docs/guide/shortcuts-and-config.md">ショートカット</a> · <a href="docs/guide/troubleshooting.md">トラブルシューティング</a> · <a href="ROADMAP.md">ロードマップ</a> · <a href="CONTRIBUTING.md">貢献</a> · <a name="code-signing-policy"></a><a href="docs/code-signing-policy.md">コード署名ポリシー</a> · <a href="https://ko-fi.com/pedronalis">Ko-fi で rpv を支援</a>
</p>
