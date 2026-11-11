# Áudio e contêineres próprios no player

Objetivo: substituir a ponte nas rotas já suportadas pelos crates aprovados, preservando amostras, timestamps, controles e apresentação. Autorização: fila do Claude/Pedro de 08/11; execução local, sem push.

## Contratos

- `AudioDecoder`, `StreamInfo`, `Packet`, `AudioFrame`, `AudioTrim` e `packet_discard_padding()` mantêm seus formatos públicos. `Demuxer` ganha `audio_presentation_end(stream: u32) -> Option<i64>` com default `None`: fim exclusivo de uma edição contínua, em PTS já editado, válido após busca e leading empty edit.
- Uma seleção compartilhada cobre abertura, restauração, troca de faixa e busca. AAC/HE-AAC, AC-3/E-AC-3, FLAC, MP3/MP2, Vorbis, Opus, PCM/ALAC, DTS e TrueHD usam os decodificadores próprios quando suportados.
- MKV/MP4 existentes e TS/PS/AVI/FLV/ASF/Ogg próprios: identificar conteúdo antes de confiar na extensão. A ponte atende formato/variante sem suporte; erro de arquivo inválido não vira sucesso silencioso.
- Fim de arquivo drena a ponte; busca descarta saída e histórico anteriores. Priming e descarte final do contêiner não podem ser duplicados. Corrupção de um pacote não condena o filme inteiro à ponte.
- O worker de mídia mantém o trabalho pesado fora da apresentação; filas limitadas e áudio como relógio mestre preservados. Nenhuma ligação de vídeo por software nesta etapa.
- Guarda 3.8 tem prioridade: CPU NI19 absoluto/quatro núcleos/j4/quiet-run; nenhuma prova GPU concorrente. Candidatos congelados e provas anteriores permanecem intactos.

## Etapas

- [x] A.1 🔍 Seleção de contêiner por assinatura e integração no player, com regressões de extensão trocada, suporte ausente, dados inválidos, busca e catálogo. Prova: testes CPU do player e `rpv-pktcmp` nos formatos próprios. Medido 08/11: TS 17, PS 17, AVI 18, FLV 18, ASF 12, Ogg 20 pacotes idênticos; assinatura TS cobre 188/192/204 e prefixo; Ogg desconhecido e programa de edição MP4 descontínuo/rate vão para a ponte.
- [x] A.2 🔍 Seleção de áudio própria compartilhada, incluindo AAC trim, Opus padding, EOF e reconstrução na busca/troca. Prova: fixtures pequenas versionadas, PCM/timestamps contra a ponte, regressões de saída pendente e priming após busca. Medido 08/11: 18 testes do wrapper verdes, incluindo 17 comparações PCM curtas; abertura/busca/restauração/troca de AAC/FLAC/Opus e EOF verdes. Revisão independente final sem bloqueador. **Isso não fecha a integral A.3.**
- [x] A.3 🔍 Prova real por codec: episódio completo com gate original de timing, PCM igual à ponte dentro da tolerância já fixada nos oráculos de cada crate, CPU/memória e backend registrados. Usar remux/transcode CPU de episódio real se faltar codec no acervo; geração e hashes documentados. Prova gráfica só quando guarda e isolado permitirem; pendência ambiental continua explícita. **Medido 11/11, pela regra 80/20 do Pedro (10/11):** a correção por codec já estava medida (13 integrais PCM, abaixo); a fila de 13 integrais de timing foi descartada. Timing do caminho compartilhado: as três integrais aprovadas da 3.8 (`target/phase3-8/{guin14,orangetown03}-full-20261109-*`, binário fa9f2683/fonte a90ea9b; `bokurano18-full-20261109-141658`, bf8fa04f/bb7639a) tocaram com contêiner e decodificador próprios (`backend=native`: FLAC, AAC, AC-3), zero perdas, cadências erradas e relatórios ausentes, desvio 4,250/3,594/4,497 ms. Essas provas, e qualquer integral nova no isolado, usam o relógio de teste sem som (o isolado não tem PipeWire e a guarda exporta `RPV_TEST_AUDIO_CLOCK=1`): não passam pelo reamostrador nem pelo callback de saída. Por isso a integral nova no isolado não foi rodada. O caminho de saída foi provado offline no episódio inteiro (`audio::episode_oracle`, Boogiepop Phantom E01, AAC 44,1 kHz → 48 kHz, 23min52s, ~40 s de CPU): decodificador próprio → conversão → callback em períodos de 1024 contra o SoXR da FFmpeg, janela de 10 s. A primeira rodada reprovou: 675 segmentos do conversor, 81 de 143 janelas deslocadas e 1.136 quadros de silêncio, porque o carimbo de milissegundo do Matroska oscila até 2,46 ms em torno da contagem de amostras e a tolerância de junção era 2 ms (um recorte a cada ~2 s; o caminho de 48 kHz sem conversão tinha o mesmo corte). Jitter medido em 8 faixas reais (WEB-DL e BD, 44,1 e 48 kHz): máximo 2,67 ms, nunca acima de 5 ms. Tolerância passou a 5 ms (`join_tolerance`), com regressão vermelho→verde em 44,1 e 48 kHz. Repetida: 1 segmento, 68.732.552 quadros iguais em comprimento ao SoXR, 0 janelas deslocadas, pior janela −97,1 dB, 0 quadros de silêncio, jitter absorvido 2,04 ms. Som físico e latência do dispositivo real continuam na 1.12.
- [x] A.4 Fechamento: testes pertinentes, Clippy workspace/all-targets/-Dwarnings e fmt, revisão independente dos deltas de motor, plano mestre/handoff e commits locais. **Medido 11/11:** revisão independente por leitura dos deltas de motor desde `a547c67` (saída/conversão, seleção de decodificador, worker, fonte, `rpv-resample`, core), sem bloqueador. Três achados confirmados e corrigidos: saída com mais canais que a fonte (perfil 5.1) recebia o canal direito no centro, LFE e surrounds, agora silêncio (teste); WAV extensível com máscara de alto-falantes que não bate com os canais tocava mudo sem FFmpeg, agora usa o layout padrão como a FFmpeg (conferido com `ffprobe`: layout "unknown"; teste); soma de fila e passo de DTS saturados. Aberto, sem efeito no uso do Pedro (saídas estéreo, nenhum DSD no acervo): DSD128/256 sai do decodificador acima de 384 kHz e cai na interpolação linear, sem filtro. Codecs que entraram após 08/11: todos têm oráculo FFmpeg no próprio crate; o teste novo `later_decoders_play_to_their_end_natively_in_the_media_worker` (AAC Main/ER LD, WMA v1, ADPCM IMA, MP1, AMR-WB, WavPack DSD) e `aac_ssr_plays_to_its_end_natively_in_the_media_worker` tocam pelo worker até o mesmo fim da FFmpeg; LTP, WMA v2/Pro/Lossless/Voice, APE (inclusive 3.80), WavPack, ADPCM MS, AMR-NB, Speex e DSF/DFF já tinham. TTA não toca sem FFmpeg: `.tta` não tem demuxer próprio e TTA em MKV chega sem o cabeçalho que o decodificador exige ("TTA extradata shorter than its header"); nenhum TTA no acervo. Verificação: 421 testes passaram/0 falharam/29 opt-in (`rpv`, `rpv-pcm`, `rpv-core`, `rpv-resample`, `rpv-tta`, `rpv-dsd`, `rpv-wavpack`, release), Clippy workspace/all-targets/-D warnings sem aviso, fmt limpo.

Rechecagem08/11 às19h15: A.1/A.2 e a parte PCM de A.3 já têm provas CPU completas abaixo. A.3 ainda depende das13 integrais de apresentação; A.4 depende desses resultados. Não há outra implementação CPU aberta neste plano. Áudio permanece parado por prioridade da3.8; avançar CPU7.1–7.4 conforme nova ordem, sem marcar timing como concluído.

## Riscos

- Os decodificadores têm semânticas diferentes para flush/priming. Reconstruir estado na busca deve preservar o contrato do contêiner e não repetir pre-skip no meio do áudio.
- Metadados PCM e áudio em TS/PS podem representar variantes não suportadas; a queda precisa manter o índice/PTS original, sem converter corrupção em fallback permanente.
- Dados reais e FFmpeg são opt-in; suíte normal usa só fixtures pequenas geradas aqui. Comparar comprimento, canais, taxa e valores finitos antes do erro amostral.
- As integrais dependem da guarda 3.8 e do isolado livre; compilar não prova timing nem som físico. Hardware/áudio real continuam na 1.12 com Pedro.

## Decisões

- A fila foi autorizada enquanto 3.8 aguarda tela ligada; não esperar essa prova para implementar CPU. Ao ligar, voltar à 3.8.
- Não integrar vídeo por software ao player nesta frente; crates de vídeo aprovados já importados têm provas próprias e limitações de desempenho registradas.
- Comparações usam FFmpeg do sistema (`RPV_FFMPEG=/usr/bin/ffmpeg`, PATH começando em `/usr/bin`), evitando a diferença de versão da instalação Homebrew.
- Mistura estéreo conserva o centro e os surrounds pelas posições de cada quadro. AAC/AC-3/DTS/TrueHD carregam a máscara junto do PCM enfileirado; contar canais não basta (3.0 e 2.1 têm três canais). PCM multicanal sem posição conhecida e posições não suportadas caem para a ponte, preservando o som.
- O wrapper é o dono do pre-skip Opus; `OpusHead` é zerado para ambos os motores e o corte declarado maior prevalece. Vorbis desconta o atraso intrínseco da primeira janela; MP3 com trim do contêiner desativa Xing/LAME interno. Todos têm regressão; o teste de Opus reproduziu PTS 624 em vez de 312 antes da correção.
- Fim de edição é PTS, separado de priming em amostras: vale na abertura, reconstrução após busca, fallback e drenagem de EOF. A edição MP4 não unitária usa timescale 96000 para 48000 Hz, sem arredondar fronteira de pacote. FFmpeg 8/9 tratam ticks como skip samples nesse caso; oráculo decodifica sem edit e aplica `atrim=start_sample=4800`, verificando exatamente as 960 amostras restantes. Fonte: [mov.c da FFmpeg](https://raw.githubusercontent.com/FFmpeg/FFmpeg/n8.0/libavformat/mov.c), [ISO 14496-12, 8.6.6.3](https://b.goeswhere.com/ISO_IEC_14496-12_2015.pdf).
- Recursos: entrada de áudio ≤8 MiB; saída retida ≤64 quadros/16 milhões de floats, com guardas também durante expansão multi-AU nos motores. Erro descarta a chamada atual e reconstrói histórico nativo, preservando só PCM de chamadas anteriores. Testes independentes de quantidade/bytes e do vazamento após erro passaram em vermelho→verde. Overflow do PTS ajustado retorna `Invalid`, sem pânico.
- A comparação PS achou dois defeitos anteriores: frame-rate lido no byte de largura e DTS/PTS inventados antes do primeiro B. Regressão literal 24 Hz falhou antes; correção passou no novo VOB e nos oito arquivos do oráculo PS, com 1.769 pacotes idênticos.

## Evidência CPU de 08/11

- Fixtures sintéticas versionadas: origem em `crates/rpv/tests/fixtures/audio/README.md`, hashes conferidos, pasta de fixtures do player inteira abaixo de 1 MiB.
- Wrapper/oráculos: `/tmp/quiet-run-q5ln6a0k.log`, 18 testes verdes. PCM lossless exato nos sintéticos; limites com perdas são os já fixados pelos crates. MP2 tem comparação de PCM quantizado com no máximo 1 LSB, além de pico/RMS. Opus confere pico/RMS/erro relativo contra o decoder nativo da FFmpeg.
- Player/legendas CPU: `/tmp/quiet-run-5pi_injt.log`, 126 passaram/2 opt-in. Suíte inicial de 19 crates CPU: `/tmp/quiet-run-49410qx7.log`, 263 passaram/98 opt-in; rodada ampliada final registrada no handoff.
- PS externo: `/tmp/quiet-run-2kmd83_g.log`; Clippy workspace/all-targets/-Dwarnings e check Windows all-targets verdes. Fmt/checks finais no handoff.
- 3.8 continua usando seu candidato congelado; 16 arquivos e SHA do candidato conferidos. Nenhum desses testes de CPU prova apresentação ou som físico.

## A.3 — PCM integral medido, apresentação pendente

- Bokurano18 completo (23min18s), vídeo copiado e 12 faixas: AAC, AC-3, E-AC-3, FLAC, MP3, MP2, Vorbis, Opus, PCM24, ALAC, DTS e TrueHD. HE-AAC: Jin-Roh completo (101min59s), arquivo real. Receita, identidades SHA-256 e 13 resultados em `target/native-audio-integration/pcm-final-summary.json`; preparação em `prepare-command.json`. Tentativa FDK HE-AAC rejeitada pelo encoder local preservada como parcial, fora da prova.
- Todos os 13 comprimentos iguais ao oráculo, backend próprio até EOF. FLAC/PCM/ALAC/TrueHD bit-exatos; pico AAC/AC-3/E-AC-3 1,79e-7, HE-AAC 4,888e-6, MP3 2,667e-6, MP2 3,3028e-5 e no máximo1LSB quantizado, Vorbis 1,94e-7, DTS 4,47e-7, Opus pico0,003160726/RMS1,3206e-5/relativo0,000221699, dentro dos limites anteriores. HE-AAC 587.448.320 amostras; faixas lossless do episódio134.206.464.
- A primeira integral TrueHD achou perda da máscara de canais no último AU curto/EOS. PCM válido provocava fallback após invalidação dos parâmetros. Fixture sintética de5808 amostras falhou antes; máscara preservada, integral repetida bit-exata e sem fallback. Falha e logs originais preservados; resumo final aponta a substituição.
- Timing:13 integrais em série, aproximadamente6h20 de reprodução líquida além da espera ambiental, custo localUS$0. Regra inicial, substituída pela janela escura abaixo em08/11: supervisor próprio só admitia após3.8 marcada feita no plano e seis provas3.8 concluídas, serviço3.8 parado com sucesso, tela habilitada ligada120s, isolado livre e nenhum bb-probe/Xid. Guarda acompanha startup/execução/cleanup; TTL cobre filme longo; interrupção ambiental não vira aprovação. Candidato/checker congelados, CPU/memória/pmon/backend/faixa registrados e legendas ocultas/zero upload. Gate original:zero perdas/cadências/relatórios ausentes e desvio total≤10ms. Ainda não executado; A.3 aberta.


## Opus PLC/FEC — integração CPU de 08/11

- Importado somente o delta aprovado até8d5a93d; o player usa PLC em lacunas de PTS e corrupção, preservando o histórico válido por rollback antes da ocultação. Unsupported mantém a queda anterior. FEC depende de perda identificada e duração explícita, sem inventar sinalização do contêiner.
- Regressões vermelho→verde incluem duração/PTS/padding, DTX, limites públicos e fila64, FEC40/60ms, multistream, FEC inicial, cauda recortada, ticks arredondados e erro após mutação. Prova CPU própria e libopus em docs/testing-external-corpora.md; cinco oráculos de perdas verdes e FEC20/40/60ms fresco exato, incluindo o pre-skip zerado no teste.
- Limitação mantida explícita: tons SILK longos já divergem sem perda; os oráculos40/60ms com história comparam cada janela contra seu controle sem perda, com margens fixas. Não afirmar que esses streams completos são exatos. Nenhuma tolerância herdada afrouxada.
- Episódio Opus inteiro repetido:134.206.464 amostras, mesmo comprimento e pico0,003160726/RMS0,000013206/relativo0,000221699; backend nativo até EOF. Isso continua sendo prova PCM, não fecha A.3/apresentação nem3.8; candidatos congelados não foram trocados.
- Integração Ogg encadeado aprovada em d69e152 executada e medida em CPU abaixo; prova de apresentação desta fonte continua pendente.

## Ogg encadeado — contrato de integração

- `PacketStreamInfo<'a> { epoch: u64, info: &'a StreamInfo, at_start: bool }` e `Demuxer::packet_stream_info(selected: u32) -> Option<PacketStreamInfo<'_>>` descrevem os parâmetros canônicos do último pacote quando ele continua a faixa selecionada entre links. `epoch` muda por link/serial, inclusive com parâmetros iguais; `at_start` só identifica o primeiro pacote codificado do link. Default None preserva os outros contêineres. `has_stream_segments() -> bool` permite precisão comum de PTS de vídeo apenas em arquivos encadeados.
- Ogg mantém o índice interno de origem no pacote em fila, incluindo pacotes retidos, busca e capas. Continua a faixa pela posição dentro do mesmo tipo de mídia, sem trocar outra faixa multiplexada. O worker drena o codec anterior antes de reconstruir; priming é reaplicado só no começo real do link, não no meio após busca.
- `playback_audio::Decoder::send_demuxed` aplica a transição e entrega PCM com a base de tempo correspondente via callback, usado pelo worker e pelas provas CPU. O vídeo também troca cabeçalhos/dimensões e mantém uma base de apresentação em nanossegundos só nos Ogg encadeados, evitando reinterpretar quadros antigos quando muda a taxa do novo link.
- Provas: fixtures sintéticas pequenas versionadas, reprodução/retorno de busca, PCM por link e reset com parâmetros iguais; oráculo de 12 cadeias do demuxer, testes/Clippy/fmt/Windows. Nenhuma mudança nos candidatos congelados ou nos critérios da 3.8.


## Ogg encadeado — evidência CPU de 08/11

- Delta aprovado d69e152 importado; abertura Ogg própria já existia. Worker agora segue links com codec/taxa/canais/cabeçalhos/resolução diferentes, drena o decoder anterior e preserva a base dos quadros retidos. Época nova reinicia mesmo com parâmetros iguais. Nenhum crate de vídeo por software foi ligado ao player.
- Regressões vermelho→verde: seleção atravessa links e retorna na busca; metadados chegam à apresentação sem comando; reset de priming e ausência de buraco6,5ms em Opus; identidade por ordinal entre faixas multiplexadas; comentários Vorbis/FLAC truncados retornam Invalid; temporário não sobrescreve outro arquivo; classificação de keyframe Theora corrigida; capas entre links preservam índices públicos únicos (teste real de comentários e pacotes). Cauda só de áudio respeita horizonte1s mais um pacote limitado, e worker espera comandos em vez de girar sem quadro.
- 14 quadros do player com hashes de pixels iguais à FFmpeg e PTS globais literais. PCM de três cadeias igual ao oráculo por link dentro dos limites anteriores:129.664/95.488/96.000 amostras, pico máximo5,22e-8; busca global1,0/1,5s no segundo link Opus preservou aquecimento e os96.000/48.000 floats posteriores ao alvo foram exatos.
- Normal CPU:151 testes do player/legendas,79 de core/bridge/Ogg/Opus, zero falhas; opt-in25. Oráculo12 cadeias sem diferenças; CLI pktcmp129 pacotes iguais em3 links. Fuzz local5s/3.332 mutações, zero pânico; não é campanha600s nova. Receitas/hashes, comandos e limitações em docs/testing-external-corpora.md e no handoff.
- Nada disso fecha a3.8 nem A.3: os candidatos de apresentação continuam congelados,16/25pins e serviços conferidos, sem GPU/janela/som físico executados para esta fonte. Nova rodada de timing deverá identificar o candidato que de fato contiver estes deltas.

## Retomada de 08/11 — PS integral

- A prova nova do áudio de Bokurano18 inteiro em PS/MP2 encontrou perda de cabeçalhos divididos entre PES: os1–3 bytes finais eram descartados enquanto o parser procurava sync. Regressão sintética cobre as três divisões e PTS literal; falhou com um pacote em vez de dois e passou após preservar o prefixo até a próxima entrada. Nove testes PS verdes (`/tmp/quiet-run-90e4qa1c.log`).
- Integral repetida:58.250 pacotes iguais à ponte, incluindo bytes/hash/PTS/DTS e metadados (`/tmp/quiet-run-pfy2vkd3.log`);134.208.000 floats com comprimento igual e pico3,3028e-5, RMS1,2484e-5, no máximo1LSB (`/tmp/quiet-run-bw9yzabn.log`). Nenhum limite afrouxado. Falha inicial preservada em `target/native-audio-integration/containers-current/initial-failure/`.
- Preparação por cópia de áudio, sem recodificar: origem, comandos e hashes em `target/native-audio-integration/containers-current/prepare.json`; resultados CPU por contêiner em `pcm-results.json`. Essa prova não inclui vídeo/apresentação e não fecha A.3.

## Transporte WAVE e provas por contêiner — 08/11

- `AudioCoding { block_align: u32, bit_rate: u64 }` e `Demuxer::audio_coding(stream) -> AudioCoding` têm default zero. ASF, AVI, MKV A_MS/ACM e ponte conservam os campos WAVE, separados de extradata. `BridgeAudioDecoder::with_coding` valida conversões antes de abrir; o wrapper retém os parâmetros na abertura, busca, troca e queda. Não altera a aritmética dos codecs aprovados.
- A fixture ASF com WMA falhava ao abrir por `block_align` ausente. O teste novo exige PCM inteiro/não vazio/finito e igualdade bit-exata contra a ponte em ASF, AVI e MKV; a extensão AVI falhou com coding zero antes de corrigir os outros produtores. Verde `/tmp/quiet-run-72fo644a.log`. Fixtures sintéticas adicionais14.593 bytes; pasta de fixtures inteira permanece abaixo de1MiB. Controles em seis contêineres exigem backend esperado, faixa, cauda de áudio, busca/restauração e EOF (`/tmp/quiet-run-h0kgq083.log`).
- Áudio integral real por contêiner, sem recodificar: TS/AC-3 134.206.464 floats/pico1,79e-7; PS/MP2 134.208.000/pico3,3028e-5/≤1LSB; AVI/MP3 e ASF/MP3 134.210.304/pico2,667e-6; FLV/AAC 134.209.536/pico1,79e-7. Cinco comprimentos iguais, dois backends nativos até EOF, logs e CPU em `target/native-audio-integration/containers-current/pcm-results.json`, rodada52,1s incluindo compilação (referência estável: JSON e logs por arquivo).
- Os13 codecs integrais foram repetidos na fonte desta retomada:188,4s CPU/reprodução acelerada, todos passaram, mesmas contagens e erros anteriores (`/tmp/quiet-run-vb4t8o8y.log`; `target/native-audio-integration/current-20261108/pcm-results.json`). HE-AAC completo82,99s,587.448.320 floats. Sem prova de apresentação implícita.
- Verificação:21 testes wrapper/oráculos curtos (`/tmp/quiet-run-91l3qq3b.log`), suíte CPU de11 crates/97 testes de biblioteca do player (`/tmp/quiet-run-qxo63jj8.log`),12 testes do binário/2opt-in (`/tmp/quiet-run-p_cba_3k.log`), Clippyworkspace/all-targets/-Dwarnings (`/tmp/quiet-run-sxid_qmr.log`), check Windowsworkspace/all-targets (`/tmp/quiet-run-yh5u4qnp.log`). Revisão independente dos deltas de motor sem bloqueador; A.3 continua aberta até timing real.


## Janela escura para A.3 — decisão de 08/11

- O pedido do Claude das15h50 manda avançar durante a espera da3.8. A dependência de concluir toda a3.8 bloqueava esse avanço desnecessariamente: áudio usa legendas ocultas. Agora pode qualificar120s com a3.8 em WAITING fresco (≤10s), mesmo candidato, serviço ativo/identidade estável, fase2 ACEITA e parada, as duas saídas conhecidas apagadas ou desabilitadas e isolado livre. Estado ausente, RUNNING/erro/reinício, saída desconhecida/ausente/acesa, probe externo ou Xid fecham a admissão. Nenhuma tela real é alterada.
- Admissão direta, supervisor e guarda chamam a mesma função. A tela ligada cancela o áudio; a3.8 tem120s de qualificação para assumir. Trava global do isolado arbitra a abertura; a limpeza usa só o runtime possuído. A guarda cobre preparação, inicialização, execução e cleanup.100ms é intervalo **entre sondagens**, não promessa de latência máxima: consultas externas têm timeout2s e a parada aguarda a limpeza. Interrupção ambiental preserva parcial e reinicia a qualificação; falha de timing continua falha.
- Depois da3.8 completa/parada conserva-se a rota original de tela ligada. O candidato e os16pins da3.8 permanecem intactos. Serviço antigo de áudio, ainda WAITING/sem provas, parado às16h03; estado e manifesto arquivados em `target/native-audio-integration/timing/archive-20261108-160327`, binário c9 retido. Novo candidato será identificado separadamente, com fonte das correções atuais; nenhum resultado antigo muda de autoria.
- Regressão de admissão falhou antes porque exigia plano3.8 fechado; passou após admitir apenas a espera escura. Backend de contêiner também é obrigatório no log: o teste rejeitou ausência/ponte somente depois do ajuste.27 testes de supervisor/guarda/cancelamento verdes (`/tmp/quiet-run-z06n200m.log`), incluindo cabeçalho de estado vencido, candidato incorreto, tela acesa/ausente/desabilitada, reinício, probe, disputa e transição. Revisão independente por leitura sem bloqueador. Gate de A.3 permanece original: zero perdas/cadências/relatórios ausentes, desvio total≤10ms e zero Xid.

- Candidato de timing novo congelado e armado às16h12: fonte5d48c822ac2e4223b992d2c41c49ece8c9588462, SHA4f33e0980a46d05c2b91cc853186740c4d6c9a5c014e1702c324c1da5f3ebd2d,28pins, binário `timing/candidate-5d48c82/rpv`. Fonte antiga/binário c9 preservados. Serviço ativo NI19/1GiB/sem swap, nova invocação a2aabb275ada493c8652c56943e4405d. Nenhum timing ainda aprovado; a3.8 está RUNNING e tem prioridade.
- Limpeza autorizada: somente builds próprios regeneráveis target/debug e incremental/debug da build CPU;9.141.010.432bytes reais liberados. JSON de antes/depois em `target/native-audio-integration/cleanup-20261108.json`; corpus, provas, frozen e target/release intocados.

## Falha independente da3.8 e posse da GPU — 08/11 16h

- A integral congelada `target/phase3-8/bokurano18-full-20261108-160112` foi reprovada:227.865 apresentações,4.280 atualizações sem quadro novo,416 cadências incorretas, desvio1.571,395ms e intervalo1.886,087ms. Isso não vira aprovação ou interrupção ambiental.97,7% das perdas nos90s iniciais; nesse trecho a thread principal consumiu73,8% de um núcleo, sem swap/pressão de memória. O log agrega fence/preparo de legendas/upload/submit/present em draw_video; ainda não separa a origem do travamento. Baseline90s anterior passou. Nenhuma atribuição a Steam/CPU externa sem prova.
- Com a3.8 FAILED e seu serviço parado/MainPID0/status estável, ela não é dona da GPU. A.3 pode usar também a janela de tela ligada da guarda original, além da escura. WAITING continua exclusivamente escuro, com heartbeat/serviço ativo; rearmar/iniciar a3.8 cancela o áudio. Candidate, DPMS observado, exclusão, probe e Xid seguem verificados antes/depois; mudar modo reinicia120s de qualificação. A falha de legendas continua aberta e separada do resultado de áudio.
- Regressão FAILED/inativo/tela ligada falhou antes e passou com encaminhamento à guarda original; WAITING/tela ligada permanece negado.33 testes CPU de guardas/corpus verdes (`/tmp/quiet-run-y6p137k9.log`), revisão independente sem bloqueador. Serviço áudio parado antes de atualizar helpers/pins; binário4f33 original permanece congelado, somente a revisão dos helpers muda.

## Ordem automática após a sequência de startup — 08/11 23h10

- Adaptador novo `scripts/native-audio-after-startup.py` e manifesto suplementar `target/native-audio-integration/timing-after-startup/candidate/manifest.json` (SHA793fb47fb02304bd83c1f4c4460efc316d19f969b8ea5752edfc809ccf075182). Binário de áudio5d48c82/SHA4f33e098… e checker anteriores preservados. Todos os arquivos originais congelados permanecem intactos; somente a dependência da sequência de legendas passa de e848c327… para a79f9ab… no manifesto novo.
- Agora A.3 espera a sequência3.8 terminar e seu serviço parar com sucesso:6 recibos de timing com validação/integral (três full e três controles),6 amostras normais sem validação, resumo12 vinculado às pastas/candidato corretos e manifesto canônico promovido pela própria sequência. Exige snapshot estável antes/depois; depois conserva tela ligada120s, isolado livre, ausência de probe/Xid, backend e gate original. Isso libera a **medição de áudio**, sem marcar automaticamente3.8 como aceita nem substituir inspeção da tinta.
- Serviço `rpv-native-audio-wait.service` armado no adaptador novo, atualmente WAITING;13 integrais em série,6h20 líquidas/US$0 além da espera. Estado novo separado em `timing-after-startup/wait-state.json`. Cancelamento/isolado/cgroup continuam os helpers originais, com reentrada obrigatória no adaptador.6 testes novos e17 dos helpers anteriores verdes; revisão independente favorável após fechar dois falsos aceites com vermelho→verde: sample normal fingindo integral e resumo apontando run antigo. A.3/A.4 continuam abertas.

## Candidata corrigida para A.3 — 09/11

- A base congelada `5d48c82` também tinha o limite incondicional de um segundo
  de áudio que pode impedir a liberação de vídeo reordenado após laces. A
  candidata privada `84a41ac` aplica somente o patch já provado na 3.8 e suas
  quatro regressões. RED fresco na base; build limpo em target exclusivo:
  100 testes de biblioteca e reprodução real Guin/FLAC, Clippy, fmt e release
  verdes (`/tmp/quiet-run-9kwhax13.log`). Isso não atribui ao catálogo A.3 uma
  falha de timing que ele ainda não mediu.
- Novo player SHA-256
  `59d1188b300f3dae8d98e186204c7c709e26c8093537428b3e243f8ab0303b6f`,
  em `target/phase3-8/guin14-investigation-20261109/downstream-read-ahead/isolated-build-v2/audio-candidate/`.
  O manifesto canônico e a dependência da 3.8 foram atualizados com backups;
  a espera `rpv-native-audio-after-subtitles.service` está armada. Os 13 recibos
  de timing precisam pertencer a este novo SHA; A.3 permanece aberta.
- A primeira compilação que compartilhou target com a candidata de imagem foi
  rejeitada na conferência de shaders, sem execução GPU ou promoção. O guard
  agora separa o destino padrão por checkout real; produtor e coletor desta
  candidata usam o mesmo target exclusivo. Regressões e guardas: 120 testes
  Python verdes, revisão independente sem bloqueadores. Evidência e comandos
  atuais em `isolated-build-v2/promotion.json` e `armed-commands.json`.
- A instalação do Pedro continua no release `dfbeceb7`: três binários conferidos
  contra o build-info e desktop validado. A prova física 1.12 permanece aberta;
  nenhum binário instalado foi substituído nesta correção. Sem push.
