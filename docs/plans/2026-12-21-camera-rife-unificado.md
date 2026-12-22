# Plano: Modo Câmera Unificado sobre RIFE 4.26 (`RIFE-Canvas` + Detector Afim 6-DOF + Escada 165 Hz)

**Objetivo:** Aposentar integralmente o `CamFlow v1` e seus 20 remendos heurísticos, fazendo o modo `Câmera` rodar o próprio motor RIFE 4.26 em Rust + Vulkan sintetizando pós-restauração no `SavedCanvas` (`RIFE-Canvas`), acionado por um detector de panorâmica afim 6-DOF no espaço de fluxo neural e regulado por uma escada adaptativa de passo inteiro a 165 Hz.
**Base instalada:** `28f67433f5381625c03ad4dea9ed9355c9620442` (`feat/proximos-1912`), worktree `/home/pedro/dev/worktrees/rpv-camera-rife`, branch `feat/camera-rife-unificado`.

## Contratos invioláveis

- **Pesos aprovados:** reutilizar os pesos MIT do RIFE 4.26 já embarcados em `packaging/models/rife426.json` + `head`/`block0..4.rpvnn` sobre nosso motor 100% Rust + Vulkan + WGSL/SPIR-V (zero dependência ou modelo novo no pacote; `-3,3 MiB` e `-98 MiB` de VRAM ao remover `CamFlow v1`).
- **Qualidade vence interpolação:** `Redesenhada 2x` / `Restaurada` reserva GPU primeiro e roda **1× por quadro real (24×/s)**, nunca 2× nem 7×; sob pressão de GPU, cai apenas o degrau de interpolação (`Stride-1 → Stride-2 → Stride-3 → Steady → Off`).
- **Mesmo comportamento do RIFE em panorâmicas:** pirâmide completa `s = 16, 8, 4, 2, 1`, `t` contínuo nativo em cada instante (`1..=127/128`), zero inversão de Lagrange, zero chaveamento winner-take-all, zero `CAMERA_HOLD = 1,8` e zero `HOLD_CARRY`.
- **Guardiões RPV:** CPU pesado via `python3 scripts/cpu-proof-guard.py --heavy -- <cmd>`; GPU offscreen via `/home/pedro/dev/active/rpv/scripts/phase7-offscreen-guard.py` (sem aninhar); tela/timing no `hypr-isolado` com `/home/pedro/dev/active/rpv/scripts/phase3-screen-guard.py` (sem `--`); nunca testar sobre `~/.local/bin/rpv`; nunca `gamescope`; parar imediatamente em qualquer `Xid`.
- **Git e publicação:** nenhum push ou PR sem Pedro dizer `"publica agora"`.

## Ondas de execução

- [x] **0. Fundação de evidência: 4 provas de falseamento e suíte imparcial (~1 sessão; ~45 min de máquina)**
  - Provas A (INT8 `block0` é a causa da queda em `t ≠ 0,5`; `block0` FP32 = 17,507 ms vs INT8 coop 0,112 ms — manter `block0` INT8), B (`H_cam` + `σ_bg` derrubou `hold` de 31,64%→0,13% em `witchbeast_fire_pan` e 54,33%→0,00% em `film_grain_1994`; Voto Cego 0 com `Gemini Carbon (High)` 11/11 a favor de `var_b` = Catmull-Rom 5-tap + residual de grão C1, `p = 0,00049`), C (`b1_sim4` atingiu calib 10/12, blind 30/37, **0/12 FP**), D (RTX 3080 Ti: `rife-pair --fused` 1080p 3,072 ms coop / 4,478 ms no-coop; TMU economiza +0,188 ms/par; `cr5` +0,0057 ms em 1440p e +0,0206 ms em 4K; `NO_XID`).
  - Construído `scripts/camera-rife-eval.py`, `scripts/test_camera_rife_eval.py` (7/7 OK) e `scripts/camera-rife-scenes-extra.toml` (commit `f3529111`).
  - **Portão:** fechado e devolvido ao planner; Wave 1 autorizada com `block0` INT8, `var_b` (com flag `var_a`), TMU `RGBA16F` e detector `b1_sim4`.

- [x] **1. Motor `rpv-nn` unificado: `t` contínuo, TMU, 4K/HDR e `RIFE-Canvas` (~1–2 sessões; ~40 min de máquina)**
  - Liberado `set_timestep_f32(f32)` (`1..=127/128`), fases reaproveitáveis (`record_detect`, `record_finish_anchor`, `record_instant(t)`), texturas TMU (`pic_imgs` em `rgba8unorm` 4 B/px e `feat_imgs` em `rgba16float`, `FEAT[1]` compartilhado), escala interna `/2` acima de 1080p, entrada generalizada para 4:2:2/4:4:4/12-bit/GBR/HDR (PQ/HLG), `σ_bg` e warp por `H_cam` no `bad_fit`, `final_canvas_fp16/fp32` (Catmull-Rom 5-tap com anti-ringing `[lo5, hi5]` + `var_b` binomial com porta de borda perceptual `sqrt` e invariância de escala `peak_nits`) e `final_yuv` (`Original`).
  - **Prova (`v6`, 0 avisos, `NO_XID`):** `cargo test -p rpv-nn` **62/62**; `RPV_NN_VALIDATE=1 --quick` **0 avisos Vulkan**; `record_instant` 1080p quente = **1,629 ms** (meta `≤ 1,70 ms`), `final_canvas` 1440p `fp16 = 0,665 ms / fp32 = 0,782 ms`, 4K `fp16 = 1,487 ms / fp32 = 1,608 ms`; VRAM 4K `scale=2` = **301,6 MiB** (meta `≤ 350 MiB`); paridade TMU vs SSBO `854×480 = 0,0949/255`, `1280×720 = 0,0946/255`, `1920×1080 = 0,0988/255` (`hold = 0,00%`); `12/12` formatos, `3/3` `final_yuv`, `bad_fit` (`legacy = 100%`, `explicit = 0%`, `auto = 0%`, `cut_auto = 100%`), `phases+letterbox` (`lb_err = 0,000001`, `scale203_err = 0,000729`, `pairs = 1`).
  - **Cenas reais e voto cego v2 (`Gemini Carbon (High)`):** `hold_pct` caiu em `film_grain_1994` (`stock 45,32% → 0,00%`, `auto 0,00%`) e `witchbeast_fire_pan` (`stock 32,79% → 0,00%`, `auto 4,26%`); `max|var_b − var_a|` caiu de `81/255` → `1–4/255` (`0` halos pretos `var_b==0/var_a>20` em todas as 5 cenas) e grão plano `var_b` preservado acima de `stock` e `var_a` (`film_grain_1994`: `1,065` vs `0,883`/`0,969`; `hack_dunes`: `0,935` vs `0,814`/`0,868`). No voto cego (11 pares, Gate 1 3× + Gate 2 1440p): **0 defeitos críticos / 0 halos / 0 ringing**, `9/11 TIE` (incluindo `2/2` em `witchbeast_fire_pan`), `1` vitória `var_b` (`film_grain_1994` Gate 1 vs `var_a`) e `1` vitória `stock` apenas em `film_grain_1994` Gate 2 (onde `stock` congelou 45% no quadro A; avaliação estática de 1 quadro).
  - **Portão:** fechado e devolvido ao planner para iniciar a Onda 2.

- [ ] **2. Detector de panorâmica afim 6-DOF em espaço de fluxo e cadência limpa (~1 sessão; ~25 min de máquina)**
  - Implementar `crates/rpv-vkvideo/src/pan_detect.rs` (RANSAC determinístico + 3 passos IRLS, `< 30 µs`), 4 invariantes físicos (`Cut`, `M_cam`, `inlier_frac_textured` + veto `A_still_bg` + quadrantes, histerese sem `HOLD_CARRY`), cadência MKV limpa (incl. 3s `125/126 ms`) e remover subtração da parábola `shift` em `Mode::Camera`.
  - **Prova:** testes unitários em `pan_detect.rs` + matriz de confusão via `scripts/camera-rife-eval.py`.
  - **Portão:** `≥ 90%` recall em pans difíceis (`hack_dunes`, `lazarus_fence_parallax`, `taktop_ink_tilt`, `bokurano`, zooms/rotações) e `≤ 1%` FP (`orb_wall_hand`, `claymore_roll_still`, `orb_end_credits_card`, close-ups e diálogos parados).
  - **Replanejar se:** alguma classe real violar recall e FP simultaneamente sem usar consistência forward-backward em `block0..1`.

- [ ] **3. Integração no player (`SavedCanvas` + `Original`) e escada adaptativa 165 Hz (~1–2 sessões; ~60 min de máquina)**
  - Ligar `Mode::Camera` ao `RIFE-Canvas` pós-restauração (`Restore2xAnime` 1×/par em `SavedCanvas`) e `Original`/vídeo rotacionado ao `rife_final_yuv`; liberar 4:2:2/4:4:4/12-bit/ProRes; compartilhar uma única instância de `Rife` entre `Câmera` e `Completa`.
  - Evoluir `Stride` para escada de passo inteiro (`Stride-1`, `Stride-2` com fatiamento de blocos em 2 refreshes, `Stride-3/2×`) com proteção de GPU fria pós-pausa (`> 1,0 s`) e fallback afim 6-DOF sem `shaderInt8`.
  - Atualizar painel `I` (todos os idiomas) e telemetria `pairs.csv`/`dumps.csv`.
  - **Prova:** matriz funcional de modos/formatos + `hypr-isolado` 2560×1440@165 Hz via `/home/pedro/dev/active/rpv/scripts/phase3-screen-guard.py` (quente, fria pós-2 s e `RPV_NN_NO_COOP=1`).
  - **Portão:** `0` intervalos `> 9 ms`, `p99 ≤ 6,2 ms`, `0` `late_pair` após 0,5 s; queda limpa para `Stride-2` em `NO_COOP` mantendo `Redesenhada 2x`.
  - **Replanejar se:** disputa entre fila de restauração e síntese gerar picos `> 9 ms` em `Stride-1` 1080p→1440p@165 Hz.

- [ ] **4. Remoção total do `CamFlow v1`, 20 remendos e empacotamento (~1 sessão; ~35 min de máquina)**
  - Remover `camflow.rs`, `camflow_wgsl.rs`, `camflow-v1.json`, `cam_*.rpvnn`, `camflow_zone`, `fixed_stroke`, `stationary_ridge`, `new_stroke`, `redraw_on_pan`, `front_of`, `behind_stroke`, `stroke_halo`, `rigid_frame`, `CAMERA_HOLD = 1,8`, `HOLD_CARRY`, `dim_still`, `no_overlap_detail`, `RPV_CAMFLOW`.
  - Atualizar `models.sha256`, `install.sh`, `build-appimage.sh`, `build-windows-zip.sh`, `smoke-appimage.py`, compatibilidade do auto-updater, `rpv-motion-bench` (165 Hz), `motion_gpu.rs` e `docs/codemap.md`.
  - **Prova:** `cpu-proof-guard.py --heavy -- cargo test --workspace`, `cargo clippy --workspace --all-targets`, `smoke-appimage`.
  - **Portão:** zero referências residuais a `camflow` no código de produção, `-3,3 MiB` no pacote, testes e lint limpos.

- [ ] **5. Suíte completa, voto cego em 2 portões e instalação local (~1 sessão; ~60 min de máquina)**
  - Rodar `scripts/camera-rife-eval.py` em todas as 63 cenas + cenas novas sobre cópia isolada do binário no `hypr-isolado`; provar não-regressão do `Completa` (`rife-equal`, `rife-pair`, `RPV_NN_VALIDATE=1`, `pace_late = 0`).
  - Publicar voto cego em 2 portões (3× recortes pixel-exatos + 1440p quadro inteiro) comparando motor novo, build instalada `28f67433` e RIFE `Completa`.
  - Após aprovação visual: verificar ancestralidade, salvar rollback em `target/installed-before-camera-rife/`, instalar atomicamente em `~/.local/bin/rpv`, atualizar `~/.local/share/rpv/build-info.txt`, rodar `scripts/warm-shader-cache.sh`, atualizar `handoff.md` e gravar post-mortem em `docs/solutions/`.

## Decisões tomadas e abordagens descartadas

- **Adotado (`RIFE-Canvas` unificado):** RIFE 4.26 roda na fonte decodificada (ou `/2` em `> 1080p`) e sintetiza direto sobre `SavedCanvas` pós-restauração com Catmull-Rom 4-tap + detector afim 6-DOF em fluxo neural + escada adaptativa de passo inteiro.
- **Descartado — novos remendos no `CamFlow v1` ou cabeça `cam_fixed` aprendida:** `s = 2` sem bloco `s = 1`, clipping INT8 em `±27,5 px`, `r_logit` não supervisionado, e `cam_fixed` MLP/Conv falharam com 6.307/7.196 desvios na mão do `.hack` pela amplificação da `camflow_zone`.
- **Descartado — `rife2x` YUV→YUV antes de `Redesenhada 2x`:** multiplica restauração por 2–7× (inviável a 165 Hz), bloqueia HDR/`Original`/4:2:2/4:4:4 e gera pulldown 3:4 ou 2:1 em 165 Hz `Nearest`.
- **Descartado — RIFE 1× em `t = 0,5` + projeção Lagrange:** desoclusão depende de `t`; projeção a partir de `t = 0,5` gera contorno duplo de até 1/4 do passo (comprovado em 16/12) e diverge em descontinuidades de fluxo.
