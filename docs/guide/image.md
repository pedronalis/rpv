# Picture and restoration

[English](#english) · [Português](#português)

<a id="english"></a>

Open the settings gear in the bottom bar to adjust **Picture** without stopping playback. Official installers start with `Redrawn` enabled by default.

<p align="center"><img alt="Settings panel showing Picture and Motion options" src="img/settings-en.png" width="860"></p>

## The five Picture steps

Each step builds on the previous one:

| Setting | What it does | When to use |
|---|---|---|
| **Original** | Disables the custom image pipeline and plays decoded frames directly. | Reference checks or when an upload already has zero compression damage. |
| **Basic** | Turns on linear GPU scaling and HDR tone mapping when needed. | Clean high-bitrate sources that only need accurate scaling. |
| **Debanded** | Adds debanding to smooth stepped gradients in dark backgrounds and skies. | Sources with color banding (`image-deband=yes`). |
| **Restored** | Enables full shader cleanup: debanding, block cleanup, contour deringing, light denoising, luma-guided chroma, and grain guard. | Compressed episodes where you want artifact removal without neural redraw. |
| **Redrawn** | Keeps full restoration and runs `rpv`'s own neural restoration network (`1x` cleanup or `2x` redraw). | Default choice for anime episodes with compression damage or low resolution. |

## Network selector (`Auto` · `Anime` · `Film`)

Under **Redrawn**, choose which model family handles neural restoration:

- **Auto:** automatically selects the anime network when appropriate and skips content without detected compression damage.
- **Anime:** forces the in-house anime restoration models (`rpv-restore1x-anime` at 1080p or `rpv-restore2x-anime` when upscaling lower resolutions like 720p).
- **Film:** reserved for a dedicated live-action model (`rpv-restore1x-film`). Until that model is shipped, `Film` leaves neural restoration off while keeping shader restoration active.

## Grain preservation and edge upscaling

`rpv` is designed to remove compression blocks, banding, and halo ringing while keeping native film or animation grain intact (`image-grain-guard` and `image-grain`).

- **Edge upscaling (`image-edge-upscale`):** applies edge-directed 2x luma enlargement cleanly on contours.
- **Hardware decoding (`Auto` / `Never`):** `Auto` (`hwdec=auto`) decodes H.264, HEVC, AV1, and VP9 via Vulkan Video on the GPU and falls back automatically to `rpv`'s Rust software decoders for anything your card cannot decode (such as 10-bit H.264 / Hi10). Choose **Never** (`hwdec=no`) to force software decoding. Note that GPUs without Vulkan Video hardware decode support also disable the GPU restoration pipeline.

---

<a id="português"></a>

Clique na engrenagem na barra inferior para ajustar **Imagem** sem interromper o vídeo. Os instaladores oficiais já saem com `Redesenhada` ligada por padrão.

## Os cinco degraus de Imagem

Cada nível soma etapas sobre o anterior:

| Opção | O que faz | Quando usar |
|---|---|---|
| **Original** | Desliga o pipeline de melhoria e mostra os quadros direto da decodificação. | Comparação ou arquivos sem nenhum dano de compressão. |
| **Básica** | Liga escala linear na placa de vídeo e mapeamento HDR quando necessário. | Fontes limpas de alta taxa que precisam só de escala fiel. |
| **Sem faixas** | Adiciona remoção de faixas (`debanding`) em céus e fundos escuros. | Vídeos limpos que sofrem apenas com degradês marcados (`image-deband=yes`). |
| **Restaurada** | Liga toda a limpeza por shaders: remoção de faixas, blocos, halos de contorno, redutor leve de ruído, croma guiado por luminância e guarda de grão. | Episódios comprimidos quando você quer limpar defeitos sem rede neural. |
| **Redesenhada** | Mantém toda a restauração e liga a rede neural própria do `rpv` (limpeza `1x` ou redesenho `2x`). | Padrão recomendado para animes comprimidos ou abaixo da resolução da tela. |

## Seletor de rede (`Automática` · `Anime` · `Filme`)

Logo abaixo de **Redesenhada**, você escolhe o tipo de modelo:

- **Automática:** escolhe a rede de anime quando cabe e poupa vídeos sem dano de compressão detectado.
- **Anime:** usa os modelos próprios de anime (`rpv-restore1x-anime` em 1080p ou `rpv-restore2x-anime` ao ampliar resoluções menores como 720p).
- **Filme:** reservado para o modelo dedicado de filmes e live-action (`rpv-restore1x-film`). Enquanto esse modelo não entra no pacote, a seleção mantém a limpeza por shaders sem rede neural.

## Preservação de grão e ampliação de contorno

O foco do `rpv` é remover blocos, faixas e halos sem plastificar a textura original da obra (`image-grain-guard` e `image-grain` preservam o grão nativo).

- **Ampliação de contorno (`image-edge-upscale`):** aplica ampliação 2x orientada às bordas no canal de luminância.
- **Decodificar pela placa (`Automático` / `Nunca`):** em **Automático** (`hwdec=auto`), H.264, HEVC, AV1 e VP9 são decodificados via Vulkan Video na placa de vídeo, com queda automática para os decodificadores próprios em Rust quando necessário (como H.264 10 bits / Hi10). Em **Nunca** (`hwdec=no`), força decodificação no processador. Placas sem decodificação Vulkan Video também desligam o pipeline neural na GPU.
