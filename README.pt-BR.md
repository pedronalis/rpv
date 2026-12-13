<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/design/logo/rpv-wordmark.svg">
    <img alt="rpv" src="docs/design/logo/rpv-wordmark-light.svg" width="300">
  </picture>
</p>

<p align="center">Player de vídeo para anime que tira da imagem o estrago da compressão, na placa de vídeo.</p>

<p align="center"><a href="README.md">English</a> · <b>Português</b> · <a href="README.zh-CN.md">简体中文</a> · <a href="README.ja.md">日本語</a></p>

<p align="center">
  <a href="https://github.com/pedronalis/rpv/releases/latest"><img alt="Última versão" src="https://img.shields.io/github/v/release/pedronalis/rpv?style=flat-square&logo=github&logoColor=ecb86e&label=Release&labelColor=0b0b0c&color=27272a"></a>
  <a href="#feito-do-zero-sem-ffmpeg"><img alt="Rust — sem FFmpeg" src="https://img.shields.io/badge/Rust-no%20FFmpeg-27272a?style=flat-square&logo=rust&logoColor=ecb86e&labelColor=0b0b0c"></a>
  <a href="#requisitos"><img alt="Vulkan 1.3" src="https://img.shields.io/badge/Vulkan-1.3-27272a?style=flat-square&logo=vulkan&logoColor=ecb86e&labelColor=0b0b0c"></a>
  <a href="LICENSE"><img alt="Licença GPL-3.0" src="https://img.shields.io/badge/License-GPLv3-27272a?style=flat-square&labelColor=0b0b0c"></a>
  <a href="https://ko-fi.com/pedronalis"><img alt="Apoiar o rpv no Ko-fi" src="https://img.shields.io/badge/Ko--fi-Apoiar%20o%20rpv-ecb86e?style=flat-square&logo=ko-fi&logoColor=ecb86e&labelColor=0b0b0c"></a>
</p>

<p align="center">
  <a href="https://github.com/pedronalis/rpv/releases/latest/download/rpv-setup.exe"><img alt="Baixar para Windows" src="https://img.shields.io/badge/Windows-rpv--setup.exe-ecb86e?style=for-the-badge&labelColor=0b0b0c"></a>
  <a href="https://github.com/pedronalis/rpv/releases/latest/download/rpv-x86_64.AppImage"><img alt="Baixar para Linux" src="https://img.shields.io/badge/Linux-AppImage-ecb86e?style=for-the-badge&labelColor=0b0b0c"></a>
</p>

<p align="center"><img alt="Comparação antes e depois da restauração de anime 480p e 720p na placa de vídeo" src="docs/readme/before-after.png" width="900"></p>

<p align="center"><a href="https://pedronalis.github.io/rpv/">Comparador interativo antes e depois em 1440p</a> · Capturas diretas da saída 1440p do rpv para demonstração.</p>

https://github.com/user-attachments/assets/54205dc0-38c2-45b1-9b82-9be3327b5637

<p align="center"><sub>Modo Câmera: Original (24 fps) vs rpv Câmera (60 fps) em panorâmica contínua.</sub></p>

## O que ele faz

- **Toca quase tudo, sem FFmpeg.** Demuxers e decodificadores próprios em Rust lidam com formatos e trilhas atuais ou antigos sem depender do FFmpeg.
- **Decodifica na placa de vídeo.** Usa decodificação em hardware via Vulkan Video quando disponível, passando automaticamente para os decodificadores próprios quando necessário.
- **Restaura anime.** Redes neurais próprias tiram blocos, faixas e halos de episódios comprimidos, mantêm o grão e podem redesenhar a imagem no dobro do tamanho.
- **Panorâmica suave sem deformar o desenho.** O modo Câmera move entre os quadros só o que acompanha a câmera; o desenho continua trocando no tempo dele.
- **Legendas desenhadas pelo rpv.** ASS/SSA com os estilos, SRT, WebVTT, PGS, VobSub e DVB.
- **Quatro idiomas.** English, Português, 简体中文 e 日本語, escolhidos no instalador e nas configurações.

## Feito do zero, sem FFmpeg

- **Demuxers e decodificadores próprios em Rust:** MKV, WebM, MP4, AVI, TS, VOB, WMV, FLV, Ogg; H.264 (incluindo Hi10p 10 bits), HEVC, AV1, VP9, MPEG-2, DivX/Xvid; AAC, AC-3, DTS, TrueHD, FLAC, Opus e outros.
- **Decodificação em hardware via Vulkan Video:** H.264, HEVC, AV1 e VP9 passam pelo Vulkan Video (`ash`), com queda automática para os decodificadores próprios em Rust quando a placa não suporta.
- **Pipeline neural próprio em WGSL/SPIR-V:** `Restore1xAnime` e `Restore2xAnime` rodam em pipeline linear `rgba16f` no Vulkan (com aceleração INT8 por matriz cooperativa quando disponível), dividindo o orçamento de quadro com a interpolação de movimento.
- **Legendas e interface próprias:** renderizador próprio de ASS/SSA, SRT, WebVTT, PGS, VobSub e DVB direto em overlays na GPU.

## Requisitos

- Windows 10 ou 11, 64 bits, ou Linux com glibc 2.35 ou mais novo (Ubuntu 22.04, Debian 12, Fedora 36 e posteriores).
- Placa de vídeo com Vulkan 1.3.

## Instalar

**Windows:** baixe o `rpv-setup.exe` e abra, ou instale pelo Winget:

```powershell
winget install pedronalis.rpv
```

Como o instalador ainda não tem certificado Authenticode, o SmartScreen avisa na primeira vez: clique em **Mais informações** e depois em **Executar assim mesmo**.

<p align="center"><img alt="Instalador do rpv" src="docs/readme/setup-pt.png" width="560"></p>

**Linux:** baixe o `rpv-x86_64.AppImage`, ou instale o pacote `rpv-bin` do AUR no Arch Linux (`yay -S rpv-bin`):

```sh
chmod +x rpv-x86_64.AppImage
./rpv-x86_64.AppImage
```

A primeira abertura já vem com a restauração ligada, como no Windows. As configurações ficam em `~/.config/rpv/rpv.conf`.

**Verificar lançamentos:** cada versão traz `SHA256SUMS.txt` e a assinatura Ed25519 de 64 bytes `SHA256SUMS.txt.sig`. Salve a chave pública abaixo em `rpv-release.pub` e confira assinatura e hash:

```sh
cat <<'EOF' > rpv-release.pub
-----BEGIN PUBLIC KEY-----
MCowBQYDK2VwAyEAc8Nx4iWH1BA0Ft6QHx1b8Q4crQyF2TD/KbBuHjAZFuA=
-----END PUBLIC KEY-----
EOF
openssl pkeyutl -verify -pubin -inkey rpv-release.pub -rawin -in SHA256SUMS.txt -sigfile SHA256SUMS.txt.sig
sha256sum -c --ignore-missing SHA256SUMS.txt
```

## Compilar do código

Precisa do Rust 1.98 e dos cabeçalhos do ALSA (`libasound2-dev` ou `alsa-lib-devel`).

```sh
cargo build --release -p rpv
./target/release/rpv video.mkv
```

Os arquivos das redes não estão no repositório: extraia `usr/share/rpv/models` do AppImage (`./rpv-x86_64.AppImage --appimage-extract`) e aponte `RPV_MODELS_DIR` para essa pasta. O `scripts/install.sh` instala uma build em `~/.local`; `scripts/build-windows-zip.sh`, `packaging/windows/build.sh` e `packaging/linux/build-appimage.sh` geram os arquivos da versão.

## Guia de recursos

Explicações detalhadas com capturas da interface em **[docs/guide/](docs/guide/README.md#português)**:

- **[Imagem e restauração](docs/guide/image.md#português)** · De `Original` a `Redesenhada`, grão e Vulkan Video.
- **[Movimento e interpolação](docs/guide/motion.md#português)** · Modos `Leve`, `Câmera` e `Completa`, ritmo e prioridade de qualidade.
- **[Legendas e estilos](docs/guide/subtitles.md#português)** · Painel de faixas (`Tab`), fontes e cópia de estilos ASS.
- **[Atalhos, `rpv.conf` e auto-update](docs/guide/shortcuts-and-config.md#português)** · Teclas, janela e atualizações.
- **[Painel `I` e diagnóstico](docs/guide/troubleshooting.md#português)** · Avisos de estado e onde achar os logs.

## Próximos passos

- **Interpolação Câmera:** rastreamento mais preciso em panorâmicas rápidas e cenas mistas, menos engasgos em pares segurados e fim dos quadros originais logo após abrir ou buscar.
- **Redesenho em animes:** reconstrução mais limpa em DVDs 480p/576p e rips 720p comprimidos, mantendo o grão natural sem alisar texturas.
- **Limpeza de compressão em filmes:** rede própria dedicada a live-action (`rpv-restore1x-film`) para remover blocos, faixas e halos preservando grão e detalhes reais.
- **Busca instantânea e estabilidade:** imagem imediata no quadro-chave em buscas longas, ajuste fino para DVD e 4K HDR, recuo seguro em VRAM justa e assinatura/validação no Windows real.

Lista completa em [ROADMAP.md](ROADMAP.md#português).

## Apoie

O `rpv` é gratuito e de código aberto, desenvolvido de forma independente. Se ele melhorou a imagem dos seus animes, você pode apoiar o projeto no [Ko-fi](https://ko-fi.com/pedronalis).

<a href="https://ko-fi.com/pedronalis"><img alt="Apoiar o rpv no Ko-fi" src="https://img.shields.io/badge/Ko--fi-Apoiar%20o%20rpv-ecb86e?style=for-the-badge&logo=ko-fi&logoColor=ecb86e&labelColor=0b0b0c"></a>

## Créditos

- O modo de movimento Completa roda os pesos do [RIFE 4.26](https://github.com/hzwer/Practical-RIFE) (MIT) no código de placa do próprio rpv.
- A interface usa a fonte [Newsreader](https://github.com/productiontype/Newsreader) (SIL Open Font License).

## Licença e contribuições

O `rpv` (incluindo o motor em Rust, os shaders WGSL e os pesos dos modelos próprios de restauração distribuídos nos lançamentos) é software livre e de código aberto sob a licença **GNU General Public License v3.0 ou posterior** ([LICENSE](LICENSE), `GPL-3.0-or-later`), Copyright (c) 2026 Pedro Guina Saltareli. Os componentes de terceiros listados em Créditos seguem suas respectivas licenças (`RIFE 4.26` sob MIT, fonte `Newsreader` sob SIL Open Font License 1.1). Relatos de erro e Pull Requests seguem [CONTRIBUTING.md](CONTRIBUTING.md#português).
