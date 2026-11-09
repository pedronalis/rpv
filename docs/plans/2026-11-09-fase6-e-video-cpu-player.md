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

## Etapas

- [x] 6.1 Auditar integração existente e corpus/evidências; fixar inventário por contêiner e plano de prova. Prova: inventário/hash em target/phase6-20261109, testes playback_source e oráculos atuais dos seis crates.
- [x] 6.2 🔍 Fechar pktcmp de AVI, TS/M2TS, PS/VOB, Ogg, ASF/WMV e FLV e fuzz; corrigir diferenças com vermelho→verde. Prova: relatórios por arquivo, zero diferenças no escopo, campanhas determinísticas com mutações positivas/zero pânico, fallback explícito para variantes sem suporte; testes/clippy/fmt e revisão independente. Marcar fase 6 só após conferir cada família.
- [ ] 4.C1 🔍 Adaptar os oito codecs CPU aprovados ao caminho do player e a seleção placa→CPU→ponte. Prova: regressões da seleção, Unsupported, corrupção, replay, busca/flush/drain, limites e metadados; framemd5 do player igual ao crate por codec, incluindo quadros B e profundidades aprovadas.
- [ ] 4.C2 🔍 Provas externas dos caminhos completos e fechamento da integração. Prova: vetores aprovados/arquivos reais por família, saída não vazia e EOF/PTS iguais; testes CPU pertinentes, Clippy workspace/all-targets/-D warnings, fmt e Windows check se interfaces comuns mudarem; candidatos congelados intactos e revisão independente. Não marcar toda fase 4: outros codecs e desempenho continuam pendentes.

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
