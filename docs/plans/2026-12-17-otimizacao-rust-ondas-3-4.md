# Otimização Geral em Rust Puro Sem Perda de Qualidade — Ondas 3 e 4

Objetivo: Acelerar os motores neurais (`rpv-nn` Tensor Cores, RIFE e fallback universal sem Tensor Cores) na Onda 3 e otimizar legendas, UI/texto, áudio (DSP, resampler, decodificadores e callback RT) e capas (`rpv-still`) na Onda 4, em Rust, WGSL e SPIR-V próprios com perda zero de qualidade visual ou sonora.

## Contratos

- **Base instalada oficial:** `~/.local/bin/rpv` SHA-256 `be9f3e319bf73b82eb449d4f9f7c78d314b90b0e9e5bc1c860246239ee902919` (`integra/onda2-stroke-still-1612` `ee1032ea` = merge `495cbc0e`, `RPV_VERSION=0.2.1`, contendo Ondas 1–2, créditos sem tremor, 3 instantes por pose e passo `close` no RIFE; base inicial `c70b6610` atualizada durante a Onda 3 e mesclada antes do Marco 3).
- **Isolamento:** worktree `/home/pedro/dev/worktrees/rpv-ondas-3-4` (ramo `perf/ondas-3-4-1612`) com symlink para `test-data` do checkout principal; diretório `target` exclusivo via `scripts/cpu-proof-guard.py`.
- **100% próprio e zero perda de qualidade:** apenas Rust, WGSL e SPIR-V próprios; zero dependências externas novas (`miniz_oxide = "0.8"` já existe no workspace); pesos `.rpvnn` e `crates/rpv-nn/models.sha256` (`4/4 SUCESSO`) intocados; saída bit-exata / 0-ULP / dentro do oráculo (`camflow-equal`, `rife_fused...zero_ulp`, `bokurano-opening.pixels.sha256` 253/253, `raster_libass`, `rpv-resample` `quality`/`soxr`, FFmpeg bit-exact e `rpv-still`).
- **A/B individual na Onda 3:** cada sub-otimização em `coop_spv.rs` ou `rife` entra apenas se vencer em GPU quente + após 2 s ociosa com 0 divergência na saída e 0 achados Vulkan sob `RPV_NN_VALIDATE=1`; empates e regressões são revertidos na hora.
- **Guardas obrigatórios:** CPU via `python3 scripts/cpu-proof-guard.py --heavy -- <cmd>` (no worktree); GPU offscreen via `python3 scripts/phase7-offscreen-guard.py -- <cmd>` (nunca aninhado dentro do guarda CPU); player completo no `hypr-isolado` via `/home/pedro/dev/active/rpv/scripts/phase3-screen-guard.py <cmd>` usando cópia em bytes fora de `~/.local/bin/rpv`. Parar em qualquer `Xid`; saída 75 = aguardar e repetir. Sem `push` nem PR até `"publica agora"`.
- **Marcos de instalação:** Marco 3 ao fechar a Onda 3 (`target/installed-before-onda3-1612/rpv`) e Marco 4 ao fechar a Onda 4 (`target/installed-before-onda4-1612/rpv`), sempre com cópia atômica, `scripts/warm-shader-cache.sh` e registro no `handoff.md`.

## Etapas

### Onda 3 — Motores Neurais (`rpv-nn` + `motion.rs`)

- [x] 3.0 **Criar worktree isolada, registrar base e capturar linha de base neural.**
  - **Escopo:** Confirmar `sha256sum ~/.local/bin/rpv`, criar `/home/pedro/dev/worktrees/rpv-ondas-3-4` (`perf/ondas-3-4-1612` sobre `c70b6610`), congelar `/tmp/rpv-ondas-3-4-bench/rpv-base-c70b6610`, compilar `rpv-nn-check` e `rpv-motion-bench` e capturar tempos quentes e após 2 s ociosa (`restore1x`, `restore2x`, `camflow-time` 1080p/4K e `rife-pair` 1080p) em COOP e `RPV_NN_NO_COOP=1`, mais `camflow-equal` e testes RIFE 0-ULP.
  - **Prova:** Base registrada sob `RPV_NN_VALIDATE=1` (`0` achados), `models.sha256` `4/4 SUCESSO`, `camflow-equal` `3/3` pass (COOP/`NO_COOP`) e `7/7` testes `rpv-nn-check --ignored` ok. Base medida: `restore1x` 720p COOP `0.843 ms` (`0.844 ms` idle) / `NO_COOP` `1.450 ms` (`2.842 ms` idle); `restore2x` 720p COOP `1.250 ms` (`3.387 ms` idle) / `NO_COOP` `3.598 ms` (`9.941 ms` idle); `CamFlow` 1080p COOP `0.771 ms` (`0.786 ms` idle) / `NO_COOP` `1.228 ms` (`1.230 ms` idle); `CamFlow` 4K COOP `0.784 ms` (`0.784 ms` idle) / `NO_COOP` `1.241 ms` (`1.241 ms` idle); `RIFE` 1080p COOP `3.456 ms`/par / `NO_COOP` `6.575 ms`/par.
  - **Custo estimado:** ~20 min.
  - **Riscos:** Worktree sem symlink `test-data` ou GPU ocupada (`< 25%` exigido).

- [x] 3.1 **Tensor Cores: aliasing de SMEM, `vec4`, bancos exatos, double-buffering `stride==1` e micro-ajustes (`coop_spv.rs`).**
  - **Escopo:** Unificar `wg_c`/`wg_a` em 1 `OpVariable Workgroup` `array<vec4<u32>>` (inserindo barreira `Workgroup` antes do epílogo quando `k_chunks == 1`), vetorizar `wg_a` (`STS.128`), `wg_c` (`LDS.128`) e `v_wts` (`vec4`), aplicar padding exato de bancos (`wpc = 12` em `stride == 1`; testado e revertido `wpc = 10` em `stride == 2`), ativar `wg_a[2]` somente em `stride == 1 && k_chunks >= 2`, fazer hoist/unroll de `c1` (`<= 4`) em `Shuffle2xAdd`, usar `OpBitFieldInsert` (`201`) no pack INT8 e ler `h` via `wg_a` não-aliased em `Epi::Res|ResL` (`k_chunks == 1`), preservando `OP_FDIV` IEEE-754 intacto.
  - **Prova:** Todos os itens aceitos passaram `spirv-val` (`3/3`), `camflow-equal` (`3/3`), `rpv_nn_check --ignored` (`7/7`), `block0`/`restore1x`/`restore2x` `max_abs = 0.0` e `0` achados Vulkan sob `RPV_NN_VALIDATE=1`. Ganhos acumulados em 3.1 sobre 3.0: `restore1x` `0.843 -> 0.833 ms`, `restore2x` `1.250 -> 1.228 ms`, `CamFlow 1080p` `0.771 -> 0.744 ms`, `CamFlow 4K` `0.784 -> 0.759 ms`, `RIFE 1080p` `3.456 -> 3.293 ms`/par.
  - **Custo estimado:** ~35 min.
  - **Riscos:** Falha de `spirv-val` no aliasing de ponteiro `i32`/`u32` (fallback: `array<vec4<i32>>` + `OP_BITCAST`); nunca usar `wpc = 12` nem `wg_a[2]` em `stride == 2`.

- [x] 3.2 **Tensor Cores: epílogo `STG.E.128` coalescido (testado/revertido), `tile_n` exato, fim de ociosidade de ondas e barreira redundante (`coop_spv.rs`, `exec.rs`, `motion.rs`).**
  - **Escopo:** Testados `stage_pdst_v4` (`3.2a1`) e `stage_cout24` (`3.2a2`) para epílogo via SMEM e revertidos por regressão medida em GPU; adotado `tile_n = 48` para `cout ∈ {48, 80, 208}` (`a92e0193`, superando `16`/`32`/`64`), adicionado `grid_hint = 4` `(16, 8, 64)` em `stride == 1` quando `!ow.is_multiple_of(32) && ow.is_multiple_of(16) && gz <= 2` ou `gx*gy*gz < 320` (`1326b2a0`, superando `(16, 4, 64)`), e removida `compute_barrier` redundante em `motion.rs:3490`.
  - **Prova:** `coop_spv` `3/3` (`spirv-val`), `rpv_nn_check --ignored` `7/7`, `camflow-equal` `3/3`, `r1x`/`r2x`/`b4` `0`-diff, `6/6` testes `motion_gpu` CamFlow sob `RPV_NN_VALIDATE=1` + `VK_LAYER_KHRONOS_validation` (`0` achados de sync). Ganhos sobre `3.1`: `RIFE 1080p` `3.2929 -> 3.2458 ms` (`block2.0 0.0256 -> 0.0205`, `b3.res 0.0276 -> 0.0256`, `block3.28 0.0840 -> 0.0748`, `block4.28 0.0860 -> 0.0758`), `CamFlow 1080p` `0.744 -> 0.742 ms`, `4K` `0.759 -> 0.757 ms`, `restore2x` `1.228 -> 1.225 ms`.
  - **Custo estimado:** ~30 min.
  - **Riscos:** Pressão de registradores no epílogo se `n` deixar de ser o laço externo; nunca ativar `(16, 8, 64)` em `stride == 2`.

- [x] 3.3 **RIFE completo 0-ULP sobre `c70b6610` / `ee1032ea` (`rife.rs`, `rife_wgsl.rs`, `build.rs`, `tests.rs`).**
  - **Escopo:** Corrigido `preload_block` SMEM OOB (`a8523956`), mantido SPIR-V 1.6 condicional em `build.rs` (`fcc4cfff`; `pack4xI8` em `rife_wgsl::pk` revertido por regressão em `input3`), ativado `prepare_pad32` + `STG.E.128` + `corners` compartilhado (`46e0e2da`), fundido `colour_yuv + head.0` em SMEM `33×17` (`2da9a50e`, `colour_yuv_head0`), mesclada a base atualizada `ee1032ea` com passo `close` (`b529ebaa`), mantidos `(p0_self, p1_self)` em registradores + carga de borda `diff_tile` em `final`/`final_420` (`145fb9ad`), alargado `final_420` para WG `16×8` (`9de06564`) e compactado `fit` (`warps` `li < 16u` + reduções de linha `li < 8u`).
  - **Prova:** `cargo test -p rpv-nn --lib` (`58/58`), `RPV_NN_VALIDATE=1 rpv-nn-check -- --ignored --test-threads=1` (`8/8` incl. `rife_close_pass_fills_holes_like_the_cpu` e `rife_fused_frame_in_out_and_pruned_block4_match_unfused_zero_ulp`), `0`-diff vs `rife_ref_ee1032ea.f32` (COOP e `RPV_NN_NO_COOP=1`) e `0`-diff nos mapas `fit`/`hold`. Ganhos sobre `ee1032ea` (`b529ebaa`): RIFE 1080p não-fundido `3.2135 -> 3.1612 ms`, fundido (`+close`) `3.1040 -> 3.0578 ms` (`colour_yuv + head.0` `0.1186 -> 0.0636 ms`, `fit` `0.2949 -> 0.2580 ms`, `final_420` `0.2673 -> 0.2519 ms`).
  - **Custo estimado:** ~30 min.
  - **Riscos:** Manter intactos `PUSH_BYTES = 44`, `mix4(a, b, p.t)` e caminho não fundido; isentar `colour_yuv_head0` da asserção `!source.contains("fma")` em `tests.rs`.

- [ ] 3.4 **Bordas na RTX 3080 Ti e fallback universal `NO_COOP` (`variants.txt`, `variant.rs`, `exec.rs`, `tests.rs`).**
  - **Escopo:** Adicionar `p2` em `3 32 3 f prelu` (`restore2x conv1`), relaxar `pixel_load` em `wgsl_px` para `tile && k == 3 && matches!(cin, 16 | 24 | 32)` (cobrindo `restore1x tail57` e `NO_COOP` `ResL`/`Lrelu`) e vetorizar `wts`; implementar tiling SMEM `cq_tile` (`SMEM <= 32 KiB`), `px = 2/4` e cargas `vec4<u32>` em `variant.rs`/`variants.txt` para `split > 0`, `stride == 2`, `k == 2` e `Shuffle2xAdd` (`32/64→12`), atualizando os 3 testes acoplados ao texto WGSL. Manter `RPV_NN_FUSE2` desligado e não mover `AddY` para TC.
  - **Prova:** `cargo test -p rpv-nn --lib`, `listed_network_files_run_every_convolution_in_a_variant`, paridade + tempos em COOP e `RPV_NN_NO_COOP=1`, `RPV_TEST_NO_INT8=1`, sob `RPV_NN_VALIDATE=1`.
  - **Custo estimado:** ~35 min.
  - **Riscos:** Nunca ativar `p2`/`p4` em formas cujo WGSL ainda não divide por `key.px` (`exec.rs:985`).

- [ ] 3.5 **Fechamento da Onda 3, revisão Vulkan, A/B no `hypr-isolado` e Marco de Instalação 3.**
  - **Escopo:** Revisão dedicada Vulkan/SPIR-V/concorrência no diff da Onda 3, CI CPU completo (`fmt`, `clippy -D warnings`, check Windows, suíte `rpv-nn`/`rpv-image-vk`/`rpv-vkvideo`/`rpv`, build release `RPV_VERSION=0.2.1`), provas GPU cross-crate (`restore`, `motion_gpu`, `rpv-motion-bench --quick`), `models.sha256`, A/B intercalado no `hypr-isolado` contra `/tmp/rpv-ondas-3-4-bench/rpv-base-c70b6610` com conferência visual em `.preview/onda3-marco3/`, instalação atômica em `~/.local/bin/rpv` (volta em `target/installed-before-onda3-1612/rpv`), `scripts/warm-shader-cache.sh`, registro no `handoff.md` e cópia congelada `rpv-marco3`.
  - **Prova:** Todos os portões acima verdes com `0` Xids e `0` achados Vulkan.
  - **Custo estimado:** ~45 min.

---

### Onda 4 — Legendas, UI/Texto, Áudio e Capas (`rpv-still`)

- [ ] 4.0 **Capturar linha de base de Legendas, UI/Texto, Áudio e Capas sobre o Marco 3.**
  - **Escopo:** Medir via `cpu-proof-guard.py --heavy` os tempos de `bokurano_opening_libass_and_exact_pixels`, `RPV_RASTER_QUICK=1 raster_libass`, benchmarks `performance` de `rpv-resample`, `rpv-aac`, `rpv-vorbis`, `rpv-opus`, `rpv-ac3`, `rpv-flac`, mais medições release de `rpv-dsp`, `rpv-dts`, `rpv-mp3`, `rpv-still` e `Font::layout`/ponte estática.
  - **Prova:** Logs gravados em `~/.cache/espreme/rpv/20261217/onda4/base/`.
  - **Custo estimado:** ~20 min.

- [ ] 4.1 **Ponte de legendas, `rpv-text` (OSD/UI) e parser/layout ASS (`rich_subtitle.rs`, `main.rs`, `sub_style.rs`, `rpv-assrender`, `rpv-text`, `rpv-ass`).**
  - **Escopo:** Expor validade estática em `Renderer` para `SubtitleWorker` saltar `cursor = until` sem girar a 166 Hz, pular wakeups cobertos em `main.rs`, remover clone duplo de `Vec<Image>`, usar `has_bitmaps` + busca binária e poupar `Arc` em `lift_above`; eliminar $O(N^2)$–$O(N^3)$ e `parse_script` por pacote na thread de apresentação (`sub_style.rs` via `HashMap` + header cacheado + `Arc<[Cue]>`); indexar `event_cache`/`settled_cache` por `read_order` para `sync_events` não limpar cache ativo, detectar platôs estáticos de `\fad`/`\move`/`\t`, trocar `last_layout` por `bool`, eliminar 4× `String`/char em `build_chars`/`face_for`, trocar 6 `HashMap<usize, _>` por `Vec` e `TimeIndex` na stack; cachear `ShaperData`/`ShaperInstance` em `rpv_text::Font`, reciclar `UnicodeBuffer` (`GlyphBuffer::clear()`), pré-computar métricas em `FaceShaper`, acelerar rasterizador de UI e reusar `Arc<[u8]>` em `catalog.rs`; pré-compilar `Format:` em `rpv-ass`, `args` na stack e dispatch por 1º byte em `TAG_NAMES` + evitar `ass_text()` ocioso.
  - **Prova:** `cargo test -p rpv-ass -p rpv-text -p rpv-assrender -p rpv --lib`, `layout_libass`, `raster_libass` e `bokurano_opening_libass_and_exact_pixels` (253/253 SHA-256 exato).
  - **Custo estimado:** ~30 min.

- [ ] 4.2 **`Mask::crop`, fim de cópias duplas, blur 100% bit-exact, caches LRU, bitmap subs e desenho GPU instanciado.**
  - **Escopo:** Fast-path de identidade em `Mask::crop`; migrar armazenamento de bitmaps para `Arc<Vec<u8>>` com mutação in-place (`Arc::get_mut`) e cópia em bloco quando `stride == row`; criar pool dedicado de blur separado do `ThreadPool` principal (zero deadlock / sobre-subscrição) com strip-tiling em registradores na ordem exata `0..2r+1` sem FMA nem dobramento simétrico em `convolve_axis`, ring buffer de 3 linhas em `be_blur` e laços constantes sem `weights` `Vec` em `expand_axis`/`shrink_axis`; chunking em `parallel_run` preservando `catch_unwind`; LRU + teto em bytes em todos os caches (incl. `clip_cache`); otimizar stroker/rasterizador (`atan2` condicional + `sin_cos()`, `offset` in-place, `transform_and_flatten`, cache `matrix`, scratch `thread_local!`, `sqrt`, `first == last`) validando 253/253 em `bokurano`; cache RLE em fades PGS + PGS/VobSub/DVBSub sem clones extras; trocar `wait_idle` por `wait_all_fences` e `draw_subtitles` em `gpu_subtitle.rs`/`subtitle.wgsl` por 1 `cmd_draw` instanciado com SSBO `FRAMES_IN_FLIGHT`.
  - **Prova:** suítes de legendas + `gpu_subtitle`, `bokurano` 253/253 SHA-256 exato, `RPV_RASTER_QUICK=1 raster_libass`, oráculos PGS/VobSub/DVBSub, teste de estresse paralelo sem deadlock e `RPV_NN_VALIDATE=1` (`0` achados).
  - **Custo estimado:** ~30 min.
  - **Riscos:** Qualquer mudança numérica que quebre 1 LSB do SHA-256 de `bokurano` é revertida na hora.

- [ ] 4.3 **Áudio DSP (`rpv-dsp`) e transformadas rápidas em `rpv-dts` e `rpv-mp3` (100% Rust safe).**
  - **Escopo:** `rpv-dsp`: `Fft` iterativo mixed-radix 2/3/4/5 no lugar de `fft_rec`, `HalfImdct` via 1× `Fft(n/2)` (modelo `rpv-ac3`) preservando escala `1/(n*32768)`, e `Imdct` via `Fft(block/4)` com fallback `block % 4 != 0`; `rpv-dts`: trocar `Imdct32`/`Imdct64` $O(N^2)$ do core float por FFT 16/32 pts (mantendo `fixed.rs` intocado), hoist dos 28 planos e `xll` + `Cow` em `normalize()`; `rpv-mp3`: IMDCT 36/12 fatorado (Lee) + DCT-II 32 pts em borboleta + eliminar clones de `Granule` e alocações de `buffer`/`pcm`.
  - **Prova:** `cargo test -p rpv-dsp -p rpv-aac -p rpv-vorbis -p rpv-opus -p rpv-wma -p rpv-dts -p rpv-mp3`, oráculos FFmpeg (incl. DTS XLL bit-exact) e benchmarks contra 4.0.
  - **Custo estimado:** ~25 min.

- [ ] 4.4 **Áudio Runtime RT-safe (`audio.rs`), `rpv-resample` e demais decodificadores.**
  - **Escopo:** `rpv-resample`: tabela polifásica exata no regime nominal `scale == 1.0` (`L <= 512`), tabela 2048-phase sob demanda com pré-interpolação única por quadro (`>= 2` canais) e teste click-free `< -110 dB`, cache global `Arc<Kernel>` e fast-paths em `remix.rs`; `audio.rs` + `playback_audio.rs`: pré-alocar `s.samples` e scratch de `tail` (zero alloc sob `Mutex`), cópia em bloco `as_slices()` + fast-path `gain == 1.0` em `fill()`, passthrough 1-lock zero-cópia extra e coalescência de blocos contíguos em `push()` (TrueHD); corte de alocações e gargalos quentes em `rpv-opus`, `rpv-aac`, `rpv-vorbis` (incl. LUT Huffman 8–9 bits), `rpv-flac` (leitor `u64` + LUT CRC-16 + scratch), `rpv-ac3` e `rpv-truehd`.
  - **Prova:** `rpv-resample` (`quality`, `soxr`), `rpv --lib audio`, oráculos bit-exact (`rpv-truehd`, `rpv-flac`, `rpv-dts` XLL) e FFmpeg (`opus`, `aac`, `vorbis`, `ac3`) + benchmarks vs 4.0.
  - **Custo estimado:** ~30 min.

- [ ] 4.5 **Capas na Home (`crates/rpv-still`).**
  - **Escopo:** `shrink` row-major fundido; JPEG IDCT inteiro rápido (Loeffler/AAN) + `>> 4` em 4:2:0 + eliminação de clones em `decode_raw`/`upsample`; PNG com `miniz_oxide::inflate::core::decompress` (`TINFL_FLAG_IGNORE_ADLER32`, já no workspace, preservando `damaged_at` em truncados e `pub mod inflate`), filtros sem branches internos, `split_at_mut` sem `previous.copy_from_slice` e fast-paths por linha `RGBA8`/`RGB8`.
  - **Prova:** `cargo test -p rpv-still` (PNGs byte-exatos, JPEGs `max <= 2/3` e `PSNR >= 45 dB`, `mutation`) + `playback_still_tests` + microbench vs 4.0.
  - **Custo estimado:** ~15 min.

- [ ] 4.6 **Fechamento da Onda 4, revisão RT/Vulkan, prova no `hypr-isolado` e Marco de Instalação 4.**
  - **Escopo:** Revisão dedicada de concorrência/RT/Vulkan no diff da Onda 4, CI CPU completo (`fmt`, `clippy -D warnings`, check Windows, suíte completa, `bokurano` 253/253, `RPV_RASTER_QUICK=1 raster_libass`, oráculos de áudio e `rpv-still`, build release `RPV_VERSION=0.2.1`), comparativo final de benchmarks, prova completa no `hypr-isolado` com conferência visual em `.preview/onda4-marco4/`, instalação atômica em `~/.local/bin/rpv` (volta em `target/installed-before-onda4-1612/rpv`), `scripts/warm-shader-cache.sh` e atualização final do `handoff.md`.
  - **Prova:** Todos os portões verdes, `0` Xids e `0` achados Vulkan.
  - **Custo estimado:** ~40 min.

## Decisões tomadas e descartadas

- **Descartado na Onda 3 (`RPV_NN_FUSE2` e `AddY` em TC):** `RPV_NN_FUSE2` piora o roofline de `restore2x` na RTX 3080 Ti (+33,3% MMAs no tile `30×8` sobre passa de banda não-fundida + spill/ocupância); portar `24→3 AddY` para Tensor Cores desperdiçaria 93,75% da matriz 16×16.
- **Descartado na Onda 3 (`wpc = 12` e `wg_a[2]`/`(16,8,64)` em `stride == 2` + `wpc = 10` com `vec2<u32>` em `stride == 2`):** `wpc = 12` e `wg_a[2]`/`(16,8,64)` derrubam ocupância em `stride == 2`; no A/B empírico da etapa 3.1b, `a_wpc = 10` (`array<vec2<u32>>`, `STS.64`/`LDS.64`) manteve paridade `0.0` em `block4`, mas regrediu `RIFE` (`3.374 -> 3.392 ms`), `block3.0` (`0.0584 -> 0.0696 ms`) e `block4.0` (`0.1792 -> 0.1997 ms`), portanto revertido em favor de `wpc = 8` (`STS.128`/`LDS.128`) em `stride == 2`.
- **Descartado na Onda 3 (`3.2a` staging de epílogo em SMEM: `stage_pdst_v4` e `stage_cout24`):** ambas passaram paridade `0.0` e `RPV_NN_VALIDATE=1`, mas regrediram o A/B em GPU: `stage_pdst_v4` (`3.2a1`, `STG.E.128` via SMEM para `oq % 4 == 0`) piorou `restore2x` (`1.228 -> 1.278 ms`), `RIFE` (`3.293 -> 3.330 ms`) e `CamFlow` (`0.744 -> 0.749 ms`) por reduzir lanes ativas pela metade e adicionar barreira de subgrupo em escritas já coalescentes; `stage_cout24` (`3.2a2`, staging `n=0..2` + dreno `3 x u32` para `cout == 24`) piorou `restore1x` (`0.833 -> 0.939 ms`, `step6 24->24` `0.105 -> 0.123 ms`) pelo custo das barreiras e loops de SMEM. Mantido o epílogo direto (`STG.E.32`) da base `442c9cb8`.
- **Descartado na Onda 3 (`3.2b` variantes perdedoras de tile em GPU):** em `cout ∈ {80, 208}`, `tile_n = 16` e `tile_n = 32` regrediram `block4.28` no RIFE (`0.0860 -> 0.1137 ms` e `0.0973 ms`) pelo excesso de re-leituras de `A` (`gz=13`/`7`), enquanto `tile_n = 48` (`gz=5`/`2`) venceu em tudo (`RIFE 3.2929 -> 3.2756 ms`, `block2.0 0.0256 -> 0.0205 ms`, `block3.28 0.0840 -> 0.0748 ms`, `block4.28 0.0860 -> 0.0758 ms`); em `grid_hint = 4` (`stride == 1`, `ow = 240`), `(16, 4, 64)` regrediu RIFE para `3.3185 ms` (`b3.res 0.0276 -> 0.0338 ms`) contra `3.2458 ms` do vencedor `(16, 8, 64)` (`b3.res -> 0.0256 ms`).
- **Descartado na Onda 4 (dobramento simétrico `(-k, +k)` e FMA em `convolve_axis`):** mudam arredondamento `f32` em bordas `127.5` e quebram `bokurano-opening.pixels.sha256`; substituídos por strip-tiling em registradores na ordem exata `0..2r+1` sem FMA.
- **Adotado na Onda 4 (`map_rows_parallel` em pool próprio):** evita deadlock e sobre-subscrição quando chamado de dentro dos workers de `ThreadPool`.
- **Descartado na Onda 3 (`3.3a` `pack4xI8` em `rife_wgsl::pk`):** manteve `0`-diff vs `rife_ref_fixed.f32` e `7/7` RIFE 0-ULP, mas regrediu o passo `input3` (`0.4465 -> 0.4598 ms`) e o par (`3.2592 -> 3.2735 ms` sobre a base pós-fix `a8523956`); mantidos os shifts em `pk()` e apenas o suporte condicional a SPIR-V `1.6` em `build.rs`.
- **Descartado na Onda 3 (`3.3b-ref` remoção de `FlowM`/`Pf` e escopos em `input1..4`):** manteve `0`-diff em COOP e `NO_COOP` (`input1` `-0.0061 ms`, `input3` `-0.0164 ms`), mas `input2` oscilou `+0.0174 ms`, deixando o total empatado/pior no não-fundido (`3.1896 -> 3.1915 ms`) e no fundido (`3.0885 -> 3.104 ms`); mantida a versão `46e0e2da`.
- **Descartado na Onda 3 (`3.4a` `l` / tile SMEM em `wgsl_first` `3->24` e `3->32`):** com `p2` sem `l`, `3 32 3 f prelu p2` venceu em COOP (`1.230 -> 1.224 ms`, idle `6.475 -> 3.871 ms`, passo 0 `0.163 -> 0.160 ms`) e `NO_COOP` (`3.288 -> 3.285 ms`, idle `13.131 -> 12.708 ms`), `0`-diff e `0` achados `RPV_NN_VALIDATE=1`; adicionar `l` regrediu ambos (`restore2x` `1.224 -> 1.256 ms`, `restore1x` `0.835 -> 0.854 ms`), mantido apenas `p2`.
