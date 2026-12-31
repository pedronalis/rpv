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
- **Formatting controls:** adjust **Weight** (`Regular` / `Bold`), **Italic**, **Size** (`Small` / `Medium` / `Large`), text **Color**, **Outline** thickness and color, **Shadow** (`None` / `Soft` / `Strong`), **Background** (`None` / `Box`), and **Position** (`Bottom` / `Top`).
- **Apply to styled subtitles (`sub-style-ass`)** applies your look to the dialogue family of ASS/WebVTT tracks. In ASS/SSA, plain edge-band captions, lyrics, notes, and titles also receive the full theme (font, weight, size, color, outline, shadow, and backdrop) while keeping their position and alignment. Positioned, animated, drawn, or karaoke signs keep their original look untouched. The setting defaults to `Off`.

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
- **Ajustes visuais:** **Peso** (`Normal` / `Negrito`), **Itálico**, **Tamanho** (`Pequeno` / `Médio` / `Grande`), **Cor**, **Contorno** (espessura e cor), **Sombra** (`Nenhuma` / `Suave` / `Forte`), **Fundo** (`Nenhum` / `Caixa`) e **Posição** (`Embaixo` / `Em cima`).
- **Aplicar em legendas estilizadas (`sub-style-ass`)** aplica o estilo escolhido às falas e suas variantes em faixas ASS e WebVTT. Em ASS/SSA, legendas simples nas bordas (letras, notas, títulos e textos planos no topo ou rodapé) também recebem o tema completo (fonte, peso, tamanho, cor, contorno, sombra e fundo) mantendo posição e alinhamento. Placas posicionadas, animadas, desenhadas ou karaokê mantêm o visual original intacto. A opção vem desligada.
