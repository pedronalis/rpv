# Plano mestre — Otimização geral do RPV sem perda de qualidade

**Objetivo:** Reduzir o tempo de frame e o overhead de CPU/GPU em toda a cadeia do RPV (restauração de imagem, rede neural 1x/2x, interpolação RIFE `Completa`, síntese `Câmera`, seek e painel/OSD) sem perder qualidade visual, mantendo fallbacks universais em Vulkan e provando cada pacote antes de seguir para o próximo.

**Branch e worktree:** `feat/otimiza-geral` em `/home/pedro/dev/worktrees/rpv-otimiza` (base `4fedded`).

**Invariantes do plano:**
- Zero perda de qualidade de imagem (tolerâncias do oráculo FP64 e paridade intactas; comparação visual quando aplicável).
- Zero código, shader, peso ou dependência externa de restauração.
- Caminhos otimizados com hardware específico mantêm fallback universal em Vulkan.
- Pacotes seguem por entregas com revisão do planejador entre marcos; nada de push/PR sem Pedro pedir `"publica agora"`.

---

## Pacote 1 — Cadeia de imagem, síntese Câmera e painel/OSD

- [ ] **1.1 Croma guiado (`chroma_guided`) em memória compartilhada:** pré-carregar blocos de croma UV e luma-guia em workgroup shared memory (`tile_u`/`tile_v` no tamanho adequado) em vez de reler texturas 32× por pixel. Provar com testes unitários (`rpv-image-vk --lib`) e paridade GPU (`restore_gpu`).
- [ ] **1.2 Filtro separável no `restore_guard`:** substituir a convolução Gaussiana 7×7 bidimensional (49 leituras/pixel) por passa H+V separável em memória compartilhada + bloco 5×5 em cache local. Provar paridade matemática exata com `restore_gpu guard`.
- [ ] **1.3 Tiles em memória compartilhada e constantes no `edge_luma` e `restore_denoise`:** trocar o padrão 7×7 (49 leituras/pixel no `edge_luma`, 225 no `restore_denoise`) por tiles cooperativos em workgroup shared memory e pré-computar pesos constantes no `edge_bucket`. Provar com `restore_gpu`.
- [ ] **1.4 Laço apertado no `polar_rgb`, orientação sem trigonometria e `neural_post` em shared memory:** estreitar o laço horizontal de `polar_rgb`, remover `atan2/cos/sin` em `aperture_orientation` (fórmulas algébricas de ângulo duplo) e pré-carregar `source_code(0)` + `nn_pick(0)` em shared memory no `neural_post`. Provar com `restore_gpu`.
- [ ] **1.5 Síntese separável no modo Câmera (`synth_canvas`):** trocar Lanczos-4 2D (64 taps + 16× `sin()` por pixel 1440p em cada VRR) por passa H+V separável via shared memory e aproximação polinomial/tabulada exata do núcleo Lanczos, preservando caminho held-pixel. Adicionar teste de deslocamento fracionário no `motion_gpu` e provar.
- [ ] **1.6 `OsdGpu` persistent-mapped e atualização do painel `i` a 4 Hz:** mapear buffer de staging do OSD uma vez (`upload_osd` sem `map_memory`/`unmap_memory` por quadro) e limitar o recálculo de `media_facts` no painel `i` aberto para ~4 Hz quando métricas mudam. Provar com testes do `rpv`.
- [ ] **1.7 Verificação completa e benchmark isolado antes × depois:** rodar `rpv-image-vk`, `rpv-vkvideo`, `rpv` completos e benchmark intercalado em Hyprland isolado (`mushoku-pan.mkv` 1080p NN ligado/desligado, `bokurano-86.mkv` 720p 2x+Câmera, painel `i` aberto) + prova visual de paridade (<= 1 nível 8-bit).
- [ ] **1.8 Marco de instalação 1:** gravar rollback da cópia atual do player, instalar o novo binário atomicamente em `~/.local/bin/rpv`, aquecer cache de shaders e atualizar `handoff.md` antes da Revisão 1.

---

## Pacote 2 — RIFE `Completa` (skip de duplicatas/cortes, fim do NVOF, podas de 128 canais e shader tuning)

- [ ] **2.1 Reutilizar fluxo / pular síntese em quadros duplicados e queda limpa em cortes de cena** na fila de interpolação RIFE.
- [ ] **2.2 Remover dependência de NVOF no fluxo da RIFE** mantendo detecção e qualidade em compute shaders próprios.
- [ ] **2.3 Podar ativações/convoluções mortas da arquitetura 128-ch e otimizar passes de entrada/saída (`f16` / amostragem linear)**.
- [ ] **2.4 Verificação em Hyprland isolado** (tempo de quadro RIFE, fluidez em anime 24p/12p, 0 regressão visual) e atualização do marco.

---

## Pacote 3 — Decodificação Vulkan Video assíncrona e seek leve

- [ ] **3.1 Anel assíncrono no `rpv-vkvideo` (`hevc_decoder` / `video_session`)** removendo esperas síncronas quadro a quadro.
- [ ] **3.2 Pular quadros não-referenciados (B-frames descartáveis) durante seek** sem alterar a semântica de quadro exato ao parar.
- [ ] **3.3 Benchmark de decodificação + seek em Hyprland isolado.**

---

## Pacote 4 — Emissor SPIR-V INT8 Cooperative Matrix (`VK_KHR_cooperative_matrix`)

- [ ] **4.1 Detecção em runtime de suporte a `VK_KHR_cooperative_matrix` (INT8)** com fallback garantido para o shader universal de compute.
- [ ] **4.2 Gerador SPIR-V em `rpv-nn` para convoluções INT8 em Tensor Cores** respeitando restrições e layouts da GPU, validado com `spirv-val` e paridade numérica FP32/INT8.
- [ ] **4.3 Prova em GPU offline e Hyprland isolado** comparando tempo da rede 1x/2x e fidelidade visual contra o caminho atual.

---

## Pacote 5 — Pós-escala `rgba16f`, fusão 2x, enxugamento do binário/SPIR-V, VRAM real e sincronização do 1º slice

- [ ] **5.1 Conversão para `rgba16f` / fusão de passes de saída 2x** eliminando leituras/gravações intermediárias desnecessárias.
- [ ] **5.2 Redução de tamanho do binário (`rpv`) e dos SPIR-Vs embutidos** sem perder dados de diagnóstico úteis em falhas.
- [ ] **5.3 Verificação de VRAM real disponível** nas decisões de plano neural e sincronização leve da 1ª fatia para reduzir latência inicial.
- [ ] **5.4 Benchmark integrado em Hyprland isolado e Marco de instalação.**

---

## Pacote 6 — Escalonador unificado Restore + RIFE (e votação cega se houver alteração em 720p)

- [ ] **6.1 Escalonador unificado** coordenando carga de GPU entre restauração neural e interpolação RIFE sob orçamento de frame VRR.
- [ ] **6.2 Se qualquer ajuste afetar a saída de rede em 720p/480p, rodar votação cega em 2 portões** (recortes 3x + quadro inteiro 1440p) com `revisor-visual` / entrega ao Pedro.
- [ ] **6.3 Verificação final completa, instalação atômica em `~/.local/bin/rpv` e encerramento no `handoff.md`.**
