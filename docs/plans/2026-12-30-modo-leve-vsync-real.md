# Modo Leve (`Mode::Steady`) sem RIFE + Display-Sync V-Sync Real

Objetivo: consertar e deixar o modo **Leve** (`interp=steady`) realmente leve (zero RIFE, −380 MiB VRAM, deslocamento no escalador único, bug de 2s/3s corrigido) e somar trava real de relógio no VBlank (±0,15%), mantendo `Desligada` (áudio bit-exact), `Câmera` e `Completa` 100% intactos.

## Contratos

- Base: `main` `86b504b2` (`v1.0.2`), branch `feat/steady-light-vsync` em `/home/pedro/dev/worktrees/rpv-steady-vsync`. Zero push/PR sem "publica agora".
- Sem mistura temporal de quadros (protege traço de anime e grão nativo).
- `Mode::Camera` e `Mode::All` permanecem intactos (provado por `camflow-regression.py check`).
- `Mode::Off` e `pacing=nearest` mantêm áudio 100% bit-exact (`DisplaySync` liga apenas em `Mode::Steady` + `pacing=auto` + monitor fixo + timestamps confiáveis por saída).
- Sem `DwmGetCompositionTimingInfo` no Windows (somente `IDXGIOutput::GetFrameStatistics` da saída real da janela).
- Qualidade vence interpolação: `Mode::Steady` não compete com restauração neural e nunca cai via `BesideNetwork`.

## Etapas

- [x] 1. **Modo Leve sem RIFE, escalador único e correção de 2s/3s:** criar `rpv-vkvideo/src/camera_est.{rs,wgsl}` (<= 12 MiB VRAM, zero INT8, zero `.rpvnn`, respeita crop visível `1920x1080` em `1920x1088` e `710x480`), desacoplar `Mode::Steady` e `LockOnly` de `SharedRife`, corrigir `CameraPath` para quadros repetidos (`push_repeat`), deslocar via `Production::record_shift` / `video.wgsl::scaled`, liberar `Target::Video` e impedir queda `BesideNetwork`. Prova: `python3 scripts/cpu-proof-guard.py --heavy -- cargo test -p rpv-vkvideo -p rpv --lib` e teste GPU offscreen `RPV_NN_VALIDATE=1` via `scripts/phase7-offscreen-guard.py` (< 0,5 ms quente, <= 0,25 px, <= 12 MiB). Custo: ~20 min CPU, ~5 min GPU. Risco: precisão do estimador em pans difíceis de anime ou bordas com padding.
- [x] 2. **Display-Sync V-Sync real (±0,15%) isolado e fallbacks por saída:** criar `crates/rpv/src/display_sync.rs` (snap ±0,15%, slew ±0,25%, guarda de VRR oculto < 100 ms, integrador único no lugar de `SelectionClock`), adicionar micro-resampler 1:1 consumidor sem lock em `audio.rs` (`scale = 1.0 / speed`, ring pré-alocado, crossfade 5 ms, `clock_locked_state` por quadros de entrada consumidos), adicionar fallbacks `wp_presentation` (Wayland) e `IDXGIOutput::GetFrameStatistics` (Windows), ligar status nos 4 idiomas em `ui/text.rs` e atualizar `docs/guide/motion.md`. Prova: `python3 scripts/cpu-proof-guard.py --heavy -- cargo test -p rpv --lib` (simulação 60/120/144/164,847 Hz, fila 2 s + `POLLERR` 82 ms + 1 h <= 1 ms drift, zero recriação de `Segment`, zero clique, VRR oculto < 100 ms). Custo: ~15 min CPU. Risco: sinal invertido em `set_rate_scale` ou fila Wayland disputando `wl_surface` do `winit`.
- [x] 3. **Regressão completa, provas no `hypr-isolado` e instalação local:** `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`, build `dist` sem FFmpeg, `camflow-regression.py check` contra `v1.0.2`, provas de `Mode::Steady` (120/144 Hz fixo, 60/165 Hz com `Restore2xAnime`, clássico, `RPV_TEST_NO_INT8=1`, cena 2s/3s), captura do painel `I`, instalação atômica em `~/.local/bin/rpv` com rollback e `scripts/warm-shader-cache.sh`. Custo: ~35 min CPU, ~15 min GPU/isolado. Risco: yield (exit 75) ou variação em placa fria pós-idle.
  - CPU: `clippy --workspace --all-targets -- -D warnings` verde, `cargo test --workspace` verde (0 falhas) + revalidação pós-fix `display_sync` (10/10 incluindo jitter ±35 µs), check `x86_64-pc-windows-gnu` verde, `dist` `ffmpeg: not linked`.
  - GPU offscreen (`RPV_NN_VALIDATE=1`): `0,261 ms/par` quente, `0,515 ms` frio pós-idle 2 s, `9.657.824 B` (~`9,21 MiB` <= 12 MiB) VRAM, 0 erros de validação Vulkan.
  - `camflow-regression.py check --tier quick` vs `v1.0.2` (`6a17fb9942c5`): **`pass`** bit-exact em todas as cenas e métricas.
  - `hypr-isolado` (`rc=0`, 0 `Xid`): `60/165 Hz` com `Restore2xAnime` (`off=None`, sem `BesideNetwork`, 0 MiB RIFE; 165 Hz `ms=2.6`), clássico e `RPV_TEST_NO_INT8=1` ok, `hack_dunes` 484/751 shifts sustentados em repetições, `twos_regios1` 0/751 shifts inventados, `Mode::Off` sem trava (`speed=1.000000`).
  - Trava `DisplaySync` ponta a ponta (pós-correção de período telescopado em 256 quadros + histerese + PI amortecido; vídeos sintéticos `sync-5x` 24,918 fps @ 120 Hz/124,68 Hz real e `sync-4x` 24,938 fps @ 100 Hz/99,73 Hz real, `--deinterlace off`): **`1` trava / `0` destravas**, `reanchors=0`, `selection_reanchors=0`, `pace_late=0`, `5–5` e `4–4` com `0` cadência incorreta, `desvio da escolha: 0,000000 ms`, drift de fronteira A/V `max |x-med| = 0,965 ms` (5×) e `1,095 ms` (4×). Painel `I` capturado e verificado em `.preview/steady-vsync-info-panel.png` (`trava V-Sync -0,086%`).

## Decisões tomadas e descartadas

- **Tomada:** rota aditiva preservando `CameraPath` no modo `Leve`, substituindo `SharedRife` por estimador piramidal leve próprio e somando `DisplaySync` isolado no `Leve`.
- **Descartada:** mistura temporal de quadros (`Oversample` / Smooth Motion) por risco de duplo-contorno em anime e pulso de grão em filme a 60 Hz; shift global a cada VBlank (Camada C) por sawtooth em créditos/2s/3s e borda `clamp`; `DisplaySync` em `Mode::Off` nesta rodada para evitar risco de regressão no áudio bit-exact; `DwmGetCompositionTimingInfo` no Windows por ser só do monitor primário.
