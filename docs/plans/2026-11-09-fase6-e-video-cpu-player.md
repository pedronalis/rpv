# Fase 6 e vídeo CPU aprovado no player

Objetivo: fechar as provas dos contêineres próprios e retirar da ponte os codecs de vídeo CPU já aprovados, preservando apresentação e recuperação.
Autorização: Pedro/Claude em 09/11; execução CPU enquanto as provas gráficas esperam, commits locais e nenhum push. Parar em 95% de uso semanal, reservando 5% para 3.8/A.3/7.8.

## Contratos

- Seleção de contêiner compartilhada na abertura/busca/troca: assinatura → demuxer próprio → ponte somente em Unsupported ou formato desconhecido. Invalid/Io não viram sucesso silencioso. AVI usa a rota unpacked já integrada; Ogg conserva épocas de links/formatos.
- Ordem de vídeo: Vulkan próprio quando suportado → CPU própria aprovada → ponte. Escopo CPU: VP8, MPEG-1/2, MPEG-4 ASP/H.263 já aprovado, Theora, ProRes, DNxHD/HR, VC-1 progressivo e VP9. H.264/HEVC/AV1 CPU e VC-1 entrelaçado ficam fora desta ligação.
- Preservar GOP replay limitado, descarte de quadros já entregues, limites de filas/memória, drain no EOF, flush/seek e recuperação no próximo quadro-chave. Unsupported muda de backend; corrupção não torna a queda permanente. Metadados e PTS passam pelo mesmo caminho do player.
- Prova de pacotes cobre metadados, bytes, PTS/DTS, flags, índices e EOF contra a ponte. Diferenças de representação permitidas precisam de contrato explícito e teste; não afrouxar tolerâncias para declarar zero diferenças. Corpus ausente/rodada vazia não passa.
- Framemd5 do caminho CPU do player igual ao do crate para os mesmos pacotes, dimensões/profundidade/PTS e drain; referência FFmpeg complementar conserva os limites já aprovados do codec. Testes normais autocontidos; corpus externo opt-in falha se faltar.
- Nenhuma prova GPU, janela ou áudio físico nesta frente. CPU via quiet-run, nice 19, CPU 0–3, máximo -j 4. Todos os candidatos e hashes das guardas 3.8/A.3/capturas/7.8 permanecem intactos; não editar seus helpers nem timing.rs/checker pinados.

- API adicionada ao adaptador VC-1: `rpv_vc1::Decoder::new(&StreamInfo) -> Result<Decoder>`, `drain() -> Result<()>`, implementação de `VideoDecoder`; tipos públicos de rpv-core intactos. Simple/Main e Advanced progressivo suportado usam a CPU; entrelaçado, Advanced B e demais variantes recusadas seguem para a ponte.

## Etapas

- [x] 6.1 Auditar integração existente e corpus/evidências; fixar inventário por contêiner e plano de prova. Prova: inventário/hash em target/phase6-20261109, testes playback_source e oráculos atuais dos seis crates.
- [x] 6.2 🔍 Fechar pktcmp de AVI, TS/M2TS, PS/VOB, Ogg, ASF/WMV e FLV e fuzz; corrigir diferenças com vermelho→verde. Prova: relatórios por arquivo, zero diferenças no escopo, campanhas determinísticas com mutações positivas/zero pânico, fallback explícito para variantes sem suporte; testes/clippy/fmt e revisão independente. Marcar fase 6 só após conferir cada família.
- [x] 4.C1 🔍 Adaptar os oito codecs CPU aprovados ao caminho do player e a seleção placa→CPU→ponte. Prova: regressões da seleção, Unsupported, corrupção, replay, busca/flush/drain, limites e metadados; framemd5 do player igual ao crate por codec, incluindo quadros B e profundidades aprovadas.
- [x] 4.C2 🔍 Provas externas dos caminhos completos e fechamento da integração. Prova: vetores aprovados/arquivos reais por família, saída não vazia e EOF/PTS iguais; testes CPU pertinentes, Clippy workspace/all-targets/-D warnings, fmt e Windows check se interfaces comuns mudarem; candidatos congelados intactos e revisão independente. Não marcar toda fase 4: outros codecs e desempenho continuam pendentes.

## Riscos

- Contêineres podem normalizar pacotes/cabeçalhos de forma diferente; distinguir variante Unsupported de diferença real. Comparação não pode consumir somente o primeiro argumento nem omitir arquivos silenciosamente.
- Decodificadores têm APIs distintas de pacote/saída e campos de cor. Uma adaptação deve preservar as filas e o resultado normativo aprovado.
- Usar toda a cota impediria corrigir as provas gráficas; medir novamente ao concluir cada etapa e parar ao atingir 95% usado.

## Decisões

- Em09/11, playback_source já seleciona TS/PS/AVI/FLV/ASF/Ogg nativos por assinatura e possui regressões de fallback. Não duplicar essa implementação: fechar o que faltar nas provas e nos casos reais.
- Medida inicial da cota: 83% usado, janela 10080 min, evento 08:16:58 UTC. Reserva de 5% é limite de parada, não convite a gastar o saldo restante.

## Evidência da fase 6 — 09/11

| Família | Arquivos | Pacotes iguais | Diferentes | Mutações em 600 s |
|---|---:|---:|---:|---:|
| AVI | 23 | 60.468 | 0 | 8.536.683 |
| TS/M2TS | 18 | 45.849 | 0 | 977.034 |
| PS/VOB | 8 | 59.095 | 0 | 924.865 |
| Ogg, inclusive 12 cadeias | 35 | 2.129 | 0 | 1.083.978 |
| ASF/WMV | 9 | 58.944 | 0 | 1.128.327 |
| FLV | 10 | 67.574 | 0 | 3.686.163 |

- Total: **103 arquivos, 294.059 pacotes, zero diferentes, zero pânicos**. Inclui cinco cópias integrais do Bokurano 18 em AVI/TS/VOB/ASF/FLV. `id3.ts` tem somente dados, nenhum A/V nos dois lados: negativo explicitamente reprovado, fora dos 103 positivos.
- Inventário SHA-256: `target/phase6-20261109/audit.json`. Resultados e logs por arquivo: `packets-final-v2/results.json`. Fontes/fixtures/checker congelados em `frozen/`; campanhas aceitas em `fuzz-accepted.json`. Corpus vazio, metadata ausente e argumento extra não aprovam; negativos CLI exercitados de verdade.
- Vermelho→verde: ASF truncado perdia 1.218 bytes; Ogg atribuía keyframe a outro pacote pela granule e invertia o bit intra VP8; AVC truncado no FLV era keyframe; MP3/AC-3 do FLV tinham taxa incorreta/ausente. AAC raw mantém sua ASC mesmo com bytes que imitam ADTS.
- `playback_source` já cobre abertura/busca/troca por assinatura, com queda por Unsupported/formato desconhecido e Invalid/Io preservados. AVI desempacota DivX no player, com regressão contra `mpeg4_unpack_bframes`; pktcmp compara pacotes na representação original. Não duplicada a seleção existente.
- Gate: inicialização, tipo/codec/idioma/timebase, geometria, taxa/canais, stream/PTS/DTS/keyframe e bytes até EOF. Duração inferida de pacote não é declaração uniforme dos contêineres; não entra na igualdade. Duração Ogg encadeada mantém o contrato por link.
- Revisão independente somente leitura sem bloqueadores nos três parsers e no comparador. Testes/Clippy -D warnings/fmt e Windows check verdes; comandos no guia de corpus. Nenhuma GPU usada.
- Quatro manifestos protegidos e seus **1.954 pins** conferidos, hashes anteriores preservados. Guardas 3.8/A.3/capturas/7.8 ativas; nenhum latch Xid.

### Inicialização em banda: exceções testadas do pktcmp

- TS/PS entregam H.264/HEVC/MPEG-1/2 Annex-B nos pacotes; a FFmpeg também extrai esses cabeçalhos para extradata. Permite-se somente extradata nativa vazia, codec igual e referência com start code, nessas extensões. Cada caso aparece no log; todos os pacotes continuam byte-idênticos.
- AAC LATM em TS carrega StreamMuxConfig nos pacotes. A exceção exige TS/M2TS, nativo Aac sem extradata e ponte `aac_latm` com configuração não vazia. Não se aplica a AAC raw nem a MKV/MP4/FLV.
- CodecPrivate/ASC não vazios divergentes reprovam. Negativos por contêiner/codec e testes vermelho→verde preservados. Não há tolerância nos bytes de mídia.

## Integração CPU e revisão — 09/11

- Factory compartilhada pelo worker: Vulkan → CPU própria → ponte; oito famílias autorizadas, sem ligar H.264/HEVC/AV1 CPU. Inicialização MPEG-1/2/4 é reenviada após flush; drain libera referências atrasadas. Testes normais cobrem seleção, hashes, PTS, formato, cor, EOF e repetição após busca, inclusive o worker completo.
- Replay limitado a 64 MiB/16.384 pacotes, contando overhead; saída de recuperação a 64 quadros/128 MiB. Unsupported na entrada, saída ou EOF aciona a queda sem duplicar PTS já entregues. Corrupção mantém o backend próprio, entrega os quadros completos anteriores e espera nova chave antes de reconstruir referências.
- Revisão independente corrigiu: cabeçalhos VC-1 consumidos fora de ordem, estado parcial do AU em erro, held perdido no decoder e no facade, drain não repetível, ambiguidade de múltiplos AUs no mesmo pacote e crescimento das filas. Cada caso tem regressão vermelho→verde. Adaptador não duplica planos para preservar o held; publica a imagem somente após validar o AU inteiro.

| Família CPU | Arquivos externos completos | Quadros iguais | Diferentes |
|---|---:|---:|---:|
| MPEG-2 | 9 | 444 | 0 |
| MPEG-4 ASP/H.263 | 13 | 865 | 0 |
| Theora | 2 | 18 | 0 |
| ProRes | 8 | 15 | 0 |
| DNxHD/HR | 9 | 32 | 0 |
| VC-1/WMV3 progressivo | 6 | 184 | 0 |
| VP8 | 17 | 844 | 0 |
| VP9 | 571 | 7.242 | 0 |
| **Total** | **635** | **9.644** | **0** |

- `target/phase4-player-20261109/external-results.json` contém hashes por quadro, dimensões, formato, cor e PTS; teste usa a mesma fachada e a abertura de contêiner do player, comparadas com construtores independentes dos crates. MPEG-1 e demais fixtures pequenas também passam na suíte normal: 12 arquivos/80 quadros, repetidos após flush, e os mesmos 80 pelo worker de mídia.
- VP9: identidades dos 592 vetores conferidas; a prova do player usa 571 arquivos completos de até 200 quadros/pacotes. Os 21 longos/sem contagem explícita conservam a prova anterior do crate; não são contados como prova completa do player. Quatro MPEG-4 fora do subconjunto aprovado e VP3 ficam nominalmente fora desta ligação.
- Os dois VC-1 entrelaçados dão 43 quadros idênticos à ponte na queda real. O adaptador progressivo não recebe crédito pelo decoder entrelaçado do crate.
- `SMM0005.rcv` entrega os 24 pacotes e a ponte retorna Invalid ao pedir o EOF; a CLI FFmpeg reproduz o erro. Original preservado como falha, sem afrouxar Invalid/Io. O gate usa um remux MKV cujos 24 payloads são comparados byte a byte com o RCV fixado, até consumir todo o original; os 24 quadros completos entram na linha VC-1 acima. Essa limitação do demux de teste RCV permanece documentada.
- Seguimento da fase 6: FourCC vídeo RIFF ignora caixa nas tags conhecidas e preserva nomes desconhecidos; DVR passa a Mpeg2. AVI classifica VOP mesmo quando idx1 discorda. Busca interleaved/NI compartilha a seleção de âncoras, com 4.096 probes/256 KiB por operação, sem nova varredura na abertura; esgotamento é Invalid explícito e não aplica busca parcial. Regressões reais com índice I/P invertido e 4.097 entradas adversariais, vermelho→verde.
- Repetição pktcmp: **104 arquivos/294.087 pacotes iguais/zero diferentes**, incluindo GMC AVI; o negativo sem A/V continua fora da contagem. Nova evidência não substitui os arquivos congelados da fase 6.
- Gate desta integração não fecha desempenho nem os outros codecs da fase 4. As provas gráficas continuam nos candidatos anteriores, sem atribuir seus resultados ao novo binário.

- Verificação CPU final: **215 testes normais** (142 dos dez crates, 65 do caminho de mídia/seleção, 8 do pktcmp), Clippy workspace/all-targets/-D warnings, fmt e Windows check verdes. Binário Linux novo compilado; nenhuma instalação nem execução gráfica atribuída a ele.
- Fuzz final de 600 s: AVI **8.091.524**, ASF **1.684.060**, adaptador VC-1 **26.719** mutações, zero pânicos. `fuzz-accepted.json` identifica a campanha por crate e confere fontes de produção/campanha; tentativas AVI cuja fonte mudou ficam preservadas e descartadas. VC-1 do lote misto é aceito separadamente porque suas fontes permaneceram idênticas. No ASF, só o arquivo de testes unitários não compilado pela campanha recebeu formatação depois.
- A revisão do facade também exigiu preservar saída já pendente durante uma queda subsequente. A matriz Invalid→reset, com/sem fallback, falha no código anterior; fallback agora mantém a fila anterior e aplica cutoff e limites conjuntos ao replay novo. Revisão final somente leitura sem bloqueadores.
- Reserva: leitura 09:54 UTC ainda **84% usado**, limite de parada 95%. Guardas 3.8/A.3/capturas/7.8 ativas, quatro manifestos/1.954 pins intactos; nenhum Xid no journal desde o início desta frente CPU.

### Fechamento 4.C2

- Última repetição após a última correção do facade: `external-final-facade.log`, exit 0, **635 arquivos completos/9.644 quadros iguais/0 diferentes** e **43 quadros iguais na queda VC-1 entrelaçada**. `audit.json` confere fontes, binários, entradas, contagens e recursos protegidos.
- Fonte da integração: commit local `f39c3a7`. Manifesto de evidência: `75823e11e556ca4907f8ec8fe48d555b0766f7bf700f7224c435d191b3ede092`, **1.474 pins**, incluindo 784 fontes/fixtures e logs completos. Binário compilado/congelado: `4299b06f3300631deb67f64cf433f7b775fd01f4e5a406d3a469349504fcae7b`.
- Reserva final medida: **84% usado**, evento `2026-11-09T10:04:28.895Z`; parada em 95% continua obrigatória para trabalho futuro. Sem push, sem instalação e sem promover candidatos gráficos.
- Próximo: acompanhar a sequência já armada 3.8 → A.3 → capturas 7 → timing 7.8 e corrigir somente reprovação real. O restante da fase 4 e as provas de desempenho continuam abertos.

## HEVC software próprio no caminho CPU — 09/11

- Ordem: placa → `rpv-hevcsw` → ponte (de novo em produção desde o aceite de tempo real abaixo). `Software::new` cria o decoder HEVC com 4 workers fixos (como VP9, sem depender de `RPV_THREADS`); `finish` chama `drain()`. A queda da placa no meio do fluxo também passa pelo HEVC próprio antes da ponte. Unsupported na abertura, no envio, na saída ou no EOF reaproveita o replay limitado já existente; Invalid mantém o backend próprio e espera a próxima chave.
- Lacunas que continuam na ponte (Unsupported → replay): profundidade fora de 8/10/12 e luma≠croma (`TSUNEQBD_A`), 4:0:0 e planos de cor separados, NAL multicamada/profile space/SPS 3D, área acima de 16.777.216 amostras de luma (8K) e uma imagem sozinha acima de 64 MiB retidos ou na saída (4:4:4 de 10/12 bits acima de ~11,2 M amostras). As duas últimas eram Invalid no crate, o que deixaria o player sem vídeo esperando chave para sempre; agora são Unsupported, com regressões vermelho→verde no crate e fixtures reais de 2 quadros (`area-8192x2064.hevc`, `rext444-4096x2752.hevc`) que caem na ponte com saída idêntica a ela.
- Fora do decoder: a ponte e o upload do renderizador só aceitam 8/10 bits, então HEVC de 12 bits continua sem reprodução CPU (antes Unsupported na ponte, agora Unsupported no upload). `EXT_A_ericsson_3` tem extensão de SPS que o parser recusa como Invalid na abertura; a FFmpeg 8.1.3 também não entrega nenhum quadro. Ambos sem oráculo, fora da contagem.
- Vermelho→verde: com a ligação removida, 5 testes do player falharam por backend `ffmpeg` (seleção, framemd5/flush do player, worker de mídia, queda por capacidade, corrupção HEVC) e 3 do crate por Invalid; com ligação e correção, crate 15+6+1 e player 139 testes verdes (`target/phase4-hevcsw-player-20261109/{red,green}.log`).
- Fixtures normais pelo facade e pelo worker de mídia, comparadas com o crate serial (1 worker) e repetidas após flush: `tiny.hevc` Annex-B 8 bits com B, `ts-hevc-ac3.ts` 8 bits, `hevc.mkv` 10 bits hvcC. Corrupção HEVC preserva o quadro completo anterior, não cai para a ponte e volta na próxima chave.

| Prova pelo facade CPU (sem placa) vs `/usr/bin/ffmpeg` 8.1.3 framemd5 | Arquivos | Quadros | Diferentes |
|---|---:|---:|---:|
| Conformância HEVC 4:2:0 8 bits | 166 | 8.527 | 0 |
| Conformância 4:2:0 10 bits | 11 | 906 | 0 |
| Conformância RExt 4:2:2 10 bits | 4 | 45 | 0 |
| Conformância RExt 4:4:4 8 bits | 1 | 20 | 0 |
| Conformância RExt 4:4:4 12 bits | 4 | 13 | 0 |
| Fixtures 8 bits (Annex-B, TS) | 2 | 79 | 0 |
| Fixtures 10 bits (MKV, MP4, MP4 fragmentado) | 3 | 144 | 0 |
| **Total** | **191** | **9.734** | **0** |

- 188 identidades SHA fixadas conferidas; 2 fora (acima), nenhum diferente. Backend `native` do início ao EOF em todos os 191. Resultado por quadro em `target/phase4-hevcsw-player-20261109/conformance-results.json` (sha256 `bac9c374…352b39f`), log `conformance.log`, 237,9 s.
- Desempenho da primeira ligação (uma AU por vez): Guin Saga E14 1080p Main 10, 120 s, **13,24 q/s** (55% do tempo real) contra 133,2 q/s da ponte. Por isso o orquestrador tirou o HEVC próprio da frente da ponte até ele passar de 36 q/s pelo player; ver a seção seguinte. Log `perf.log`.
- Gate verde pela guarda: **279 testes** de `rpv-hevcsw` e `rpv` (0 falhas), Clippy workspace/all-targets/-D warnings, fmt e check/Clippy -D warnings `x86_64-pc-windows-gnu` (`gate.log`). Nenhuma GPU, janela, instalação ou prova de timing usada; scripts e provas congeladas da fase 3 intactos.

## HEVC próprio em tempo real pelo player — 09/11

- Perfil pela guarda (perf, release): MC e transformada inversa eram os maiores custos. No x86-64 base (SSE2) o produto i32 vira emulação `pmuludq`; com operandos i16 em forma de produto escalar o compilador gera `pmaddwd` (conferido no assembly). Restante depois das correções: MC ~21% (`luma/chroma_pred_q` + `put_*`), transformada ~10%, coeficientes ~9%, CABAC ~7%, deblock ~4%, conversão de saída ~4%.
- Correções no crate, todas bit-exatas: filtros QPEL/EPEL e matrizes da transformada em i16 com somas em pares (`pmaddwd`), janela com borda só onde a referência sai da imagem, buffers de MC reaproveitados, transformada esparsa por linhas não nulas, escrita direta de uni/bi-predição, agendador de lote que prioriza o caminho crítico (maior altura de dependência, depois ordem) e conversão de saída paralela em ordem.
- Lote no worker CPU do player: o adaptador `HevcBatch` junta até 24 AUs (limitado também a 150 MiB de saída estimada; 1080p 10 bits começa em 12 e sobe para 24 com o tamanho real do quadro) e chama `send_batch`, transacional. Chave fecha o lote anterior; EOF envia o resto e drena; flush/busca descarta o pendente; Invalid no lote repete as AUs uma a uma para preservar a recuperação na próxima chave. Orçamento do decoder no player 160 MiB (fila de saída e reconstrução do lote); uma imagem sozinha acima de 64 MiB continua Unsupported → ponte. Filas do player intactas (64 quadros/128 MiB).
- Bancada do crate (480 quadros, CPUs concorridas, sem registro de carga): 12,9 → 16,5 q/s com MC nova; lote 10 35,1; lote 24 ~40–41; uma AU por vez 19,8.

| Guin E14, 120 s (2.875 quadros), facade CPU release, guarda 4 CPUs/300% | HEVC próprio | Ponte | loadavg 1 min início→fim | Outras `rpv-cpu-heavy-*` ativas |
|---|---:|---:|---|---|
| Uma AU por vez (primeira ligação) | 13,24 | 133,2 | não registrado | não registrado |
| Lote, orçamento 64 MiB | 33,45 | — | não registrado | concorrido, não registrado |
| Lote, orçamento 160 MiB | 36,45 | — | não registrado | concorrido, não registrado |
| Tentativa 21:36 | 37,09 | — | 4,85→6,28 | 62156 |
| Tentativa 21:46 | 35,54 | 166,24 | 9,51→9,27 | 143582, 146458, 146722, 152076 |
| Tentativa 21:52 | 35,38 | 143,61 | 5,10→9,83 | 173155, 174306, 175871, 178046, 178126, 178713 |
| Tentativa 22:09 | 34,59 | 181,67 | 5,46→7,57 | 346753, 350929, 352370, 360480 |
| Com `benchmark-hold`, 22:12 | 36,91 | 213,86 | 9,66→7,30 | 376787 (iniciada antes da trava) |
| **Aceite, 22:15, `benchmark-hold`** | **37,92** | 204,05 | 5,94→9,01 | **nenhuma** (19 amostras de 5 s) |

- Aceite: **37,92 q/s ≥ 36** (158% do tempo real de 23,976 q/s) numa janela sem outra unidade pesada, com a trava `target/cpu-proof-arbitration/benchmark-hold` criada às 22:12:04 e removida às 22:16:40; a guarda continuou cedendo às provas de timing (quatro tentativas anteriores saíram com 75 e não contam). Produção volta a preferir o HEVC próprio (placa → `rpv-hevcsw` → ponte); a chave de teste saiu e o teste de seleção agora exige backend próprio em produção. Logs `batched-perf-*.log`.
- Conformância depois das mudanças: crate 186 iguais/0 diferentes/2 fora; player 191 arquivos/9.734 quadros iguais/0 diferentes/2 fora, `conformance-results.json` com o mesmo sha256 `bac9c374…352b39f` (`batched-*-conformance.log`). Gate pela guarda: **281 testes** de `rpv-hevcsw` e `rpv`, Clippy -D warnings, check e Clippy `x86_64-pc-windows-gnu`, fmt (`batched-gate.log`).

## Velocidade 1080p e 4K dos decodificadores próprios — 10/11 (só medição, nada otimizado)

- Método: clipes de 30 s (719 quadros a 23,976 q/s) cortados de um episódio real 4K (X-Men 97 S01E01, lido só para leitura de `/media/SSD`) e recodificados com `/usr/bin/ffmpeg` sob `nice -n 19` + `taskset -c 0-3` (taxas: MPEG-1 8M, MPEG-2 15M/40M, MPEG-4 ASP 5M/15M, VP8 6M/15M, VP9 5M/15M, Theora q7, ProRes 422 perfil 2, DNxHR HQ, H.264 8M/25M, HEVC 10 bits 5M/15M, AV1 4M/12M; 1080p/4K). Bitrate real de cada clipe fica entre 2 e 25 Mbit/s (anime: abaixo do alvo em MPEG-1/2/4 e VP8). Clipes em `target/bench-sw/clips` (ignorado); script `scripts/bench-sw-video.py` (`encode`, `measure`).
- Medida: teste `hevc_cpu_decode_speed_of_a_real_file` (facade CPU do player, release, só decodificar, sem placa) por `cpu-proof-guard.py --heavy`, ou seja 4 CPUs a nice 19: **números conservadores**, abaixo do que o player normal faz. A ponte (`/usr/bin/ffmpeg` 8.1.3 pela mesma facade, 4 threads) roda nos mesmos pacotes logo em seguida. Resultados brutos em `target/bench-sw/results.jsonl`.
- Carga: loadavg de 1 min entre 3,2 e 6,6 durante as rodadas (inclui o próprio job de 4 CPUs); nenhuma outra `rpv-cpu-heavy-*` ativa, só os dois `rpv-phase7-*-wait` parados. Janela não foi a silenciosa do aceite HEVC (37,92 q/s em Guin E14 10 bits, com `benchmark-hold`); aqui o HEVC 1080p deu 30,6 q/s num clipe diferente e com carga, então não contradiz o aceite.
- Threads do decodificador próprio: MPEG-1/2, MPEG-4 ASP, VC-1, VP8, Theora = 1; ProRes e DNxHD = faixas por `available_parallelism` (4 sob a guarda); VP9, H.264, HEVC, AV1 = 4. Ponte = 4.
- MPEG-1 só em 1080p (formato não faz 4K). MPEG-2 e MPEG-4 ASP em 4K estão fora da norma (nível/perfil) mas o FFmpeg codifica e as duas pontas decodificam. VC-1: o FFmpeg não codifica; só existe amostra pública SD (FATE SA20021, Advanced progressivo 704x480, 60 quadros repetidos 12x por `-stream_loop`), então 1080p/4K são **estimativas por área de pixels**, não medida.

| Codec | Resolução | Quadros/s próprio | Tempo real (÷ 23,976) | Ponte q/s | Threads próprio | loadavg início→fim |
|---|---|---:|---|---:|---:|---|
| MPEG-1 | 1080p | 148.0 | 6.17x ok | 1683 | 1 | 5.38→5.11 |
| MPEG-2 | 1080p | 135.9 | 5.67x ok | 1726 | 1 | 5.11→5.02 |
| MPEG-2 | 4K | 30.9 | 1.29x ok | 383 | 1 | 5.02→4.07 |
| MPEG-4 ASP | 1080p | 151.6 | 6.32x ok | 1890 | 1 | 4.07→3.9 |
| MPEG-4 ASP | 4K | 36.0 | 1.50x ok | 377 | 1 | 3.9→3.56 |
| VC-1 | 704x480 (SD) | 132.8 | 5.31x ok | 1177 | 1 | 4.52→4.4 |
| VC-1 | 1080p estimado (por área) | 21.6 | 0.90x **ABAIXO** | — | 1 | — |
| VC-1 | 4K estimado (por área) | 5.4 | 0.23x **ABAIXO** | — | 1 | — |
| VP8 | 1080p | 32.6 | 1.36x ok | 1081 | 1 | 3.56→3.44 |
| VP8 | 4K | 8.1 | 0.34x **ABAIXO** | 275 | 1 | 3.44→3.23 |
| Theora | 1080p | 317.1 | 13.23x ok | 1768 | 1 | 4.61→4.61 |
| Theora | 4K | 70.1 | 2.93x ok | 371 | 1 | 4.61→4.18 |
| ProRes 422 (perfil 2) | 1080p | 88.5 | 3.69x ok | 361 | 4 | 4.18→4.38 |
| ProRes 422 (perfil 2) | 4K | 21.6 | 0.90x **ABAIXO** | 85 | 4 | 4.38→5.75 |
| DNxHR HQ | 1080p | 122.3 | 5.10x ok | 650 | 4 | 5.75→6.01 |
| DNxHR HQ | 4K | 39.7 | 1.66x ok | 190 | 4 | 6.01→6.07 |
| VP9 | 1080p | 72.2 | 3.01x ok | 416 | 4 | 3.23→3.73 |
| VP9 | 4K | 22.2 | 0.92x **ABAIXO** | 132 | 4 | 3.73→4.61 |
| H.264 High 8 bits | 1080p | 82.1 | 3.42x ok | 437 | 4 | 6.07→6.45 |
| H.264 High 8 bits | 4K | 18.6 | 0.77x **ABAIXO** | 111 | 4 | 6.45→6.6 |
| HEVC 10 bits | 1080p | 30.6 | 1.28x ok | 249 | 4 | 6.6→5.96 |
| HEVC 10 bits | 4K | 8.4 | 0.35x **ABAIXO** | 78 | 4 | 5.96→4.67 |
| AV1 | 1080p | 69.5 | 2.90x ok | 622 | 4 | 4.67→5.26 |
| AV1 | 4K | 17.8 | 0.74x **ABAIXO** | 169 | 4 | 5.26→6.29 |

- **Abaixo do tempo real em 1080p:** nenhum medido; VC-1 estimado em 0,90x (a confirmar com amostra real). Mais apertados: HEVC 1,28x e VP8 1,36x.
- **Abaixo do tempo real em 4K:** VP8 0,34x, HEVC 0,35x, AV1 0,74x, H.264 0,77x, ProRes 0,90x, VP9 0,92x (e VC-1 estimado 0,23x). Passam em 4K: MPEG-2 1,29x, MPEG-4 ASP 1,50x, DNxHR 1,66x, Theora 2,93x. Em todos os casos a ponte fica 4 a 34 vezes acima do próprio.
- Achado fora do escopo (não corrigido): o WMV3 Main real `Ghost in the Shell ... Fan Disc Interval.wmv` (704x376) falha no decodificador VC-1 próprio com `Invalid("vc1: bitstream ended")` nos primeiros 5 s; por isso não entrou na tabela.
