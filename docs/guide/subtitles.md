# Subtitles and styles

[English](#english) · [Português](#português)

<a id="english"></a>

## Supported formats and track selection

`rpv` decodes and draws subtitles on its own text and graphics renderers:

- **ASS / SSA** with full styling, fonts, colors, positioning, and animated tags.
- **SRT** with inline formatting (`<i>`, `<b>`, `<u>`, `<s>`, `<font>`, `<br>`, and `{\anN}` alignment).
- **WebVTT, PGS, VobSub, and DVB.**
- **External subtitle files** sitting in the same folder next to the video (shown as `External file` in the Tracks panel).

Press **`Tab`** (or click the subtitle status in the bottom bar) to open the Tracks panel and switch between audio streams, embedded subtitle streams, external files, or `No subtitles`:

<p align="center"><img alt="Audio and subtitle tracks panel in English" src="img/tracks-en.png" width="860"></p>

Shortcuts while watching: `j` cycles subtitle tracks, `v` toggles subtitle visibility, and `#` cycles audio tracks. Language order preferences live under **Languages** in Settings (`Preferred audio` and `Preferred subtitles`).

## Customizing subtitle looks

Go to **Settings -> Subtitles -> Style** to open the subtitle style editor. Plain-text formats (such as SRT) use the active look immediately.

<p align="center"><img alt="Subtitle style editor in English" src="img/subtitles-style-en.png" width="860"></p>

- **Built-in looks:** `Default`, `Classic`, `Black box`, and `Yellow` remain available at the top of the list.
- **Custom looks:** click **New style**, **Duplicate**, **Rename**, or **Delete** to manage your own presets stored inside the player's config directory.
- **Copy from this episode's subtitles:** when watching an ASS/SSA file, extracts the episode's primary subtitle typography and colors into an editable custom look.
- **Font picker:** click **Font** to browse system fonts with smooth scrolling and live **Search** typing (`Esc` clears the search box first before closing).
- **Formatting controls:** adjust **Weight** (`400` / `500` / `600` / `700`), **Italic**, **Size** (`Small` / `Medium` / `Large`), text **Color**, **Outline** thickness and color, **Shadow** (`None` / `Soft` / `Strong`), **Background** (`None` / `Semi` / `Box`), **Blur** (`None` / `Soft` / `Strong`), and **Position** (`Bottom` / `Top`).
- **Live subtitle preview:** while editing a style, a dimmed backdrop keeps the active subtitle rendered brightly in a reserved strip at the bottom (including silent gaps, paused frames, or the start screen).
- **Scale, offset, margins, and HDR:** under **Settings -> Subtitles**, fine-tune **Scale** (`50%–200%`), **Offset** (`-20%–+20%`), **Use black bars** (`sub-use-margins` moves edge dialogue into letterbox bars while keeping positioned signs anchored to the video), **HDR brightness** (`100` / `150` / `203` nits), and **Secondary mode** (`Same` / `Smaller` / `Subtle`).
- **CC/SDH cleaner (`sub-strip-sdh`):** optional toggle (off by default) that strips `[...]`, music notes (`♪`/`♫`), conservative `(...)` sound cues, and ALL-CAPS speaker labels (`NAME:`) while preserving inline ASS tags, signs, timestamps (`10:30`), and URLs.
- **Apply to styled subtitles (`sub-style-ass`)** applies your look to the dialogue family of ASS/WebVTT tracks. In ASS/SSA, plain edge-band captions, lyrics, notes, and titles also receive the full theme (font, weight, size, color, outline, shadow, blur, and backdrop) while keeping their position and alignment. Positioned, animated, drawn, or karaoke signs keep their original look untouched. You can also remember `sub-ass-on`/`sub-ass-off` per folder in `series.conf` right beneath the toggle. The setting defaults to `Off`.
- **Bitmap scaling:** PGS and VobSub subtitles use premultiplied 4×4 Mitchell-Netravali scaling on the GPU when resized (1-tap fast path when displayed at native size).

---

<a id="português"></a>

## Formatos suportados e troca de faixas

O `rpv` decodifica e desenha legendas com motor próprio de texto e gráficos:

- **ASS / SSA** respeitando fontes, cores, posições e animações originais.
- **SRT** com formatação inline (`<i>`, `<b>`, `<u>`, `<s>`, `<font>`, `<br>` e alinhamento `{\anN}`).
- **WebVTT, PGS, VobSub e DVB.**
- **Arquivos externos de legenda** na mesma pasta ao lado do vídeo (listados como `Arquivo externo` no painel de faixas).

Pressione **`Tab`** (ou clique na faixa de legenda na barra inferior) para alternar áudio, legenda embutida, legenda externa ou `Sem legenda`. Durante a reprodução, **`j`** troca a legenda, **`v`** mostra ou esconde e **`#`** troca o áudio. A prioridade automática de idiomas fica em **Configurações -> Idiomas**.

## Editor de estilos de legenda

Em **Configurações -> Legenda -> Estilo**, você edita a aparência usada por legendas em texto simples (como SRT) conforme mostrado na captura acima:

- **Estilos prontos:** `Padrão`, `Clássica`, `Caixa preta` e `Amarelo`.
- **Seus estilos:** crie, duplique, renomeie ou apague estilos personalizados salvos na pasta de configuração.
- **Copiar da legenda do episódio:** em arquivos ASS/SSA, copia fonte, tamanho e cores do estilo principal do episódio para um estilo editável.
- **Lista de fontes:** clique em **Fonte** para navegar pelas fontes instaladas no sistema com busca ao vivo (`Esc` limpa a busca antes de fechar).
- **Ajustes visuais:** **Peso** (`400` / `500` / `600` / `700`), **Itálico**, **Tamanho** (`Pequeno` / `Médio` / `Grande`), **Cor**, **Contorno** (espessura e cor), **Sombra** (`Nenhuma` / `Suave` / `Forte`), **Fundo** (`Nenhum` / `Meio` / `Caixa`), **Suavização** (`Nenhuma` / `Suave` / `Forte`) e **Posição** (`Embaixo` / `Em cima`).
- **Prévia ao vivo:** ao editar um estilo, o fundo escurecido mantém a legenda viva numa faixa dedicada na parte inferior (inclusive em silêncio, pausado ou na tela inicial).
- **Escala, deslocamento, barras pretas e HDR:** em **Configurações -> Legenda**, ajuste **Escala** (`50%–200%`), **Deslocamento** (`-20%–+20%`), **Usar barras pretas** (`sub-use-margins` move falas nas bordas para as barras pretas mantendo placas `\pos`/`\move` ancoradas no vídeo), **Brilho HDR** (`100` / `150` / `203` nits) e **Segunda legenda** (`Igual` / `Menor` / `Discreta`).
- **Limpar CC/SDH (`sub-strip-sdh`):** opção desligada por padrão que remove `[...]`, notas musicais (`♪`/`♫`), indicações conservadoras entre `(...)` e rótulos de falante em MAIÚSCULAS (`NOME:`), preservando tags ASS inline, placas, horários (`10:30`) e URLs.
- **Aplicar em legendas estilizadas (`sub-style-ass`)** aplica o estilo escolhido às falas e suas variantes em faixas ASS e WebVTT. Em ASS/SSA, legendas simples nas bordas (letras, notas, títulos e textos planos no topo ou rodapé) também recebem o tema completo (fonte, peso, tamanho, cor, contorno, sombra, suavização e fundo) mantendo posição e alinhamento. Placas posicionadas, animadas, desenhadas ou karaokê mantêm o visual original intacto. Também dá para lembrar `sub-ass-on`/`sub-ass-off` por pasta no `series.conf` logo abaixo da opção. A opção vem desligada.
- **Escala de legendas em imagem:** legendas PGS e VobSub usam reamostragem Mitchell-Netravali 4×4 pré-multiplicada na GPU quando redimensionadas (caminho direto de 1 toque no tamanho nativo).
