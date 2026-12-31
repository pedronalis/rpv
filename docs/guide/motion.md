# Motion and interpolation

[English](#english) · [Português](#português)

<a id="english"></a>

Open Settings from the gear icon and check the center **Motion** column (shown in [Picture and restoration](image.md)). The `u` key cycles through the same four modes.

## The four Motion modes

| Mode | `rpv.conf` key | How it works |
|---|---|---|
| **Off** | `interp=off` | Presents decoded source frames at their original cadence, aligned cleanly to the monitor refresh rate. |
| **Light** | `interp=steady` | Equalizes camera pans directly in the single scaler, locks playback onto fixed-rate monitors via `DisplaySync` (`Snap` within ±0.15%, or `Fractional 1.000×` VBlank PLL anywhere else), and applies linear-light temporal oversample at non-integer refresh ratios (`steady-oversample=auto`, pan-aligned with stationary-credit and occlusion guards). |
| **Camera** | `interp=camera` | Tracks global camera pans and moves only what follows the camera across intermediate frames, while drawings keep their own timing. |
| **Full** | `interp=all` | Runs neural optical-flow interpolation using RIFE 4.26 weights on `rpv`'s own Vulkan compute engine (`rife2x`). |

## Quality comes first

When GPU time or display refresh rate cannot fit both neural restoration and **Full** interpolation together, `rpv` always keeps restoration active and automatically steps motion down (`Full -> Camera -> Off`).

That is why `Full` appears crossed out in [the Settings screenshot](img/settings-en.png): you can still select `Full`, and if a clip or 60 Hz display leaves too little frame budget, `rpv` runs `Camera` instead and explains why inside the [Info overlay](troubleshooting.md). On high-refresh displays (such as 144 Hz or 165 Hz), the unified GPU scheduler coordinates both restoration and `Full` under a single frame budget.

## Pacing, cadence, and still-camera options

Windows and Linux packages start with **Camera**, **Frame pacing** and **Drop repeated frames** both set to **Auto**. Switching motion modes keeps your pacing and repeated-frame settings.

- **Frame pacing (`Auto` / `Nearest`):** `Auto` picks the smoothest cadence alignment (using VRR presentation timing when available). `Nearest` picks the closest refresh slot directly.
- **Drop repeated frames (`cadence-dedup`):** when set to `Auto`, `rpv` detects 24 fps anime stored inside ~29.97 fps containers, drops the duplicated frame, and re-times the stream cleanly.
- **Light oversample (`steady-oversample`):** `Auto` by default (`auto|off`). In **Light** mode on non-integer refresh ratios (for example 24 fps on 60 Hz or 165 Hz), blends boundary VBlanks in linear light with pan alignment while keeping stationary credits and occlusions sharp.
- **Steady still camera (`still-lock`):** off by default (`Off`). Turn `On` when watching titles where an otherwise locked shot jitters by a few pixels.

---

<a id="português"></a>

Abra as Configurações pelo ícone de engrenagem para ajustar a coluna central **Movimento** (ilustrada em [Imagem e restauração](image.md#português)). A tecla `u` percorre os mesmos quatro modos.

## Os quatro modos de Movimento

| Modo | Chave no `rpv.conf` | Como funciona |
|---|---|---|
| **Desligada** | `interp=off` | Exibe apenas os quadros originais do vídeo, alinhados à taxa do monitor. |
| **Leve** | `interp=steady` | Iguala panorâmicas de câmera direto no escalador único, trava o relógio em monitores de taxa fixa via `DisplaySync` (`Snap` em ±0,15%, ou `Fractional 1.000×` no PLL de VBlank nos demais casos) e aplica oversample temporal em luz linear nas razões não inteiras (`steady-oversample=auto`, alinhado ao pan com proteção para créditos parados e oclusões). |
| **Câmera** | `interp=camera` | Mede o deslocamento global de câmera e move nos quadros intermediários apenas o que acompanha a câmera, deixando o desenho trocar no tempo original. |
| **Completa** | `interp=all` | Roda interpolação neural usando os pesos do RIFE 4.26 no motor Vulkan próprio do `rpv` (`rife2x`). |

## Qualidade sempre tem prioridade

Quando a placa de vídeo ou a taxa de atualização da tela não comportam restauração neural e **Completa** ao mesmo tempo, o `rpv` preserva a restauração ligada e recua apenas o movimento (`Completa -> Câmera -> Desligada`).

É isso que aparece riscado na [captura de Configurações](img/settings-en.png): você ainda pode deixar `Completa` selecionada, e se o vídeo ou monitor de 60 Hz não der margem, o player executa `Câmera` e avisa o motivo no [painel de informações](troubleshooting.md#português). Em monitores de alta frequência (como 144 Hz ou 165 Hz), o escalonador unificado executa restauração e `Completa` juntos dentro do mesmo orçamento de quadro.

## Opções de ritmo e cadência

No Windows e no Linux, o rpv vem com **Câmera**, ritmo e remoção de quadros repetidos em **Automático**. Trocar o modo de movimento mantém essas duas escolhas.

- **Ritmo (`Automático` / `Mais próximo`):** `Automático` escolhe o melhor alinhamento temporal (usando VRR quando disponível). `Mais próximo` escolhe direto o instante de atualização mais perto.
- **Remover quadros repetidos (`cadence-dedup`):** em `Automático`, remove o quadro duplicado típico de animes em 24 fps gravados em ~29,97 fps e corrige o tempo da faixa.
- **Oversample do modo Leve (`steady-oversample`):** ligado por padrão (`auto|off`). No modo **Leve** em taxas não inteiras (como 24 fps em 60 Hz ou 165 Hz), mistura apenas o VBlank de transição em luz linear com alinhamento de pan, mantendo créditos parados e oclusões nítidos.
- **Estabilizar câmera parada (`still-lock`):** desligada por padrão. Ligue apenas em séries onde cenas totalmente estáticas tremem alguns pixels.
