# Interface do rpv (versão 3 aprovada)

Objetivo: trocar a barra fina de progresso pela interface aprovada em 11/11 (versão 3 refinada, https://claude.ai/artifact/8PaorjwqnSkZxTCL1NMuzN): cantos com tipografia serifada, tempo com relógio e término, fileira de ícones de traço, fio com capítulos, avisos rápidos, painéis de faixas/info/configurações e chamada para o próximo episódio.

Referência de fidelidade: `docs/design/interface/mockups/{1-barra,2-pausa,3-volume,4-faixas,5-info,6-proximo,7-config}.{html,png}` (2560×1440; `style.css` e `build.py` têm as medidas exatas; quadros de fundo em `docs/design/interface/frames/`).

Branch `feat/ui`, worktree `~/dev/worktrees/rpv-ui`, criada de `integration/next` 7a421fc. Worktree próprio para não tirar `integration/next` do worktree onde os outros agentes integram.

## Contratos

- **Primitiva nova no OSD:** `Shape { rect, radius, color_a, color_b, gradient_dir }`, desenhada por SDF de retângulo arredondado no `osd.wgsl`. Círculo é `radius = h/2`; véu e vinhetas são gradientes. Entra na mesma lista instanciada dos quads atuais. As vinhetas de canto do mockup são um gradiente vertical multiplicado por uma máscara horizontal: a forma pode ganhar uma segunda rampa de alfa multiplicativa para isso.
- **Fonte:** Newsreader variável (OFL), empacotada com `include_bytes!` em `crates/rpv/assets/fonts/`, com o arquivo de licença ao lado. `--text-font` continua sobrepondo.
- **Ícones:** `rpv_assrender::icon::rasterize(path: &str, stroke_px: f32, size_px: u32) -> Mask`, `pub` fino sobre `raster` e `geometry`. Paths em sintaxe de desenho ASS, convertidos uma vez dos SVG dos mockups. As máscaras entram no atlas como glifos.
- **Módulo `crates/rpv/src/ui/`:**
  - `UiState { visible_until, hover: Option<(f32,f32)>, panel: None|Tracks|Info|Settings, notice: Option<(Notice, Instant)>, next: Option<Countdown> }`;
  - `layout(&UiState, &UiData, screen) -> (Vec<DrawItem>, Vec<HitRect>)`, função pura, testável sem GPU;
  - `UiData`: título, número, total, posição, duração, capítulos, faixas, volume, mudo, info, configurações, hora local e hora de término.
- **Título:** `episode::parse(nome) -> {serie, numero, titulo}` cobre "Nome 18 - Título", "Nome - 18", "[Grupo] Nome - 18 [...]" e "S01E18". Fora desses formatos, nome do arquivo sem extensão. Total vem de `siblings()`.
- **Capítulos:** `rpv-mkv` lê EditionEntry/ChapterAtom (início, fim, nome) e expõe `chapters()` no demuxer. Outros formatos devolvem vazio.
- **Entrada:** `CursorMoved` guarda a posição; `MouseInput` faz hit-test no `HitRect` (fio = busca, botões, itens de lista, valores das configurações); roda do mouse muda o volume. Esc fecha o painel antes de sair. `I` abre info, `Tab` abre faixas; as teclas do mpv continuam. `#`, `j`, `9`, `0`, `m` e setas disparam o aviso rápido.
- **`rpv.conf`:** chaves `audio-lang`, `sub-lang`, `image-quality`, `image-deband`, `hwdec`, `sub-size`, `sub-position`, `autoplay-next`, `resume`. Escrita atômica (temporário + rename) que mantém comentários e chaves desconhecidas e troca só as linhas dessas chaves. Legenda, próximo episódio e retomada valem na hora; placa e qualidade de imagem reabrem o arquivo na mesma posição, pelo caminho do próximo/anterior com retomada.
- **Próximo episódio:** no fim do arquivo, com irmão seguinte e `autoplay-next` ligado, contagem de 10 s. Clique avança; Esc cancela e fica parado no fim.
- **Captura de teste:** `rpv --ui-test <tela>` força o estado de uma das 7 telas (`barra`, `pausa`, `volume`, `faixas`, `info`, `proximo`, `config`) com dados fixos iguais aos do mockup, para `--dump-frame`.

## Etapas (uma sessão cada, executadas por agente opus high e conferidas pelo orquestrador)

- [x] U1. Base de desenho: Shape no shader, fonte empacotada, rasterizador de ícones e `--ui-test <tela>`. Prova: testes unitários (SDF, ícones, fonte carregada) e uma captura de cartão de teste no Hyprland isolado. Custo: ~5 min de CPU e uma captura curta.
  Medido 11/11: 15 testes novos passam (SDF dentro/fora/borda/círculo, 9 ícones dentro de 44 px e simétricos, traço de 3,2 px medido em 3,2 ± 0,1 px em 24/44/96 px, Newsreader com wght 200–800 e opsz 6–72 nos dois arquivos, algarismos tabulares de largura igual); `cargo test --workspace` (499 s) e `-p rpv --features ffmpeg` (358 testes) verdes, Clippy e fmt limpos. Captura do cartão em 2560×1440 no Hyprland isolado (`target/ui/u1/`): vinheta de canto bate com a fórmula do CSS com erro máximo de 1,1 nível de 255 no caminho padrão. Com `--image-quality` a mistura é em luz linear e a vinheta clareia (canto 151 contra 75): fica para a U2.
- [x] U2. Controles e pausa (mockups 1 e 2): cantos, tempo, relógio e término; fio com capítulos e hover com o nome; fileira de ícones, faixas ativas e volume com número; mouse com hover e clique; capítulos no rpv-mkv, getter de volume e relógio local (`localtime_r`). Prova: testes do parser de capítulos (fixture pequena com chapters), `episode::parse`, hit-test e formatação de tempo; capturas 1 e 2 lado a lado com o mockup (fidelidade-visual). Custo: ~10 min de CPU e duas capturas.
  Medido 11/11: testes novos de capítulos (fixture `crates/rpv-mkv/tests/data/chapters.mkv`, gerada por `scripts/generate-mkv-chapters.sh` com mkvmerge: duas edições, a padrão com átomo oculto e segunda legenda), `episode::parse` nos 4 formatos e na volta ao nome cru, hit-test, tempo, término e volume; `cargo test --workspace` (536 s, 1550 testes) e `-p rpv --features ffmpeg` (375) verdes, Clippy `-D warnings` e fmt limpos. Bokurano 18: 6 capítulos com início igual ao ffprobe até o nanossegundo. Capturas 2560×1440 no Hyprland isolado (`target/ui/u2/`): todos os elementos medidos em dx=0, dy=0 contra os mockups; diferença média 1,3 (barra) e 1,4 (pausa) no caminho padrão; fidelidade-visual passa em barra/pausa padrão e pausa `--image-quality`; barra `--image-quality` reprova só porque o vídeo sai mais claro nesse modo (centro 146 contra 129, sem interface), assunto da fase 7. Vinheta com `--image-quality` agora mistura como o CSS: canto 70 contra 70,6 (antes 151 contra 75), erro máximo 1,1 nível. Mouse real conferido: busca no fio, pausa, mudo, roda (−10), painel sublinhado, sair da tela cheia e próximo episódio.
- [x] U3. Avisos rápidos, painel de faixas e painel de info (mockups 3, 4, 5) e as teclas. Prova: testes e capturas 3, 4, 5 contra o mockup; trocar faixa pelo painel muda áudio e legenda de verdade num arquivo real. Custo: ~10 min de CPU e três capturas.
  Medido 11/11: testes novos de layout dos painéis, hit-test de cada item, item ativo e hover, aviso que aparece e some em 1,5 s, teclas do mpv preservadas (Tab abre faixas, `i`/`I` abre info, Esc fecha painel antes de sair), troca de faixa por índice no decoder e contador de quadros/s que ignora quadros pulados; `cargo test --workspace` (~530 s, 1563 testes) e `-p rpv --features ffmpeg` (388) verdes, Clippy `-D warnings` e fmt limpos. Capturas 2560×1440 no Hyprland isolado (`target/ui/u3/`): fidelidade-visual passa em volume (0,0% de pixels diferentes, diferença média 1,62), faixas (0,12%, 1,06), info (0,13%, 1,55) e faixas `--image-quality` (0,13%; média 10,1 só pelo brilho do vídeo nesse modo, assunto da fase 7); barra e pausa sem regressão; todos os elementos em dx=0, dy=0 (número do volume e uma linha de legenda com deslocamento de suavização abaixo de meio pixel); revisor visual independente sem diferença perceptível. Bokurano 18 real: clicar Japonês e Inglês no painel troca áudio e legenda (log `rpv: faixas áudio=2 (jpn…) legenda=4 (eng, Dekinai)`, legenda inglesa na tela), `#` volta ao português; painel de info com valores reais (Matroska · 523 MB · 23:17, H.264 High 10, 23,976 quadros/s, 10 bits, BT.709, decodificado no processador, AC-3 2.0, ASS). Quadros perdidos omitidos: o player não conta. Desvios: item desligado chama "Sem legenda" (mockup 4), aviso de faixa em duas linhas e mudo no desenho do volume (mockup 3), relógio some com painel aberto (mockups 4 e 5), lista longa encolhe o painel.
- [ ] U4. 🔍 Configurações e próximo episódio (mockups 7 e 6): gravação do `rpv.conf`, aplicação na hora ou reabertura na posição, contagem no fim. Prova: teste de ida e volta do `rpv.conf` com comentários preservados e falha de escrita sem perder o arquivo; capturas 6 e 7; /code-review (grava dado). Custo: ~10 min de CPU, duas capturas e uma revisão.
- [ ] U5. Fechamento: as 7 capturas em 2560×1440 conferidas e publicadas lado a lado com os mockups; prova de tempo de 60 s com a interface visível sem perder quadro; merge em `integration/next` e instalação no `~/.local` com a origem no handoff. Custo: ~2 min de tela e uma rodada curta de tempo.

## Riscos

- O empacotamento do overlay é na CPU a cada mudança de chave. Hover e contagem viram chaves quantizadas (1 px, 0,25 s), como a barra já faz. Se pesar na prova de tempo, os quads dinâmicos passam a ser atualizados por quadro.
- A fase 7 (imagem) mexe em `gpu.rs` e no formato do overlay: conflito resolvido no merge, sem mudança de desenho.
- Arquivo sem capítulos fica só com o fio; nome fora dos padrões fica com o nome cru.

## Decisões

- Fonte Newsreader empacotada, para a tela ser igual em qualquer máquina (inclusive Windows depois).
- Ícones rasterizados pelo código de legenda ASS que já existe, sem biblioteca SVG nova.
- Fora: interpolação (fase 9 parada), velocidade de reprodução, lista de episódios e tela inicial.
- Worktree próprio `rpv-ui` em vez de trocar a branch do `rpv-integration`.

## Verificação ponta a ponta

- `cpu-proof-guard --heavy -- cargo test --workspace` nos dois builds (padrão e `--features ffmpeg`), Clippy e fmt.
- `rpv --ui-test <tela> --dump-frame` no Hyprland isolado para as 7 telas, comparadas com os PNGs aprovados.
- Sessão real: abrir o Bokurano 18, trocar a faixa pelo painel, buscar pelo fio e chegar ao fim para ver a contagem.
