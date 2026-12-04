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

- [x] **1.1 Croma guiado (`chroma_guided`) em memória compartilhada:** `tile_u` (`16×16` UV) e `tile_v` (`16×16` `chroma_guide_at`) pré-carregados em `guided_preload_uv`. Provado em GPU (`restore_gpu guided_chroma`: 2/2 ok, erro máximo RGBA = 0).
- [x] **1.2 Filtro separável no `restore_guard`:** passa H+V separável em `denoise_tile`/`guard_diff`/`guard_h` (`22×14` e `16×14`) + variância 5×5 em cache compartilhado. Provado em GPU (`restore_gpu guard`: 2/2 ok, pior caso `0,0234` códigos 10-bit).
- [x] **1.3 Tiles em memória compartilhada e constantes no `edge_luma` e `restore_denoise`:** `denoise_tile` (`22×14`), `edge_tile`/`edge_t`/`edge_th` (`14×14` → `12×12` → `8×12`) com pesos 1D constantes sem `exp()`. Provado em GPU (`denoise` 2/2 ok, `edge` 7/7 ok com 0 pixels > 0,02 códigos).
- [x] **1.4 Laço apertado no `polar_rgb`/`polar_uv`, orientação sem trigonometria e `neural_post` em shared memory:** fórmulas algébricas de ângulo duplo em `aperture_orientation`, limites horizontais exatos em `polar_rgb`/`polar_uv` e `neural_src` (`20×12`) + `neural_nn` (`18×10`) em `neural_post`. Provado em GPU (`restore_gpu` 32/32 + 3/3 `anime_1x` ok com `rpv-restore1x-anime-v1.rpvnn`).
- [x] **1.5 Síntese separável no modo Câmera (`synth_canvas`):** Lanczos-4 H+V separável em `sc_tile` (`15×15`) + `sc_horiz` (`8×15`) com fast path para `is_snap` e `held_pair`/`local=0`, mantendo fallback `local=1`. Provado em `motion_gpu` (`synth_canvas_camera_matches_direct_lanczos_and_letterbox`: diff max `4.23e-6`, snap/letterbox `0.0`; `synth_on_its_own_pictures_is_unchanged` `53ad994527180a8b`).
- [x] **1.6 `OsdGpu` persistent-mapped e atualização do painel `i` a 4 Hz:** mapeamento persistente preguiçoso em `OsdGpu` (`gpu_osd.rs`) e cache a `250 ms` no `Panel::Info` com invalidação imediata em seek/troca/pausa/faixas (`main.rs`). Aprovado em `cargo test --release -p rpv`.
- [x] **1.7 Verificação completa e benchmark isolado antes × depois:** CPU `rpv-image-vk` + `rpv-vkvideo` + `rpv` 100% ok. Em Hyprland isolado 2560×1440@165 Hz (`mushoku-pan.mkv` e `bokurano-86.mkv`):
  - `synth_canvas` Câmera (pan ativo med): **`1.807 → 0.799 ms`** (1080p, `-55.8%`), **`2.045 → 0.790 ms`** (720p 2x, `-61.4%`), **`1.975 → 0.798 ms`** (1080p anime, `-59.6%`).
  - Cadeia de imagem `yuv_ns` (1080p NN 1x): **`6.775 → 4.109 ms`** (`-39.4%`); 1080p NN off: `19.538 → 18.726 ms` (fallback anime `19.497 → 17.917 ms`); 720p fallback: **`9.637 → 7.388 ms`** (`-23.3%`).
  - Painel `i` (8 s): `overlay packs` **`427 → 56`** (`-86.9%`), `osd uploads` **`133 → 47`** (`-64.7%`), 0 drops (`pace_late=0`).
  - Paridade `--dump-frame`: **`max_diff = 0`** (`0.0%` diferença em 14.745.600 bytes com NN off e NN anime).
- [x] **1.8 Marco de instalação 1:** rollback salvo em `target/installed-before-otimiza-p1/rpv`, instalado atomicamente em `~/.local/bin/rpv`, cache de shaders aquecido via `scripts/warm-shader-cache.sh` e `handoff.md` atualizado antes da Revisão 1.

---

## Pacote 2 — RIFE `Completa` (skip de duplicatas/cortes, fim do NVOF, podas de 128 canais e shader tuning)

- [x] **2.1 Reutilizar fluxo / pular síntese em quadros duplicados e queda limpa em cortes de cena** na fila de interpolação RIFE (`4b60421`; cel-holds 12fps pulam síntese redundante sem corte falso, `pace_late=0`).
- [x] **2.2 Remover dependência de NVOF no fluxo da RIFE** mantendo detecção e qualidade em compute shaders próprios (`2eb6b20`: `pair_diff` GPU OK em 3.07s).
- [x] **2.3 Podar ativações/convoluções mortas da arquitetura 128-ch e otimizar passes de entrada/saída (`f16` / amostragem linear)** (`8ffa391`: cache `wt` em shared memory + `wgsl_px` residual + tile `diff_tile` e leitura direta bloco 4 no `final_wgsl`).
- [x] **2.4 Verificação em Hyprland isolado** (RIFE 1280×720 em `Bokurano 18`, 160 passos, `cached=false`: `5.11–5.15 ms -> 3.22–3.23 ms`, `-37%`, `pace_late=0`; 10/10 pares `.yuv` não precedidos de duplicata idênticos bit a bit, `0/1023`, `PSNR=inf`) e atualização do marco.

---

## Pacote 3 — Decodificação Vulkan Video assíncrona e seek leve

- [x] **3.1 Anel assíncrono no `rpv-vkvideo` (`hevc_decoder` / `video_session`)** removendo esperas síncronas quadro a quadro (anel de 4 slots; `recovery_policy_tests` 8/8 GPU OK em 2.82s).
- [x] **3.2 Pular quadros não-referenciados (B-frames descartáveis) durante seek** sem alterar a semântica de quadro exato ao parar (`seek_skip_tests` + `seek_parity_tests` OK; 0/255 diff em `hwdec=no` e `hwdec=auto`).
- [x] **3.3 Benchmark de decodificação + seek em Hyprland isolado** (`Mushoku Tensei E02` GOP longo `10.218 s` @ `225.325s`: `0.599 s -> 0.483 s`, `-19.4%`, `max_diff=0/255` e `changed=0` nas 3 iterações).

---

## Pacote 4 — Emissor SPIR-V INT8 Cooperative Matrix (`VK_KHR_cooperative_matrix`)

- [x] **4.1 Detecção em runtime de suporte a `VK_KHR_cooperative_matrix` (INT8)** com fallback garantido para o shader universal de compute (`probe_coop_matrix_int8` + `DeviceOwner` + `RPV_NN_NO_COOP=1` + `shaders_digest`).
- [x] **4.2 Gerador SPIR-V em `rpv-nn` para convoluções INT8 em Tensor Cores** respeitando restrições e layouts da GPU, validado com `spirv-val` (75/75 variantes em `coop_spv::tests`, `pack_int8_conv_coop`, `RPV_NN_VALIDATE=1` 0 achados) e paridade bit a bit (`max_diff=0`, `changed=0`, `PSNR=inf` contra `RPV_NN_NO_COOP=1` em `restore1x`, `restore2x` e `rife426`).
- [x] **4.3 Prova em GPU offline e Hyprland isolado** (`rpv-nn-check`: `restore1x_1080p` `3.858 -> 3.196 ms`, `restore2x_720p` `4.653 -> 1.995 ms` `-57.1%`, `rife426_720p` `3.303 -> 2.373 ms` `-28.1%`, `rife426_1080p` `6.538 -> 3.858 ms` `-41.0%`; `rpv` isolado 2560×1440: `Restore1xAnime` `3.46 -> 2.79 ms` `-19.4%`, `Restore2xAnime` `3.99 -> 1.98 ms` `-50.4%`, `rife2x` `3.22 -> 2.32 ms` `-28.0%`, `pace_late=0`, `--dump-frame` `0/255`).

---

## Pacote 5 — Pós-escala `rgba16f`, fusão 2x, enxugamento do binário/SPIR-V, VRAM real e sincronização do 1º slice

- [x] **5.1 Conversão para `rgba16f` / fusão de passes de saída 2x** eliminando leituras/gravações intermediárias desnecessárias (`R16G16B16A16_SFLOAT` linear SDR com fallback `RPV_LINEAR_FP32=1`, `synth_canvas_fp16`, skip de `clear_canvas` sem margens / estágio 3 `tone_is_clamp`, e fusão `DIRECT_ENCODE_2X` modo 19 com `direct_2x_eligible` em `--interp off`; `1080p Restore1xAnime` `Mushoku E02` `3.942 -> 3.608 ms` `-8.5%`, `max_diff=1/255`, `PSNR=66.09 dB`; `720p Restore2xAnime` `Bokurano 18` com legenda `1.542 -> 1.451 ms` `-5.9%`, `PSNR=70.36 dB`; `720p` sem legenda direto `1.752 -> 0.577 ms` `-67.1%`, `yuv 1.537 -> 0.547 ms`, `ovl 0.095 -> 0.000 ms`; GPU `direct_2x_encode_matches_unfused_stage_14_and_encode_bit_for_bit` `0/255` em 8/10-bit e dither off/on).
- [x] **5.2 Redução de tamanho do binário (`rpv`) e dos SPIR-Vs embutidos** sem perder dados de diagnóstico úteis em falhas (`rpv` release `154 MB -> 71 MiB` / `74,071,264 B` `-53.9%`; `.spv.z` deflate + remoção de debug SPIR-V + 9 passes `-fma` idênticos podados: `rpv-image-vk` `11.20 -> 3.84 MiB`, `rpv-nn` `7.54 -> 2.00 MiB`; `debug = "line-tables-only"` no workspace e `package."*".debug = 0`, preservando `decodedline` do workspace).
- [x] **5.3 Verificação de VRAM real disponível** nas decisões de plano neural e sincronização leve da 1ª fatia (`VK_EXT_memory_budget` em `vram_budget_ext=1`, `VRAM_HEADROOM` / `Rife::new_with_budget`, buffer `Sliced.params` de 128 B + `slice_complete()` não-bloqueante; `sliced_first_step_is_isolated_from_subsequent_prepare_frame` OK, `6/6` `restore_gpu` com modelos reais + `RPV_NN_VALIDATE=1` + validação do player completo/direto com `0` achados).
- [x] **5.4 Benchmark integrado em Hyprland isolado e Marco de instalação** (`Bokurano 18` @ 166 Hz `rife2x Completa` sem recusa, `total=1.883 ms`, `pace_late=0`; `Câmera` `2.158 ms`, `pace_late=0`; Marco 3 instalado atomicamente em `~/.local/bin/rpv`).

---

## Pacote 6 — Escalonador unificado Restore + RIFE (e votação cega se houver alteração em 720p)

- [x] **6.1 Escalonador unificado** coordenando carga de GPU entre restauração neural e interpolação RIFE sob orçamento de frame VRR (prioridade 1 restauração / prioridade 2 RIFE sem sobrepor fences, corte de co-operação 50% até 3.5 ms em `neural_slices.rs`, não-inanição em legendas ASS animadas no mesmo quadro, recuo em 3 degraus `Completa -> Câmera -> Off`, correção de `vulkan_memory_model_device_scope` em `rpv-nn`):
  - Validação Vulkan @ 165 Hz (`Bokurano 18`, 4 s): `VAL_ERRORS=0`.
  - `720p @ 165 Hz` (`Bokurano 18`, 12 s): `Restore2xAnime + rife2x` unificado (`1.98 + 2.48 ms`, `1 + 2` fatias), `0` recusas, `pace_late=0`, `pace_reanchors=0`, `selection_reanchors=0`, `frames_done=547`, `nn_late=10` (`1.83%`), `new1` med `1.324 ms` (p95 `1.620 ms`), `new0` `0.054 ms`.
  - `1080p @ 165 Hz` (`Mushoku E02`, 12 s): `Restore1xAnime + rife2x` unificado (`2.79 + 3.78 ms`, `1 + 2` fatias), `0` recusas, `pace_late=0`, `pace_reanchors=0`, `selection_reanchors=0`, `frames_done=414`, `nn_late=5` (`1.21%`), `new1` med `2.782 ms` (p95 `4.754 ms`), `new0` `0.033 ms`.
  - `60 Hz` fallback (`Bokurano 18`, 8 s): `Restore2xAnime` ligado (`off=None`), `all->camera` (`Full(Restoration)`), `pace_late=0`, `nn_late=0`, `selection_reanchors=0`.
  - Paridade `RPV_PROOF_DUMP` em `F_k` (`pts_us=5005000`, `11.059.200` canais RGB): `|diff|>=2 = 0`, `alpha_diff=0`, `+1=16.65% / -1=16.61%` (assinatura exata `1/6` de dither ±0.5 LSB entre `picture=215` e `118`, linear idêntico).
  - Preview visual capturado no `hypr-isolado`, conferido e aberto no Ostler Visor (`.preview/pacote6-unified/index.html`).
- [x] **6.2 Se qualquer ajuste afetar a saída de rede em 720p/480p, rodar votação cega em 2 portões** — não aplicável (nenhuma matemática ou saída de rede foi alterada; paridade linear de `F_k` confirmada com `|diff|>=2 = 0`).
- [x] **6.3 Verificação final completa, instalação atômica em `~/.local/bin/rpv` e encerramento no `handoff.md`** (commit explícito na `feat/otimiza-geral`, rebase sobre `e4c0530`, testes + smoke 165 Hz pós-rebase, instalação atômica, aquecimento de shaders e registro no `handoff.md`).
