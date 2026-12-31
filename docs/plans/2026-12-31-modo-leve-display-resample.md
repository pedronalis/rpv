# Modo Leve (`Mode::Steady`): `DisplaySync` Universal + `Oversample` Linear e Alinhado por Pan

Objetivo: equiparar o **Modo Leve** (`interp=steady`) ao `video-sync=display-resample` + `tscale=oversample` do `mpv` em qualquer monitor fixo (Etapa 1) e superá-lo em panorâmicas a 60 Hz e 165 Hz com alinhamento pelo vetor de câmera já medido (Etapa 2), mantendo `Desligada` bit-exact e `Câmera`/`Completa` intactos.

## Contratos

- Base: `main` `2050da96a9da2e7126a9bfa835dbb9d4933adbf9`, branch `feat/steady-display-resample` em `/home/pedro/dev/worktrees/rpv-steady-resample`. Zero push/PR sem "publica agora".
- 100% Rust + WGSL próprio (zero código/shader/modelo/dependência de terceiros).
- `Mode::Off` permanece bit-exact no áudio e sem mistura temporal.
- `Mode::Camera` e `Mode::All` permanecem intactos (provado por `camflow-regression.py check --tier quick`).
- `Mode::Steady` não cai via `BesideNetwork`, nunca compete com `Restore2xAnime` e mantém `CameraEst` em `<= 12 MiB` VRAM e `< 0,5 ms/par` quente.
- Provas respeitam `cpu-proof-guard.py`, `phase7-offscreen-guard.py` e `phase3-screen-guard.py` sem interromper o player do Pedro.
- Etapa 2 só fica ligada por padrão após passar no voto cego do Gemini Carbon contra a Etapa 1 (sem regressão em créditos, mãos e 2s/3s).

## Etapas

- [x] 1. **Etapa 1A — `DisplaySync` universal + 6 correções de relógio:** trava fracionada `1,000×` fora de `±0,15%` (`164,847 Hz`, `25 fps`, `59,94 fps`), correção de `observe_present` para VBlank único perdido (`k*T` normalizado), `EvenPtsTracker` + âncora de fase sem inversão de empate MKV 1 ms, `effective_frame_step_ns` ao vivo para `cadence-dedup=auto` e VFR, reset de `refresh_ns`/`refresh_interval_ns` em `on_monitor_change`, proteção contra salto de recalibração `PresentTiming` + attach tardio de `wp_presentation` + `Wait2`, `UnityHold -> Bypassed` e `latency_filtered` em `audio.rs`, e `VrrWatch` com checagem de `fullscreen` em `misc:vrr == 2`. Prova: `cargo test -p rpv --lib` (`866` pass, `display_sync` `15/15`) sob `cpu-proof-guard.py`.
- [x] 2. **Etapa 1B — `Oversample` linear (modos `28u`/`29u`) + correções do `Mode::Steady`:** setting `steady-oversample=auto|off` (`rpv.conf` + CLI, padrão `auto`), congelamento de `steady_shift` por quadro `a_pts`, cache de `RifeDetection`, reabilitação de `store_ahead`/`try_submit_restore_finalize` com `next_shift`, fix do deslocamento 1:1 no escalador separável e eixo rotacionado em `video.wgsl`, fallback `prev_pixels` em `Target::Video`, limpeza de `camera_est_failed` por arquivo e remoção de `CameraRifeSynth::shift` morto, painel `I` honesto nos 4 idiomas e fim do spam em `stats.rs`. Prova: `rpv-image-vk --lib` (`93/93`), `rpv --bin rpv` (`119/119`), GPU offscreen `steady_mix_gpu_parity_and_timing` (`RPV_NN_VALIDATE=1`, `max_err=0`, `0,1618 ms`, 0 erros Vulkan).
- [x] 3. **Etapa 2 — `CameraEst` reforçado + `Oversample` alinhado por pan:** janela 80%×80% e L2 com clip em todos os níveis, `CUT_MAD_255 = 24.0`, votos `follow`/`still` no readback de 8 words, `steady_mix_rgb` com `v_eff_px`, bordas de fonte dupla, guarda de créditos/traço estático (`err_still` vs `err_pan`) e `behind_stroke`. Prova: paridade CPU/GPU (`pan_err=0`, `border_err=0`, `credit_err=0`, `mode28_err=0`), `9.657.824 B` VRAM (~9,21 MiB `<= 12 MiB`), `gpu_median=0,150 ms` (`cold=0,152 ms`, `< 0,5 ms/par`) e `time_29=0,1618 ms` / `time_28=0,3164 ms` @ 1440p.
- [x] 4. **Provas completas, voto cego Gemini Carbon, regressão e instalação local:** `clippy --workspace --all-targets -- -D warnings`, check Windows `x86_64-pc-windows-gnu`, `cargo test --workspace`, build `dist` sem FFmpeg, `camflow-regression.py check --tier quick` (`17/17 pass` bit-exact), `hypr-isolado` sem `Xid` (taxas medidas pelo `DisplaySync` em `cage`: `165,910 / 124,377 / 62,419 Hz` todas em `Fractional` + `oversample=true` com 0 reanchors, e `interp=off` com `locked=false` e `used=0`), voto cego Gemini Carbon (High) `pan_align=1` vs `pan_align=0` (`4/4` em pans ativos: `orb_credits_roi`, `orb_credits_pan`, `hack_hand`, `hack_dunes`; `1` empate em `orb_wall_hand`; `1` empate técnico em `twos_regios1` fora do degradê de HUD, com `pan_align=false` nos dois lados; `0` regressões; `pan_align` mantido `true`), merge de `fix/sub-style-ass-rewrite` (`6de56cfd`) para ancestralidade da base instalada, commits locais, instalação atômica com rollback e `warm-shader-cache.sh`.

## Decisões tomadas e descartadas

- **Tomada:** `DisplaySync` universal em 2 faixas (`Snap ±0,15%` + `Fractional 1,000×`) com `Oversample` em luz linear (`auto` por padrão no `Mode::Steady`) e Etapa 2 alinhada por pan com recuo automático para Etapa 1.
- **Descartada:** ampliar snap para `±2%` (queda de `-31,1 cents` em `164,847 Hz`) ou `WSOLA` em `1,0×`; Camada C deslocando todo VBlank (sawtooth em créditos/2s/3s e 6× custo de encode).
