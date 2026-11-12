# Tela inicial do rpv (versão 3 escolhida em 12/11)

Objetivo: `rpv` aberto sem arquivo (pelo Vicinae) passa a mostrar a tela inicial em vez de fechar. A tela traz o quadro de onde o Pedro parou, "continuar", os recentes, abrir arquivo e soltar vídeo arrastado. A referência é a versão 3, a escolhida, em `docs/design/interface/inicial/variant-c-{inicio,primeira,arraste}.{html,png}`.

## Contratos

- **Entrada sem arquivo:** `parse_args` deixa de recusar a falta de arquivo. Sem arquivo e sem `--test-pattern`, o app entra em `Home`. `--test-pattern` continua como está.
- **Recentes:** `rpv::controls::recent(store, n) -> Vec<Position>` devolve as linhas de `posicoes.tsv` da mais nova (a última linha) para a mais velha, só arquivos que existem, no máximo `n` (3).
  - O formato do TSV não muda: 4 campos, por causa dos binários congelados das provas.
  - A duração vem de abrir o demuxer de cada recente numa thread, e o tempo e o fio só aparecem quando ela chega.
- **Fundo:** com recentes, o mais novo abre pausado na posição salva (`Start::Saved`, `paused = true`) e o quadro real fica de fundo. Arquivo que falha ao abrir vai para o fundo preto e ainda aparece como recente.
- **Estado de UI:** `UiData.home: Option<HomeView>`, com `HomeView { recents: Vec<Recent> }` e `Recent { episode, total, position, duration }`; e `UiData.dragging: Option<Option<Episode>>`, fora da tela inicial porque soltar também vale durante a reprodução. O `layout` desenha o arraste quando `dragging` existe, senão a tela inicial quando `home` existe, e os controles normais ficam escondidos.
  - O nome do episódio vem de `episode::of_path`: nome que começa pelo número ("03 - Título") pega a série da pasta, sem etiquetas e pulando pastas de temporada. Vale também para o canto do player e para o total de episódios.
  - Telas novas de `--ui-test`: `inicio`, `primeira`, `arraste`.
  - Ações novas em `Action`: `Continue`, `OpenRecent(usize)`, `OpenPicker`.
- **Teclas na tela inicial:**
  - Enter ou espaço continua;
  - `o` abre o seletor;
  - Esc fecha o rpv;
  - fora da tela inicial, `o` não muda de função.
- **Clique:** o play e o título continuam, as miniaturas abrem o recente na posição salva, e "Abrir" chama o seletor.
- **Seletor:** `zenity --file-selection` numa thread; o caminho escolhido abre o arquivo. `shortcut: zenity como seletor; trocar pelo portal FileChooser via D-Bus se faltar zenity`.
- **Arrastar e soltar:** `rpv::dnd` usa `wl_data_device` na MESMA conexão do winit (`Backend::from_foreign_display`, com a feature `client_system` já ativa pelo winit) e uma fila própria, despachada em `about_to_wait`.
  - `enter` aceita `text/uri-list` e marca `dragging` com o nome do arquivo, quando já dá para ler.
  - `drop` recebe a lista por pipe numa thread e abre o primeiro arquivo tocável (ou o primeiro tocável da pasta).
  - Vale também durante a reprodução: soltar troca o vídeo. No X11, usa `WindowEvent::DroppedFile` do winit.
- **Miniaturas:** ao gravar a posição (`save_position`), se o quadro de qualidade estiver em RGBA8, uma leitura da GPU reduz o quadro para 384×216 e grava em `$XDG_CACHE_HOME/rpv/quadros/<hash do caminho>.rgb`, com um cabeçalho de 8 bytes (largura e altura u32 LE) seguido de RGB.
  - Recente sem miniatura aparece como bloco escuro com o número do episódio.

## Etapas

- [x] H1. Tela inicial sem arquivo: entrada sem arquivo, recentes, fundo pausado, layout `inicio`/`primeira`, teclas, clique e seletor.
  - Prova: testes de `recent` (ordem, arquivo sumido, limite), do layout (hits de continuar/abrir/recentes) e das teclas; capturas `inicio` e `primeira` no isolado contra a versão 3 (`fidelidade-visual`); smoke no isolado: `rpv` sem arquivo abre, Enter toca o Ao Ashi na posição.
  - Custo: ~10 min de CPU e ~2 min de isolado.
  - Feito 12/11: 279 testes da biblioteca e os do binário verdes; no isolado, `rpv` sem arquivo mostrou o Ao Ashi 01 em 02:00 / 24:30 com os outros dois recentes, e o Enter continuou com legenda (`retomada=120.782`). O "Abrir" abriu o seletor; o Hyprland tira a tela cheia do rpv enquanto ele está aberto, e o rpv volta à tela cheia quando o seletor fecha. A primeira tela real saiu igual à captura de teste, pixel a pixel.
  - Recente sem miniatura aparece como bloco escuro, sem número (o número já está na legenda embaixo).
  - O teto de tamanho de letra do `rpv-text` subiu de 256 para 1024 px: o número do episódio tem 354 px numa tela de 2160 linhas.
- [x] H2. 🔍 Arrastar e soltar (motor novo no Wayland): `rpv::dnd`, estado `arraste` e troca de vídeo ao soltar.
  - Prova: teste do parser de `text/uri-list` (`file://`, percent-encoding, pasta); captura `arraste`; teste real no isolado arrastando um arquivo de um gerenciador de arquivos com o mouse virtual. Se não der para arrastar no isolado, o Pedro testa uma vez na máquina dele.
  - Custo: ~10 min de CPU e ~3 min de isolado.
  - Feito 12/11 (368cc97): no isolado, arrastando do Quack com o mouse virtual, a tela "Solte para assistir" mostrou "02 Ao Ashi"; sair sem soltar a tirou; soltar abriu o Ao Ashi 02 da tela inicial; durante a reprodução, soltar trocou para o 04; soltar a pasta S2 abriu "01 Ao Ashi Season 2". A posição do episódio anterior foi gravada (na cópia do isolado).
  - A lista de arquivos é lida e resolvida numa thread; fonte que não responde em 5 s é largada. Arquivo oculto (`._01.mkv` do Mac) não conta, nem no próximo/anterior. No X11 e no Windows, os arquivos do winit viram um lote só.
  - Achado no teste real: com o Quack aberto, o Hyprland põe o rpv em meia tela (1253×1398) e a tela inicial se sobrepunha. Agora a tela inicial e a de soltar escalam pela largura em janela mais estreita que 16:9, com o recente e a fileira presos embaixo.
  - /code-review high: 8 achados, 6 corrigidos. Recusados: aceitar "mover" (um gerenciador pode apagar o original depois de um "mover"); preferir "Season 1" a "Extras" ao soltar a pasta raiz (as pastas do Pedro são S1/S2).
- [x] H3. Miniaturas dos recentes: leitura do quadro ao gravar a posição, cache e desenho na tela inicial.
  - Prova: teste de ida e volta do arquivo `.rgb`; abrir e fechar um episódio no isolado e conferir a miniatura na captura `inicio`.
  - Custo: ~10 min de CPU e ~3 min de isolado.
  - Feito 12/11 (98fbb61): no isolado, com o `rpv.conf` do Pedro (qualidade de imagem ligada), Ao Ashi 01, Black Clover 03 e Bokurano 18 vistos por 6 s cada; a tela inicial seguinte mostrou o quadro de cada um nos cartões, com o fio de progresso por cima, como na versão 3.
  - O quadro entra na interface por um tipo novo de item (imagem colorida com cantos arredondados). Sem a qualidade de imagem, ou com o arquivo terminado, nada é guardado e o cartão fica escuro.
  - Limite anotado: a legenda que estava na tela entra na miniatura (o quadro guardado é o que foi para a tela).
- [x] H4. Fechamento: capturas nas larguras do projeto, instalação no `~/.local` a partir de `main`, origem no handoff e conferir no Vicinae que o rpv abre e mostra o ícone.
  - Feito 12/11: as três telas em 1920×1080 e 3840×2160 saíram iguais às de 2560×1440 reduzidas ou ampliadas (diferença de 0,1 % a 0,4 %; 0,6 % só na borda fina da tela de soltar em 1080). O teste de escala passou a cobrir as três telas novas.
  - `main` avançou para `feat/tela-inicial` (d86caf5, sem conflito) e o `~/.local` foi instalado a partir dela.
  - Vicinae num Hyprland isolado, com o tema de ícones do Pedro (Papirus-Dark): "rpv" aparece com o ícone novo, e o Enter abre o rpv em tela cheia na tela inicial.
  - Página com as capturas: https://claude.ai/artifact/SuEbFrxDA5SkHsvNrzkBo4

## Riscos

- O winit lê o socket do Wayland e os eventos de arraste ficam na nossa fila até o `dispatch_pending`. Se o `about_to_wait` não rodar enquanto o mouse arrasta sem mover a janela, o aviso de arraste atrasa. Remédio: despachar também no `RedrawRequested`.
- Fundo pausado: abrir o arquivo mais novo custa o tempo de abertura de um vídeo (decodificador, áudio). HD externo desmontado: fundo preto.
- Miniatura só existe para o que foi visto depois desta versão. Os 3 recentes de hoje começam sem imagem.

## Decisões

- O fundo é o vídeo real pausado, não uma imagem em cache: qualidade igual à da reprodução, e "continuar" só tira a pausa.
- Sem mudar o TSV de posições, porque binários congelados das provas leem o mesmo formato.
- O seletor é o zenity, que já está instalado, sem dependência nova de D-Bus.
- Fica de fora: lista longa de recentes, apagar recente e capa de série.
