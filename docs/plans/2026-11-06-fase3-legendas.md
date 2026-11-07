# Fase 3: legendas completas, sem libass

Objetivo: o player desenha ASS completo (letreiros, karaokê, efeitos, fontes anexadas), PGS, VobSub, DVB e WebVTT com código próprio, conferido pixel a pixel contra o libass e contra a FFmpeg.
Divisão: peças de CPU pelo DeepSeek (dsh, fila em `~/dev/worktrees/rpv-dsh`, branch `dsh/adianta`, sandbox com `/media` e o repo principal só leitura); integração na placa pelo Codex; revisão de tudo pelo orquestrador antes de entrar em `main`.

## Contratos

- `rpv-ass` (feito): `parse_script(&str) -> Script`, `parse_text(&str) -> Vec<Span>`, `decode_uuencode`.
- `rpv-pgs`, `rpv-vobsub`, `rpv-dvbsub`: saída comum por display set `{ pts, rects: Vec<{x, y, w, h, rgba}> }`; lista vazia limpa a tela.
- `rpv-webvtt`: cues com tempos, settings tipados e spans de texto.
- `rpv-assrender` (CPU):
  ```
  FontSelector::new(attachments, embedded); select(family, weight, italic, ch) -> Option<FaceRef>
  Renderer::new(script, selector); set_frame_size(frame_w, frame_h, video_w, video_h)
  Renderer::render(t_ms) -> Frame { images: Arc<Vec<Image>>, changed: bool }
  Image { x, y, w, h, stride, mask: Arc<[u8]>, color: u32 /* 0xRRGGBBAA, AA = transparência, como ASS_Image */ }
  ```
- Entrada ASS por pacote: `rpv_ass::parse_packet(&rpv_core::Packet, Rational) -> Option<PacketEvent>`; `PacketEvent { read_order: u32, start_ms: i64, end_ms: i64, event: Event }`. Preserva o tempo exato do pacote em ms, separado da projeção de arquivo em centésimos.
- Streaming do renderer: `Renderer::push_event(&PacketEvent) -> bool` (ignora ReadOrder duplicado); `Renderer::clear_events()` (busca, mantém fontes/caches). Uma instância por faixa; CodecPrivate inicial sem diálogos.
- Player: máscaras sobem para a placa como textura R8 (1 byte por pixel), com cache por imagem; a passada de overlay existente compõe `color × mask` pré-multiplicado depois da escala do vídeo. Bitmaps (PGS/VobSub/DVB) sobem como RGBA.

## Etapas

- [x] 3.0 `rpv-ass` (parser). Medido 06/11: 19 testes, 27 casos malformados iguais entre duas implementações, contagem de eventos igual à FFmpeg em 3 episódios.
- [x] 3.1 `rpv-pgs`. Medido 06/11: 24.771 display sets em 9 faixas de 3 filmes, idênticos à FFmpeg (pts, retângulos, hash RGBA).
- [x] 3.2 Fuzz de 600 s em `rpv-ass` e `rpv-pgs`. **Medido pelo dsh (`f9b0e28`):** ASS 10.990.676 mutações/600,000 s, semente `0x5250564153533031`, 5 entradas, maior 541.043 bytes; PGS 2.643.593/600,000 s, semente `0x5250565047533031`, 50 entradas, maior 40.134 bytes. Zero pânicos em ambos; limite de profundidade 32 e regressões para transformações aninhadas/chaves incompletas.
- [x] 3.3 WebVTT, VobSub e DVB integrados do dsh. **Medido:** WebVTT (`5bf750e`, `target/webvtt-fuzz-600.log` do clone) 2.891.836 mutações/600,001 s, semente `0x5250565756545431`, 10 entradas/maior 525.842 bytes, zero pânicos, oráculo FATE e round-trip WebM. VobSub (`53254b3`): 43 legendas FATE em IDX/SUB e MKV, 9.905 legendas/13 faixas/3 pares reais, tempos e RGBA idênticos; sintéticos HD/menu; 11.389.834 mutações/600 s, semente `0x525056564f425330`, zero pânicos. DVB (`cbd7d30`): 46 display sets/66 retângulos FATE e 7 pacotes sintéticos, RGBA/tempos iguais; 746.893 mutações/600 s, semente `0x5250564456425331`, zero pânicos. Nenhum DVB encontrado nos 806 MKVs sondados; referência real disponível é a do FATE.
- [x] 3.4 🔍 Fontes do ASS integradas (`8e189c2`, aliases ajustados em `beddac2`). **Medido pelo dsh:** 81/82 seleções exatas de arquivo/face nos 5 episódios; uma substituição Courier pelo fontconfig explicada no teste. Isso registra a exceção, não igualdade irrestrita. Prova reproduzível: `quiet-run nice -n 19 cargo test -j 4 -p rpv-assrender --test real_font_selection -- --ignored --nocapture`.
- [x] 3.5 🔍 Layout e animação integrados (`59508ec`, ajustes `beddac2`). **Medido pelo dsh:** amostra original 8/8 caixas a ±2 px; caixas internas EventImages 18.132/19.467 a ±2 px (1.335 divergentes, pior 10 px). União pública ASS_Image: 10.370/19.467 a ±2 px; restantes dentro de 20 px por padding; 30 efeitos Banner/Scroll excluídos. **O gate estrito de todas as caixas a ±2 px ainda não está satisfeito**; diferença aberta para revisão/fechamento 3.8. Prova: `quiet-run nice -n 19 cargo test -j 4 -p rpv-assrender --test layout_libass real_anime_ink_boxes_match_libass -- --ignored --nocapture`; comparação interna exige libass de depuração, descrito no teste.
- [x] 3.6 🔍 Rasterização e efeitos integrados (`6701e2c`, após `e587b31`/`e6f2928`). **Medido pelo dsh:** 2.324 instantes nos cinco episódios, 99,609% total dentro de 12/255, diálogo 99,698%, letreiros/karaokê/vetorial 99,175%; pior CPU 30,38 ms, zero acima de 40 ms. Cache: 966 instantes, média 0,0107 ms contra 0,0404 ms do libass. Fuzz 1.409 scripts/600 s, semente `0x043a55f01234abcd`, zero pânicos. A prova anterior a cada 0,5 s cobriu 6.926 instantes com 99,007% total/99,161% diálogo; as otimizações finais foram medidas nos 2.324 instantes, sem inventar nova integral. Prova: `CARGO_TARGET_DIR=target/fase3-build quiet-run nice -n 19 cargo test -j 4 --release -p rpv-assrender --test raster_libass real_episodes_match_libass -- --ignored --nocapture`.
- [x] 3.7 🔍 Integração no player conferida (07/11): worker de rasterização antecipado, ASS/R8 e bitmaps/RGBA na passada de overlay, cache/upload somente em mudanças, busca, troca de faixa e anexos. Capturas no Hyprland isolado contra libass na mesma saída, duas amostras60s com gate original verde e PSNR1.3 preservado. **A integração WebVTT básica está entregue; conformidade avançada permanece uma diferença explícita a corrigir no fechamento3.8.** Evidências e limites abaixo.
- [ ] 3.8 Fechamento: 3 episódios com letreiros/karaokê inteiros com timing verde; CPU e memória medidos; lista final de diferenças contra o libass e correção das diferenças WebVTT explicitadas abaixo.

## Riscos

- Fonte diferente da escolhida pelo libass invalida a comparação de pixels: por isso 3.4 vem antes e tem prova própria.
- Letreiros pesados (centenas de eventos por quadro) podem custar CPU demais: medir em 3.6; se passar do orçamento, cache por evento e rasterização em outra thread.
- Cota do Ollama da conta usada pelo dsh: se estourar, a fila para após duas falhas e as etapas restantes passam para o Codex.

## Decisões

- Rasterização na CPU no formato do libass (máscara + cor), composição na placa: compara pixel a pixel com o libass e mantém a placa só compondo. Descartado: efeitos inteiros em shader (blur, borda, clip vetorial e 3D ficariam difíceis de igualar ao libass).
- Oráculo do ASS: programa C de teste com `libass` 0.17.4 instalado (a FFmpeg daqui não tem o filtro `subtitles`).
- Peças de CPU pelo dsh para poupar a cota do Codex (fase 2 gastou ~40% da semanal).

## Integração no main — 07/11

- Merge local `8d14860`, origem `dsh/adianta` fixada em `4e4382b1481bf75cd9d36281c5eaf2eb6b470ad1`. Os números acima são provas históricas dos commits do dsh; não foram repetidos no main durante a integral 4K.
- A marcação 3.2–3.6 registra a entrega CPU integrada e as medições disponíveis; as exceções explícitas de fontes/layout e a comparação final continuam abertas, sem promover igualdade que não foi medida.
- Suíte normal autocontida: dados AAC e ASS pequenos versionados; testes que exigem FATE, `/media`, libass de depuração ou geração prévia ficam opt-in. Preparação e comandos em `docs/testing-external-corpora.md`.
- Regressão AAC descoberta com a fixture gerada: pacote ADTS vazio/ruído antes do primeiro cabeçalho dividia por sample_rate=0. Teste vermelho antes da correção; atualizar a posição somente após decodificar blocos preserva o tempo até o primeiro cabeçalho.
- Enquanto a tentativa 2 do supervisor DPMS roda (início ~12h06, fim previsto ~13h50), só testes de crates CPU com nice 19 e até quatro jobs. Workspace, testes de player/Vulkan/janela e provas gráficas esperam o encerramento. Não sobrescrever os binários release conferidos pelo supervisor; builds futuros do candidato fase 3 usam `CARGO_TARGET_DIR=target/fase3-build`.

### Verificação CPU do merge

- `target/dsh-cpu-test-final.log`: 21 pacotes selecionados (18 novos + texto/MKV/MP4), **363 passaram, zero falhas, 71 ignorados**, 40,8 s, nice 19/j4.
- `target/dsh-cpu-clippy-final.log`: mesmos pacotes, todos os targets, `-D warnings`, código 0. `target/dsh-fmt-check.log`: workspace formatado, código 0.
- `target/dsh-cpu-file-audit.log`: os 18 novos passaram sob strace (50,9 s); zero consultas a `/media/`, `target/fate` ou `test-data/` em 35 MB de acessos registrados. Primeira tentativa de esconder dados com bubblewrap não pôde executar rustc (EACCES); a verificação por syscalls foi a segunda rota, sem mudar política de segurança.
- Texto 1.7: `scripts/check-text.py` contra FreeType novamente **2,012/6,237/1,623 por 255** (latim/japonês/árabe), iguais à referência anterior. Nenhum rasterizador de UI do player foi alterado nesta integração CPU.
- Workspace completo interrompido a pedido do orquestrador quando a prova DPMS iniciou; não conta como gate verde. Repetir testes e Clippy completos quando a integral terminar. Capturas, timing do novo player e etapa 3.7 continuam pendentes.

### Preparação CPU da 3.7 (integral 4K ainda em andamento)

- `rpv-ass` passa a fornecer o evento completo de um pacote Matroska, com ordem, layer, estilo, margens, tags e tempos exatos; pacotes sem duração/PTS válidos e aritmética fora de limites não inventam eventos.
- Renderer recebe eventos em fluxo sem reconstruir o catálogo de fontes, ignora duplicatas e limpa diálogos na busca; repetições estáticas mantêm o mesmo Arc de imagens e `changed=false`.
- TDD: três testes de pacotes e quatro de streaming falharam antes e passaram depois (logs `target/fase3-{packets,streaming}-{red,green}.log`), somente CPU/nice19/j4. Estes são os primeiros componentes de entrada da integração; **o player ainda não foi conectado**. R8/RGBA, transporte de bitmaps, troca de faixa, capturas e timing seguem pendentes.
- Ajuste documental do contrato de `Frame.images` para `Arc<Vec<Image>>`: é o formato já entregue pelo dsh e evita copiar a lista de imagens de um instante estático. Nenhuma alteração no candidato 8ba2d5b.

- Coordenação tarefa 18: dsh trabalha no interior de `rpv-assrender` a partir de main `7df3160` (cache animado por evento, Banner/Scroll, negrito sintético). Codex fica na API pública/testes de streaming desse crate e no crate `rpv`. As duas rotinas de apoio de LayoutEngine já existentes em `b548d83` ficam congeladas; qualquer necessidade nova de alterar o interior será comunicada antes.

### Integração inicial no player e gates finais — 07/11, 12h45

- `rpv` usa o parser próprio de pacotes ASS e preserva `Arc<PacketEvent>` em cada cue até Playback. CodecPrivate das faixas e anexos ficam disponíveis na apresentação; texto simples continua sendo desenhado até a conexão R8. Dependência interna nova no player: `rpv-ass`, já presente no workspace, para preservar o evento em vez de descartá-lo após remover tags.
- APIs de apresentação: `Metadata::streams() -> &[StreamInfo]` e `Playback::subtitle_cues() -> &[Cue]`; `Cue.ass: Option<Arc<rpv_ass::PacketEvent>>`. A consulta respeita ocultação e precedência do SRT externo, sem copiar o vetor.
- TDD do player: helper que descartava os dados e decoder antigo falharam nos dois testes novos. Verde: MKV sintético gerado no próprio teste, estilo/layer/tags preservados, faixa oculta sem cues, busca descarta os eventos antigos e os relê sem duplicar. O teste de 5.000 cues continua com uma mensagem/quatro vagas de quadro e agora confere a identidade do Arc do evento ASS. Logs `target/fase3-player-{ass,ingestion}-red.log` e `target/fase3-player-ass-green.log` (43 testes de biblioteca passaram).
- **Gates do workspace depois da integração:** `target/dsh-workspace-test-final.log`, **526 passaram, zero falhas, 123 ignorados**, 59,9 s; `target/dsh-workspace-clippy-final.log`, todos os targets com `-D warnings`, código 0; `target/dsh-workspace-fmt-final.log`, código 0. Nice 19/j4. Zero Xid no lote; os três hashes do candidato/prova permanecem idênticos.
- A tentativa DPMS 2 acabou CONTAMINATED às12h33m58 quando uma tela religou. Os gates completos só começaram depois, com supervisor WAITING e tela ligada; guarda privada aborta os comandos se essa condição deixar de ser verdadeira, antes da nova qualificação de 120 s. O supervisor não foi modificado nem parado. A integral 4K segue pendente e a 2.11 permanece aberta.
- Este começo da 3.7 ainda **não compõe as máscaras do ASS nem os bitmaps**: faltam R8/RGBA, cache/upload changed, renderização de efeitos no player, integração PGS/VobSub/DVB/WebVTT, controles e capturas/timing do candidato fase 3. Não marcar 3.7 ou 3.8 como fechadas por causa dos gates CPU.

### 3.7 — implementação e revisão, 07/11

- Tarefa18 aprovada pelo orquestrador e mergeada em `c7d0240` (origem `a1cc7ac`). A ancestralidade traz ASF/FLV/resample; quatro oráculos/smokes externos ASF/FLV ficaram opt-in e documentados. Nenhuma alteração nossa no interior do assrender. Medição do dsh após tarefa18:99,632% total/99,311% letreiros, pior28,26ms. Claude reproduziu os percentuais, pior25,8ms, nenhum quadro acima40ms. Não são novas medições nossas.
- Fontes e rasterização em thread `rpv-subtitles`, até200ms adiantados, pedidos/respostas limitados e consulta sem espera no laço de apresentação. Cena/generação invalida resultado de busca/faixa; cue futura não apaga uma imagem atual compatível. Limites temporais sub-ms arredondam para cima, evitando reter imagem após o fim real.
- Imagens R8 e RGBA em texturas próprias, máscara/cor alfa pré-multiplicado na passada de overlay após a escala; composição repetida reutiliza a imagem final. Cache por identidade/stride/formato/tamanho, retendo Arc até liberação segura; orçamento128MiB usa VkMemoryRequirements real, não estimativa por pixels. Upload estático medido:ASS492160bytes (8texturas/11máscaras), PGS72000bytes, sem repetição por apresentação.
- Leitor de legendas MKV independente, no mesmo worker de mídia. Na busca recomeça a faixa até o destino, preserva estado e retém no máximo um pacote futuro codificado; avanço de200ms evita rasterizar/guardar dezenas de segundos de bitmaps. Demux de vídeo não aplica a faixa novamente. Leitura filtrada salta os payloads dos outros streams e pausa por Timestamp do cluster+offset negativo máximo+CodecDelay, retomando quando o limite avança. Não existe watermark por PTS/prefixo que possa descartar cues removidas do orçamento.
- Revisão independente: corrigidos retenção da cena atual, fim fracionário, literais WebVTT que pareciam tags ASS, restauração de ênfase aninhada, limites de bitmap/cache e recuperação de busca. Casos novos em vermelho→verde: cold-seek dos cinco formatos; PGS com clear ignorado; paleta sem novo objeto; evento futuro14 armazenado antes do keyframe12;350 bitmaps/100ms que ultrapassavam o orçamento; faixa esparsa sem outra legenda e CodecDelay atravessando o limite. Testes focalizados atuais:47 biblioteca player +11 formatos +6 controles/busca +15 MKV, zero falhas.
- Fixture de537KB gerada localmente, cinco formatos e fonte Liberation Sans/OFL anexada; fonte e comandos de regeneração em crates/rpv/tests/fixtures/README.md. Capturas mostraram uma fixture DVB vazia: ela não tinha objeto de pixels; corrigida com RLE de4bits, sem mudar o decoder DVB para mascarar a prova. Captura DVB deve ser repetida no gate final.
- Prova ASS/libass na mesma saída2560×1440:GPU×CPU99,997233% dos pixels dentro2/255;GPU×libass99,820285% do quadro dentro12/255. Na união da tinta,93,9529% dentro12/255/MAE1,6997. As métricas têm denominadores diferentes; o fundo preto não prova igualdade de glifos. Capturas e análise em target/phase3-subtitles. Referência H264 precisa de matriz709 explícita; tentativa601 não conta como divergência do overlay.
- Timing60s anterior à última reestruturação da busca:ASS real9967 apresentações/1436 trocas, bitmap9964/1436; zero perdas/cadência/relatórios, desvios3,095/3,085ms, ~166,13Hz, validação limpa/zeroXid. Repetir no binário final; nenhum resultado parcial promove a2.11.
- WebVTT integrado para texto, ênfase, posição/tamanho e side data Matroska/WebM. A projeção atual NÃO é conformidade completa com a [norma WebVTT](https://www.w3.org/TR/webvtt1/): continuam diferenças em CSS/classes/ruby/timestamps, empilhamento/rolagem de regiões, progressão vertical RL/LR e métricas reais de linhas/direção base. A revisão exige que esses limites permaneçam explícitos; não declarar WebVTT completo com testes que só inspecionam tags projetadas. position:auto/start/end e linha percentual vertical foram corrigidos conforme a norma; demais diferenças continuam abertas.

## Decisões adicionais da integração

- Rasterizar fora da apresentação é obrigatório: pior25,8ms real não cabe numa atualização de6ms. O canal contém snapshots imutáveis; fontes e rasterizador pertencem exclusivamente ao worker.
- Bitmaps decodificados ativos/futuros têm orçamento agregado64MiB e64sets; quadros expirados saem imediatamente. Leitor contínuo conserva os pacotes que ainda não foram decodificados; descartá-los por um prefixo de busca foi rejeitado após teste reproduzir perda de legendas.
- Não substituir as provas integrais3.8 por amostras60s. Não alterar candidato8ba2d5b, manifesto ou supervisor fase2; todos os builds release desta etapa usam target/fase3-build.

### Gate final da integração 3.7 — 07/11, 15h14

- Workspace completo:594 passaram/zero falhas/132ignorados,76,9s (`/tmp/quiet-run-e_i5nbof.log`). Clippy workspace/all-targets com-Dwarnings e fmt-check verdes; release próprio passou. Fixture foi reforçada depois com clear9anteskeyframe10,4 e imagem12; os6testes de busca passaram de novo (`/tmp/quiet-run-fi0idxtw.log`).
- Após as revisões finais:50 testes de biblioteca do player,11formatos,6busca/troca e4worker verdes. Cues coalescidos em1slot de snapshot, consulta try_lock sem esperar; só quadros ocupam o canal4. Dois testes liveness (EOF e fila cheia) e testeWeak de retenção de imagem falharam antes/passaram depois. Worker continua atualizando legendas e publicando só o snapshot mais recente mesmo quando o vídeo não avança; End não é reenviado.
- Candidato final:60s ASS real9966apresentações/1436trocas/desvio3,209ms;60s bitmap9964/1436/3,241ms. Zero perdas, cadências incorretas ou relatórios ausentes; frequências166,052/166,082Hz. Logs `target/phase3-subtitles/timing-{ass-real,bitmap}-check.log`, validação limpa/zeroXid. São amostras de integração, não as integrais3.8.
- PSNR1.3 repetido no candidato final: H264GPU48,713, H264software48,713, HEVC49,040, AV148,684dB; iguais aos valores anteriores. Upload nativo zero em todos os3codecsGPU; software172800bytes. Quatro capturas inspecionadas. Formatos ASS/PGS/VobSub/DVB/WebVTT, ocultação e buscaPGS/paleta também capturados e inspecionados; DVB agora ciano visível com objeto real. Roteiro `target/phase3-subtitles/controls-fidelity.py`, código0/17,2s.
- Comparação visual em `target/phase3-subtitles/comparison.html`; capturas/CSV/logs no mesmo diretório. Roteiros com guarda exigem supervisor WAITING e tela real ligada e encerram isolado antes da qualificação DPMS; nenhuma GPU concorrente com a integral fase2. Manifesto congelado9/9 hashes idênticos. Supervisor continua armado; 2.11 permanece aberta.
- O fechamento desta etapa significa integração CPU/GPU/controles medida. Não significa fechar3.8, igualdade irrestrita com libass ou conformidade normativa integral WebVTT. A revisão estática final de mailbox/generação não encontrou novo bloqueador de concorrência; as diferenças de layout WebVTT e as exceções3.4–3.6 continuam visíveis neste plano.

- Repetição final ASS/libass, mesmo binário:3capturas novamente inspecionadas, validação limpa/zeroXid;99,820285% do quadro dentro12/255. União da tinta definida como qualquer canal>0:110452pixels/94,001919% dentro12/255/MAE1,708036. O valor anterior usava outra contagem de tinta; ambos os números ficam identificados, sem confundir fundo com glifos. UploadASS492160bytes ePGS72000bytes continuam exatos.

### Integração aprovada da tarefa19 — 07/11

- Merge local `4f618b8`, origem fixada em `0a3b5d53a8ae6d9ab91186c58036f2dfbf4b3a1f`. Entrou sem conflito sobre3.7 `64bcb7c`; DSP/AAC/Vorbis/Opus, metadata de priming MP4/MKV e defaults aditivos de Demuxer. Não troca o áudio do player pela implementação nativa: essa conexão continua sendo fase4, e não foi inventada neste merge.
- Pós-merge:599 testes workspace passaram/zero falhas/138ignorados,96,8s (`/tmp/quiet-run-2ug1j9mi.log`); Clippy workspace/all-targets-Dwarnings, fmt-check e release separado verdes. Os8crates afetados e todos os testes de legenda/MKV/MP4 estão nesse gate.
- Oráculos AAC opt-in:4testes FATE e2de priming passaram (`/tmp/quiet-run-8ufhwe4g.log`); referência `/usr/bin/ffmpeg`8.1.3 comPATH=/usr/bin:$PATH. al22/PCE8canais:pico0,000000149/RMS0,000000016; ADTS860quadros/880640amostras/CRC0. Priming1024amostras em iTunSMPB e edit-list iguais à referência. FATE foi lido por symlink emtarget apontando ao corpus do clone dsh, sem alterar corpus/repo de origem; não entra na suíte normal.
- Atenção à diferença já medida por Claude:FFmpeg9.0.2/linuxbrew ordena al22 de outra maneira; correção111 fica comdsh. Não modificar o decoder para mascarar essa diferença de referência. Desempenho210,6×AACintegral é a medição reproduzida porClaude; não foi repetida aqui nem somada ao gate de integração.
- Candidato3.7 medido antes do merge está identificado porSHA/source64bcb7c emtarget/phase3-subtitles/candidate-64bcb7c.json. Release pós-merge tem identificação separada e uma amostra de regressão própria; não atribuir os CSVs antigos ao binário reconstruído. Supervisor e9hashes congelados continuam intactos.

- Regressão gráfica pós-merge19, binário de4f618b8:ASSreal60s9967apresentações/1436trocas, zero perdas/cadência/relatórios, desvio3,140ms a166,202Hz. Validação limpa/zeroXid; isolado encerrado. candidate.json/CSVtiming-ass-post19 identificam este binário separadamente do candidato64bcb7c.

### Integração aprovada da tarefa181 — 07/11

- Merge local `07c957e`, origem fixada em `467e7810df2a68564610b37cd7165681d827c926`, sem conflito. API pública de assrender e tests/streaming.rs intactos. As métricas de cinco episódios são a prova aprovada pelo Claude: 99,632% total, dinâmicos1,63×libass, estáticos2,48× e pior quadro11,7ms; não foram repetidas nem atribuídas a esta amostra de integração.
- O worker do player aplica NI19 na própria thread Linux antes de fontes/Renderer. O pool global de até8threads e os filhos de blur herdam a prioridade; nenhum ajuste é aplicado à thread de apresentação, áudio ou mídia. O teste em processo separado falhou com worker+8threads emNI15 no antigo e passou emNI19 com chamador intacto.
- Revisão independente encontrou três falhas, corrigidas e cobertas por vermelho→verde: clip disjunto só emX acessava slice fora do limite; falha de setpriority seguia rasterizando em prioridade normal; falha no terceiro spawn deixava workers órfãos e OnceLock não inicializado. Agora o recorte limita os dois lados à largura; erro de prioridade encerra o raster antes de fontes/pool, com frame vazio no canal desconectado para liberar preroll; pool parcial conserva workers efetivos e executa inline se nenhum spawn passar. Testes negam setpriority por seccomp real só na thread do teste/filha e injetam EAGAIN no terceiro/primeiro spawn. Segunda revisão sem bloqueadores.
- Gate CPU final:607passaram/zero falhas/138ignorados,82,3s (`/tmp/quiet-run-e8inpagw.log`); assrender isolado59testes de biblioteca,5streaming e demais testes normais verdes (`/tmp/quiet-run-ia4n6qdh.log`). Clippy workspace/all-targets-Dwarnings, fmt e release separado verdes. O binário4f618b8 foi preservado emtarget/phase3-subtitles/rpv-4f618b8 antes da reconstrução.
- A primeira amostra gráfica foi preservada emtarget/phase3-task181/invalid-priority: o gate de prioridade constatouNI−4 inclusive no player e pool. A máquina tem ananicy-cpp com regra Bash/Doc-ViewNI−4; há corrida entre identificação do shell e execução do candidato no mesmoPID. Esperar1s antes de renice0/exec no lançador isolado mantém player/mídiaNI0 e worker/poolNI19. Não se alterou o daemon, suas regras ou qualquer processo fora do isolado. A primeira amostra não vale como prova de prioridade, ainda que seu CSV de timing passe.
- Amostra válida pós181:ASSreal60s,9964apresentações/1436trocas,166,154Hz, desvio total3,190ms; zero perdas/cadência/relatórios ausentes. Doze amostras de escalonamento emtarget/phase3-task181/thread-priorities.json conferem worker+8poolNI19; player, mídia e decodificação de áudioNI0. Cage/HyprlandRR1; validação limpa/zeroXid. Candidate.json e CSVs nesta pasta identificam07c957e; não substitui integrais3.8 ou2.11.
- Três capturas pós181 inspecionadas:ASS/libass/PGS, validação limpa/zeroXid. QuadroASS dentro12/255:99,8203125%; união da tinta110452pixels:94,002825%/MAE1,707454. A pequena diferença em relação ao checkpoint anterior não piora as métricas; não é igualdade irrestrita. Página target/phase3-task181/comparison.html.
