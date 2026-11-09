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
- [ ] 4.H1 🔍 Fechar núcleo 4:2:0 8/10 bits: CAVLC/CABAC, intra/inter, referências, transformadas, scaling e deblocking, corrigindo cada divergência com vermelho→verde. Prova: `quiet-run cargo test --release -j4 -p rpv-h264sw`, sweep FATE pinado com diferente=0, mínimo igual positivo por profundidade/entropia/tipo, testes do parser da fase 2 sem regressão, Clippy/fmt e revisão.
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
