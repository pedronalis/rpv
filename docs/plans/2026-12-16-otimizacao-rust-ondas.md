# Otimização Geral em Rust Puro Sem Perda de Qualidade — Mapa das 6 Ondas e Plano das Ondas 1–2

Objetivo: Reduzir latência de abertura, custo de CPU/GPU a 144/165 Hz, banda de VRAM, uso de RAM e tempo de decodificação em todo o RPV usando apenas Rust, WGSL e SPIR-V próprios, com perda zero de qualidade visual ou sonora. Plano ativo detalha as Ondas 1 e 2; Ondas 3 a 6 ficam anotadas como fila sequencial.

## Contratos

- **Base registrada:** `~/.local/bin/rpv` SHA-256 `2ca9b51db27f032e95d7c29dd35978d981402f39d11c35a603330f27909ab6b` (`feat/unifica-1612` `d4b0f406` / `355156aa`, `RPV_VERSION=0.2.1`). Antes de criar a worktree de execução, conferir novamente `sha256sum ~/.local/bin/rpv` e o estado de `feat/unifica-1612` (há correção local não commitada em `crates/rpv-vkvideo/src/motion.wgsl` e `crates/rpv-vkvideo/tests/motion_gpu.rs` na raiz: nunca sobrescrever nem reverter; se já tiver sido instalada, partir dela).
- **Isolamento:** worktree exclusiva `/home/pedro/dev/worktrees/rpv-ondas-1-2` (ramo `perf/ondas-1-2-1612`) com symlink para `test-data` do checkout principal. Diretório `target` exclusivo por checkout via `scripts/cpu-proof-guard.py`.
- **100% próprio e zero perda de qualidade:** Rust, WGSL e SPIR-V próprios; zero dependências novas de terceiros; pesos `.rpvnn` e `crates/rpv-nn/models.sha256` intactos. Política estrita: saída bit-exata ou dentro do oráculo FP64 (`rpv-image-production-check`, `RPV_PERF_VERIFY=1`, `rpv-vkmd5`, `--dump-frame`). Qualquer mudança com troca de precisão ou comportamento visível sai do escopo.
- **Guardas obrigatórios (`AGENTS.md` e `rpv-provas`):** CPU via `python3 scripts/cpu-proof-guard.py --heavy -- <cmd>`; GPU offscreen via `python3 scripts/phase7-offscreen-guard.py -- <cmd>` (com `RPV_NN_VALIDATE=1` onde aplicável); player completo no `hypr-isolado` via `/home/pedro/dev/active/rpv/scripts/phase3-screen-guard.py <cmd>` usando cópia em bytes fora de `~/.local/bin/rpv`. Parar em qualquer `Xid` latch; saída 75 significa esperar e repetir, nunca acordar monitor nem contornar. Sem `push` nem PR até `"publica agora"`.
- **Instalação por marco:** ao fechar a Onda 1 e ao fechar a Onda 2, salvar cópia de volta em `target/installed-before-onda1-1612/rpv` e `target/installed-before-onda2-1612/rpv`, instalar atomicamente (cópia + troca de nome), rodar `scripts/warm-shader-cache.sh` e registrar origem, SHA-256 e volta no `handoff.md`.

## Mapa Geral das 6 Ondas

| Onda | Status | Escopo principal e alvos | Ganho esperado | Duração estimada |
|---|---|---|---|---|
| **Onda 1** | Planejada abaixo | Núcleo do player, abertura até o 1º quadro, loop 144/165 Hz (inclusive pausado sob VRR), upload CPU→GPU em 1 cópia, cache de fontes/workers persistentes e interações sem trava (`crates/rpv`, `rpv-text`, `rpv-assrender`, `rpv-image-vk` fronteira de upload) | Abertura ~50–250 ms menor; menos re-trabalho a 165 Hz; fim de `mmap`/`munmap` e 3× cópias em decode CPU; troca de legenda sem seek | ~1 a 2 dias |
| **Onda 2** | Planejada abaixo | Cadeia GPU de imagem, HDR (`BT.2390` direto e histograma fundido), fusão de `encode`/`PolarCubic`/`4K→1440p`, pool de bitstream Vulkan Video em H.264/AV1/VP9 + AV1 Film Grain assíncrono, compilação paralela Vulkan 1.3 (`pipelineCreationCacheControl`) e ajustes em `motion.wgsl` (`rpv-vkvideo`, `rpv-image-vk`, `rpv-image`, `rpv-nn` cache/bank) | Economia de 59–265 MB/quadro de banda VRAM; menos 132 MB de VRAM em 4K→1440p; fim da espera síncrona no AV1 Film Grain; troca de modo em paralelo | ~2 a 3 dias |
| **Onda 3** | Anotada | Motores neurais `rpv-nn`: Tensor Cores (`coop_spv.rs`: aliasing `wg_c`/`wg_a` liberando 5 KiB SMEM/WG, double-buffer/prefetch no laço K, epílogo `STG.E.128` coalescido sem desperdício de 50–75% em `cout=32/64`, loads/stores `vec4` SMEM/pesos, `tile_shape (16,8,64)`, correção de conflito de banco em `stride=2`, preservando `OP_FDIV` por `out_scale`); RIFE (`colour_yuv + head.0` fundido cortando 33,4 MB VRAM/quadro em 1080p, SPIR-V 1.6 `pack4xI8`, evitar releitura de `pic0`/`pic1` em `final`); fallback universal não-coop (`variants.txt`/`variant.rs`: SMEM + `vec4<u32>` + `px=2/4` em `64->64`, RIFE/CamFlow e `shuffle2xadd`, removendo amplificação 36×–432× em AMD RDNA 1/2, Intel e GTX/RTX antigas) | Redução acentuada no custo neural em RTX e aproximação forte do fallback universal sem Tensor Cores | ~2 a 3 dias |
| **Onda 4** | Anotada | Legendas ASS pesadas (`rpv-assrender`, `rpv-ass`, `rpv-text`, `rpv/src/gpu_subtitle.rs`, `rpv-pgs`/`rpv-vobsub`/`rpv-dvbsub`: remover `last_layout = Some(layout.clone())` nunca lido, pool fixo + simetria + AVX2 no Gaussian blur `map_rows_parallel`, evicção LRU nos caches, chunking no `parallel_run`, zerar cópias `Mask::to_vec`, desenho instanciado em `draw_subtitles`, remover ~330k clones de `event_format` no parser ASS, `atan2` condicional no stroker, reuso de `GlyphBuffer`, cache de RLE em fades PGS); Áudio (`rpv-dsp`: `HalfImdct` 1× FFT `N/2` 8× menos trabalho em AAC/SBR, `Imdct` `N/4` 4× em Vorbis, FFT iterativa radix-2/3/4/5 no Opus CELT; `rpv-opus` stack buffers eliminando 50–100 allocs/frame; `rpv-resample` tabela polifásica exata 66 KB L2 + pré-interpolação única por frame + cache global de `Kernel`; `rpv/src/audio.rs` cópia por fatia no callback RT + zero cópia no passthrough; `rpv-dts`/`rpv-flac`/`rpv-ac3`/`rpv-vorbis`/`rpv-truehd` pooling/hoist); Capas (`rpv-still`: `shrink` row-major 5–10×, JPEG IDCT Loeffler/AAN sem 2 clones de plano, PNG `with_capacity` + fast-path RGB/RGBA + `miniz_oxide` já no workspace) | Queda drástica de uso de CPU e alocações em karaokês/placas ASS, áudio AAC/Opus/Vorbis/DTS/44.1↔48 kHz e capas na Home | ~2 a 3 dias |
| **Onda 5** | Anotada | Decodificadores de vídeo por CPU e Demuxers: `rpv-hevcsw` (4×–10×: tirar `thread_local!`/env por bin CABAC e 40+ pontos, tirar 2 `frame.clone()` no `finish()`, tabelas `const` + stack em intra/TU, butterfly no lugar de $O(N^3)$, AVX2 + WPP/tiles + `PlanePool`); `rpv-av1sw` (3×–8×: reservatório 64-bit + SIMD no `SymbolDecoder`, tiles em paralelo no `WorkerPool`, arena plana no lugar de `Box<BlockSnap>`, AVX2 em MC/transform/LF/CDEF/Wiener/SGR, `PlanePool`); `rpv-vp9sw` (2,5×–5×: corrigir bug `rows = h + 7` com `phase_y == 0` que desperdiça 2,75× em 4×4, cortar cópia tripla em multi-tile + `Stripe` por frame, reservatório 64-bit, AVX2 e frame-threading); `rpv-h264sw` (fechar parte dos ~2× para FFmpeg e acelerar quadros-chave/setas: especializar 8 bits em `u8`, `intra.rs` + AVX2, reciclar `mb`/`motion`/`mvd` ~4,34 MB/quadro 1080p, remover 57 `slice_index_fail` no deblock AVX2, cobrir partições pequenas e croma 4:2:2, `put_idct` 4×4 em `i16`, `renormalise()` só quando `range < 256`, reusar pool no `decode_split`); secundários (`rpv-prores`/`rpv-dnxhd` pool + IDCT AVX2 + pack rápido; `rpv-vp8`/`rpv-vc1`/`rpv-mpeg2v`/`rpv-mpeg4v`/`rpv-theora` pooling + IDCT/MC AVX2); Demuxers (`rpv-core::container::Input` com `read_slice`/`read_into` + `pread` + janela dupla; `rpv-ts` lookback de 256 KiB alinhados para trás 500×–1.000× + `Pes::data.clear()`; `rpv-ogg` abertura início+fim 10×–100×; `rpv-mkv` sem cópia dupla de `SimpleBlock` nem leitura de `Void` nem duplicação de anexos; `rpv-mp4` `ChunksExact` sem `Vec<&[u8]>` nem `i128`; `rpv-ps`/`rpv-flv`/`rpv-asf`/`rpv-avi` slices sem `Vec` descartável) | Maior salto bruto de desempenho em reprodução e busca por CPU (2× a 10×+, e até ~1.000× em seek reverso de TS) | Multi-sessão |
| **Onda 6** | Anotada | Perfil de compilação e tamanho do executável: `[profile.release]` com `lto = "thin"` + `[profile.dist]` com `lto = "fat"` e `codegen-units = 1` + PGO opcional para pacotes (A/B medindo ganho CPU, tamanho e tempo de build; nunca usar `panic = "abort"` enquanto `rpv-assrender/src/render.rs` usar `catch_unwind`); corte de ~4,2 MB gratuitos no executável e pacotes (desduplicar embed dos pesos do `CamFlow` de 3,1 MB já presentes em `share/rpv/models/`, e comprimir os 35 `.spv` de `rpv-vkvideo` de 1,4 MB com `miniz_oxide`) | ~5–15% de ganho transversal em CPU inter-crates e redução de ~4,2 MB + `.text` | Rápida |

---

## Onda 1 — Plano Detalhado (Núcleo, Abertura, 165 Hz e Upload CPU→GPU)

- [x] 1.0 **Conferir base, criar worktree isolada e capturar linha de base.**
  - **Mudanças e arquivos:** Conferir `sha256sum ~/.local/bin/rpv` e o estado de `feat/unifica-1612` (preservando intactos os arquivos locais não commitados na raiz). Criar worktree `/home/pedro/dev/worktrees/rpv-ondas-1-2` na branch `perf/ondas-1-2-1612` com symlink para `test-data` do checkout principal. Guardar cópia congelada do binário instalado fora de `~/.local/bin/rpv` para comparações A/B.
  - **Prova:** `cargo test -p rpv --lib` verde via `scripts/cpu-proof-guard.py --heavy`; linha de base medida no `hypr-isolado` via `/home/pedro/dev/active/rpv/scripts/phase3-screen-guard.py` cobrindo abertura fria/quente até o 1º quadro, loop a 165 Hz com painel `I`/mouse e pausado sob VRR, reprodução CPU Hi10P, troca de legenda e troca de episódio (`0` Xids).
  - **Custo estimado da prova:** ~25 min de máquina (compilação base + suíte + 1 rodada baseline no isolado).
  - **Riscos / armadilhas:** Worktree nova sem symlink de `test-data` falha testes; saída 75 do `phase3-screen-guard.py` se o monitor estiver dormindo ou o player do Pedro estiver aberto (aguardar e repetir).

- [x] 1.1 **Abertura rápida até o 1º quadro (`crates/rpv/src/main.rs`, `gpu.rs`, `gpu_osd.rs`, `playback.rs`).**
  - **Mudanças e arquivos:**
    - Disparar a thread `rpv-open` ainda no início de `main()` (antes de `EventLoop::new()` e `Gpu::new()`), fazendo o `resumed()` apenas anexar a abertura já em andamento.
    - Criar caminho leve `Gpu::draw_black_with_overlay(overlay)` reutilizando `draw_fill(0.0, None)` mais `draw_interface`/`draw_osd` direto na swapchain, sem instanciar um grafo completo `Quality`/`Production` para `black_frame()` (64×36 `Yuv444p`) enquanto o arquivo abre ou na Home sem vídeo recente.
    - Tornar `Video::new(info, None)` preguiçoso em `Playback::open_with` (`playback.rs`) para não subir e destruir imediatamente um decodificador CPU com 4 threads quando `hwdec` está ativo; passar `Option<Arc<DeviceContext>>` em aberturas subsequentes para `open_in_background` construir `VkDecoder` fora da thread de UI.
    - Pré-compilar o pipeline `osd.interface` na inicialização de `Gpu::new`/`OsdGpu` para evitar compilação síncrona no 1º quadro SDR com qualidade ligada.
  - **Prova:** Testes `rpv` via `cpu-proof-guard.py`; medição no `hypr-isolado` do tempo até o 1º quadro (`cold` e `warm`), confirmando zero regressão visual na tela inicial e transição limpa para o 1º quadro do vídeo.
  - **Custo estimado da prova:** ~15 min (build incremental + testes + rodada curta no isolado).
  - **Riscos / armadilhas:** Garantir ordem segura de destruição/cancelamento caso o usuário feche a janela antes de `rpv-open` concluir; verificar fallback limpo para CPU decode quando `VkDecoder::new` falhar em abertura subsequente.

- [x] 1.2 **Índice em disco do catálogo de fontes, compartilhamento de anexos MKV e workers persistentes (`crates/rpv-text`, `crates/rpv-assrender`, `crates/rpv-mkv`, `crates/rpv/src/overlay.rs`, `rich_subtitle.rs`, `main.rs`, `ui/draw.rs`).**
  - **Mudanças e arquivos:**
    - Persistir índice binário em `$XDG_CACHE_HOME/rpv/font-catalog.bin` validado por `(path, len, mtime)`, paralelizar a varredura fria em pool de threads e compartilhar faces do sistema via `Arc<[Face]>` imutável em `crates/rpv-text/src/catalog.rs`.
    - Indexar `Catalog` no `finish()` com `HashMap<String, Vec<usize>>` e guardar `Arc<FaceRef>` no `FontManager` (`crates/rpv-assrender/src/layout.rs`) com cache de `has_family` e do último `(family, weight, italic)` resolvido, mantendo desempate por `(score, order)` bit-idêntico.
    - Compartilhar um único `Arc<[Attachment]>` desde o demuxer (`rpv-mkv`/`playback_buffered.rs`) até `OverlayThread` e `SubtitleWorker` (zerando 5 cópias completas de 25–200 MB de fontes embutidas).
    - Enviar mensagem de troca de anexos para `OverlayThread` e `SubtitleWorker` persistentes entre episódios, evitando `thread.join()` bloqueante na thread de UI e preservando `ui_fonts` e o índice de fontes do sistema aquecidos entre arquivos.
  - **Prova:** `cargo test -p rpv-text -p rpv-assrender -p rpv-mkv -p rpv` via `cpu-proof-guard.py`; teste dedicado de invalidação do `font-catalog.bin` (cache frio vs quente vs arquivo alterado/removido) e verificação de troca rápida de episódios MKV com fontes pesadas no `hypr-isolado`.
  - **Custo estimado da prova:** ~20 min.
  - **Riscos / armadilhas:** Cache em disco deve detectar adição/remoção/alteração de fontes em qualquer diretório do sistema sem servir metadados obsoletos; usar gravação atômica (arquivo temporário + `rename`) no `font-catalog.bin`.

- [x] 1.3 **Loop 144/165 Hz, separação overlay linear vs. interface SDR, swapchain e atlas OSD (`crates/rpv/src/gpu_quality.rs`, `gpu.rs`, `gpu_osd.rs`, `gpu_subtitle.rs`, `video.wgsl`, `osd.wgsl`, `ui/draw.rs`, `main.rs`, `rich_subtitle.rs`, `stats.rs`, `sub_style.rs`, `hypr_vrr.rs`).**
  - **Mudanças e arquivos:**
    - Separar `quality_linear_overlay_epoch` de `self.overlay_dirty` em `gpu_quality.rs`, incrementando a época linear apenas quando `subtitle_dirty`, `!interface_after_encode()`, ou mudam itens de legenda (`SUBTITLE_KINDS`); usar `!self.has_linear_overlay(overlay)` em `direct_2x_eligible` e `direct_encode` para que mover o mouse, atualizar o painel `I` ou mostrar OSD não re-codifique nem re-sintetize o vídeo nem bloqueie o caminho direto 2×.
    - Calcular `(has_subtitle, has_interface)` uma única vez em `upload_osd`, pular `draw_interface` quando há apenas legenda de texto e transicionar direto `COLOR_ATTACHMENT_OPTIMAL → PRESENT_SRC_KHR` sem passagem intermediária por `TRANSFER_DST_OPTIMAL`.
    - Trocar `vkDeviceWaitIdle` em `recreate()` (`gpu.rs`) e no crescimento de buffers em `gpu_osd.rs`/`gpu_subtitle.rs` por `wait_all_fences()`, guardando pipelines antigos de interface em `spare` em `gpu_osd.rs` (como `ensure_osd_format` já faz).
    - Remover alocações/syscalls 165×/s no loop principal (preservando o comportamento de refresh pausado sob VRR de `553791a4`): cachear `SubStyle` ativo fora de `sub_style::find`, comparar struct `Copy`/`PartialEq` em `stats.state()` formatando só quando mudar, checar assinatura barata antes de construir `UiFrame`/`HomeView` (evitando clonar `font_families`, listas e `Recent`), cachear `self.cursor_visible`, notificar `watch.follow` só quando o monitor mudar, evitar wakeups de `SubtitleWorker::request` quando ocioso/coberto, compartilhar `Arc<[Cue]>` e usar arrays na stack para `Gpu::collect` e `waits`.
    - Corrigir dupla leitura de croma em `video.wgsl::chroma()` com `if/else`.
    - Compactar atlas de glifos/ícones de `Canvas::pack` (`ui/draw.rs` + `osd.wgsl`) de `u32` (4 B/px) para 1 byte/pixel (4 por `u32`, idêntico a `subtitle.wgsl`), reduzindo em 4× banda PCIe, staging mapeado e leitura GPU; cachear `Picture::scaled` por `(w, h)` na Home.
  - **Prova:** `cargo test -p rpv` via `cpu-proof-guard.py`; validação Vulkan `RPV_NN_VALIDATE=1` sem erros em SDR, 2× direto, interface ativa/oculta e legendas; captura antes/depois do OSD/Home com diferença zero de pixels (`revisor-visual` / conferência direta); medição a 165 Hz com mouse/painel `I`/pausado VRR no `hypr-isolado`.
  - **Custo estimado da prova:** ~30 min.
  - **Riscos / armadilhas:** Erro de sincronização de épocas pode deixar legenda ou OSD antigo na tela: testar todas as transições (`Direct2x` ↔ interface ↔ legenda linear ↔ `CanvasSynth`); empacotamento 1 byte/px em `osd.wgsl` deve preservar exatamente os canais de contorno (`kind == 0`) e ícones sem alteração de 1 nível.

- [ ] 1.4 **Upload CPU→GPU em 1 cópia sem `mmap`/`munmap` e corte do replay morto (`crates/rpv/src/gpu_quality.rs`, `image_quality.rs`, `planar.rs`, `gpu_video.rs`, `playback_video.rs`, `playback_buffered.rs`, `crates/rpv-image-vk/src/production.rs`).**
  - **Mudanças e arquivos:**
    - Reutilizar `next_cpu_scratch` via `canonical_into` em `set_next_frame` (`gpu_quality.rs`) eliminando alocações `Vec<u8>` >1 MiB (`mmap`/`munmap` + page faults) por quadro na thread de apresentação.
    - Adicionar caminho rápido `extend_from_slice(&p.data[..row * rows])` quando `stride == row` em `image_quality::canonical_into` e `planar::write_into`.
    - Expor escrita planar direta para o staging mapeado do slot em `Production` (de 3 cópias inteiras para 1) e manter `retained_cpu` sob demanda ou compartilhando `Frame::Cpu(Arc<VideoFrame>)` (corte também de clones em `preview_of`).
    - Em `gpu_video.rs` + `planar.rs`, escrever direto em `p.mapped[f]` e fazer deinterleave NV12/P010 em 1 passada (ou subir em 2 planos `R8G8`/`R16G16` com `packed=1` já suportado por `video.wgsl`).
    - Em `#[cfg(not(feature = "ffmpeg"))]` dentro de `playback_video.rs`, limitar `Video::replay` a `error_delay + 1` pacotes (ou zero quando `error_delay == 0`), economizando até 64 MiB de RAM e 1 clone por pacote.
  - **Prova:** `cargo test -p rpv-image-vk -p rpv` via `cpu-proof-guard.py`; teste com frames de `stride > row` e `stride == row` em 8/10/12-bit, 4:2:0/4:2:2/4:4:4 e NV12/P010/GBR; `--dump-frame` bit-exato antes × depois em CPU decode (`RPV_NN_VALIDATE=1`, `0` erros).
  - **Custo estimado da prova:** ~25 min.
  - **Riscos / armadilhas:** Escrita direta em buffer mapeado da GPU deve respeitar estritamente os dois slots em voo (`slot` vs `prev`) e a vida útil antes do `submit`/fence para nunca sobrescrever quadro ainda sendo lido pela GPU; testar `Input::Retained` quando o vídeo pausa ou alterna qualidade.

- [ ] 1.5 **Interações sem trava: troca de legenda, seek, troca de modo e miniatura de saída (`crates/rpv/src/playback_buffered.rs`, `playback.rs`, `subtitle_decode.rs`, `playback_video.rs`, `gpu_quality.rs`, `gpu_video.rs`, `main.rs`, `controls.rs`).**
  - **Mudanças e arquivos:**
    - Em `SelectSubtitle(None)`, limpar cues e decodificador instantaneamente sem `seek_begin`; em `SelectSubtitle(Some(idx))` para MKV com `subtitle_source.is_some()`, recuperar cues ativos via `SubtitleReader` sem reiniciar demux/decodificadores de vídeo e áudio.
    - Manter o `MkvDemuxer` de lookback de legendas aberto no `Decoder` entre seeks em vez de reabrir e re-parsear EBML/Cues do disco a cada seek.
    - Durante `exact seek` com `discard_audio_before == Some(target)`, ignorar decodificação de pacotes de áudio com `pts < target - 0.25` (preservando 250 ms de priming para MDCT/SBR/Opus/Vorbis/MP3 sem diferença de amostra em `target`).
    - Substituir readback 1440p/4K + downscale CPU + `fsync` síncrono de `keep_picture` por `cmd_blit_image` na GPU direto para 384×216 (331 KB) e gravação assíncrona em background.
    - Ativar flags de seek rápido (`set_seeking(true)` / `set_seek_target` / descarte de B-frames) em `playback_video::picture_at` para miniaturas da Home.
    - Não destruir `self.quality` (`self.quality.take()`) em `apply_image_options` quando `was_enabled && new_enabled` e `Settings` do grafo não mudou (invalidando apenas `cache`/`saved` e deixando `requires_pipeline` decidir).
  - **Prova:** `cargo test -p rpv` via `cpu-proof-guard.py`; teste de paridade de áudio após seek exato (amostra a amostra idêntica a partir de `target`); teste de troca de legenda desligada/ligada em CPU Hi10P sem salto de A/V; conferência visual da miniatura salva pelo `keep_picture`.
  - **Custo estimado da prova:** ~25 min.
  - **Riscos / armadilhas:** Priming de 250 ms em áudio exige atenção caso um codec ou faixa tenha priming maior ou pacote sem duração explícita (manter margem conservadora verificada contra teste de paridade); `keep_picture` em background precisa fazer flush limpo no encerramento do processo (`Drop`/shutdown) para não perder o último estado salvo ao fechar o app.

- [ ] 1.6 **Fechamento da Onda 1, revisão dedicada e Marco de Instalação 1.**
  - **Mudanças e arquivos:** Revisão dedicada de concorrência, Vulkan, lifetimes de `Arc` e sincronização de GPU no diff acumulado da Onda 1.
  - **Prova:**
    - CI CPU completo via `cpu-proof-guard.py --heavy`: `cargo fmt --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `RPV_SETUP_ALLOW_EMPTY=1 cargo check --target x86_64-pc-windows-gnu --workspace`, `cargo test -p rpv-text -p rpv-assrender -p rpv-image-vk -p rpv`.
    - Prova ponta a ponta A/B intercalada no `hypr-isolado` (via `/home/pedro/dev/active/rpv/scripts/phase3-screen-guard.py`, cópia fora de `~/.local/bin/rpv`) contra a base congelada da Etapa 1.0: abertura fria/quente, 165 Hz painel `I`/mouse e pausado VRR, Hi10P CPU, troca de legenda, `--dump-frame` bit-exato, capturas conferidas visualmente, `0` erros Vulkan e `0` Xids.
    - Instalação atômica em `~/.local/bin/rpv` com volta salva em `target/installed-before-onda1-1612/rpv`, `scripts/warm-shader-cache.sh` completo e registro de origem, SHA-256 e volta no `handoff.md`.
  - **Custo estimado da prova:** ~45 min (CI CPU + isolado A/B + aquecimento de shaders).
  - **Riscos / armadilhas:** Se qualquer etapa introduzir regressão visual no OSD, legenda ou quadro, corrigir ou reverter o candidato antes do Marco 1.

---

## Onda 2 — Plano Detalhado (GPU de Imagem, HDR, Vulkan Video, AV1 Grain e Cache 1.3)

- [ ] 2.0 **Linha de base GPU da Onda 2 sobre o Marco 1.**
  - **Mudanças e arquivos:** Medir linha de base por passe em `rpv-image-vk` e `rpv-vkvideo` sobre o código fechado no Marco 1 (sem alterar código).
  - **Prova:** `phase7-offscreen-guard.py` com `RPV_NN_VALIDATE=1`: `rpv-image-production-check`, tempos por passe em 480p/720p/1080p SDR→1440p, 4K SDR→1440p, 4K HDR PQ→1440p, AV1 com Film Grain (`rpv-vkmd5`/testes grain), H.264/VP9 Vulkan Video, e tempo de troca de modo quente.
  - **Custo estimado da prova:** ~15 min.
  - **Riscos / armadilhas:** Garantir GPU livre (<25% utilização) e ausência de `Xid` antes e depois da coleta.

- [ ] 2.1 **Pool de bitstream unificado no `VideoSession` e AV1 Film Grain assíncrono (`crates/rpv-vkvideo/src/{video_session,session,hevc_session,av1_session,vp9_session,decoder,hevc_decoder,av1_decoder,vp9_decoder,grain}.rs`, `grain.wgsl`, `crates/rpv-image/src/av1_grain.rs`).**
  - **Mudanças e arquivos:**
    - Mover o pool/reuso de `Buffer` de bitstream (redimensionado sob demanda por potência de 2, hoje exclusivo do `hevc_session.rs`) para `VideoSession`, atendendo H.264, HEVC, AV1 e VP9 sem `vkCreateBuffer`/`vkAllocateMemory`/`vkDestroyBuffer` a cada quadro.
    - Eliminar validações duplicadas/triplicadas entre `events()` e `session.picture()`, chamada a `nal_units()` quando `!concealing()`, `Vec`s <= 16 em stack (`resources`/`infos`/`references`/`bound`), realocação de `kept_images` (`video_session.rs`) e `vkGetPhysicalDeviceProperties` repetido em `grain::validate`.
    - Dar anel assíncrono de 4 slots ao `grain::Engine` mantendo `input.lease` vivo no slot até concluir e removendo o `self.timeline.wait(next)` síncrono por quadro (`GpuFrame.ready` já aponta para `(self.timeline.handle, next)`).
    - Otimizar `rpv_image::av1_grain::Templates::new` para usar arrays fixos na stack em vez de 76 `Vec<i32>` e computar o buffer `scratch` na CPU via `words420()` (~30 µs), removendo o dispatch escalar `prepare()` `@workgroup_size(1)` + barreira + buffer `device_local`.
    - Otimizar `grain.wgsl` (gravar direto em `STORAGE_IMAGE` planar quando suportado ou usar carga 2D com compartilhamento de luma entre Cb/Cr no fallback SSBO) preservando aritmética inteira AV1 7.18.3 bit-exata.
  - **Prova:** `cargo test -p rpv-image -p rpv-vkvideo` via `cpu-proof-guard.py`; conformidade `rpv-vkmd5` / testes AV1 Film Grain bit-a-bit (8-bit e 10-bit, luma e chroma from-luma/independente) e benchmark de throughput GPU em `rpv-vkbench` / testes GPU sob `RPV_NN_VALIDATE=1` (`0` erros).
  - **Custo estimado da prova:** ~25 min.
  - **Riscos / armadilhas:** No anel assíncrono de 4 slots do `grain::Engine`, manter a posse da `Lease` de entrada e do frame de saída até a timeline do slot completar para nunca reciclar superfície DPB ou imagem em uso pela GPU.

- [ ] 2.2 **Eliminar ida e volta de domínio no `PolarCubic` e fundir `Pass 0 + Pass 1 H` em 4K→1440p (`crates/rpv-image-vk/src/{production.wgsl,production.rs,graph.rs,shader_source.rs}`).**
  - **Mudanças e arquivos:**
    - Quando `polar_scale == true`, aplicar `domain_forward()` uma única vez nos dois produtores de `images[0]` (`Pass 0` e `Pass 14`) em vez de recomputar `wide_color_decode` → gravar → ler com halo 2,25×–4× em `polar_preload_rgb` → `domain_forward()`, incluindo atalho algébrico exato quando o transfer de origem coincide com o domínio polar alvo.
    - Fundir `Pass 0 (convert) + Pass 1 (scale_h)` no downscale separável 4K→1440p fora de `Redesenhada 2×` (`Básica`, `Restaurada`, `Sem bandas`, HDR), usando a mesma mecânica de `scale_tile` em SMEM do `Pass 21`, eliminando 132 MB de VRAM, 265 MB/quadro de banda e desbloqueando `linear_fp16` em SDR.
  - **Prova:** `rpv-image-production-check` (`tiny` 512, `matrix` 1.098.472, `polar`) + `restore_gpu` completos sob `RPV_NN_VALIDATE=1` (`phase7-offscreen-guard.py`), confirmando 0 ULP / dentro do oráculo FP64 em todos os domínios (`Linear`, `Sigmoid`, `PQ`, `Gamma`) e `0` erros Vulkan.
  - **Custo estimado da prova:** ~20 min.
  - **Riscos / armadilhas:** No `Pass 14` (caminho com `Restaurada` ou `Redesenhada 1×` + `PolarCubic`), validar que ambos produtores gravam exatamente no espaço esperado pelo `polar_preload_rgb`, inclusive quando `aperture` está ligado (`Domain::Gamma`).

- [ ] 2.3 **Fusão do `Pass 4 (encode)` para todos os modos sem overlay (`crates/rpv-image-vk/src/{production.wgsl,production.rs,graph.rs}`, `crates/rpv/src/gpu_quality.rs`).**
  - **Mudanças e arquivos:**
    - Generalizar `can_direct_encode_2x()` para `can_direct_encode()`, estendendo a fusão `+ encode` com atalho `fma` SDR para `Pass 0` (1:1), `Pass 1` (`polar_rgb`), `Pass 2` (`scale_v`, inclusive `Redesenhada 2×` 1080p→1440p) e `Pass 3` (`tone_map` HDR) estritamente quando não há `SavedCanvas` pendente, nem overlay linear, nem imagens de legenda (`self.subtitle_frame.images.is_empty()`), nem `lock_shift`.
  - **Prova:** `rpv-image-production-check` e novos testes GPU em `restore_gpu` comparando bit a bit todos os novos caminhos diretos contra a cadeia não-fundida (8/10-bit, com e sem margens, dither on/off, SDR e HDR) sob `RPV_NN_VALIDATE=1`.
  - **Custo estimado da prova:** ~20 min.
  - **Riscos / armadilhas:** Garantir preenchimento exato das bordas/margens (`letterbox`/`pillarbox`) e aplicação correta do `dither_id` por quadro sem deixar lixo nas bordas fora de `visible`.

- [ ] 2.4 **HDR `BT.2390` direto, fusão `Pass 6 (histogram)`, passes da `Restaurada` e CPU `rpv-image` (`crates/rpv-image-vk/src/{production.wgsl,denoise.wgsl,production.rs}`, `crates/rpv-image/src/filter.rs`).**
  - **Mudanças e arquivos:**
    - Em `tone_ipt` (`production.wgsl:1561`), avaliar Hermite `BT.2390` (`mode == 0`) direto sobre `i0` em PQ sem ida e volta `pq_decode` → `pq_encode` → `pq_decode` → `pq_encode_fine`, mantendo `tone_sample` para Spline e demais curvas.
    - Quando `measure_peak` está ligado, fundir a acumulação do histograma de 256 bins (em `local_histogram`) no próprio pass que produz a imagem `linear` (`Pass 0`, `1` ou `2`), zerando `cmd_fill_buffer` antes dele e eliminando 1 leitura completa de 132 MB em 4K.
    - Otimizar `restore_clean` (SMEM `18×10` luma + `10×10` `vec2` chroma), `restore_dering_chroma_pair` (`vec2`), `restore_deband_luma` (6 colunas pré-somadas) e desacoplar cópia UV inerte entre regiões de `restored` em `guard` e `denoise`.
    - Otimizar `record_shift` (`production.rs` + `rpv-image/src/filter.rs`) para recomputar só o eixo alterado sem alocações por linha e enviar por buffer host-mapped do slot; pular upload de `pq_table()` (512 KiB) em SDR puro (`transfer != 16 && tone_is_clamp()`).
  - **Prova:** `cargo test -p rpv-image -p rpv-image-vk` + `rpv-image-production-check` + `restore_gpu` sob `RPV_NN_VALIDATE=1`, verificando paridade 0-ULP em `Restaurada`, `measure_peak` e `tone_ipt` BT.2390.
  - **Custo estimado da prova:** ~20 min.
  - **Riscos / armadilhas:** Em `restore_deband_luma`, manter exatamente a ordem de soma por coluna para preservar bit-exatidão; em `measure_peak` fundido, manter a barreira `cmd_fill_buffer -> compute` antes do pass produtor de `linear`.

- [ ] 2.5 **Compilação paralela Vulkan 1.3 (`pipelineCreationCacheControl`) e ajustes em `motion.wgsl`/`motion.rs` (`crates/rpv-vkvideo`, `crates/rpv-image-vk`, `crates/rpv-nn`, `crates/rpv`).**
  - **Mudanças e arquivos:**
    - Consultar e habilitar `pipeline_creation_cache_control` (core Vulkan 1.3, com fallback limpo se ausente) nos contextos Vulkan de `rpv-vkvideo`, `rpv-image-vk` e `rpv`.
    - Atualizar `production.rs`, `rpv-nn/src/{exec,camflow,rife}.rs` (compartilhando `PipelineBank` no `Rife` e usando `write()` no cache do `CamFlow`) para resolver hits em lote com `FAIL_ON_PIPELINE_COMPILE_REQUIRED` e compilar apenas misses em paralelo com caches temporários por thread seguidos de `vkMergePipelineCaches`.
    - Em `motion.wgsl`/`motion.rs`: fazer hoist de `l0_tile_s` para registradores em `l0_sad`, promover `synth_canvas` fp16 (`pipelines[10]`, Completa) para `16×16` com SMEM `f16` empacotada (reduzindo halo de 3,52× para 2,06×), zerar os 4 contadores ao fim de `est_pick` eliminando 4 `cmd_fill_buffer` + 8 barreiras, e remover o `compute_barrier` duplicado em `motion.rs:3168`.
  - **Prova:** `cargo test -p rpv-nn -p rpv-vkvideo -p rpv-image-vk -p rpv` via `cpu-proof-guard.py`; `rpv-motion-bench --compare` (`QUALITY GATE: PASS`, `0` erros Vulkan com `RPV_NN_VALIDATE=1`); testes `motion_gpu` relevantes e medição quente/fria de troca de modo SDR ↔ HDR e `Básica` ↔ `Redesenhada`.
  - **Custo estimado da prova:** ~25 min.
  - **Riscos / armadilhas:** Em driver sem `pipeline_creation_cache_control`, cair exatamente no caminho com caches temporários por thread + `merge` (nunca serializar sem necessidade nem mutar `VkPipelineCache` compartilhado concorrentemente); ao zerar contadores em `est_pick`, garantir ordem de execução sem corrida entre workgroups antes do próximo passo.

- [ ] 2.6 **Fechamento da Onda 2, revisão dedicada e Marco de Instalação 2.**
  - **Mudanças e arquivos:** Revisão dedicada Vulkan/sincronização/memória no diff acumulado da Onda 2.
  - **Prova:**
    - CI CPU completo via `cpu-proof-guard.py --heavy`: `cargo fmt --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `RPV_SETUP_ALLOW_EMPTY=1 cargo check --target x86_64-pc-windows-gnu --workspace`, suítes `--lib` e `--bin` de `rpv-image`, `rpv-image-vk`, `rpv-nn`, `rpv-vkvideo` e `rpv`.
    - Provas GPU offscreen sob `RPV_NN_VALIDATE=1`: `rpv-image-production-check`, `restore_gpu`, `rpv-motion-bench --compare` (`QUALITY GATE: PASS`), AV1 Film Grain / `rpv-vkmd5`, `0` erros Vulkan.
    - Prova A/B intercalada no `hypr-isolado` (via `/home/pedro/dev/active/rpv/scripts/phase3-screen-guard.py`) comparando Marco 1 vs Marco 2 e base original vs Marco 2: 1080p/4K SDR, 4K HDR PQ→SDR, AV1 Film Grain, troca de modo, `--dump-frame` idêntico, capturas conferidas visualmente, `0` Xids.
    - Instalação atômica em `~/.local/bin/rpv` com volta salva em `target/installed-before-onda2-1612/rpv`, `scripts/warm-shader-cache.sh` completo e registro de origem, SHA-256, volta e ganhos medidos no `handoff.md`.
  - **Custo estimado da prova:** ~50 min (CI CPU + provas GPU + isolado A/B + aquecimento de shaders).
  - **Riscos / armadilhas:** Se qualquer caso em `rpv-image-production-check` ou `--dump-frame` divergir fora da tolerância 0-ULP / FP64, isolar a etapa responsável e corrigir antes do Marco 2.

---

## Decisões tomadas e descartadas

- Manter o refresh pausado sob VRR de `553791a4`: a Etapa 1.3 corta o custo de CPU por quadro a 144/165 Hz mantendo o comportamento de apresentação intacto.
- Manter `OP_FDIV` por `out_scale` no `coop_spv.rs` (Onda 3) para não alterar arredondamento `roundEven` em meios-inteiros.
- Não ativar `panic = "abort"` (Onda 6) enquanto `rpv-assrender/src/render.rs` depender de `std::panic::catch_unwind`.
- Manter `ash` com feature `"debug"` (pesa apenas 4,6 KiB no binário final).
- Preservar intactos os dois arquivos locais não commitados na raiz (`crates/rpv-vkvideo/src/motion.wgsl` e `crates/rpv-vkvideo/tests/motion_gpu.rs`), sem misturá-los com a gravação deste plano.

## Registro das etapas

- **1.0** (16/12): Base instalada conferida (`~/.local/bin/rpv` SHA-256 `2ca9b51db27f032e95d7c29dd35978d981402f39d11c35a603330f27909ab6b` = `feat/unifica-1612` `d4b0f406`), congelada em `~/.cache/espreme/rpv/20261216-ondas/rpv-base` (`cmp` idêntico). Worktree `/home/pedro/dev/worktrees/rpv-ondas-1-2` criada na branch `perf/ondas-1-2-1612` com symlink `test-data`. `cargo test -p rpv --lib`: `716 passed; 0 failed; 23 ignored`. Coleta parcial no `rpv-base` em `Mushoku S01E04` (`2560×1440`): `680 font faces discovered by cmap`, `quadro 2 levou 2863.9 ms`, `playing after 2867 ms`, `gpu new_frame=1 1.99–2.05 ms`, `overlay pack=10.354 ms`; rodada completa no `hypr-isolado` cedeu com exit `75` (outro processo utilizando o isolado), ficando o `rpv-base` preservado para o A/B intercalado no fechamento.
- **1.1** (16/12): `rpv-open` disparado antes de `EventLoop::new()`/`Gpu::new()`; `Gpu::draw_black_with_overlay` sem instanciar `Quality`/`Production` para `black_frame()`; `Video::new_deferred` + `Playback::open_with_options` (decodificador CPU preguiçoso e `VkDecoder` fora da thread de UI em aberturas subsequentes); pré-compilação de `osd.interface` em `OsdGpu::new`. Prova: `cargo test -p rpv` completo verde (`718 lib`, `78 bin`, integração sem falhas, incluindo `deferred_video_decodes_identical_first_frame_and_reports_no_device` e `deferred_video_rejects_unsupported_codec_at_open`).
- **1.2** (16/12): Cache binário em disco (`RPVFNT01` v2 com ranges de codepoints e reuso de `coverage` em instâncias variáveis) em `$XDG_CACHE_HOME/rpv/font-catalog.bin`, indexação O(1) (`by_family`, `by_full_or_ps`, `order_to_idx`) + descoberta paralela (>= 8 misses, até 4 threads) e `discover_shared`; `FontSelector::new_shared` + cache MRU no `FontManager::face_for`; `Metadata::shared_attachments` e reuso persistente de `OverlayThread` (`set_attachments` com geração) e `SubtitleWorker` (`reset()` sem zerar `subtitle_scene_id`). Prova: `cargo test -p rpv-text` (`37 passed`), `cargo test -p rpv-assrender` (`78 passed`), `cargo test -p rpv --lib` (`720 passed`) e `cargo test -p rpv --bin rpv` (`78 passed`).
- **1.3** (16/12): Separação SDR vs linear em `gpu_quality.rs`/`gpu_osd.rs` (`quality_had_osd_linear`, `has_interface_items`, `direct_2x_eligible`/`direct_encode` com `!linear_overlay`, `!self.overlay_dirty` nos 3 ramos de `hold`, `draw_interface` direto para `PRESENT_SRC_KHR` retornando `bool`); remoção de `device_wait_idle` em `Gpu::recreate` (`wait_all_fences` + `queue_wait_idle`) e reuso de `osd.spare` em `osd.interface`; atlas OSD compactado 4× em strips (`1 B/px` para glifos/ícones em `rpv-text`, `ui/draw.rs`, `osd.wgsl` + cache em `Picture::scaled`); corte de alocações a 165 Hz (`StateKey` em `stats.rs`/`main.rs`, `sub_style::find` direto/condicional); `video.wgsl` com `if/else` em `packed`. Prova: `cargo test -p rpv-text` (`37 passed`), `cargo test -p rpv --lib` (`721 passed`) e `cargo test -p rpv --bin rpv` (`78 passed`), incluindo `packed_atlas_merge_preserves_glyph_icon_and_picture_addressing`.
