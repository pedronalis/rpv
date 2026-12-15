# Decodificador H.264 por processador com instruções largas (AVX2)

Objetivo: acelerar o decodificador H.264 por processador em máquinas com AVX2 (i9-10900K do Pedro, i5-9600K do amigo), com imagem idêntica ao FFmpeg. Meta 1,3× (4:2:0 10 bits ≥ 178 q/s, 4:4:4 ≥ 109 a 4 threads); qualquer ganho acima do ruído fica. Processador sem AVX2 segue como hoje.

## Contratos

- **Base:** ramo `feat/arrow-keyframe-seek` `d7d553eb`, worktree `/home/pedro/dev/worktrees/rpv-pulo-chave`.
- **`unsafe` confinado:** o crate passa de `#![forbid(unsafe_code)]` para `#![deny(unsafe_code)]`; só `crates/rpv-h264sw/src/simd.rs` tem `#![allow(unsafe_code)]`; cada bloco `unsafe` com `// SAFETY:` de uma linha. Sem dependência nova, sem `target-cpu`.
- **Escolha:** `simd::avx2() -> bool`, `is_x86_feature_detected!("avx2")` num `OnceLock<bool>`; `RPV_H264_SIMD=0` força o caminho de hoje (A/B no mesmo binário).
- **Kernels:** `simd::luma_block` e `simd::chroma_block` (reexportados por `mc`, chamadores intactos) mandam as partições de largura 16 e 8 (luma, altura par) e 8 e 4 (croma, altura par e múltipla de 4) para `simd::luma::block` e `simd::chroma::block` (AVX2, 16 lanes de 16 bits, várias linhas por vetor quando a partição é estreita); o resto vai para `mc::luma_block_impl` e `mc::chroma_block_impl`. Linhas lidas direto da referência quando a janela cabe na largura; senão, a janela com borda replicada de hoje.
- **Trava de imagem:** testes de `rpv-h264sw`/`rpv-h264` nos dois caminhos; `RPV_PERF_VERIFY=1` nos dois clipes (`lh-420p10.mkv`, `lh-444p10.mkv`) a 4 threads.
- **Régua:** 15 pares intercalados de 300 quadros, 1 thread, `cycles:u`, mesmo binário com `RPV_H264_SIMD=0` (A) e padrão (B). Fica se a mediana B/A < 0,97 nos dois clipes e B ganha em ≥ 10 de 15 pares.

## Etapas

- [x] 1. Gêmeos AVX2 sem intrinsics. Prova: `ymm` nos gêmeos (`objdump`), testes nos dois caminhos, VERIFY, régua. Custo: ~30 min de máquina.
  - Resultado (14/12): gêmeos com `ymm` confirmados, testes e VERIFY limpos. Régua com os seis gêmeos: B/A 1,017 (420p10, B ganhou 3/15) e 1,007 (444p10, 5/15). No perfil por função, `filter_edge` em AVX2 ficou ~40% mais lento (transposições entre metades de 128 bits) e `chroma_block` +9% no 4:2:0 (largura ≤ 8 já cabe em 128 bits). Sem esses dois: 1,000 (8/15) e 0,998 (9/15), ruído. Reprovada: gêmeos automáticos removidos; fica só o módulo `simd.rs` para os kernels à mão.
- [x] 2. Intrinsics na compensação de movimento (filtro de 6 taps em 16 bits com deslocamento +10240 e `((v+16)>>5) - 320`; cópia da janela fundida com o filtro horizontal; larguras 16 e 8), só se `luma_block`/`chroma_block` seguirem no topo do perfil. Teste de igualdade com entradas extremas (0 e 1023) em todas as fases. Mesma prova. 🔍 /code-review high.
  - Resultado (14/12): luma em 16 bits (larguras 16 e 8, altura par; o centro `j` em 32 bits com `madd` sobre somas com viés 16384) e croma bilinear (largura 8 com altura par, largura 4 com altura múltipla de 4), lendo as linhas da referência direto quando a janela cabe na largura. Testes de igualdade ganharam amostras só 0/máximo; sabotagem de 1 no arredondamento é pega pelos dois. VERIFY limpo nos 1.439 quadros de cada clipe. Régua: só luma 0,988 (420p10, 15/15) e 0,968 (444p10, 15/15); luma + croma **0,938 (15/15) e 0,965 (13/15)**. Perfil: ~60% do custo que sobra na luma é a espera da referência vir da memória (cópia de fase inteira), igual nos dois caminhos; por isso a meta de 1,3× não é alcançável por aqui. Lição: `#[inline]` em função `#[target_feature]` não garante inlining (`at::<8>` virou chamada); os carregadores e passes viraram macros.
- [x] 3. Intrinsics no desbloqueio e na transformada, só se aparecerem no topo depois da 2. Mesma prova. 🔍 /code-review high.
  - Não se aplica (14/12): depois da 2, `filter_edge` e `reconstruct_4x4` pesam ~2% cada; o topo é `Engine::decision` (14%), a compensação e `edge_bs` (desvios, não vetoriza).
- [x] 4. Prova real no Hyprland isolado (setas e clique na barra, 4:4:4 e Log Horizon, pelo processador) contra a instalação atual (`cd5aac0e…`); aceite: setas sem piora, clique igual ou mais rápido. Instalação com cópia de volta em `target/installed-before-avx2/`, `warm-shader-cache.sh`, `handoff.md`.
  - Resultado (15/12): setas no `hypr-isolado`, 3 rodadas intercaladas contra `cd5aac0e`: 4:4:4 ~155 → ~145 ms por pulo; Log Horizon sem os picos de 0,27–0,51 s. Repetida contra a CamFlow instalada (`9d2faf9e`) com o mesmo padrão; `0` Xids. Clique na barra: primeiro quadro após busca igual nos dois caminhos (quadro-chave não usa compensação). A instalação de 15/12 00:44 (CamFlow) chegou no meio, então o AVX2 foi aplicado sobre ela no ramo `perf/h264-avx2` e instalado de lá (`e81565dc…f2ea`, volta em `target/installed-before-avx2/`).

## Riscos

- Diferença de 1 no arredondamento do filtro em 16 bits (etapa 2): o teste com 0 e 1023 pega antes da medida.
- Ruído de ±10% por par com a máquina carregada: a régua de 15 pares no mesmo binário detecta a partir de ~3%.
- Gêmeo não alinhado pelo compilador (laço em 128 bits): conferido por `objdump` antes da medida.

## Decisões

- Desbloqueio: o gêmeo fica em `filter_edge` (os filtros), não em `deblock_row`, cujo resto (`edge_bs`) é cheio de desvios e não vetoriza.
- Igualdade da etapa 1: o corpo é o mesmo código-fonte nos dois caminhos (Rust não tem matemática inexata), então os testes existentes, rodados nos dois caminhos, mais o VERIFY bastam; teste novo de igualdade só com intrinsics (etapas 2 e 3).
