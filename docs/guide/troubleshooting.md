# Info overlay (`I`) and troubleshooting

[English](#english) · [Português](#português)

<a id="english"></a>

Press **`I`** during playback (or click the `(i)` icon in the bottom bar) to inspect every active stage on the left side of the picture. Unlike modal panels, the Info overlay leaves playback running and lets you seek normally.

<p align="center"><img alt="Diagnostic Info overlay showing Decoding, Restoration, Interpolation and Display" src="img/info-panel-en.png" width="860"></p>

## What each stage shows

- **Decoding:** video codec, bit depth, resolution, frame rate (`23.976` or the stream's rate), and whether frames are decoded on the graphics card (Vulkan Video) or CPU.
- **Restoration:** active neural model (`Anime 1x` or `Anime 2x`) and measured GPU time per frame (for example `3.7 ms`). When shader-only cleanup runs without a neural network, it shows why.
- **Interpolation:** active motion mode (`Light`, `Camera`, or `Full`), how many invented frames per second are produced (`7 invented/s`), and late pairs if any missed the budget.
- **Display:** output resolution, refresh rate (`165 Hz`), SDR/HDR state, and `missed` frames count.

## Common status messages explained

| Message in Info | What it means |
|---|---|
| `only in pans` | Camera mode is active and only interpolates scenes with camera motion, keeping character cuts intact. |
| `the card couldn't run both` / `Full doesn't fit beside restoration` | Your GPU or refresh rate (for example 60 Hz) could not fit both neural restoration and `Full` interpolation in time, so `rpv` kept restoration on and stepped motion down. |
| `no Vulkan Video on this card` | Your GPU driver does not expose Vulkan Video hardware decoding, so GPU restoration is disabled. |
| `out of video memory` | Available GPU VRAM was too low to allocate restoration or RIFE buffers (closing heavy GPU apps frees VRAM). |
| `HDR video` | Neural anime models target SDR content and turn off automatically on HDR streams. |
| `no compression damage` / `content not identified` | In `Auto` mode, the scan saw clean frames or non-anime footage and left neural processing idle. |
| `model missing` | `.rpvnn` neural model files were not found (for source builds, extract `usr/share/rpv/models` from the AppImage and set `RPV_MODELS_DIR`). |

## First launch after an update and logs

- **Slow first open (5 to 7 s):** after updating the player or graphics driver, the GPU driver compiles `rpv`'s shaders once and caches them for faster startups afterward (around 1 s).
- **Requirements:** Vulkan 1.3 capable graphics card and driver, Windows 10/11 64-bit or Linux with `glibc 2.35+`.
- **Where logs go when reporting an issue:**
  - **Windows:** `%LOCALAPPDATA%\rpv\log.txt` (because `rpv.exe` runs without a console window).
  - **Linux:** run `rpv` from a terminal to see standard error output (or check `journalctl --user` if launched via desktop entry).

---

<a id="português"></a>

Pressione **`I`** durante o vídeo (ou clique no ícone `(i)` da barra inferior) para ver o pipeline em tempo real na captura acima. O vídeo continua tocando normalmente com o painel aberto.

## O que cada bloco mostra

- **Decodificação:** codec, profundidade de bits, resolução, taxa de quadros e se a decodificação está rodando na placa de vídeo (Vulkan Video) ou no processador.
- **Restauração:** modelo neural ativo (`Anime 1x` ou `Anime 2x`) e tempo medido por quadro na placa (ex.: `3,7 ms`). Quando roda só limpeza por shaders, explica o motivo.
- **Interpolação:** modo ativo (`Leve`, `Câmera` ou `Completa`), quantos quadros inventados por segundo estão sendo gerados e contagem de pares atrasados.
- **Tela:** resolução do monitor, taxa de atualização (`165 Hz`), SDR/HDR e contagem de atualizações perdidas.

## O que significam os avisos comuns

| Aviso no painel `I` | Significado |
|---|---|
| `só em panorâmica` | Modo Câmera ativo interpolando apenas deslocamentos globais de câmera. |
| `a placa não aguentou as duas` / `Completa não cabe com a restauração` | A placa ou a taxa do monitor (como 60 Hz) não comportaram restauração e RIFE juntos no orçamento do quadro; o `rpv` manteve a restauração ligada e recuou a interpolação. |
| `placa sem Vulkan Video` | O driver ou placa não expõe decodificação Vulkan Video, desativando a restauração na GPU. |
| `sem memória de vídeo` | Faltou VRAM livre para alocar os buffers da rede (feche outros aplicativos pesados na placa). |
| `vídeo HDR` | As redes de anime rodam em SDR e desligam automaticamente em faixas HDR. |
| `sem dano de compressão` / `conteúdo não identificado` | Em modo `Automática`, a leitura inicial detectou vídeo limpo ou fora do perfil de anime. |
| `modelo ausente` | Os arquivos `.rpvnn` não foram encontrados (em compilação do código, aponte `RPV_MODELS_DIR` para `usr/share/rpv/models` extraída do AppImage). |

## Primeira abertura e onde achar logs

- **Primeira abertura mais lenta (5 a 7 s):** após atualizar o player ou o driver de vídeo, a placa compila os shaders uma única vez; nas aberturas seguintes o cache já está pronto (~1 s).
- **Onde ficam os logs:** no Windows em `%LOCALAPPDATA%\rpv\log.txt`; no Linux na saída de erro do terminal ao abrir por linha de comando.
