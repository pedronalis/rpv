# Decodificador H.264 por processador, fase 2

Aprovado por Pedro em 15/12/2026. Worktree `/home/pedro/dev/worktrees/rpv-h264-fase2`, ramo `perf/h264-fase2`.

## Contexto

O AVX2 da compensação de movimento rendeu 6% (4:2:0) e 3,5% (4:4:4). O pedido agora é espremer o resto sem mudar um pixel. A investigação de 15/12 mediu onde o tempo vai (dados brutos em `target/h264-bench2/`):

- Estamos a 3,3× (4:2:0) e 2,8× (4:4:4) do FFmpeg em ciclos a 1 thread: 53,5 e 36,1 q/s contra 174,6 e 97,7.
- A seta custa o tempo de decodificar um quadro-chave numa thread só: 85 ms (4:2:0) e 114 ms (4:4:4), igual com 1, 4 ou 8 threads.
- O pulo de ~720 ms não é defeito do decodificador: é pulo exato de 147 quadros quando não há quadro-chave dentro dos 5 s da seta.
- O filtro de desbloqueio gasta 11,2% e 8,6% do tempo e não altera nenhuma amostra nestes clipes (QP baixo demais).

Resultado esperado: 25 a 35% menos ciclos a 1 thread nos dois clipes (somas não se acumulam; só a medição final diz), seta proporcionalmente mais rápida, clique na barra mais rápido pelo ganho do decodificador e pelas threads do pulo. Ainda ficaremos perto de 2× do FFmpeg.

## Hipóteses por ganho contra custo

Teto = % dos ciclos a 1 thread (4:2:0 / 4:4:4). Áreas se sobrepõem.

| # | Frente | Número que sustenta | Ganho estimado | Custo |
|---|---|---|---|---|
| 1 | Desbloqueio: pular macrobloco quando o QP garante filtro inerte (achado novo; cobre as hipóteses 4 e 5 nestes clipes) | 11,2 / 8,6 gastos sem efeito; FFmpeg gasta 1,4 / 1,0 | 8 a 11 / 6 a 8 | meia sessão |
| 2 | CABAC (hip. 1) | `decision` 15,8 / 14,3; leitura bit a bit 18% dela, recarga de estado 8%, chamada 7%; distância ao FFmpeg na leitura 18 / 15 | 5 a 8 | 1 a 2 sessões |
| 3 | Compensação: linhas da referência e espera de memória (hip. 2 e parte da 7) | `RefPic::row` 5,1 / 4,8; laço de linhas ~20% dos kernels; espera de memória 7,1 / 11,1 | 4 a 6 / 6 a 9 | 1 sessão |
| 4 | Cópias e zeragens (hip. 3) | memmove+memset 7,7 / 9,7 (com saída 9,9 / 12,8); FFmpeg 0,4. Publicação de linhas 2,5 / 3,3; resíduo devolvido por valor 1,6 / 2,2; planos zerados 2,0 / 2,3 | 3 a 5 sem threads; +2,5 a 3,3 com a publicação sem cópia | 1 sessão; +1 a 2 |
| 5 | Resíduo e escrita no quadro (hip. 6 e parte da 7) | IDCT+reconstrução 5,2 / 6,2 (FFmpeg 2,4); `decode_picture` próprio 5,9 / 6,7, ~35% dele em cópia e soma; média bi-pred 0,6 | 3 a 5 | 1 a 2 sessões |
| 6 | Threads no pulo (hip. 8) | 4 threads rendem 2,67× e 2,52×; conversão de saída roda em série na thread chamadora (2,2 / 3,0); teto de 8 threads | clique na barra e pulo exato: a medir no player | 1 sessão |
| 7 | Desbloqueio onde ele age: `edge_bs` por máscara e filtros em AVX2 (hip. 4 e 5) | 5,5 / 3,8 de `edge_bs` vira zero com a frente 1 nestes clipes; valor real depende do episódio de verdade (medição em curso) | a medir no clipe real | 1 a 2 sessões |
| 8 | Quadro-chave em duas threads: leitura numa, reconstrução na outra | seta = 1 quadro-chave numa thread (85 / 114 ms); perfil só do quadro-chave em curso | até a fatia fora da leitura | 2 sessões, risco alto |
| 9 | Regra da seta (hip. 9): sempre encaixar | 720 ms cai para ~145 ms | zera o pulo lento | 15 min |

## Contratos

- **Base:** instalado `d0fcd1da…cacfe` = `feat/unifica-1512` `54f5e5e2` (reinstalado idêntico às 09:46 pela sessão da release). Trabalho: worktree `/home/pedro/dev/worktrees/rpv-h264-fase2`, ramo `perf/h264-fase2` (hoje em `8edc3582`). Sem push.
- **Papéis:** a sessão planeja e confere a prova. Cada rodada vai a um subagente Opus medium (Pedro, 15/12: "use opus medium e só revise lá no final"), que devolve as linhas da prova, não narrativa. Os 🔍 por etapa caem: uma revisão só, no fechamento (etapa 15.2).
- **Rodadas (para andar mais rápido):** 1+14 · 2+3 · 4+5 · 6+7 · 8 · 9 · 10 · 11 · 12 · 13. Cada etapa da rodada continua com commit e medição próprios.
- **Régua rápida por etapa:** 5 pares (melhor de 3 por lado) nos três clipes; fica se ganhar em ≥ 4 de 5 nos ciclos sem piorar nenhum clipe, ou se as instruções caírem ≥ 1% sem os ciclos piorarem. Os 15 pares ficam só para o ponta a ponta do fechamento.
- **Régua (do pedido):** 15 pares intercalados, 300 quadros, 1 thread, `cycles:u`, resumo por `abcstat.py`. Fica se B ganhar em ≥ 12 de 15 nos dois clipes sem piorar nenhum. Qualquer ganho acima do ruído fica.
  - A = binário do teste `perf` compilado no commit anterior à etapa, guardado em `target/h264-bench2/bins/<etapa>-A`; B = o da etapa. Kernels AVX2 novos também medem contra `RPV_H264_SIMD=0` no mesmo binário.
  - **Mudança na régua que este OK cobre:** entra um terceiro clipe, `real-ep.mkv` (60 s de um episódio de verdade, onde o desbloqueio age). Etapa que só age em conteúdo real (frente 7) fica com ≥ 12 de 15 no clipe real sem piorar os outros dois.
- **Trava de imagem (toda etapa):** `cargo test -p rpv-h264sw` + `RPV_PERF_VERIFY=1` a 4 threads nos três clipes (1.439 quadros cada, contra o FFmpeg). Código novo com caminho alternativo ganha teste de igualdade contra o caminho de hoje, com amostras só 0 e máximo e com amostras aleatórias. Kernel novo: sabotagem de 1 no arredondamento tem de derrubar o teste (feita uma vez, desfeita).
- **Limites:** `unsafe` só em `crates/rpv-h264sw/src/simd.rs`, cada bloco com `// SAFETY:`. Sem dependência nova, sem `target-cpu`. Escolha em tempo de execução por `simd::avx2()`, caminho escalar de hoje como reserva. Sem `#[inline]` em função `#[target_feature]`: `macro_rules!` e `objdump` sem `call` interno. Nenhuma variável de ambiente nova no produto.
- **Execução:** CPU sempre por `python3 scripts/cpu-proof-guard.py --heavy -- <cmd>` a partir da worktree; exit 75 = esperar e repetir. Tela só por `/home/pedro/dev/active/rpv/scripts/phase3-screen-guard.py` no `hypr-isolado`; nunca acordar monitor.
- **Etapa que reprova:** tenta uma segunda rota; reprovou de novo, sai (commit revertido) e o número fica registrado aqui. A fila segue.
- **Commit por etapa:** `perf(h264sw): <mudança> (cycles B/A 420 <x>, 444 <y>)`.

## Etapas

Custo de prova por etapa: ~25 min de máquina (build 4 + testes 5 + régua 10 + trava 2), 4 núcleos em prioridade baixa, PC utilizável.

- [x] 0. Fechar a medição em curso (perfil só do quadro-chave, episódio real, o que o clique na barra faz, fração em série) e montar a régua nova: `real-ep.mkv`, `abc.sh` com três clipes e A/B por dois binários, binário-base guardado, 5 pares A contra A para o ruído. Prova: tabela das cinco respostas + A/A com mediana entre 0,995 e 1,005. Se o episódio real mostrar o desbloqueio agindo em mais de 20% dos macroblocos, a etapa 9 sobe para depois da 1.
- [x] 1. Desbloqueio: sair cedo, por macrobloco, quando o QP dele e dos vizinhos (luma e croma, com os deslocamentos da fatia) deixa o filtro sem efeito. Arquivo: `deblock.rs` (`deblock_row`). Prova: régua; teste novo que compara o atalho com o caminho completo em estados sorteados em volta do limiar (índice 15 e 16); trava.
- [x] 2. CABAC, motor: reservatório de bits com recarga de 2 bytes e renormalização por contagem de zeros, no lugar da leitura bit a bit. Arquivo: `cabac.rs` (`Engine`). Motor de hoje fica só em teste, como oráculo. Prova: régua; igualdade motor novo contra o de hoje em fluxos sorteados, inclusive fim de dados; trava.
- [x] 3. CABAC, laços de resíduo: estado em variáveis locais, decisão embutida nos laços de `residual_block` e `residual_8x8`, bypass em lote no sinal e no escape, níveis escritos no destino. Prova: régua; trava.
- [x] 4. Compensação, acesso à referência: faixa e limites resolvidos uma vez por bloco em vez de por linha; divisões fora do caminho quente (`wait_chroma`, `sub_x/sub_y`); peso calculado uma vez por fatia. Arquivos: `mc.rs`, `inter.rs`, `lib.rs` (`Decoded::row`), `simd.rs`. Prova: régua; testes de igualdade existentes de `mc.rs`; trava. 🔍
- [ ] 5. Compensação, espera de memória: prefetch das linhas de referência da partição seguinte. Arquivo: `simd.rs`. Prova: régua (alvo principal 4:4:4); trava. 🔍
- [x] 6. Cópias sem mexer em threads: resíduo preenchido no destino em vez de devolvido por valor, sem caixa por macrobloco no 4:4:4; matrizes de `reconstruct_*` no lugar; vetores temporários de `intra.rs` e `deblock.rs` fora do laço. Arquivos: `picture.rs`, `transform.rs`, `intra.rs`. Prova: régua; trava.
- [x] 7. Resíduo e escrita, escalar: atalho para bloco só com DC; predição escrita direto no quadro quando não há resíduo; soma e corte numa passada. Arquivos: `transform.rs`, `picture.rs`. Prova: régua; igualdade do atalho contra a transformada completa; trava.
- [x] 8. Resíduo e mistura em AVX2: IDCT 4x4 e 8x8 com soma e corte, média bi-pred e peso explícito. Arquivos: `simd.rs`, chamadas em `transform.rs` e `inter.rs`. Prova: régua; igualdade com 0/máximo e sorteio, todos os tamanhos e profundidades; sabotagem; `objdump`; trava nos dois caminhos. 🔍
- [x] 9. Desbloqueio onde age: força das bordas por máscara de bits por macrobloco, limiares uma vez por borda, transposição só quando há o que filtrar; depois filtros de luma e croma em AVX2 com uma transposição por macrobloco. Arquivos: `deblock.rs`, `simd.rs`. Duas medições separadas (escalar, depois AVX2). Prova: régua pelo clipe real; igualdade; sabotagem; trava. 🔍
- [x] 10. Quadros reaproveitados: planos de `Picture` e buffers de saída voltam para uma reserva em vez de alocar e zerar a cada quadro. Arquivos: `picture.rs`, `lib.rs`. Prova: régua; teste de que nenhum quadro reaproveitado vaza amostra antiga (reserva suja com valor sentinela); trava a 1, 4 e 8 threads. 🔍
- [x] 11. Threads no pulo: conversão de saída no worker; quadro descartado antes do alvo não gera saída; teto de threads do pulo de 8 para o melhor entre 8, 12 e 16 medido no player. Arquivos: `lib.rs` (`Job::run`, `set_threads`), `crates/rpv/src/playback_video_cpu.rs`. Prova: sequência idêntica à de 1 thread; trava a 8 e 16 threads; pulo exato no `hypr-isolado` antes e depois (~15 min de tela isolada). 🔍
- [x] 12. Publicação de linhas sem cópia: a faixa pronta é movida para a referência em vez de copiada. Arquivos: `lib.rs` (`band_of`, `Decoded`), `picture.rs`. Só em Rust seguro; se exigir `unsafe` fora de `simd.rs`, para e vira decisão do Pedro. Prova: régua a 1 e 4 threads; trava a 1, 4 e 8 threads, 3 passadas. 🔍
- [ ] 13. Condicional: quadro-chave em duas threads (leitura numa, reconstrução uma linha atrás na outra). Só entra se o perfil da etapa 0 mostrar ≥ 35% do quadro-chave fora da leitura depois das etapas 2, 3, 7 e 8. Prova: `perf_seek_first_frame` nos três clipes; trava. 🔍
- [x] 14. Regra da seta: sempre encaixar no quadro-chave, sem limite de distância (decisão do Pedro, 15/12). Pulo exato só quando não existe quadro-chave naquela direção. Arquivo: `crates/rpv/src/playback_buffered.rs` (`snap` e o comentário dela). Prova: teste novo com os quadros-chave do clipe 4:4:4 (de 23,90 s para trás cai em 12,804 s; para a frente além do último quadro-chave segue exato); `cargo test -p rpv`; na prova real da etapa 15 nenhuma seta acima de 250 ms.
- [ ] 15. Fechamento.
  1. Ponta a ponta: base contra o último commit, régua nos três clipes; q/s a 1 e 4 threads; `perf_seek_first_frame`.
  2. /code-review high no diff inteiro do ramo (unsafe e threads).
  3. Conferir o instalado (SHA-256 e topo do `handoff.md`). Se outra sessão instalou algo novo, levar o ramo para cima da origem dela, recompilar e repetir a trava.
  4. Prova real no `hypr-isolado`, cópia em bytes do instalado contra o binário novo, com o `rpv.conf` do Pedro: setas (4:4:4 e episódio) e clique na barra, 3 rodadas (~30 min de tela isolada).
  5. Instalar: volta em `target/installed-before-h264-fase2/`, cópia e troca de nome, `scripts/warm-shader-cache.sh`, origem + SHA-256 + volta no `handoff.md`.
  6. Relatório em pt-BR simples; limpeza do que for temporário; gasto total das rodadas.

## Riscos

- Ganho medido em clipe de QP baixo não vale para episódio comum: por isso o terceiro clipe entra na etapa 0.
- Diferença de leiaute entre dois binários soma ruído de até ~1%: mudança pequena pode empatar e sair mesmo sendo real. Segunda rota: medir com interruptor no mesmo binário antes de descartar.
- Etapas 10 a 13 mexem em dados compartilhados entre threads: erro raro não aparece numa passada. Trava repetida e revisão obrigatória.
- A prova de threads além de 4 núcleos só existe no player (o guard prende a 4 núcleos).
- Máquina carregada por outras sessões: par ruim invalida a rodada, não reprova a etapa; repetir uma vez.

## Decisões

- Base é a unificação instalada, não `perf/h264-avx2` (já contido nela).
- Descartado antes, não volta sem fato novo: gêmeos `#[target_feature]` vetorizados pelo compilador, `codegen-units=1`, CABAC sem desvio. `crop` sem zerar volta só dentro da etapa 10 (fato novo: a zeragem mede 0,85 / 1,3% e a reserva tira também a alocação).
- Regra da seta (Pedro, 15/12): **sempre encaixar**, como o mpv. Descartadas: limite de 2× o tamanho da seta; manter o pulo exato de 5 s.
- Sem variável de ambiente nova no produto: A/B por dois binários.

## Verificação final

`abc.sh` nos três clipes (base contra final) · `RPV_PERF_VERIFY=1` a 1, 4 e 8 threads · `cargo test -p rpv-h264sw -p rpv` · prova real de setas e clique na barra no `hypr-isolado` · SHA-256 do instalado igual ao do binário provado.

## Custo

Investigação até aqui: ~US$ 20. Execução: 15 etapas, US$ 5 a 10 cada, total estimado US$ 80 a 140; 10 a 14 horas corridas com a fila do guard, em segundo plano.

## Registro das etapas

(preenchido a cada etapa: commit, B/A por clipe, vitórias, instruções, trava)

- **0** (15/12): quadro-chave fora da leitura de entropia 34% (420), 43% (444), 71% (real). Por quadro-chave, nós contra FFmpeg: 2,18× / 2,61× / 4,64×. Real-ep: 1.439 quadros idênticos ao FFmpeg; 3,16× os ciclos do FFmpeg; seta 45 ms; desbloqueio muda amostra em 19,91% dos MBs (abaixo do gatilho de 20%: etapa 9 não sobe), inerte por QP só em 0,57%; desbloqueio = 18,1% do tempo. A/A 5 pares melhor de 3: instruções 1,00000 nos três; ciclos com ruído de até 8% sob carga (medianas 1,007 / 1,003 / 1,008). Decisão usa instruções ≥ 1% com ciclos sem piora; mudança só de memória (etapa 5, 10) precisa de mais pares nos ciclos. Uma rodada de 5 pares = 637 s. Base `bins/base` SHA-256 `9a2289ee…5d48`.
- **1** `b5c431b5`: ciclos B/A 0,887 (5/5) · 0,915 (4/5) · real 0,993 (3/5); instruções 0,841 · 0,866 · 1,001. Trava: 122 testes, VERIFY 3×1.439 idênticos. Igualdade: 4.000 estados sorteados; sabotagem derrubou o teste.
- **14** `901e798e`: seta sempre encaixa no quadro-chave daquele lado; `cargo test -p rpv` 882 ok.
- **4** `e0159d29`: ciclos B/A 0,933 (4/5) · 0,921 (5/5) · real 0,902 (4/5); instruções 0,870 · 0,847 · 0,848. Trava: 124 testes, VERIFY 3×1.439 idênticos. Igualdade: `motion_compensation_in_picture_paths_match_the_clamping_path` 14.400 blocos (caminho por faixa contra o de limite) e `slice_resolved_weights_match_the_per_partition_weighting` 5.184 casos.
- **5** estacionada: patch em target/h264-bench2/parked, medir no fechamento com a máquina livre. Rota 1 (prefetch de croma, luma da lista 1 e luma da partição seguinte), 15 pares: ciclos 1,021 (7/15) · 0,974 (9/15) · real 1,021 (5/15); instruções 1,144 · 1,178 · 1,170: reprovada. Rota 2 (só croma, faixa resolvida uma vez; é o patch), parcial antes de ceder (75) com carga 40-75: ciclos 0,936 (4/4) · 0,985 (3/4) · real 0,965 (3/3); instruções 1,069 · 1,087 · 1,083. Trava da rota 2: 124 testes ok; VERIFY rodou antes dos pares, mas a saída se perdeu quando o guard cedeu: refazer no fechamento.
- **2** `dc34ad6b`: ciclos B/A 1,011 · 0,946 · real 0,924; instruções 0,984 · 0,984 · 1,002.
- **3** `26d93890`: ciclos B/A 0,992 · 0,985 · real 0,992; instruções 0,987 · 0,988 · 1,000.
- **6** `01afc588`: ciclos B/A 0,915 (5/5) · 0,948 (5/5) · real 0,970 (5/5).
- junção `e777bd57`: trava ok, 125 testes, VERIFY 3×1.439 idênticos ao FFmpeg a 4 threads; `bins/merge1` SHA-256 `85c6e029…fa125`.
- **9a** `d661adc7` (escalar; A `merge1`, B `bins/9a-B` 570569819000…): ciclos B/A 1,023 (0/5) · 1,053 (0/5) · real 0,902 (4/5); instruções 1,001 · 1,000 · real 0,904. Repetição com carga 40-60: 0,958 (3/5) · 1,041 (1/4) · real 1,049 (2/4), ruído. Mantida pela regra das instruções no clipe real (−9,6%); 420 e 444 quase não desbloqueiam (instruções iguais). Trava: 125 testes ok, VERIFY 3×1.439 idênticos. Perfil real-ep: desbloqueio 20,6% → 16,7% dos ciclos (9b: cerca de 14,3%).
- **9b** `8f2bc64b` (AVX2; A `bins/9a-B`, B `bins/9b2-B` 48753e12…6d89): ciclos B/A 1,011 (1/5) · 1,054 (0/5) · real 0,968 (4/5); instruções 0,999 · 0,999 · real 0,941; carga 26-70. Rota 1 (montagem das bordas de croma com `map` e closure `dyn`) ficou em real 0,999 (3/5), instruções 0,995: reprovada; a rota 2 tirou essas chamadas. `RPV_H264_SIMD=0` contra o padrão no mesmo binário (todo o AVX2, compensação de movimento incluída): ciclos 0,884 (5/5) · 0,952 (4/5) · real 0,865 (5/5); instruções 0,862 · 0,904 · 0,782. Trava: 127 testes ok, VERIFY 3×1.439 idênticos. Sabotagem (arredondamento +1 no delta fraco) derrubou o teste de igualdade na rodada 1; desfeita. objdump: os 4 kernels só chamam `slice_index_fail` (57 caminhos de pânico), sem memset nem iterador. Remedir 420 e 444 no fechamento com a máquina livre.
- **10** `136a3a3b` (A `bins/10-A` 19531824…f393, B `bins/10-B` d2a27b2c…1cb5): instruções 0,999 · 0,998 · real 0,999 (planas), então 15 pares; 1ª rodada (carga 20-45) 0,975 (8/15) · 0,940 (11/15) · real 1,005 (7/15), repetida pela regra: 0,984 (12/15) · 0,977 (14/15) · real 1,006 (6/15, dentro do ruído p10-p90 0,965-1,035). Mantida. Teste `recycled_planes_never_leak_old_samples`: 7 vídeos × 1 e 4 threads = 14 casos com reserva suja de sentinela 0xDEAD. Trava: 1, 4 e 8 threads, VERIFY 1.439 idênticos. Perfil real-ep 300 quadros: memset 2,98% → 0,22% (zerar do `crop` e do `decode_picture` some), memmove 5,16% → 6,29%.
- **12** `b2c9718d` (A `bins/10-B`, B `bins/12-B` 7d31db77…9ea8; Rust seguro, sem `unsafe`): o quadro inteiro passa para a referência quando ninguém esperou linha; com leitor esperando, copia faixas a partir daí. 1 thread: ciclos 0,933 (5/5) · 0,905 (5/5) · real 0,937 (5/5); instruções 1,033 · 1,020 · 1,043. 4 threads: 0,958 (5/5) · 0,963 (5/5) · real 0,957 (5/5); instruções 1,020 · 1,013 · 1,027. Teste `a_picture_published_whole_reads_like_its_bands` + o de reserva suja. Trava: 1, 4 e 8 threads × 3 passadas, 27 VERIFY 1.439 idênticos. Perfil real-ep: memmove 6,29% → 1,11% (`band_of` some), memset 0,23%.
- **7** `fbbcb4d9`: ciclos B/A 0,973 · 0,987 · real 1,031; instruções 0,989 · 0,980 · 0,992. Mantida pela regra das instruções.
- **8a** `cadb4c7d`: ciclos B/A 0,996 · 0,971 · real 0,998; instruções 0,977 · 0,965 · 0,995.
- **8b** `c70613a2` (rota 2): ciclos B/A 0,994 · 0,997 · real 0,987; instruções 0,992 · 0,996 · 0,990.
- **8** `RPV_H264_SIMD=0` contra o padrão em todo o caminho AVX2: 0,887 · 0,938 · real 0,859.
- junção `6fcdb101`: trava ok. `cargo test -p rpv-h264sw -p rpv` 1.014 passaram, 0 falharam, 32 ignorados. VERIFY 3×1.439 idênticos ao FFmpeg a 1, 4 e 8 threads e a 4 threads com `RPV_H264_SIMD=0` (12 de 12). `bins/m3` SHA-256 `37862efd…6c12`.
- **11a** conversão de saída no worker: revertida. `perf_decode` a 4 threads ciclos B/A 1,034 · 1,056 · real 1,011, tempo 1,031 · 1,058 · real 1,028 (0/5).
- **11b** `90c34c5e`: quadro substituído antes do alvo sai da fila sem conversão. `perf_exact_seek` a 4 threads ciclos 0,954 · 0,942 · real 0,914 (5/5), instruções 0,991 · 0,989 · 0,988, tempo 0,987 · 0,986 · real 0,949 (5/5); `perf_decode` neutro a 4 threads (ciclos 1,004 · 0,996 · 0,997) e a 1 thread (instruções idênticas). VERIFY 3×1.439 idênticos ao FFmpeg a 8 e 16 threads (6 de 6). `cargo test -p rpv-h264sw -p rpv -p rpv-core` 1.047 passaram, 0 falharam, 33 ignorados.
- **11c** `08556bb8`: teto do pulo medido a 8, 12 e 16 no player (`hypr-isolado`, rpv.conf do Pedro, 3 rodadas): clique na barra 444 mediana 459 · 575 · 571 ms, real 95 · 95 · 85 ms; seta 444 144 · 156 · 162 ms, real 34 · 39 · 47 ms. Fica 8. Antes `6fcdb101` → depois, mediana até o quadro do alvo: barra 444 492 → 429 ms, real 94 → 86 ms; seta 444 140 → 152 ms, real 29 → 30 ms.
