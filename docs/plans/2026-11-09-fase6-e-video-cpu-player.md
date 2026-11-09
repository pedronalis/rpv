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
