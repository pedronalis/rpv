# Fase 4 — H.264 por software, prioridade Hi10p

Objetivo: decodificar H.264 próprio em CPU, primeiro 4:2:0 8/10 bits (Hi10p de anime), com CAVLC/CABAC, intra/inter e deblocking; depois 4:2:2 e 4:4:4.
Aceite: quadros bit-idênticos à FFmpeg, episódio Hi10p real integral idêntico, tempo real 1080p10 medido com threads limitados, fuzz e seleção placa → próprio → ponte. Pedido de 09/11 autoriza executar sem nova pergunta; sem push.

## Contratos

- Crate irmão `rpv-h264sw`, tipos de `rpv-core` e parser/reordenação/referências de `rpv-h264` reutilizados. API: `Decoder::new(&StreamInfo) -> Result<Decoder>`, `finish() -> Result<()>`, implementação de `VideoDecoder`; se houver paralelismo, `set_threads(usize) -> Result<()>` limitado a 1–4, com saída idêntica em todas as contagens. Não usar decoder pronto, FFI/libavcodec no decoder próprio ou cópia da saída do oráculo.
- O parser da fase 2 continua atendendo Vulkan. Extensões de sintaxe para CPU precisam preservar eventos, slots, MMCO, POC, headers StdVideo e testes anteriores. Não alterar tipos centrais nem candidatos/helpers congelados. A geometria, referências, pesos, aritmética, filas, memória e trabalho têm limites antes da reconstrução/alocação.
- Escopo inicial verificável: progressive 4:2:0, CAVLC/CABAC, 8/10 bits, quadros I/P/B, transformadas 4×4/8×8, scaling lists, compensação fracionária, predição ponderada e filtro deblocante. Não contar como fora de escopo um Hi10p suportado que falhou. Inicialização em banda/avcC, recorte, múltiplas fatias e saída em ordem de apresentação fazem parte do gate.
- Expansão posterior: 4:2:2 e 4:4:4 a 8/10 bits, com geometria de croma, DC, predição, transformadas, deblocking e formato de saída corretos. Monocromático, 9/12/14 bits, lossless/transform bypass, separate colour planes, SP/SI, FMO/ASO e entrelaçado/MBAFF podem ser excluídos por etapa, nominalmente e com motivo independente do resultado do decoder. As variantes ainda sem prova retornam Unsupported e usam a ponte.
- Oracle por `/usr/bin/ffmpeg`, threads limitados, pixel format nativo (sem reduzir 10 bits a 8, sem filtrar/desligar deblocking nem tolerância PSNR). Comparar contagem completa, dimensões/profundidade e MD5 de planos úteis em ordem de exibição. Casos faltantes/vazios, panic, truncamento silencioso, recusa de arquivo dentro do escopo ou fallback oculto reprovam. PSNR só diagnostica erro.
- FATE: manifesto SHA-256 da fase 2 e classificação por SPS/PPS/slices antes de tentar reconstrução. Relatório por arquivo: igual, diferente ou fora com motivo; mínimo igual fixado pela medição inicial e ampliado a cada etapa. A lista fora não pode crescer para ocultar regressão.
- Episódio: fonte real em `/media/SSD` somente leitura, escolhida por ffprobe como H.264 High10, yuv420p10le, 1080p. Fixar caminho/hash/taxa/duração/faixas. Hashes em fluxo, memória limitada; não acumular vídeo raw nem vetores de todos os quadros. Comparar até EOF e provar contagem independente. Não basta um recorte de 60 segundos nem um vídeo sintético.
- Desempenho: release, 1/2/4 threads quando suportado; medir wall/user/system, FPS, fator sobre a taxa do arquivo, RSS, carga e pressão. Tempo real exige FPS ≥ taxa da fonte em 1080p10, sem sacrificar igualdade. Medir também memória e custo da configuração de threads; não declarar tempo real por extrapolação de SD ou quadros intra.
- Fuzz: campanha determinística CPU de 600 s, sementes registradas, corpus positivo, mutações/truncamento de SPS/PPS/slices, referências, send/receive/finish/flush e recuperação. Zero pânico, fonte exata arquivada; campanha com fonte alterada não fecha a etapa afetada.
- Player: Vulkan → H.264 próprio → ponte. Unsupported em construção/send/receive/EOF muda backend com replay limitado; Invalid recupera no próximo random access sem queda permanente e preserva saída completa anterior. Flush/busca/troca mantêm limites de 16.384 pacotes/64 MiB e 64 quadros/128 MiB. Hi10p passa pelo próprio, com teste do worker real e framemd5 igual ao crate.
- Execução da sessão principal; revisão independente somente leitura nas etapas de motor/concorrência. Código legado GLM não está aprovado: auditar e corrigir em worktree de quarentena, sem merge na main nem ligação de código reprovado. A promoção dessa origem aguarda aprovação da prova, conforme a ordem anterior do orquestrador.
- CPU somente: quiet-run, nice 19, CPU 0–3, quota 300%, máximo -j 4, sem GPU/janela/áudio físico. Guardas 3.8 → A.3 → capturas 7 → timing 7.8 têm prioridade. Fontes de mídia, Steam e outras sessões não são alterados.
- Medir cota ao fechar cada etapa e antes de trabalhos grandes. Parar em **95% usado**, registrando código/testes/provas/pendências, para preservar 5% de reserva. Nenhum push ou instalação.

## Etapas

- [x] 4.H0 Inventariar parser/código parcial, fixar origem em quarentena e medir baseline sem crédito de aprovação; localizar o episódio Hi10p e classificar o corpus. Prova: hashes/origem, testes CPU atuais, relatório FATE completo de baseline com todos os arquivos e motivos, metadata do episódio. Não mudar parser/decoder antes deste plano.
- [x] 4.H1 🔍 Fechar núcleo 4:2:0 8/10 bits: CAVLC/CABAC, intra/inter, referências, transformadas, scaling e deblocking, corrigindo cada divergência com vermelho→verde. Prova: `quiet-run cargo test --release -j4 -p rpv-h264sw`, sweep FATE pinado com diferente=0, mínimo igual positivo por profundidade/entropia/tipo, testes do parser da fase 2 sem regressão, Clippy/fmt e revisão.
- [ ] 4.H2 🔍 Episódio Hi10p integral e robustez do núcleo. Prova: comparador de hashes em fluxo até EOF (contagem independente, zero diferentes/recusas/fallback), 600 s de fuzz sem pânico, limites/flush/recuperação exercitados, fontes e oráculos congelados. Rodadas parciais permanecem parciais.
- [ ] 4.H3 🔍 Tempo real 1080p10 com orçamento de threads. Prova: medidas release 1/2/4 quando suportado, FPS ≥ fonte, igualdade mantida no corpus e no episódio; RSS/carga/pressão e tempo total registrados. Paralelismo só após perfil; filas e leases/referências limitados e revisão de concorrência.
- [ ] 4.H4 🔍 Expandir 4:2:2 e 4:4:4, 8/10 bits. Prova: FATE e fixtures pequenas pinadas de cada formato/profundidade/entropia, frames não vazios iguais à FFmpeg, lista fora explícita, fuzz 600 s da fonte final e regressões de geometria/recorte/deblocking. Preservar o gate Hi10p.
- [ ] 4.H5 🔍 Integrar no player após aprovação do código/prova: placa → H.264 próprio → ponte. Prova CPU do worker e da fachada, hashes iguais ao crate em 8/10 bits e formatos aprovados, Unsupported nas três fases, corrupção, múltiplas fatias, EOF, busca/flush e memória limitada. Workspace Clippy/all-targets/-D warnings, fmt, Windows check e testes CPU pertinentes; manifestos gráficos intactos. Commit local por etapa e plano mestre/handoff atualizados; não marcar toda a fase 4.

## Riscos

- O trabalho GLM possui versões CAVLC/CABAC e uma tentativa High10 ainda não aprovadas. Ter código não prova cobertura nem correção; não promover um sweep que altera PTS, ignora frames ou recalcula o escopo conforme os erros.
- 10 bits amplia intermediários, QP, predição, scaling e limiares do deblocking; um erro pequeno aparece como ruído em milhares de quadros. Exatidão é gate antes de desempenho.
- Episódio inteiro pode consumir dezenas de minutos por rodada. Medir primeiro uma amostra e guardar hashes, nunca raw integral em RAM/disco. Não extrapolar sucesso do prefixo.
- Paralelismo de frames exige respeitar referências e publicação após deblocking; paralelismo de fatias exige fronteiras e filtro entre fatias. Não desligar filtro nem alterar precisão para alcançar FPS.
- Reserva semanal pode interromper o trabalho antes de fechar tudo; registrar a porcentagem real e o primeiro gate pendente, sem declarar concluído.

## Decisões

- Em 09/11, main tem apenas parser/DPB H.264 para Vulkan; o player ainda usa a ponte para Hi10p. Usar crate irmão mantém a reconstrução de pixels separada do caminho de hardware.
- Clone GLM está limpo, em `43cae4e`, descendente de `244ffdb`; há uma tentativa High10 adicional à nota anterior. Isso não é aprovação. Baseline e correções ficam isolados da main enquanto a prova é levantada.
- Norma já disponível em `target/specs/h264.pdf` e `.txt` (fase 2); as cláusulas normativas, não o comportamento de erro de um decoder, decidem a implementação. FFmpeg é oráculo externo de pixels e ferramenta de diagnóstico.
- Não disparar outra fila de agentes nem reaproveitar a cota esgotada do Ollama; a sessão principal faz o trabalho. Nenhum custo externo adicional de GPU/API.

## Evidência 4.H0 — 09/11

- Quarentena em `/home/pedro/dev/worktrees/rpv-h264-codex`, branch `codex/h264-software`, origem GLM `43cae4e`; não promovida à main. Parser trazido por patch de três vias preservando os campos e testes atuais. A compilação inicial falhou por mudança de API de `VideoFrame`/campo HDR; só a adaptação dessa API antecedeu a medida de pixels.
- Baseline: 7 testes do parser + 37 do decoder verdes. Sweep dos 195 arquivos pinados: **79 iguais, 93 fora, 23 diferentes**. Lista completa por arquivo e motivo em `target/h264-software-20261109/baseline-compat-sweep-full.log`; origem, hashes dos vetores e norma em `baseline-origin.json`. Isso reprova 4.H1; os testes unitários não concedem aprovação à origem GLM.
- Inventário de 837 arquivos do SSD encontrou episódio real Hi10p em 1440×1080 (4:3): `[Anitsu] Yamato - The Quest for Iscandar - TV 01 [BD 1080p] [EE86B254].mkv`, 24000/1001 fps, 1506,474 s, 2.076.013.510 bytes. SHA-256 `3f805d7fbeb8421d579818d78b6c1d51699cf3dfa78afdafe159db69cfc7e09c`; metadata em `target/h264-software-20261109/episode.json`. Ainda sem prova integral própria.
- Próximo: corrigir as 23 divergências dentro do escopo com regressões; manter 4.H1 aberta até o sweep inteiro passar. Cota lida às 11:47 UTC: **85% usado**, reserva começa em 95%.

## Evidência parcial 4.H1 — 09/11

- As 23 divergências do baseline foram corrigidas na quarentena: sweep integral mais recente **195 = 102 iguais / 93 fora / zero diferentes**, com mínimo igual 102. Log `target/h264-software-20261109/qualified-cpu-parser-fate.log`, saída completa `/tmp/quiet-run-i_2alhl2.log`; preserva a lista nominal dos 93 excluídos. Nenhum desses resultados veio da ponte como decoder.
- Regressões vermelho→verde cobrem CABAC 8×8 inferido, QP/QPC negativo em Hi10p, deblocking escalado, IDCT 8×8 e ordem das passadas, referências Intra8, interleaving CAVLC 8×8, sintaxe direct8/transform8, PCM 10 bits, contextos entre fatias, offset ponderado Hi10p e coeficientes válidos acima de 16 bits. Há 11 fixtures de pixels autocontidas (216 KiB), com hashes nativos fixados e proveniência em `tests/data/README.md`.
- A revisão independente achou limites e recuperação incompletos; as correções têm testes que falham antes: orçamento físico agregado DPB/reconstrução, créditos de saída, referência com SPS incompatível, CABAC truncado/sem terminador, erros de croma propagados, metadados por quadro, slice bounds linear, descarte de gaps obsoletos, eventos de parser limitados, diferença de POC em i64 e recuperação de IDR dentro de pacote. Quadros completos retidos por reordenação são preservados na ordem de bump do parser, inclusive antes da nova IDR, sem copiar pixels no caminho normal.
- Contratos adicionados ao parser: `pending_outputs() -> Vec<(u8, i64)>` fornece apenas metadados dos quadros completos pendentes; `recover_after_error(bool) -> bool` pode conservar uma AU random access já validada, descartando o DPB inválido. O limite de eventos é aplicado antes de cada NAL/decode/gap. NALs são contados antes de expandir os vetores. O orçamento de 384 MiB é DPB/reconstrução, incluindo snapshots Arc e recuperação, **não RSS total**; também existem payload transacional e fila de saída de 128 MiB/64 quadros.
- Até aqui: 61 testes unitários do decoder, 11 fixtures, smoke autocontido e 8 testes de recuperação; Clippy dos três crates tocados e fmt verdes. Testes CPU de parser/core também verdes. A revisão final das últimas correções ainda está em andamento; **4.H1 permanece aberta até o parecer final**.
- Prefixo real Yamato: **240 quadros idênticos**, 11,061 s com oráculo, 21,699 q/s, uma thread nativa, explicitamente **parcial**. Isso não prova o episódio nem desempenho em tempo real. Próximo: congelar fontes/binários, fuzz de 600 s e comparação integral até EOF; só depois medir desempenho isolado.

## Fechamento 4.H1 em quarentena

- Parecer independente final: sem bloqueador adicional para congelar e iniciar provas longas; não autoriza promoção do GLM nem ligação no player. O núcleo continua isolado na branch `codex/h264-software`, commit `636f7db`.
- Fonte final congelada em `target/h264-software-20261109/frozen-h1/`: 94 fontes/fixtures, três executáveis, FFmpeg e mídia pinados. Manifesto SHA-256 `d2bb6a4fca7b87d1525d9682f9c3c8b6f62d51afa781ae791557d7ad93898d81`. O sweep desta exata fonte passou novamente: **102 iguais, 93 exclusões nominais, zero diferentes**. Relatório estruturado `frozen-fate-results.json`; saída completa `frozen-fate.log`. Oito recuperações finais verdes em `final-recovery-eight.log`.
- Regressão do parser da fase 2: **191 arquivos/19.234 outputs iguais, quatro FMO software, zero falhas**, em `parser-final-fate-order.log`. Nenhuma GPU utilizada.
- 4.H2 iniciada às 12:59 UTC: fuzz determinístico de 600 s e Yamato integral contra FFmpeg, executáveis congelados, uma unidade nice 19/afinidade 0–3/quota 300%/4 GiB, sem GPU. Carga e pressão registradas por minuto. Não contar rodadas em andamento como aceitas. 4.H3–4.H5 seguem abertas.

## Evidência 4.H3 — 10/11

- Branch `feat/h264sw-threads` (worktree `rpv-h264-threads`, a partir de `codex/h264-chroma` `e63e332`). Commits: `29cf253` threading por quadro com progresso por linha de MB; `ece30ba` PPS re-derivado quando o SPS com o mesmo id muda; `0ca7d07` padrão de croma do Intra_16x16 ignorado em 4:4:4, como no FFmpeg; `278588d` acesso a linhas e esperas de referência inline. Provas na fonte `278588d`, árvore limpa. Artefatos em `target/h264-software-20261109/perf-h3-threads/` (`results.jsonl` com carga, pressão, RSS e unidades concorrentes amostradas a cada 10 s).
- Perfil antes de paralelizar (trecho 20, 1 thread): compensação de movimento ~39% (montagem 17%, croma 11% com divisão inteira por amostra, luma 10,6%), deblocking ~21%, CABAC 6%, memmove 4,4%, crop 3,5%. Correções de thread única: janela de referência em bloco com filtros especializados por largura, croma sem divisão, média/cópia por linha na bipredição, deblocking por linha pulando arestas com bS zero e calculando só as arestas internas necessárias. Amostras de CPU em 600 quadros: 49K → 42K (~15%).
- Paralelismo: um worker por quadro (até `threads`, 1/2/4 ou auto ≤ 4; 1 mantém o caminho síncrono original). Cada linha de MB é publicada quando a seguinte foi construída e filtrada; MC e B_Direct esperam só as linhas que leem. Erro é determinístico: snapshot por envio, drenagem, restauração e replay síncrono, retornando o mesmo erro e os mesmos quadros de 1 thread. Quadros de lotes não confirmados ficam retidos; no máximo 16 lotes. `#![forbid(unsafe_code)]` mantido.
- Igualdade: **episódio Yamato inteiro com 4 threads, 36.119 iguais / 0 diferentes** contra `ffmpeg-full/full.framemd5`, até EOF. FATE com 4 e com 1 thread: **195 = 109 iguais / 86 exclusões nominais / 0 diferentes**. Regressão de ordem do parser: **191 arquivos, 19.234 outputs, 4 FMO software, 0 falhas**. Fixtures verificadas a 1, 2 e 4 threads.
- Fuzz 600 s ininterrupto com 4 threads, cada mutação decodificada a 1 e a 4 threads com hashes comparados, watchdog de 60 s por stream: **16.686 mutações, 0 pânicos, 0 divergências, 0 watchdog**, 57 streams de corpus.
- Testes de ambos os crates na fonte final: 114 passaram, 0 falharam; Clippy `-D warnings` e fmt verdes. Correções da revisão com vermelho→verde em `redgreen/`: `resent_sps_rederives_the_stored_pps` e `intra16x16_chroma_pattern_is_ignored_in_444`.
- Desempenho release (fps; fonte 23,976). Nenhuma outra unidade `rpv-cpu-heavy` ativa na matriz; carga 1 min 3,2–6,2.

| Entrada | 1 thread | 2 threads | 4 threads |
|---|---|---|---|
| trecho 00 (1.599 q) | 29,9 | 57,2 | 93,9 |
| trecho 10 (1.879 q) | 26,0 | 50,3 | 78,8 |
| trecho 20 (2.978 q) | 28,8 | 55,5 | 94,8 |
| episódio (36.119 q) | 25,8 | 50,0 | **77,1** aceite · 63,9 com MD5 |

- RSS máximo: 124 MiB (1 thread), 162–176 MiB (2), 225–260 MiB (4). CPU medida pelo `time`: 99% / 192–195% / 296–328%. O episódio com 1 thread já supera a fonte (25,8 fps, 23 min 22 s).
- Aceite ≥ 36 fps: **77,072 fps, episódio inteiro, 4 threads, EOF**, 7 min 49 s, com `benchmark-hold` tomado e liberado. Registro honesto: um teste guardado de AV1 iniciou no mesmo segundo e rodou em paralelo 1 min 43 s (carga 1 min até 11,2; pressão avg10 até 60,8%). Contenção só reduz fps, então o veredito se mantém; o número limpo seria igual ou maior.
- Riscos: em modo com threads um erro de reconstrução pode aparecer numa chamada posterior a `send` (sempre com o mesmo erro e saída de 1 thread após o replay); `flush` drena e pode demorar até os workers do lote terminarem. Falta a revisão de concorrência 🔍 antes de marcar 4.H3.
