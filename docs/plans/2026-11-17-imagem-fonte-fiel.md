# Imagem fiel à fonte: as sete frentes

Aprovado pelo Pedro em 17/11. Melhorar a imagem sem mexer no desenho nem no grão, em sete frentes.
Tudo é construído primeiro em CPU e vai a voto às cegas; só o que o Pedro preferir entra no player.

Pesquisa e testes: `docs/solutions/imagem-pesquisa-2026-11-17.md`. Evidência (não rastreada): `target/imagem-pesquisa/` do checkout principal.

## Custo aprovado

- Agentes: teto **US$ 150** para este plano, separado dos anteriores. Até o Portão 1: **US$ 35**. Depois do voto a conta é refeita só com o que passou.
- Fora do teto (já gasto): US$ 9,07 da pesquisa.
- Máquina: ~1 h 15 min de CPU em segundo plano (guarda, 4 núcleos), ~20 min de placa, ~40 min de ritmo no Hyprland isolado.
- Antes de cada rodada e a cada retorno de agente: `python3 ~/.claude/scripts/gasto-sessao.py <transcritos dos agentes>` e comparar com o teto.

## Base

- Instalado: `feat/restauro2` 380f15d (rpv SHA-256 `48ba7d82…`). Ponta da branch em 17/11 16:20: **1c92b66**; de 380f15d até ela só entrou `docs/plans/2026-11-17-completa-anime.md` (nenhum código).
- A worktree `~/dev/worktrees/rpv-restauro2` pertence à sessão da "Completa em anime": só leitura.
- Integração: `~/dev/worktrees/rpv-imagem3`, branch `feat/imagem3` a partir de 1c92b66.
- Uma worktree e uma branch por fatia da etapa 1: `rpv-imagem3-a` (`feat/imagem3-a`), `-b`, `-c`. A sessão principal faz as junções na `feat/imagem3`.
- Guarda de CPU: três trabalhos pesados rodam lado a lado (trava compartilhada), cada um em 4 núcleos (0–3) e 300%; o alvo do Cargo é por checkout. Saída 75 = cedeu ao ritmo ou ao player do Pedro: esperar e repetir, não é falha.
- Execução por subagente (Opus alto no complexo, Sonnet médio no simples); planejamento, junção e conferência na sessão principal.

## Contratos

**Invariantes herdados** (`2026-11-14-imagem-arquivo-comprimido.md`, `2026-11-15-restauro-nivel-2.md`): chave desligada = saída byte a byte igual à de hoje; parâmetro por quadro chega por `prepare_frame` e entra em `image_quality::Key`, nunca em `graph::Settings`; `BUDGET` de 256 MiB intacto; toda frente tem referência de CPU em `crates/rpv-image/src/` com teste em `crates/rpv-image/tests/`; prova de placa por `bash /home/pedro/dev/despachos/rpv-restauro/placa.sh run` a partir da raiz da worktree (testes `restore_gpu`, exige `crates/` commitado, grava recibo; saída 75 = a guarda cedeu); todo build e teste por `python3 scripts/cpu-proof-guard.py --heavy -- <cmd>`.

**Estágio de referência:** toda função nova segue `restore::clean`: plano único `&[f64]` em códigos nativos de 8/10 bits, `(width: u32, height: u32, depth: u8, …)`, devolve `Result<Vec<f64>>`.

**Orçamento de placa:** 24 fps em 165 Hz dá 13,8 ms por quadro. Teto do caminho inteiro com as chaves novas: **13,0 ms** em 1080p→1440p, aquecido; a medida depois de 2 s ociosos é registrada, não é portão.

**Chaves novas** (`crates/rpv/src/settings.rs`, sintaxe de `image-clean`; dependem de `image-quality=yes`; nascem desligadas; só são criadas as que passarem no voto):

| Chave | Efeito |
|---|---|
| `image-descale=off\|auto` | desfaz a ampliação do estúdio quando a varredura marca altura nativa |
| `image-deband-detail` | máscara de detalhe antes do deband |
| `image-dither=white\|blue` | ruído do dither de saída (azul 64×64 fixo, um valor por canal) |
| `image-chroma-dering` | limpeza de contorno em U e V |
| `image-chroma-recon=joint\|cfl\|krig` | reconstrução da croma (só se um rival vencer) |
| `image-scaler=polar\|ewa-lanczossharp\|lanczos3` | filtro de ampliação (só se um rival vencer) |
| `image-clean-qp` | força da limpeza por bloco, pelo quantizador lido do arquivo |
| `cadence-dedup=off\|auto` | tira o quadro repetido de arquivo 24 fps gravado a 30 |
| `image-gamut=off\|edid` | converte BT.709 para as primárias do monitor |

**Gerador de recortes** (fatia 1C; as fatias A e B só entregam funções):

- Binário `rpv-image-variants` em `crates/rpv-image/src/bin/` (só `std`):
  `rpv-image-variants --frame <quadro.yuv> --size WxH --depth 8|10 --out 2560x1440 --crop x,y,w,h --picture <n> [--set chave=valor]… --output <recorte.rgb>`
  - `--frame`: um quadro 4:2:0 planar cru (`yuv420p` ou `yuv420p10le`), BT.709 faixa limitada.
  - `--crop`: retângulo em coordenadas da saída. Os estágios na resolução da fonte rodam no quadro inteiro; só a ampliação e o dither são calculados no retângulo.
  - `--set`: as chaves desta tabela e as de hoje, com os mesmos nomes do `rpv.conf`. Valores extras só para o voto: `image-descale=<altura>:<bilinear|bicubic>:<polar|edi>` e `image-clean-qp=<arquivo do mapa>`.
  - Saída: `rgb24` cru, 8 bits, depois do dither. Mesma entrada e mesmas chaves = mesmos bytes.
- "Hoje" = as chaves do `~/.config/rpv/rpv.conf` do Pedro que têm referência de CPU, na ordem do grafo do player. O que ficar de fora (grão medido, por exemplo) é listado no `README` com o motivo e fica de fora de todas as variantes.
- `scripts/image-vote.py <casos.json> <pasta>`: extrai o quadro com FFmpeg, roda o binário por variante, grava PNG sem perda em 1:1, sorteia a ordem dos painéis por recorte com semente fixa, grava `page/index.html` e a chave em `key.json` **fora** de `page/`. A página não tem rótulo nem texto além do número do recorte.

**Desfazer a ampliação** (`rpv_image::descale`, teste `descale_reference.rs`, sonda `rpv-descale-probe <arquivo>`):

- Detecção por arquivo, a ser levada à varredura de fundo e ao cache dela na etapa 3. Ponto de partida medido: 13 quadros, só vertical, 1 coluna a cada 16, alturas 540–1000, núcleos bilinear e bicúbico (0, 0,5). Erro = `|A·X − Y|` com `X = solve(AᵀA + 1e-9·I, AᵀY)`, só nas linhas `[12:-12]` e nos pixels do percentil 85 de gradiente vertical. Queda em `h` = mediana dos vizinhos a 4–8 alturas / erro em `h`. Convenção da matriz: `matrix()` de `target/imagem-pesquisa/getnative_borda.py`, verbatim.
- Regra de partida: queda ≥ 1,5 em ≥ max(3, ⌈25%⌉) dos quadros **e** queda ≥ 1,35 × piso da altura. Piso (p90 da biblioteca): 945 → 1,21; 720 e 810 → 1,20; 900 → 1,12; 990 → 1,11; demais → 1,03.
- 13 quadros são poucos: com a regra de partida passam só 7 dos 12 positivos (tabela abaixo). A fatia 1A sobe a amostra (alvo 40 quadros, escolhidos por quantidade de traço) e refaz os limiares. **O teste de aceitação é o conjunto abaixo, não os números desta lista.**
- A sonda tira os quadros do mesmo caminho da varredura de fundo (`crates/rpv/src/grain_scan.rs`: demux nativo, decodificador em software, quadros-chave), para o resultado valer na etapa 3.
- **Conjunto de aceitação:** `target/imagem-pesquisa/aceitacao.tsv` do checkout principal (altura esperada, caminho; 0 = "nada"). 12 positivos: Solo Leveling E01/E07/E12 (878), Enen 01/13/24 (900), Mashle E01/E07/E12 (900), Spriggan E01/E04/E06 (900). 12 negativos: Fate UBW 12 e 13, One Pace Romance Dawn 04 e Orange Town 01, Sidonia S01E12 e S02E12, TO BE HERO X E01/E13/E24, Kite, Vampire Hunter D, Yamato 01. Na dúvida a resposta é "nada".
- A decisão é **por arquivo, nunca por pasta**.
- Posição: depois de limpeza e contorno, antes de rede, chuvisco, deband, croma guiada e grão. A 1A mede o erro do inverso na entrada crua e na já limpa e fica com a menor; a ordem vale para a referência e para o shader.
- Tempo real: na resolução da fonte, só no Y: inverso truncado de ±12 taps (24) em 2 passadas separáveis, erro ≤ 0,061 código de 10 bits contra a solução exata. Nenhum sistema linear na placa. Croma intocada.
- Reampliação: duas variantes no voto, direto pelo filtro polar atual e 2× por `rpv_image::edi` seguida de redução.
- Proteções: máscara de créditos = `|reampliar(desfeito) − fonte| > 0,216`, dilatada 4 px, onde vale a fonte; troca só no traço; decisão por plano; `image-descale=off` desliga tudo.

Regra de partida nos 24 + 3 isolados (13 quadros, medido em 17/11; altura, queda, excesso, bilinear):

| Arquivo | Altura | Queda | Excesso | Passa |
|---|---|---|---|---|
| Solo Leveling E01 / E07 / E12 | 878 | 2,14 / 1,44 / 1,35 | 2,08 / 1,39 / 1,31 | sim / não / não |
| Enen 01 / 13 / 24 | 900 | 1,87 / 1,49 / 2,10 | 1,67 / 1,33 / 1,88 | sim / não / sim |
| Mashle E01 / E07 / E12 | 900 | 1,56 / 1,67 / 1,60 | 1,39 / 1,49 / 1,43 | sim / sim / sim |
| Spriggan E01 / E04 / E06 | 900 | 1,55 / 1,40 / 1,62 | 1,38 / 1,25 / 1,45 | sim / não / sim |
| TO BE HERO X E01 / E13 / E24 | 882 / 778 / 925 | 1,51 / 1,40 / 1,36 | 1,46 / 1,35 / 1,32 | **sim (falso)** / não / não |
| Fate UBW 12, 13; One Pace RD04, OT01; Sidonia S01E12, S02E12 | — | 1,02–1,13 | ≤ 1,09 | não |
| Kite, Vampire Hunter D, Yamato 01 | 945 | 1,50–1,52 | 1,24–1,26 | não |
| Isolados (fora do conjunto): One Pace RD01, Fate UBW 00, Sidonia filme | 900 / 923 / 625 | 2,04 / 1,58 / 1,58 | 1,82 / 1,54 / 1,53 | sim |

**Deband com máscara:** máscara de detalhe (variação local do Y acima de limiar) calculada antes do deband; onde há detalhe o deband não age. Parâmetros de hoje intocados (1 iteração, limiar 3/1000, raio 16, grão 4).

**Croma:** contorno do modo 10 estendido a U e V; rivais da bilateral conjunta de hoje são CfL e Krig, implementados pela ideia publicada (o KrigBilateral é LGPL-3.0: sem copiar código).

**Escala:** rivais do polar Catmull-Rom raio 2: `ewa_lanczossharp` (jinc raio 3,2383, blur 0,9812505, antiring 0,6) e `Filter::Lanczos3` (já existe em `filter.rs`).

**Limpeza por bloco:** mapa de QP por macrobloco ou CU como textura (120×68 em 1080p); bloco pulado herda o passo da referência. No voto o mapa vem do FFmpeg (`target/imagem-pesquisa/qp/qp.py`, `export_side_data=venc_params`); no player vem de `rpv-h264sw` (`mb_qp_delta`) e `rpv-hevcsw` (`cu_qp_delta`).

**30 quadros:** detecção por arquivo na varredura (repetido = diferença média < 0,3 em 320×180; padrão 1 a cada 5 estável em ≥ 2 trechos); o repetido sai antes do relógio de exibição; áudio e legendas intocados. Cadência mista ou indecisa = desligado.

## Etapas

- [x] 0. **Worktrees e base.** (17/11 16:27: 10 testes verdes em 30 s) Prova: `cargo test -p rpv-image --test filter_reference` verde pela guarda na `rpv-imagem3`. ~5 min de CPU, sem agente.
- [x] 1. (17/11 18:10: três fatias juntadas na `feat/imagem3` d093fad, `cargo test -p rpv-image` verde; detecção acerta 23 de 24 do conjunto de aceitação, Kite não é medível por ser MPEG-2 e fica como hoje; gasto US$ 14,27) **Referências de CPU e gerador de recortes**, três fatias em paralelo, cada uma na sua worktree, chaves desligadas por padrão. Agentes: ~US$ 30 (tetos por fatia: A 13, B 9, C 8).
  - 1A (Opus alto): `descale` (detecção, inverso, reampliação, máscara) e a sonda. Prova: `descale_reference` (sintético 720/878/900 nos dois núcleos acha altura e núcleo; 1080p nativo comprimido e película em 945 dão "nada"; inverso ≤ 0,061) e a sonda nos 24 arquivos de `aceitacao.tsv`. Parada: no máximo 3 passadas de limiar; se não fechar os 24, devolve a tabela de acertos e erros. ~25 min de CPU.
  - 1B (Opus alto): máscara do deband, dither azul, contorno em U/V, CfL e Krig. Prova: `restore_deband` (textura intocada, degradê limpo), `noise_reference` (energia de baixa frequência do azul abaixo do branco), `chroma_recon` (tabela de PSNR 4:4:4→4:2:0 dos três métodos em 12 quadros). ~10 min de CPU.
  - 1C (Sonnet médio): rivais da escala, limpeza com mapa de QP do FFmpeg, `rpv-image-variants` e `scripts/image-vote.py`. Prova: `filter_reference` estendido + página de ensaio com 2 recortes. Depois da junção de A e B, a mesma conversa do agente liga as variantes delas. ~15 min de CPU.
- [x] 2. (17/11 22:35: paridade do "hoje" com o player provada em dois arquivos, voto recebido, **nenhuma frente passou**. Desfazer: "hoje" em 8 de 12 linhas, desfeito em 4 (precisava de 7); "hoje" venceu em Solo Leveling 3/3, Enen 2/3, Spriggan 2/3, só Mashle preferiu o desfeito 2/3. Escala: lanczos3 1, EWA 1, igual 2, "hoje" 0. Croma: guia desligada 2 de 4, CfL 1, Krig 1, igual 3, "hoje" 1. Deband com máscara: igual 2. Limpeza por bloco: "hoje" 2. Dither azul: "hoje" 1, igual 1. Votos e gabarito em `rpv-imagem3/target/imagem3/voto1/`.) **Portão 1: voto do Pedro** (~15 min dele). Um artifact, recortes sem rótulo:
  - Desfazer: hoje × desfeito + filtro atual × desfeito + pré-ampliação, em Solo Leveling, Enen, Mashle e Spriggan, 3 recortes cada; e bilinear × bicúbico.
  - Escala, deband com máscara, croma, limpeza por bloco, dither: hoje × variante(s).
  - Entra o que ele preferir; "igual" não entra.
  - Conferência da sessão principal antes de publicar: o "hoje" do gerador contra 1 dump do motor da cópia do instalado (diferença média registrada); cada recorte olhado em 1:1; os isolados (One Pace RD01, Fate 00, Sidonia filme) pela diferença desfeito−fonte, para decidir se entram como positivos. Sem agente; ~10 min de CPU, segundos de placa.
- [x] 3. (17/11: **não entra**, reprovado no Portão 1; nada construído, US$ 0) 🔍 **Desfazer no player** (Opus alto, 2 fatias + revisão): marca na varredura e no cache, passadas no shader, máscara, decisão por plano. Prova: paridade com a referência no `placa.sh run`; custo ≤ 13,0 ms; recortes do dump do motor contra a referência; ritmo do player inteiro no Hyprland isolado em Solo Leveling por 2 min. Instalar com `image-descale=auto`. ~US$ 34, ~5 min de placa, ~10 min isolado.
- [x] 4. (17/11: **não entra**, nenhuma variante teve maioria sobre "hoje"; nada construído, US$ 0) **Estágios pequenos no shader** (o que venceu de deband, dither, croma, escala). Prova: testes de CPU + `placa.sh run` + custo dentro do teto. Instalar. ~US$ 12, ~5 min de placa.
- [x] 5. (17/11: **não entra**, "hoje" venceu as 2 linhas; nada construído, US$ 0) 🔍 **Limpeza por bloco no player** (só se venceu). Começa medindo a leitura do quantizador em paralelo para arquivo decodificado na placa: acima de 6 ms por quadro em 1 núcleo, a chave vale só para arquivo decodificado em software. Prova: mapa do player igual ao do FFmpeg em 3 títulos; `restore_clean` estendido; custo. ~US$ 24, ~5 min de placa.
- [x] 6. (18/11 15:00: voto `1B 2A` = sem o repetido nos dois títulos; `cadence-dedup=auto` construído, revisado, provado em `steady` e em `camera` contra a linha de base, instalado de `feat/imagem3` fe95e9b e ligado; volta em `~/dev/worktrees/rpv-imagem3/target/installed-before-cadencia/`) 🔍 **30 quadros.** Antes do código, amostra de 30 s de Shurato e Kaiji 2 com o repetido tirado pelo FFmpeg, para o Pedro ver no player (Portão 2, junto com a etapa 7). Depois: detecção, retirada antes do relógio, sincronia. Prova: teste de CPU com cadências sintéticas (1 em 5, mista, 30 de verdade); `cad.py` nas 9 séries; ritmo no Hyprland isolado. ~US$ 19, ~10 min isolado.
- [x] 7. **Cor do monitor: NÃO ENTRA (voto de 18/11: a imagem de hoje em 5 de 5 cenas saturadas do Frieren E01, contra a corrigida para as primárias do monitor; `target/imagem3/portao2/cor/voto/`). Nenhuma chave criada.** Repetir as duas telas numa cena saturada (fogos de Frieren E01 em 230 s). "Mínima" de novo fecha como "não entra", registrado. Senão: `image-gamut=edid`, primárias numéricas do protocolo de cor do Wayland. US$ 0 ou ~US$ 8.
- [x] 8. (18/11 15:10: ritmo do player inteiro com as chaves de imagem dele e a retirada ligada, em `steady` e em `camera`, na tela isolada; instalado de `feat/imagem3` fe95e9b, volta em `~/dev/worktrees/rpv-imagem3/target/installed-before-cadencia/`; origem, SHA-256 e volta no handoff. A partida depois de ociosidade não foi medida à parte: nada novo na placa) **Fechamento.** Ritmo do player inteiro com tudo ligado no Hyprland isolado, incluindo a partida depois de ociosidade; instalar da `feat/imagem3` com cópia de volta em `target/installed-before-imagem3/`; handoff com origem, SHA-256 e volta. ~US$ 8, ~15 min isolado.

Soma estimada: ~US$ 135. As etapas 3 a 7 só gastam o que passar no Portão 1.

## Verificação de ponta a ponta

Cada frente fecha com: teste de CPU verde pela guarda, paridade de placa, custo medido contra 13,0 ms, recorte do dump do motor (nunca captura do player pausado) e, quando mexe em ritmo, prova no Hyprland isolado. O pronto de cada frente é o voto do Pedro mais a instalação.

## Riscos

- Desfazer com a pré-ampliação por borda pode estourar o orçamento (hoje ela custa 15,5 ms em 1080p→1440p). A variante pelo filtro polar é a saída.
- Falso positivo de detecção estraga a imagem: limiares conservadores, piso por altura, máscara, e conferência visual antes de ampliar a lista.
- A detecção pode ligar num episódio e não no seguinte da mesma série. O episódio sem detecção fica igual a hoje, mas a diferença entre episódios pode ser notada. Remédio: amostra maior e o conjunto de aceitação; se não fechar os 24, a frente para no Portão 1 com o número na mão.
- A frente 1 vale hoje para 4 séries; o custo da etapa 3 só é gasto se o Pedro preferir o desfeito no voto.
- O "hoje" do gerador é uma composição em CPU, não o player: se divergir do dump do motor, o voto compara coisas que o player não mostra. Conferido na etapa 2 antes de publicar.
- A `feat/restauro2` anda em outra sessão: conflito na junção. A instalação parte sempre da branch do binário instalado; se ela andar com código, rebase antes de instalar.
- A leitura do quantizador para arquivo decodificado na placa custa processador (estimado 4–6 ms por quadro).
- Tirar quadro repetido mexe no relógio de exibição: risco de sincronia com o áudio.
- A placa fica 2–3× mais lenta por 0,3–0,45 s depois de ociosa.

## Decisões

- **Revertida:** "descale em tempo real não existe em GPU" (15/11). O Pedro pediu em 17/11 e a pesquisa mostrou que o inverso truncado de 24 taps erra ≤ 0,061 código, sem resolver sistema na placa.
- **Tomadas:** tudo passa por voto às cegas em CPU antes do player; núcleo decidido por voto, não por erro; saída fica em 8 bits; branco do monitor fica em 7500 K (voto de 17/11); uma worktree por fatia na etapa 1 (as três mexem no mesmo crate).
- **Descartadas:** modo sRGB do monitor (não liga por comando); 10 bits na saída; dither temporal; núcleo como desempate de queda fraca; decidir altura com 3 quadros; altura de menor erro global; TO BE HERO X como positivo (a altura muda a cada episódio).
- **Estacionamento:** treino da rede neural parado pelas telas acesas; teste da correção de cor pelo sistema (pede reconfigurar o monitor ao vivo).
