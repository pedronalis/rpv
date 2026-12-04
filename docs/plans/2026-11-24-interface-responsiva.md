# Interface responsiva, configurações C, quatro idiomas e estilos de legenda

Objetivo: o player inteiro certo em todos os tamanhos de janela (desenhos do artifact "RPV em todos os tamanhos"), as configurações na variante C com estilos de legenda que funcionam de verdade, e a interface em pt, en, zh e ja.
Entrega num lançador de teste "RPV — Interface (teste)", com a mesma imagem do player instalado; só a interface muda.

## Base e entrega

- Instalado `b406ed6f…` = `feat/restauro2` `c24218e` + diff da Completa `b785e6b7…`. Conferido em 24/11: o diff recomposto da worktree `rpv-restauro2` (`gpu_quality.rs`, `neural_slices.rs`, `plan_cost.rs`, sem os registros da R1L em `rpv-nn`) bate byte a byte com `b785e6b7…`. `9144c49` e `31428c7` são a R1L, fora do instalado.
- Ramo `feat/interface-responsiva` em `~/dev/worktrees/rpv-interface`, commit base `2a3ab9f`. Link para `test-data`. Os dados de movimento (`target/judder-analysis`, `motion-f3*`) não foram encontrados em ~/dev (procurado em 24/11): `motion_gpu.rs` não roda aqui, e não precisa (a interface não toca movimento).
- `feat/dobro-proprio` difere dessa base só em `main.rs` nos arquivos de interface: fusão posterior pequena.
- Lançador em `~/.local/share/rpv/previews/interface-<sha8>/`, como o do Dobro. Não substitui `~/.local/bin/rpv`. A fusão no player principal fica para quando Pedro aprovar no uso.
- Build e teste só por `python3 scripts/cpu-proof-guard.py --heavy -- …`, rodado do worktree. Capturas no `hypr-isolado`, uma instância por vez, cedendo à outra sessão.

## Contratos

### Classes e escala (`ui/layout.rs`)
- Classe pela proporção `a = w/h`: Wide se a ≥ 1,6; Medium se 0,85 ≤ a < 1,6; Tall se a < 0,85.
- Compacta: `compact = h < 720 || w < 1280`.
- Escala: `u = min(h/1440, w/Wref)`, Wref 2560 em Wide, 1800 em Medium, 1440 em Tall. `Page::v` passa a usar `u`.
- Pisos em px físicos: texto 14, texto primário 18, tempo 32, ícone 20, alvo de clique 32. Em `Page::text_px(design, Floor::{Text, Primary, Time})` e `Page::icon_px`. O fator de escala do Wayland multiplica os pisos.
- Janela mínima 640x360 via `set_min_inner_size`. Abaixo dele (Hyprland em mosaico) o layout continua válido: nada fora da janela, nada de pânico.

### Rolagem (layout)
- `UiState` guarda `scroll` por painel e por seção. Roda do mouse e setas rolam.
- Corte: linha que sai do retângulo não é desenhada e não recebe clique.
- Esmaecido: a tinta de cada linha na faixa do esmaecido é multiplicada por um alfa que cai até 0 na borda, por linha. Linha parcialmente cortada entra só se a base dela cabe; senão sai inteira. Prova contra o desenho `leg-640x360` antes das etapas que usam a rolagem.
- Seletor de seção (Tall e compacta): os nomes numa linha; a seção aberta fica branca com ponto.

### Fonte da interface (`ui/draw.rs`)
- `ui::Fonts` continua com o Newsreader (`wght`, `opsz`, `tnum`) e ganha queda por trecho de texto.
- Caractere que o Newsreader não cobre (`Font::covers`) vai para uma face do `rpv_text::Catalog`, na ordem do idioma da interface: Noto Serif CJK JP para ja, SC para zh, depois qualquer face que cubra.
- Sem nenhuma face, sai o glifo vazio, nunca erro de `draw`.

### Idioma da interface (`ui/text.rs`)
- `enum Msg` com `fn text(self, lang: UiLang) -> &'static str`, `UiLang` = Pt, En, Zh, Ja. `match` exaustivo.
- Nomes de idioma (`language_name`) e avisos viram `Msg`.
- Chave `ui-lang = auto|pt|en|zh|ja`. `auto` lê `LANG`/`LC_MESSAGES`; locale desconhecido cai em `en`.

### Estilo de legenda (`sub_style.rs`)
- `SubStyle { name, family, weight: 400|700, italic, size: Small|Medium|Large, color: Rgb, outline: None|Thin|Thick, outline_color: Rgb, shadow: None|Soft|Strong, box: None|Half|Full }`.
- Arquivo `sub-styles.conf` ao lado do `rpv.conf`, um estilo por linha (`nome<TAB>family=…<TAB>color=F4F1E6…`). O nome escapa tab, `\` e quebra de linha. Gravação atômica pelo `save` do `rpv.conf` generalizado.
- No `rpv.conf`: `sub-style = <nome>` e `sub-style-ass = off|on`.
- Fábrica: "Padrão" e "Clássica", não apagáveis.
- Migração: "Padrão" reproduz a legenda simples de hoje. `sub-size` e `sub-position` continuam valendo para qualquer estilo.

### Legenda simples com estilo
- SRT do MKV e sidecar `.srt` pelo caminho rico: `rich_subtitles()` (`playback_buffered.rs:494`) ganha o ramo SRT; cabeçalho ASS sintético do `SubStyle` ativo, como o `HEADER` do WebVTT (`subtitle_vtt.rs:12`); pacote de cada cue como o do WebVTT (`subtitle_decode.rs:~145`); trocar de estilo recria o renderer.
- Caixa: `BorderStyle 3`. Quebra a 80% da largura, margens de 10%, `WrapStyle 0`.
- Com a barra visível, a camada de legenda sobe para 16 px acima dela, só a posição.
- WebVTT mantém o estilo do arquivo, a menos que "forçar" esteja ligado.

### Forçar sobre ASS
- Campos do estilo principal reescritos em `Script.styles` antes de `Renderer::new` (`rich_subtitle.rs:280`).
- Nos eventos desse estilo saem `\fn`, `\c`, `\bord`, `\shad`, `\b`, `\i`, `\fs`; ficam `\pos`, `\an`, `\move`, `\clip` e desenhos. Letreiros não mudam.

### Copiar da legenda do episódio
- Estilo principal: o com mais eventos sem `\pos` e sem desenho na janela de cues carregada (~120 s); empate, "Default".
- Origem: `extradata` da faixa ASS atual (`main.rs:1760`).
- Tamanho = `font_size × 24 / PlayResY`, levado à escolha mais próxima; cor exata vira amostra extra; contorno e sombra na escala do script.
- Cria estilo novo com o nome da série e o ativa. A ação só aparece com faixa ASS ativa.

### Lista de fontes
`Catalog::families()`, sem repetição, em ordem, anexos do episódio primeiro.

### Modos nas configurações
- "Completa" riscada vem da decisão do motor (modo aplicado por arquivo que `gpu_quality.rs` deriva de `rife2x_beside`).
- A etapa 3 confere em `apply_setting` se Rede neural, Ampliação de bordas, Ritmo e Cadência valem na hora; as que precisam reabrir usam o caminho de ImageQuality e Hwdec.

## Etapas

- [x] 1. Base, captura e texto sem queda. Worktree, ramo e links (feito: `2a3ab9f`). `scripts/ui-shots.py` (isolado no tamanho pedido, `--ui-test <tela> --ui-lang <l>`, captura de tela do isolado: o dump do motor só tem o vídeo, sem a interface; conferir 3440x1440, 1080x1920 e 640x360 antes da primeira rodada; tamanho recusado vira janela flutuante do tamanho pedido num monitor maior). `--ui-test` ganha `leg`, `copia` e `--ui-lang`; o estado rolado vai para a etapa 3, junto da rolagem. Queda por trecho para CJK. Prova: teste de layout com título zh e ja sem falha; captura `info` com título japonês. Custo ~10 min de build/teste, ~2 min de GPU.
- [x] 2. Escala, pisos, barra e cabeçalho (feito: `93b2ef9`, lançador `interface-da22f9d4`). Prova: `tests/ui_scale.rs` nos 7 tamanhos + 480x270 (`barra`, `pausa`, `volume`, `proximo`, `inicio`): nada fora, nada sobreposto, texto ≥ 14 px, alvo ≥ 32 px. Capturas `barra` e `inicio` nos 7 tamanhos contra os desenhos. Instalar. ~10 min, ~3 min de GPU.
- [x] 3. Rolagem, seletor, faixas, info e configurações C (feito: `4dc2eeb`, lançador `interface-416e8450`) (escada de modos, linhas novas, "Completa" riscada do motor). Prova: cada escolha sob o clique em todos os tamanhos; trocar e reabrir grava no `rpv.conf`; `ui_scale` com `config`, `faixas`, `info`; 21 capturas. Instalar. ~12 min.
- [x] 4. Idiomas (feito: `5c4f67c`, lançador `interface-a5df1f83`): `ui/text.rs`, `ui-lang`, linha "Idioma da interface". Prova: cada `Msg` com 4 traduções não vazias; `ui_scale` em en, zh, ja; capturas `config` e `barra` nos 4 idiomas em 2560x1440 e 1080x1920. Instalar. ~10 min.
- [x] 5. Estilos de legenda no motor (feito: `db3f5e8`, `c71eb2b`, `557b333`, revisão corrigida em `36f829a`, lançador `interface-e2e20fee`). Ressalva: o Bokurano 18 copia Continuum (faixa inglesa) ou Trebuchet MS (portuguesa), não a Open Sans do desenho; o custo foi medido em envio à GPU (1,3 MB em 17 s com a barra subindo e descendo, não por quadro), sem contador de atraso nessa rodada. 🔍 /code-review (grava dados). Prova: ida e volta de nomes com tab, `\`, acentos, CJK; antes/depois de SRT em "Padrão" (diferença nula a olho); SRT com estilo copiado; copiar no Bokurano 18 dá Open Sans negrito, contorno grosso azul-marinho; opacidade parcial da caixa; custo por quadro do SRT rico com a barra subindo e descendo. ~12 min, 6 capturas, revisão ~US$ 3.
- [x] 6. Parte de legenda nas configurações (feito: `a1b661b`, lançador `interface-52821f3d`): lista de estilos, campos, seletor de fonte com rolagem, Novo/Duplicar/Renomear/Apagar/Copiar, campo de nome com IME. Prova: clique em cada campo e ação; capturas `leg` e `copia` nos 7 tamanhos. Instalar. ~10 min.
- [x] 7. Fechamento (artifact https://claude.ai/artifact/KyVZMuhGXenE74ARdFdVYV, lição `docs/solutions/interface-estilos-de-legenda.md`, acabamento no handoff): artifact com capturas reais ao lado dos desenhos, lista de acabamento, `handoff.md` com origem/SHA-256/volta, lição em `docs/solutions/`.

## Lista de acabamento

- Tela de início em Medium e Tall: o desenho preenche a janela com a imagem (corte "cover"); o player mantém faixas pretas. Mexe no retângulo do vídeo (apresentação, restauração e legenda usam o mesmo), fora da interface.
- Miniaturas dos recentes vazias no `--ui-test` (arquivos de mentira); conferir com arquivos reais.

- Alvo de clique de 32 px pesa mais que o desenho em 640x360: degraus da escada, linha de seções e tipos da rede ficam com 32 px de altura (o desenho tem 26), então a seção mostra uma linha a menos antes do esmaecido.
- A captura de referência `config-1280x720` é do contrato anterior (uma coluna); pelo contrato atual 1280x720 não é compacta e mostra três colunas.

- Traduções zh e ja que o desenho não tinha (avisos, informações, nomes de idioma, rótulos de modo) são minhas: revisar com falante nativo antes de publicar no GitHub.
- Mensagens de terminal e erros de linha de comando seguem em português.
- No inglês, "Interface language" não cabe na linha com os quatro nomes em 2560x1440 e as escolhas descem para a linha de baixo.

- Títulos de seção em chinês e japonês: o desenho espaça as letras (画 面); o player não. A escada de modos em CJK sai um pouco maior que no desenho.
- Inglês 2560x1440: "Off" alinhado à direita passa ~3 px da borda da coluna.

- Fundo do estilo: o desenho tem Nenhum e Caixa; o motor também tem meia caixa (chega por cópia ou à mão). Opacidade da caixa não tem linha no desenho.
- Fontes de sistema: as variáveis viram uma face por peso nomeado (396 para 690 na partida); a mesma fonte variável pode ser lida duas vezes (normal e negrito), pesado num CJK.
- "Copiar da legenda" no Bokurano 18 dá Continuum ou Trebuchet MS, não Open Sans: o desenho supôs uma fonte que o episódio não tem.
- Dois players abertos ao mesmo tempo: o último a gravar `sub-styles.conf` regrava a lista inteira (a etapa 6 grava por estilo).
- Os dois testes de episódios reais escrevem na mesma pasta: rodar um de cada vez.

## Riscos

- Fusão com o ramo do Dobro: diff de `main.rs` mínimo (janela mínima, roda do mouse, entrada de texto).
- IME no Wayland pode falhar em CJK: nome aceita digitação direta; IME vai para a lista.
- CJK de quem baixa do GitHub depende das fontes do sistema; sem fonte, glifo vazio. Nada de CJK embutido.
- SRT pelo caminho rico: se o custo atrasar quadro, "Padrão" volta ao caminho plano e só os estilos novos usam o rico.
- Janela de 120 s pode escolher o estilo errado num episódio cheio de letreiro: contar o arquivo inteiro entra na lista se aparecer.
- Isolado compartilhado com a outra sessão: esperar a vez.

## Decisões

- Barra Wide que não cabe depois de soltar relógio, número do volume e nome da faixa cai para duas linhas (como Medium e Tall).
- Texto preso no piso usa o `opsz` do piso, como o Chrome desenha os mockups.
- Etapa 4: o idioma chega aos textos de dados (faixas, informações, nomes de idioma) por parâmetro; a identidade dos idiomas nas preferências continua pelo nome em português, independente da interface. "第" antes do número fica encostado, sem entrar no espaço do número como no desenho, para não sobrepor em 640x360. Nome curto de linha ("Size", "位置") ganha alvo de clique mínimo de 32 px. O título do seletor de arquivos segue o idioma.
- Lançador separado, mesma imagem do instalado. ASS sintético para a legenda simples. Inglês para locale desconhecido.
- Etapa 3: seção aberta e rolagem são um par só no estado, zerado ao abrir o painel ou trocar de seção. O seletor de seção e as abas ficam fixos acima das linhas que rolam. A conferência do esmaecido contra `leg-640x360` passa para a etapa 6, que é quem desenha a parte de legenda; na etapa 3 ela foi conferida em `config-640x360`. O lançador deixou de passar `--interp all`, que passava por cima da escolha de movimento do painel. Atlas da tela de configurações liberado até 2048 linhas (1596 medidas em 1440 linhas).
- Descartadas: remendar tela por tela com escala só pela altura (não resolve retrato); todo texto pelo `Catalog::pack` (perde `opsz` e `tnum`); embutir Noto CJK.
