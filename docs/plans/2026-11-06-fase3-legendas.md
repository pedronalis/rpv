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
- [ ] 3.7 **Em andamento (07/11):** ingestão ASS e transporte dos eventos completos no player implementados; R8/RGBA e prova gráfica ainda pendentes. Player (Codex): `rpv-assrender` e os bitmaps na passada de overlay, troca de faixa, busca, anexos. Prova: Hyprland isolado, capturas conferidas contra o libass na mesma tela, timing verde, upload só quando `changed`.
- [ ] 3.8 Fechamento: 3 episódios com letreiros/karaokê inteiros com timing verde; CPU e memória medidos; lista final de diferenças contra o libass.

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
