<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/design/logo/rpv-wordmark.svg">
    <img alt="rpv" src="docs/design/logo/rpv-wordmark-light.svg" width="300">
  </picture>
</p>

<p align="center"><a href="README.md">English</a> · <b>Português</b> · <a href="README.zh-CN.md">简体中文</a> · <a href="README.ja.md">日本語</a></p>

<p align="center">
  <a href="https://github.com/pedronalis/rpv/releases/tag/v0.5.0"><img alt="Última versão" src="https://img.shields.io/badge/Release-v0.5.0-27272a?style=flat-square&logo=github&logoColor=ecb86e&label=Release&labelColor=0b0b0c&color=27272a"></a>
  <a href="#feito-do-zero-sem-ffmpeg"><img alt="Rust, sem FFmpeg" src="https://img.shields.io/badge/Rust-no%20FFmpeg-27272a?style=flat-square&logo=rust&logoColor=ecb86e&labelColor=0b0b0c"></a>
  <a href="#requisitos"><img alt="Vulkan 1.3" src="https://img.shields.io/badge/Vulkan-1.3-27272a?style=flat-square&logo=vulkan&logoColor=ecb86e&labelColor=0b0b0c"></a>
  <a href="LICENSE"><img alt="Licença GPL-3.0" src="https://img.shields.io/badge/License-GPLv3-27272a?style=flat-square&labelColor=0b0b0c"></a>
  <a href="https://ko-fi.com/pedronalis"><img alt="Apoiar o rpv no Ko-fi" src="https://img.shields.io/badge/Ko--fi-Apoiar%20o%20rpv-ecb86e?style=flat-square&logo=ko-fi&logoColor=ecb86e&labelColor=0b0b0c"></a>
</p>

# rpv: player de filmes, séries e animes com upscaler e interpolação na GPU

O rpv toca os vídeos que já estão no seu computador (filmes, séries, animes, rip de DVD antigo) e usa a placa de vídeo para limpar o estrago da compressão. Os blocos, as faixas e os halos diminuem, e o grão continua lá. Em anime ele vai além e pode redesenhar a imagem em 2x com uma rede que a gente mesmo treinou. O modo Câmera (`RIFE-Canvas` sobre RIFE 4.26, 1,63 ms aquecido por instante interpolado em 1080p) faz a interpolação de quadros só nas panorâmicas, e no anime o desenho continua trocando no tempo dele.

É um instalador de 42,7 MiB para Windows 10/11 ou um AppImage de 38,9 MiB para Linux, sem precisar montar shader no mpv. GPL-3.0-or-later, sem anúncio e sem telemetria. Baixe pela [última versão](https://github.com/pedronalis/rpv/releases/tag/v0.5.0) ou veja antes o [comparador antes e depois](https://pedronalis.github.io/rpv/pt-BR/).

## Baixar e ver funcionando

<p align="center">
  <a href="https://github.com/pedronalis/rpv/releases/download/v0.5.0/rpv-setup.exe"><img alt="Baixar para Windows" src="https://img.shields.io/badge/Windows-rpv--setup.exe-ecb86e?style=for-the-badge&labelColor=0b0b0c"></a>
  <a href="https://github.com/pedronalis/rpv/releases/download/v0.5.0/rpv-x86_64.AppImage"><img alt="Baixar para Linux" src="https://img.shields.io/badge/Linux-AppImage-ecb86e?style=for-the-badge&labelColor=0b0b0c"></a>
</p>

<p align="center"><img alt="Comparação antes e depois da restauração de anime 480p e 720p na placa de vídeo" src="docs/readme/before-after.png" width="900"></p>

<p align="center"><a href="https://pedronalis.github.io/rpv/pt-BR/">Comparador interativo antes e depois em 1440p</a> · <a href="https://www.youtube.com/watch?v=k862mRyyzOo">Vídeo demo no YouTube</a> · <a href="https://pedronalis.github.io/rpv/pt-BR/guia/anime-480p-em-monitor-1440p.html">Guia: 480p em monitor 1440p</a> · Capturas diretas da saída 1440p do rpv para demonstração.</p>

https://github.com/user-attachments/assets/54205dc0-38c2-45b1-9b82-9be3327b5637

<p align="center"><sub>Modo Câmera: Original (24 fps) vs rpv Câmera (60 fps) em panorâmica contínua.</sub></p>

## Filmes, séries e animes

O rpv toca qualquer vídeo do seu computador e confere sozinho se o arquivo é anime, porque algumas partes, por enquanto, só rodam em anime.

| | Filmes, séries e outros vídeos | Animes |
|---|---|---|
| Reprodução, legendas e decodificação na placa | Sim | Sim |
| Limpeza por shaders (blocos, faixas e halos, com o grão mantido) | Sim | Sim |
| Limpeza e redesenho 2x pela rede neural | Ainda não, a rede de filmes está nos [próximos passos](#próximos-passos) | Sim |
| Movimento Leve e Câmera | Sim | Sim |
| Movimento Completa (RIFE 4.26) | Ainda não, roda o Câmera no lugar | Sim |

## rpv, mpv + Anime4K, SVP e madVR: qual a diferença

O rpv é um player completo, com restauração 2x e interpolação de quadros embutidas. O Anime4K é um conjunto de shaders GLSL que você carrega no mpv. O SVP acrescenta interpolação de quadros a um player que você já tem, e o madVR é um renderizador DirectShow que roda dentro do MPC-HC ou de outro player compatível. Abaixo estão capturas alinhadas em 1440p feitas em 17/12/2026 comparando Original, `mpv 0.41` + Anime4K v4 Mode A (HQ) e `rpv v0.3.0`, além de quadros intermediários em 60 fps comparando Original 24 fps, interpolação Completa (RIFE 4.26) e modo Câmera do rpv (`CamFlow v1`). Para SVP e madVR não rodamos capturas comparativas, então essas colunas ficam no que cada projeto documenta (lido em 14/12/2026).

<p align="center"><img alt="Comparação em 1440p de anime 720p e 480p: Original vs mpv + Anime4K v4 Mode A (HQ) vs rpv v0.3.0 Redesenhada 2x" src="site/assets/vs-anime4k-1440p.png" width="900"></p>

<p align="center"><sub>Capturas alinhadas em 1440p de anime comprimido 720p (recorte 3x) e 480p (recorte 3,5x): o Anime4K Mode A (HQ) alisa o grão natural da pele e da parede, enquanto o rpv v0.3.0 limpa os blocos e preserva o grão. <a href="https://pedronalis.github.io/rpv/pt-BR/">Arraste o comparador Anime4K vs rpv em 1440p</a>.</sub></p>

<p align="center"><img alt="Comparação em 60 fps: Original 24 fps vs RIFE 4.26 borrando mão a 12 fps vs modo Câmera CamFlow v1 do rpv" src="site/assets/vs-motion-camera.png" width="900"></p>

<p align="center"><sub>Quadros intermediários (t = 0,5) do motor do rpv v0.3.0: o RIFE 4.26 completo duplica e borra os dedos numa troca de pose a 12 fps, enquanto o modo Câmera (CamFlow v1, 0,77 ms aquecido / 98 MiB VRAM) mantém o traço limpo e avança a panorâmica diagonal de 7,1 px/quadro sem engasgo. Veja <a href="https://pedronalis.github.io/rpv/vs/svp.html">rpv vs SVP</a> e <a href="https://pedronalis.github.io/rpv/vs/lossless-scaling.html">rpv vs Lossless Scaling</a> (em inglês).</sub></p>

| | rpv | mpv + Anime4K | SVP 4 | madVR |
|---|---|---|---|---|
| O que é | Player para arquivos locais, com restauração e interpolação dentro dele | Player mpv mais o Anime4K, um conjunto de shaders GLSL de ampliação e redução de ruído | Interpolação de quadros (RIFE, NVIDIA Optical Flow) que se encaixa em outros players | Renderizador DirectShow; o changelog lista escala NGU e a opção "reduce compression artifacts" |
| Instalação | Um instalador ou AppImage, restauração ligada na primeira abertura | Instalar o mpv e depois os shaders, seguindo as instruções GLSL do Anime4K | Instalar o SVP e um player compatível (VLC ou mpv no Linux; VLC, IINA ou mpv no macOS) | Descompactar, rodar `install.bat` como administrador e escolher o madVR como renderizador no player |
| Fonte que ele mira | Anime comprimido no redesenho pela rede (as cenas de demonstração são 480p e 720p); a limpeza por shaders roda em qualquer vídeo | Anime 1080p nativo; o README do Anime4K diz que ele não é otimizado para 720p, 480p nem DVD | Interpolação de quadros para vídeos em geral | Qualquer vídeo |
| Sistemas | Windows 10/11 64 bits; Linux x86_64 com glibc 2.35+; placa com Vulkan 1.3 | mpv: Linux, Windows 10 1607+, macOS 10.15+; o mpv.io lista também Android e BSDs. O Anime4K tem guias para mpv, Plex e IINA | Windows 10+, macOS 13+, Linux; apps de iOS, Android e TV vendidos à parte | Windows (DirectShow); placa com Direct3D 9 |
| Preço e licença | Grátis, GPL-3.0-or-later | Grátis; mpv GPLv2+, Anime4K MIT | US$ 12,99 vitalício por computador Windows ou macOS, teste de 30 dias | Download gratuito em madshi.net; EULA de uso pessoal, sem código-fonte |
| Motor | Demuxers e decodificadores próprios em Rust, sem FFmpeg; Vulkan 1.3 em rgba16f | FFmpeg e libplacebo | Funciona ao lado do player que você escolher | Direct3D; a versão mais recente no madVR.zip é a v0.92.17 |

## Quando mpv, SVP ou madVR são a melhor escolha (alternativas)

- **mpv** roda no macOS, no Android e em BSDs, onde o rpv não tem versão. Se a maior parte dos seus arquivos é 1080p nativo, a fonte para a qual o Anime4K foi feito, o mpv com Anime4K, onde houver suporte, atende melhor, e o mpv deixa carregar seus próprios shaders GLSL com `--glsl-shaders`.
- **SVP** atende melhor se você quer interpolação RIFE em filmes e live-action, onde o modo Completa do rpv ainda não roda, se assiste no macOS ou se quer o movimento suavizado no celular ou na TV pelos apps vendidos à parte. Ele também oferece NVIDIA Optical Flow e suporte a HDR.
- **madVR** atende melhor se você já usa o MPC-HC no Windows e depende dos ajustes de mapeamento de HDR e de calibração de tela dele.
- **Limites do próprio rpv:** precisa de placa com Vulkan 1.3, não tem versão para macOS, e o instalador do Windows ainda não tem assinatura Authenticode, então o SmartScreen avisa na primeira vez. Numa RTX 3080 Ti no Linux Wayland medimos 4,3 ms por passada de restauração 2x em 1080p (1,26 ms em 720p, 0,63 ms em 480p) e 1,63 ms aquecido por instante interpolado em 1080p no modo Câmera (`RIFE-Canvas` sobre RIFE 4.26, passo adaptativo até 165 Hz). Acima há capturas alinhadas em 1440p contra `mpv + Anime4K Mode A (HQ)`; SVP e madVR seguem apenas nas especificações oficiais.

## O que ele faz

- **Toca arquivos de vídeo locais sem FFmpeg.** Demuxers e decodificadores próprios em Rust lidam com formatos e trilhas atuais ou antigos sem depender do FFmpeg. Música também toca, com a capa do álbum.
- **Decodifica na placa de vídeo.** Usa decodificação em hardware via Vulkan Video quando disponível, passando automaticamente para os decodificadores próprios quando necessário.
- **Limpa qualquer vídeo.** Os shaders reduzem blocos, faixas e halos e mantêm o grão, seja filme, série ou anime.
- **Restaura anime.** Redes neurais próprias reduzem blocos, faixas e halos de episódios comprimidos, mantêm o grão e podem redesenhar a imagem no dobro do tamanho. Uma passada 2x leva 4,3 ms numa RTX 3080 Ti, e a abertura a quente fica entre 0,6 e 1,0 s.
- **Panorâmica suave sem deformar o desenho.** O modo Câmera move entre os quadros só o que acompanha a câmera; o desenho continua trocando no tempo dele. O modo Completa roda os pesos do RIFE 4.26 em anime, para quando você quer tudo interpolado.
- **Os controles de sempre.** Capítulos, velocidade de 0,25x a 4x, avanço quadro a quadro e atraso de áudio e de legenda.
- **Legendas desenhadas pelo rpv.** ASS/SSA com os estilos, SRT, WebVTT, PGS, VobSub e DVB.
- **Quatro idiomas.** English, Português, 简体中文 e 日本語, escolhidos no instalador e nas configurações.

## Feito do zero, sem FFmpeg

- **Demuxers e decodificadores próprios em Rust:** MKV, WebM, MP4, MOV, AVI, TS/M2TS, VOB, WMV, FLV, Ogg; H.264 (incluindo Hi10p 10 bits), HEVC, AV1, VP9, VP8, MPEG-2, DivX/Xvid, VC-1, ProRes, DNxHD, Theora; AAC, AC-3, DTS, TrueHD, FLAC, Opus, MP3, Vorbis, PCM, ALAC, WMA e outros.
- **Decodificação em hardware via Vulkan Video:** H.264, HEVC, AV1 e VP9 passam pelo Vulkan Video (`ash`), com queda automática para os decodificadores próprios em Rust quando a placa não suporta.
- **Pipeline neural próprio em WGSL/SPIR-V:** `Restore1xAnime`, `Restore2xAnime` e o modo Câmera `RIFE-Canvas` (sobre RIFE 4.26) rodam em pipeline linear `rgba16f` no Vulkan (com aceleração INT8 por matriz cooperativa quando disponível), dividindo o orçamento de quadro com a interpolação de movimento.
- **Legendas e interface próprias:** renderizador próprio de ASS/SSA, SRT, WebVTT, PGS, VobSub e DVB direto em overlays na GPU.

## Requisitos

- Windows 10 ou 11, 64 bits, ou Linux com glibc 2.35 ou mais novo (Ubuntu 22.04, Debian 12, Fedora 36 e posteriores).
- Placa de vídeo com Vulkan 1.3.

## Instalar

**Windows:** baixe o `rpv-setup.exe` (42,7 MiB) e abra. Na página da versão também tem um zip portátil de 37,6 MiB, ou instale via Scoop:

```sh
scoop bucket add pedronalis https://github.com/pedronalis/scoop-bucket
scoop install rpv
```

Como o instalador ainda não tem certificado Authenticode, o SmartScreen avisa na primeira vez: clique em **Mais informações** e depois em **Executar assim mesmo**.

<p align="center"><img alt="Instalador do rpv" src="docs/readme/setup-pt.png" width="560"></p>

**Linux:** baixe o `rpv-x86_64.AppImage` (38,9 MiB):

```sh
chmod +x rpv-x86_64.AppImage
./rpv-x86_64.AppImage
```

Como no Windows, o primeiro vídeo já abre com a restauração ligada. Enquanto ele toca, o rpv mede o quanto a placa está ocupada e, se ela não der conta, baixa sozinho primeiro o movimento e depois a imagem. Se você já tinha escolhido os ajustes, ele não mexe. As configurações ficam em `~/.config/rpv/rpv.conf`.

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

Os arquivos das redes ficam em `packaging/models` (9 arquivos): aponte `RPV_MODELS_DIR` para essa pasta para rodar uma build do código. O `scripts/install.sh` instala uma build em `~/.local`; `scripts/build-windows-zip.sh`, `packaging/windows/build.sh` e `packaging/linux/build-appimage.sh` geram os arquivos da versão.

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
- **Busca instantânea e estabilidade:** imagem imediata no quadro-chave em buscas longas, ajuste fino para DVD e 4K HDR e assinatura/validação no Windows real.

Lista completa em [ROADMAP.md](ROADMAP.md#português).

## Apoie

O `rpv` é gratuito e de código aberto, desenvolvido de forma independente. Se ele melhorou a imagem dos seus vídeos, você pode apoiar o projeto no [Ko-fi](https://ko-fi.com/pedronalis).

<a href="https://ko-fi.com/pedronalis"><img alt="Apoiar o rpv no Ko-fi" src="https://img.shields.io/badge/Ko--fi-Apoiar%20o%20rpv-ecb86e?style=for-the-badge&logo=ko-fi&logoColor=ecb86e&labelColor=0b0b0c"></a>

## Créditos

- O modo de movimento Completa roda os pesos do [RIFE 4.26](https://github.com/hzwer/Practical-RIFE) (MIT) no código de placa do próprio rpv.
- A interface usa a fonte [Newsreader](https://github.com/productiontype/Newsreader) (SIL Open Font License).
- O instalador do Windows é compilado com o [Inno Setup](https://jrsoftware.org/isinfo.php) (Inno Setup License).
- mpv, Anime4K, SVP, madVR, MPC-HC, VLC e IINA são marcas ou projetos dos respectivos donos e aparecem aqui só para comparação.

## Licença e contribuições

O `rpv` (incluindo o motor em Rust, os shaders WGSL e os pesos dos modelos próprios de restauração distribuídos nos lançamentos) é software livre e de código aberto sob a licença **GNU General Public License v3.0 ou posterior** ([LICENSE](LICENSE), `GPL-3.0-or-later`), Copyright (c) 2026 Pedro Guina Saltareli. Os componentes de terceiros listados em Créditos seguem suas respectivas licenças (`RIFE 4.26` sob MIT, fonte `Newsreader` sob SIL Open Font License 1.1). Relatos de erro e Pull Requests seguem [CONTRIBUTING.md](CONTRIBUTING.md#português).

A política de assinatura do Windows (quem aprova cada versão, como os arquivos são montados e o que o rpv acessa na rede) está em [Code signing policy](README.md#code-signing-policy).

## Desenvolvimento com IA

Boa parte do código em Rust, dos shaders WGSL e dos testes do rpv foi escrita com agentes de IA, com revisão e direção humanas. Antes de sair, cada versão passa pelas camadas de validação do Vulkan (`VK_LAYER_KHRONOS_validation`), pelas suítes automáticas de teste na CPU e na placa, pela checagem de ritmo de quadros num compositor Wayland isolado e por uma comparação visual às cegas em duas etapas (recortes de traço ampliados 3x e quadros inteiros em 1440p). Todo o código, os shaders e os pesos de restauração deste repositório estão sob GPL-3.0-or-later e não trazem código nem modelo de restauração de terceiros, fora os pesos do RIFE 4.26 (MIT) citados nos créditos.
