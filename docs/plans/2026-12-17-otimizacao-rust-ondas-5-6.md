# Otimização Geral em Rust Puro Sem Perda de Qualidade — Ondas 5 e 6

Objetivo: Acelerar os 8 demuxers de contêiner, I/O comum e todos os decodificadores de vídeo por CPU (4 principais e 7 secundários) na Onda 5, e reduzir o executável/pacotes em ~4,1 MB com perfil `[profile.dist]` + LTO na Onda 6, em Rust, WGSL e SPIR-V próprios com perda zero de qualidade.

## Contratos

- **Base instalada oficial:** `~/.local/bin/rpv` SHA-256 `d392582e12a5edd854de75b7d4549e5fb79c9119c1d7b94a2a2f13c964314601` (`v0.3.0`, ramo `perf/ondas-3-4-1612` código `ba3d623a`, `HEAD` `b1e58f3e`). Antes dos Marcos 5 e 6, conferir `sha256sum ~/.local/bin/rpv` e `/home/pedro/dev/active/rpv/handoff.md`; se outro ramo tiver sido instalado no intervalo, parar e mesclar antes de sobrescrever.
- **Isolamento:** worktree `/home/pedro/dev/worktrees/rpv-ondas-5-6` (ramo `perf/ondas-5-6-1712`) com symlink para `test-data` do checkout principal; alvo Cargo exclusivo via `scripts/cpu-proof-guard.py`.
- **100% próprio, zero dependências novas e saída bit-exata:** zero crates, decodificadores ou modelos de terceiros (`miniz_oxide = "0.8"` já existe no `Cargo.lock`); toda otimização de decodificador mantém `framemd5` e conformidade bit a bit idênticos entre `1`/`4`/`8` threads e entre caminho escalar e AVX2; toda alteração em demuxer mantém comportamento íntegro em arquivos truncados/corrompidos (classe inteira e `mutation_smoke`).
- **Política de `unsafe` para AVX2 (aprovada pelo Pedro):** trocar a raiz do crate de `#![forbid(unsafe_code)]` para `#![deny(unsafe_code)]`, confinar todos os intrínsecos `unsafe` em um único `src/simd.rs` (`#![allow(unsafe_code)]`) com comentário `// SAFETY:` de uma linha por bloco, despacho em runtime via `OnceLock<bool>` + `std::arch::is_x86_feature_detected!("avx2")`, chave de desligamento `RPV_<CODEC>_SIMD=0` preservando fallback escalar portátil, sem `target-cpu` nem `#[inline]` cruzando fronteira `#[target_feature(enable = "avx2")]`.
- **Unwinding obrigatório (`panic = "unwind"`):** nunca ativar `panic = "abort"`, pois 5 módulos de produção (`rpv-assrender`, `rpv-core::pool`, `rpv-hevcsw`, `rpv-image-vk` e `rpv/src/interp.rs`) isolam pânicos em runtime.
- **Guardas obrigatórios:** CPU via `python3 scripts/cpu-proof-guard.py --heavy -- <cmd>` (no worktree); GPU offscreen via `python3 scripts/phase7-offscreen-guard.py -- <cmd>` (nunca aninhado dentro do guarda CPU); ritmo completo no `hypr-isolado` via `/home/pedro/dev/active/rpv/scripts/phase3-screen-guard.py <cmd>` usando cópia fora de `~/.local/bin/rpv`; capturas visuais no `hypr-isolado` e `scripts/warm-shader-cache.sh` após checar player, trava, Xid e carga de GPU `< 25%`. Saída `75` = aguardar e repetir; qualquer `Xid` interrompe. Sem `push` nem PR até `"publica agora"`.
- **Marcos de instalação:** Marco 5 ao fechar a Onda 5 (`target/installed-before-onda5-1712/rpv`) e Marco 6 ao fechar a Onda 6 (`target/installed-before-onda6-1712/rpv`), sempre com cópia atômica, `scripts/warm-shader-cache.sh` e registro no `handoff.md`.

## Etapas

### Onda 5 — Demuxers, I/O Comum e Decodificadores de Vídeo por CPU

- [x] 5.0 **Congelar worktree e capturar linha de base completa (CPU, demuxers e secundários).**
  - **Escopo:** Criar `/home/pedro/dev/worktrees/rpv-ondas-5-6` (`perf/ondas-5-6-1712` sobre `b1e58f3e`) com symlink `test-data`, salvar plano e medir linha de base em `/tmp/rpv-ondas-5-6-bench/baseline/` via `cpu-proof-guard.py --heavy`: throughput e busca vs FFmpeg nos 4 codecs principais (`rpv-hevcsw`, `rpv-av1sw`, `rpv-vp9sw`, `rpv-h264sw` em 1 e 4 threads), abertura/busca/RSS de pico nos demuxers (`mkv-open` com fontes embutidas, lookback reverso TS, Ogg contínuo/encadeado, MP4, FLV) e `framemd5` + tempo de referência dos 7 decodificadores secundários.
  - **Prova:** Linha de base reproduzível gravada em `/tmp/rpv-ondas-5-6-bench/baseline/` com `0` falhas:
    - `rpv` vs FFmpeg (5 s, `native` / `ffmpeg` fps): HEVC 1080p `24,61` / `165,93` · AV1 1080p `39,76` / `274,96` · VP9 1080p `25,12` / `335,86` · H.264 8b 1080p `101,50` / `326,45` · H.264 Hi10p 1080p `127,07` / `238,29` · ProRes `44,77` / `191,06` · DNxHD `64,14` / `309,27` · VP8 `19,58` / `502,13` · MPEG-2 `56,30` / `533,22` · MPEG-4 `85,16` / `713,55` · Theora 720p `339,04` / `1455,57` · VC-1 CIF `958,05` / `9361,09`.
    - MT por crate (1T / 4T): HEVC `16,2` / `15,0 fps` · AV1 `13,36` / `46,58 fps` · VP9 full BBB `22,09` / `23,97 fps` · H.264 Hi10p `36,44` / `111,85 fps`.
    - Demuxers: TS `8,03 ms` open / `563,16 ms` (5 buscas) · Ogg `14,36 ms` open / `11,46 ms` (5 buscas) · MP4 10k `0,33 ms` open · FLV `0,05 ms` open / `1,97 ms` (5 buscas) · MKV Bokurano (`52` anexos, `8,17 MB`): `9,56 ms` open (`5,1 ms` em `mkv-open`, `0,40 s` `--all`, RSS pico `13.224 KB`).
  - **Custo estimado:** ~20 min.
  - **Riscos:** Amostras grandes ausentes em `test-data` resolvidas com clipes determinísticos do FFmpeg em `/tmp/rpv-ondas-5-6-bench/`.

- [x] 5.1 **I/O compartilhado (`rpv-core::container::Input`) e toda a classe dos 8 demuxers (`mkv`, `ts`, `ogg`, `mp4`, `flv`, `asf`, `ps`, `avi`).**
  - **Escopo:** Introduzir `read_slice`, `read_exact_array`, `read_into`, leitura sem cópia sobre `Memory` e janela alinhada para varredura reversa + menos `lseek` em `rpv-core/src/container.rs` (preservando `#![forbid(unsafe_code)]`, limites `MAX_ELEMENT`/EOF e Linux+Windows); eliminar busca reversa ~1.394× por pacote e `Pes.data`/`start_codes`/`probe_pass` em `rpv-ts`; reduzir anexos MKV de 5 cópias para 1 (`Arc<[u8]>` + leitura só de `FileData` `0x465c`), pular `Void`/`CRC-32` antes de `read`, eliminar dupla cópia de `SimpleBlock` e buscar `Cues` com `partition_point` em `rpv-mkv`; fast-path início+fim em `rpv-ogg` para Ogg não-encadeado (mantendo fallback integral no encadeado/ambíguo), `read_page` sem alocação de 65 KB + CRC streaming e correção da busca de quadro-chave em Ogg+VP8; streamar tabelas `ChunksExact` + `header()` em stack + cache `next_micros` em `rpv-mp4`; respeitar `onMetaData` validado + cópia única em `rpv-flv`; remover `Reader` duplicado e `.to_vec()` descartável em `rpv-asf` e `rpv-ps`; `read_exact_array::<8>` em `rpv-avi`.
  - **Prova:** Todos os testes dos 8 demuxers + `rpv-core` + `rpv-assrender` (`80/80`) + `rpv --lib playback` (`171/171`) + `chained_ogg_matches_ffmpeg_per_link` (`1/1`) verdes e `cargo check -p rpv --examples --tests` limpo. Comparativo A/B no mesmo cache (`demux_probe` 5.0 → `demux_probe_51` 5.1): TS `open` `14,97→5,40 ms` / `seek5` `821,28→2,72 ms` (`302×`) · OGG `open` `17,40→0,33 ms` (`52×`) / `seek5` `13,66→15,63 ms` (equivalente: `11,07 ms` na bateria) · MP4 `open` `1,00→0,39 ms` (`2,5×`) · FLV `open` `0,08→0,09 ms` / `seek5` `4,73→2,58 ms` · MKV Bokurano `open` `8,60→7,30 ms` / RSS pico `13.224→12.972 KB` (sem cópia extra nos 52 anexos via `Arc<[u8]>`).
  - **Custo estimado:** ~1 sessão.
  - **Riscos:** Regressão em segmentos MKV de tamanho desconhecido, Ogg encadeado com serial reutilizado, `onMetaData` FLV inválido ou wrap de 33 bits no TS; todos cobertos por testes específicos.

- [ ] 5.2 **`rpv-hevcsw`: otimização em Rust seguro + AVX2 (`simd.rs`) + paralelismo WPP e tiles.**
  - **Escopo:** Fase segura: arrancar `thread_local!` por bin CABAC, chamadas `std::env::var` e `debug_flag!` dos laços quentes; reservatório CABAC 32/64-bit; remover ambos os `self.frame.clone()` incondicionais em `finish()` (preservando PCM/lossless só nos blocos reais, inclusive 4:2:2/4:4:4, e anel/plano para SAO apenas quando ativo); tabelas `const` em `parse_coeff` e stack em `references`/`intra.rs`; copiar `luma_res` só quando `cross_component_prediction_enabled_flag != 0`; transformada borboleta + atalho DC-only em `transform.rs`; corrigir linhas 1–2 descartadas e `avail()` por pixel no interior do CTB em `filter.rs`; `PlanePool` + workspace `PictureDecoder` reutilizável e intermediário MC `i16`. Fase SIMD/MT: migrar para `#![deny(unsafe_code)]`, criar `src/simd.rs` (`RPV_HEVC_SIMD=0`) com MC 8/10/12 bits (cuidando de `i32`/`pmaddwd` antes do `drop` em 12 bits), IDCT borboleta, deblock/SAO e pack de saída, além de paralelizar tiles e linhas WPP com defasagem de 2 CTUs via `WorkerPool`.
  - **Prova:** `conformance_sweep` nos 188 vetores bit-exatos em 1 e 4 threads e com `RPV_HEVC_SIMD=0`, `thread_counts_decode_identically`, `filtered_reconstruction_matches_ffmpeg`, teste sentinela `0xDEAD` de vazamento de pool, extremos 8/10/12 bits (`0` e `4095`), `mutation_smoke` e A/B `bench` vs 5.0.
  - **Custo estimado:** ~1 a 1,5 sessão.
  - **Riscos:** Overflow em 12 bits ou corrupção de bordas/SAO em 4:2:2 e lossless.

- [ ] 5.3 **`rpv-av1sw`: otimização em Rust seguro + tiles no `WorkerPool` + AVX2 (`simd.rs`).**
  - **Escopo:** Fase segura/MT: reservatório 64-bit e `bool()` direto + atualização CDF sem desvios em `symbol.rs`; trocar `Op::Block(Box<BlockSnap>)` por arena plana reutilizável eliminando clones duplos; pooling de `Fd`/`Plane`/`ChunkedPlane`/`cdef_out`/`lr_out`/scratch de `intra.rs`/`wiener` e alocação sob demanda de `palette_colors` (~24,8 MB/quadro 4K economizados); SGR (`box_filter`) com LUT de 256 entradas (`SGR_X_BY_X`) + janela deslizante + `i32`; atalho DC-only em `transform.rs` e cópia direta `(0,0)` em `mc_block`; paralelizar tiles via `WorkerPool` (clonando `frame_cdf`, atualizando apenas `context_update_tile_id` quando permitido e mantendo ordem determinística de `RowOps`). Fase SIMD: `#![deny(unsafe_code)]` + `src/simd.rs` (`RPV_AV1_SIMD=0`) para atualização CDF, MC/warp, transformada, loop filter, CDEF, Wiener, SGR (separando 8 bits de 10/12 bits) e pack de saída.
  - **Prova:** `framemd5` nos 255 vetores bit-exatos em `RPV_AV1SW_THREADS=1|4` e `RPV_AV1_SIMD=0` (incluindo `superres` e `apply_grain`), teste sentinela `0xDEAD`, `mutation_smoke` e A/B `throughput` vs 5.0.
  - **Custo estimado:** ~1 a 1,5 sessão.
  - **Riscos:** Divergência na ordem de filtros/CDF entre tiles paralelos ou overflow em 10/12 bits no SGR/Wiener AVX2.

- [ ] 5.4 **`rpv-vp9sw`: bug `phase_y == 0`, remoção de alocações por bloco, AVX2 e frame-threading.**
  - **Escopo:** Fase segura: corrigir bug `rows = h + 7` com `phase_y == 0` em `inter.rs` (e cópia direta em `(0,0)`); eliminar `vec![0i32; n]` por transformada e `above_y_nnz.clone()` por bloco em `block.rs`, reusando os 6 buffers em `TileState` e preservando `eob` exato; reservatório `u64` + `#[inline]` em `bool.rs`; atalho DC-only e pulo de linhas/colunas zeradas em `transform.rs`; cortar cópia tripla multi-tile e reuso de `Stripe`/`RowBuf`/`TileState` sem clonar bitstream inteiro. Fase SIMD/MT: `#![deny(unsafe_code)]` + `src/simd.rs` (`RPV_VP9_SIMD=0`) para MC/média, IDCT/ADST (8 e 10/12 bits), loop filter e pack; paralelizar `tile_rows > 1` e adicionar frame-threading quando `frame_parallel_decoding_mode == 1`, protegendo referências ativas no DPB e `show_existing_frame`.
  - **Prova:** `framemd5` nos 592 vetores bit-exatos em 1 e 4 threads e `RPV_VP9_SIMD=0`, 5× `persistent_pools_keep_thread_count_bounded`, sentinela `0xDEAD`, `mutation_smoke` e A/B `throughput_1080p` vs 5.0.
  - **Custo estimado:** ~1 sessão.
  - **Riscos:** Reciclagem prematura de slot referenciado no DPB (`show_existing_frame`) ou oscilação no limite de threads do pool.

- [ ] 5.5 **`rpv-h264sw` e camada comum (`WorkerPool`, `M_MMAP_THRESHOLD`, paridade de busca e pack).**
  - **Escopo:** Em `rpv-h264sw`: renormalizar CABAC no ramo MPS só quando `range < 256` (shift único de 1 bit, sem `lzcnt`); reciclar `mb`, `motion` (3,13 MB em 1080p) e `mvd` no `PlanePool` via `Decoded::drop`; em `decode_split`, alocar `pcm` só em `I_PCM` (corrige bug em `Sink::buffers()`), usar `WorkerPool` no lugar de `std::thread::scope` e reciclar `Batch`; otimizar e vetorizar `intra.rs` (`match` fora do laço e 1 `availability()`/MB); pré-validar janela no deblock AVX2 (zerando os 57 `slice_index_fail`), cobrir `w == 4`/croma `2`/`4x2`/`4:2:2` e ajustar `TILE_W`; especializar 8 bits em `u8` (incluindo `put_idct` 4×4 em `i16` estritamente para 8 bits; 10 bits segue em `i32`). Na camada comum: despacho sem 3 alocações por tarefa em `rpv-core/src/pool.rs`, ligar `set_seek_target`/`set_seeking` para HEVC/AV1/VP9 em `playback_video_cpu.rs`, avaliar `M_MMAP_THRESHOLD` em 1080p CPU em `playback_video.rs` e pack AVX2 compartilhado.
  - **Prova:** `conformance_sweep` nos 197 vetores (8 bits, Hi10p 4:2:0/4:2:2/4:4:4, `x264_old`) em 1 e 4 threads e `RPV_H264_SIMD=0`, `perf_decode`/`perf_seek_first_frame`/`perf_exact_seek` vs 5.0, sentinela `0xDEAD`, `cargo test -j 4 -p rpv-core -p rpv --lib playback` e `mutation_smoke`.
  - **Custo estimado:** ~1 sessão.
  - **Riscos:** Estouro `i16` se vazar para 10 bits (isolado por `depth == 8`) ou regressão em croma 4:2:2 no deblock AVX2.

- [ ] 5.6 **Decodificadores secundários (`vc1`, `prores`, `dnxhd`, `vp8`, `mpeg2v`, `mpeg4v`, `theora`) + `simple_idct` AVX2 compartilhada.**
  - **Escopo:** Safe-Rust/pooling: `u64` bits + `LongVlc` 9-bit `OnceLock` + cache `VC1_TRACE*` + fim de `vec![0u8]`/`clamp` por frame em `rpv-vc1`; cache `Tables` + `u64` bits + `LongVlc` + `WorkerPool` persistente + empacotamento paralelo em `rpv-dnxhd`/`rpv-prores`; `copy_within` + MC especializada `(0,0)`/`1D` + `u64` range + reciclagem de `Frame` em `rpv-vp8`; fatias paralelas e B-frames sem cópia extra em `rpv-mpeg2v`; reuso de scratch + rollback barato sem clonar `buffer` inteiro em `rpv-mpeg4v`; remover `IDCTDEBUG`/`THNOFILTER`, `Arc<Frame>` e `blank` sob demanda em `rpv-theora`. SIMD: `simple_idct` 8×8 AVX2 bit-exata compartilhada (cobrindo 8/10/12 bits para ProRes, DNxHD, MPEG-2 e MPEG-4 com chave `RPV_IDCT_SIMD=0`). Avaliar AVX2 pontual em `rpv-vc1` apenas se 1080p ainda não bater folga após VLC/padding.
  - **Prova:** `cargo test -j 4 -p rpv-vc1 -p rpv-prores -p rpv-dnxhd -p rpv-vp8 -p rpv-mpeg2v -p rpv-mpeg4v -p rpv-theora` (AVX2 e `RPV_IDCT_SIMD=0`), `framemd5` bit-exato contra a base FFmpeg de 5.0, `mutation_smoke` nos 7 crates e comparativo A/B de velocidade.
  - **Custo estimado:** ~1 sessão.
  - **Riscos:** Divergência de `wrapping` na `simple_idct` 10/12 bits ou quebra de rollback/erro em `rpv-vc1`/`rpv-mpeg4v`.

- [ ] 5.7 **Fechamento da Onda 5, revisão dedicada, `hypr-isolado` e Marco de Instalação 5.**
  - **Escopo:** Auditoria independente em todo o diff da Onda 5 (`// SAFETY:`, vazamento de pool, limites de demuxers, determinismo multithread); CI CPU completo (`fmt`, `clippy -D warnings`, workspace inteiro, conformidades com/sem SIMD, `rpv-pktcmp`, comparativo final `bench-sw-video.py` vs 5.0); build release `RPV_VERSION=0.3.0`; conferência no `hypr-isolado 2560×1440` (Mushoku HEVC, Kino Hi10p CPU H.264, Sidonia AV1, Tenet 4K HDR e MKV com fontes) com capturas em `.preview/onda5-marco5/`; instalação atômica em `~/.local/bin/rpv` (volta em `target/installed-before-onda5-1712/rpv`), `warm-shader-cache.sh` e registro no `handoff.md`.
  - **Prova:** Todos os portões verdes, `0` Xids no kernel e `0` regressões visuais/conformidade.
  - **Custo estimado:** ~30 min.
  - **Riscos:** Instalação paralela de outra sessão em `~/.local/bin/rpv` (parar e mesclar antes de instalar).

---

### Onda 6 — Perfil `[profile.dist]` com LTO e Redução de ~4,1 MB no Executável/Pacotes

- [ ] 6.1 **Comprimir os 47 shaders `.spv` sem compressão (`rpv-vkvideo` 37 + `rpv` 10) com `miniz_oxide`.**
  - **Escopo:** Reusar `miniz_oxide = "0.8"` já presente no `Cargo.lock`; expor `pub fn decompress_spv` em `crates/rpv-image-vk` (ou helper em `rpv`), emitir `.spv.z` deflate nível 7 em `crates/rpv-vkvideo/build.rs` e `crates/rpv/build.rs`, desduplicar o include repetido de `motion-synth_canvas.spv` em `motion.rs` e descomprimir uma única vez na criação em `motion.rs`, `grain.rs` e `gpu_resources.rs`.
  - **Prova:** `cargo test -j 4 -p rpv-vkvideo -p rpv --bin rpv`, validação Vulkan offscreen (`RPV_NN_VALIDATE=1` `instanced_subtitle` e `rpv-motion-bench --quick` com `0` achados) e queda de ~959 KB no binário stripado.
  - **Custo estimado:** ~20 min.
  - **Riscos:** Falha em pipeline cache/shader loading se algum `.spv` falhar na descompressão (coberto por validação offscreen).

- [ ] 6.2 **Remover o embed duplicado dos pesos do `CamFlow` (`-3,14 MB`) e atualizar `scripts/install.sh`.**
  - **Escopo:** Remover os 6 blobs `.rpvnn.z` embutidos em `crates/rpv-nn/build.rs` e `BundleSource::Embedded` em `crates/rpv-nn/src/camflow.rs`; manter a busca por `RPV_CAMFLOW_MODEL`, `RPV_MODELS_DIR`, `<exe>/../../share/rpv/models`, `$HOME/.local/share/rpv/models` (e `%LOCALAPPDATA%\rpv\models` no Windows), adicionando busca opcional de desenvolvimento em `lab/nn/camflow/bundle/` quando existir no disco para não quebrar ferramentas locais; atualizar `scripts/install.sh` para copiar e conferir `crates/rpv-nn/models.sha256` em `$prefix/share/rpv/models/`. Preservar fallback sem crash para fluxo legado caso modelos estejam ausentes.
  - **Prova:** `cargo test -j 4 -p rpv-nn -p rpv-vkvideo -p rpv`, `rpv-nn-check camflow-time` (com e sem `RPV_MODELS_DIR`), `motion_gpu` CamFlow (`0` achados Vulkan), teste com `RPV_MODELS_DIR` vazio (fallback legado sem crash), `scripts/install.sh` em prefixo temporário `/tmp`, `check-release-metadata.py` e queda acumulada de ~4,10 MB no binário stripado.
  - **Custo estimado:** ~25 min.
  - **Riscos:** Ferramentas/testes em checkout limpo sem `~/.local/share/rpv/models` falharem se `RPV_MODELS_DIR` não estiver definido (mitigado pelo passo de busca no checkout).

- [ ] 6.3 **Perfil `[profile.dist]` com A/B de LTO (`thin` vs `fat`) e scripts de empacotamento.**
  - **Escopo:** Criar `[profile.dist]` em `Cargo.toml` herdando `release` (`debug = 0`, `strip = "symbols"`, `codegen-units = 1`, preservando `panic = "unwind"` e `[profile.release]` ágil para dev), medir A/B entre `release`, `dist` (`lto = "thin"`) e `dist` (`lto = "fat"`) sob `cpu-proof-guard.py --heavy` quanto a tempo de build, RAM de pico (precisa caber com folga nos `4 CPUs / 12 GiB` do container de AppImage), tamanho stripado + `.text`, e desempenho em `bench-sw-video.py`, `RPV_RASTER_QUICK=1 raster_libass` e `rpv-dsp`. Fixar o vencedor e atualizar `scripts/build-windows-zip.sh`, `packaging/windows/build.sh`, `packaging/linux/build-appimage.sh`, `.github/workflows/{ci,windows-release}.yml` e `scripts/install.sh` para `--profile dist`. PGO explicitamente excluído.
  - **Prova:** `bash -n` nos scripts shell alterados, `check-release-metadata.py`, build completo `RPV_VERSION=0.3.0 --profile dist -p rpv --bin rpv`, confirmação `ELF stripped` sem 61 MB de DWARF e tabela comparativa registrada.
  - **Custo estimado:** ~40 min.
  - **Riscos:** `lto = "fat"` exceder memória do container de 12 GiB (se ocorrer ou não ganhar de `thin`, fixar `lto = "thin"`).

- [ ] 6.4 **Fechamento da Onda 6, `hypr-isolado` e Marco de Instalação 6.**
  - **Escopo:** CI CPU completo (`fmt`, `clippy -D warnings`, workspace completo, `check-release-metadata.py`), validação Vulkan offscreen (`0` achados), conferência em `hypr-isolado 2560×1440` validando carregamento do `CamFlow` em disco + capturas em `.preview/onda6-marco6/`, instalação atômica final do binário `dist` em `~/.local/bin/rpv` (volta em `target/installed-before-onda6-1712/rpv`), `scripts/warm-shader-cache.sh` e registro final completo no `handoff.md` (sem push nem PR).
  - **Prova:** Todos os portões verdes, `0` Xids, `0` achados Vulkan e tamanho final + ganhos medidos registrados.
  - **Custo estimado:** ~25 min.
  - **Riscos:** Conflito com outra sessão em `~/.local/bin/rpv`.

## Decisões tomadas e descartadas

- **PGO descartado na Onda 6:** compilação Windows é cruzada no Linux, o build do AppImage roda em container sem GPU/corpus, `llvm-tools` não está instalado localmente e o gargalo principal com `hwdec=auto` está em shaders Vulkan; alto custo de CI para retorno estreito frente a `[profile.dist]` com LTO + `codegen-units = 1`.
- **`panic = "abort"` proibido:** 5 pontos de produção (`rpv-assrender`, `rpv-core::pool`, `rpv-hevcsw`, `rpv-image-vk` e `rpv/src/interp.rs`) usam `catch_unwind` / `join` de pânico.
- **`unsafe` em SIMD restrito a `src/simd.rs`:** nunca habilitar `target-cpu` nem usar `unsafe` em `rpv-core/src/container.rs` ou nos módulos de parser dos decodificadores.
