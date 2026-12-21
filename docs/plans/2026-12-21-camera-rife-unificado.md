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

- [ ] **0. Fundação de evidência: 4 provas de falseamento e suíte imparcial (~1 sessão; ~45 min de máquina)**
  - Provas A (INT8 vs FP32 em `t = 1/7..6/7`), B (RIFE offline nas cenas críticas + `bad_fit` com `H_cam`/`σ_bg` + `structure_lock` + grão A vs B + Voto Cego 0), C (matriz de confusão 6-DOF `block0` vs `block0..1` nas 61 cenas + zoom/rotação/close-up parado) e D (microbenchmark TMU `rgba16f` + `rife_final_canvas` em quente, fria pós-2 s e `NO_COOP`).
  - Construir `scripts/camera-rife-eval.py` e `scripts/test_camera_rife_eval.py`.
  - **Prova:** scripts em scratch + `python3 scripts/cpu-proof-guard.py --heavy -- python3 -m unittest scripts/test_camera_rife_eval.py`.
  - **Portão:** números fechados para calibração, grão, profundidade do detector e custo TMU; devolução ao planner antes da Onda 1.
  - **Replanejar se:** `t ≠ 0,5` perder `> 0,5 dB` sem `flownet_v4.26.pkl` acessível; `block0..4(t)` com TMU `> 2,1 ms` em 1080p quente na RTX 3080 Ti; detector 6-DOF não atingir `≥ 90%` recall ou `≤ 1%` FP nem com `block0..1`; defeito estrutural do RIFE 4.26 em créditos/dedos não corrigido por `H_cam`/`σ_bg`.

- [ ] **1. Motor `rpv-nn` unificado: `t` contínuo, TMU, 4K/HDR e `RIFE-Canvas` (~1–2 sessões; ~40 min de máquina)**
  - Liberar `set_timestep(f32)` (`1..=127/128`), expor fases reaproveitáveis (`record_detect`, `record_finish_anchor`, `record_instant(t)`), migrar `pic0/1` e `feat0/1` para texturas `RGBA16F` com TMU, ativar escala interna `/2` acima de 1080p (4K `≤ 350 MiB`), generalizar entrada para 4:2:2/4:4:4/12-bit/HDR (PQ/HLG), adicionar `σ_bg` e warp por `H_cam` no `bad_fit`, e criar `rife_final_canvas` (Catmull-Rom 4-tap linear) e `rife_final_yuv` (`Original`).
  - **Prova:** `rpv-nn-check ops`, `rife-equal`, `rife-pair`, `rife-canvas-check`, `RPV_NN_VALIDATE=1`.
  - **Portão:** zero avisos Vulkan, `block0..4(t) ≤ 1,70 ms` em 1080p quente na 3080 Ti, VRAM 4K `≤ 350 MiB`, testes de grão/HDR/4:2:2/4:4:4/`bad_fit` verdes.
  - **Replanejar se:** `RGBA16F` TMU gerar erro `> 0,25/255` em `rife-equal` em alguma borda/escala.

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
