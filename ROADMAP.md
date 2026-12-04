# rpv Roadmap

[English](#english) · [Português](#português)

<a id="english"></a>

This roadmap lists the next improvements planned after `v2026.12.3`. Priorities follow real playback issues seen on anime, movies, and varied hardware, rather than fixed calendar dates.

## 1. Camera motion mode (`Câmera`)

- Improve camera motion tracking and occlusion handling during fast pans, zooms, and mixed scenes where both camera and characters move at once.
- Reduce micro-stutters on held or ambiguous frame pairs so motion transitions feel even across 120-165 Hz displays.
- Eliminate the brief original frames still shown immediately after opening a file or seeking when 1x restoration and Camera mode run together.

## 2. Anime redraw (`Redesenho` / 1x and 2x restoration)

- Train and tune in-house restoration weights for sharper contour reconstruction on heavily compressed 480p/576p DVDs and 720p web encodes.
- Keep natural animation grain intact and prevent over-smoothing ("oil painting" look on flat regions and distant backgrounds).
- Reduce GPU execution cost so 2x redraw and motion fit together comfortably on mid-range GPUs too.

## 3. Film and live-action compression cleanup

- Build and validate a dedicated in-house restoration network (`rpv-restore1x-film`) tuned for live-action movies and TV series.
- Remove macroblocking, gradient banding, and mosquito/ringing artifacts from dark and compressed scenes without washing out natural film grain, skin texture, or fabric detail.

## 4. Instant seeking without freezing

- Show the nearest keyframe right away while decoding forward to the exact target timestamp on long-GOP HEVC and 10-bit H.264 (Hi10) files, instead of freezing the last picture during a long seek.
- Silence stale audio packets during seeks and track changes so repeated audio snippets never play over transitions.

## 5. DVD, 4K HDR, and tight-VRAM safety

- Measure and tune GPU frame budgets specifically for 480p/540p/576p (DVD) and 4K HDR playback on high-refresh monitors.
- Step down gracefully under tight GPU memory rather than hitting `ERROR_OUT_OF_DEVICE_MEMORY` when another application shares VRAM.

## 6. Windows and Linux platform polish

- Real-hardware Windows verification of audio timing (WASAPI), HDR output, fractional scaling, and default player registration.
- Code signing for Windows (`rpv-setup.exe` / `rpv.exe`) to remove SmartScreen warnings.
- Automatic GPU shader cache warm-up after updates and broader Linux AppImage testing beyond Fedora and Ubuntu 22.04.
- Ensure restoration and motion modes remain usable on GPUs without Vulkan Video hardware decoding.

---

<a id="português"></a>

Este roadmap reúne os próximos passos planejados depois da `v2026.12.3`. A ordem segue os problemas reais encontrados em animes, filmes e placas diferentes, sem datas fixas.

## 1. Melhorias no modo Câmera

- Melhorar o rastreamento de câmera e o tratamento de oclusão em panorâmicas rápidas, zooms e cenas onde câmera e personagem se mexem ao mesmo tempo.
- Reduzir engasgos em pares de quadros segurados ou ambíguos para manter a movimentação uniforme em monitores de 120 a 165 Hz.
- Eliminar os 1 a 3 quadros originais que ainda aparecem logo ao abrir um vídeo ou após uma busca quando a restauração 1x e o modo Câmera rodam juntos.

## 2. Redesenho em animes (1x e 2x)

- Treinar e ajustar novas versões das redes próprias de restauração para reconstruir contornos com mais fidelidade em DVDs 480p/576p e rips 720p muito comprimidos.
- Preservar o grão original da animação sem alisar texturas à distância (evitando aspecto de pintura a óleo).
- Reduzir ainda mais o custo na placa de vídeo para que redesenho 2x e interpolação rodem juntos com folga em placas intermediárias.

## 3. Limpeza de compressão em filmes e séries live-action

- Concluir e validar uma rede própria dedicada para filmes e séries (`rpv-restore1x-film`).
- Tirar blocos de compressão, faixas em degradês escuros e halos ao redor de bordas sem apagar grão natural, textura de pele ou detalhes de tecido.

## 4. Busca instantânea sem travar a imagem

- Exibir o quadro-chave mais próximo imediatamente enquanto decodifica até o ponto exato em HEVC de GOP longo e H.264 10-bit (Hi10), sem congelar a imagem durante buscas demoradas.
- Cortar sobras de áudio antigo durante buscas e trocas de faixa para não repetir trechos curtos de som.

## 5. DVD, 4K HDR e uso seguro em VRAM justa

- Medir e ajustar os orçamentos de quadro para 480p/540p/576p (DVD) e 4K HDR em taxas de atualização altas.
- Recuar modos pesados automaticamente quando a memória livre da placa estiver perto do limite, evitando falhas de alocação (`ERROR_OUT_OF_DEVICE_MEMORY`) com outros programas abertos.

## 6. Acabamento no Windows e Linux

- Validar em máquinas Windows reais o sincronismo de áudio (WASAPI), saída HDR, escala fracionária e associação como player padrão.
- Assinatura digital dos executáveis no Windows (`rpv-setup.exe` / `rpv.exe`) para eliminar o aviso do SmartScreen.
- Aquecimento automático do cache de shaders após atualizações e testes em mais distribuições Linux além de Fedora e Ubuntu 22.04.
- Manter restauração e interpolação funcionais mesmo em placas sem suporte a decodificação via Vulkan Video.
