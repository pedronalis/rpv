# Shortcuts, configuration, and auto-update

[English](#english) · [Português](#português)

<a id="english"></a>

## Keyboard shortcuts and window controls

### Start screen

| Key | Action |
|---|---|
| `Enter` / `Space` | Continue watching the newest item in recent history |
| `Ctrl+O` | Open the file picker |
| `F` | Toggle fullscreen |
| `Esc` | Exit fullscreen (never quits) |
| `Q` | Quit |

### During playback

| Key | Action |
|---|---|
| `Space` / `P` | Play or pause |
| `Left` / `Right` | Seek -5 s / +5 s |
| `Down` / `Up` | Seek -60 s / +60 s (or scroll when Settings / Tracks panel is open) |
| `Tab` | Open or close the Audio and Subtitles panel |
| `I` | Show or hide the diagnostic Info overlay |
| `#` / `J` | Cycle audio track / cycle subtitle track |
| `V` | Show or hide subtitles |
| `U` | Cycle motion mode (`Off`, `Light`, `Camera`, `Full`) |
| `M` | Mute or unmute |
| `9` / `0` | Volume down / up |
| `<` / `>` | Previous / next video in the same folder |
| `Ctrl+O` | Open another file |
| `O` | Pin or unpin the controls |
| `F` | Toggle fullscreen |
| `Esc` | Close open panel, cancel next-episode countdown, or exit fullscreen (never quits) |
| `Q` | Quit |

### Window behavior

`rpv` uses a borderless resizable window with top-right minimize, maximize/restore, and close buttons:

- Drag any empty area of the window to move it.
- Double-click an empty area to maximize or restore.
- Drag any of the 8 edges or corners to resize on both Linux and Windows.
- Drag and drop video files or folders straight onto the window to start playing.

## Configuration file (`rpv.conf`)

Settings changed in the UI are written back while preserving your comments and formatting:

- **Linux:** `~/.config/rpv/rpv.conf`
- **Windows:** `%APPDATA%\rpv\rpv.conf`

| Key | Values | Default | Notes |
|---|---|---|---|
| `image-quality` | `yes`, `no` | `no` (`yes` in installers) | Enables the image quality pipeline. |
| `image-deband` | `yes`, `no` | `no` (`yes` in installers) | Enables gradient debanding. |
| `image-neural` | `off`, `auto`, `anime`, `film` | `off` (`auto` in installers) | Neural restoration model selection. |
| `image-edge-upscale` | `yes`, `no` | `no` (`yes` in installers) | Edge-directed 2x luma scaling. |
| `hwdec` | `auto`, `no` | `auto` | Vulkan Video hardware decode or software decode. |
| `interp` | `off`, `steady`, `camera`, `all` | `steady` (`camera` in packages) | Motion mode (`Off`, `Light`, `Camera`, `Full`). |
| `pacing` | `auto`, `nearest` | `auto` | Refresh pacing mode. The CLI also accepts `exact`. |
| `cadence-dedup` | `auto`, `off` | `off` (`auto` in packages) | Drops repeated frames in 29.97 fps sources when set to `auto`. |
| `still-lock` | `yes`, `no` | `no` | Stabilizes minor jitter on static shots. |
| `audio-lang` | comma list (`jpn,pt,eng`) | OS / list default | Preferred audio language order. |
| `sub-lang` | comma list (`por,pt,eng`) | OS / list default | Preferred subtitle language order. |
| `sub-style` | style name | `default` (`Crunchyroll` in installers) | Active subtitle look for plain text subtitles. |
| `sub-style-ass` | `on`, `off` | `off` | Apply the look to ASS/WebVTT dialogue and plain edge ASS captions while keeping signs untouched. |
| `autoplay-next` | `yes`, `no` | `yes` | Autoplay countdown at end of episode. |
| `resume` | `yes`, `no` | `yes` | Resume playback from last saved position. |
| `ui-lang` | `auto`, `pt`, `en`, `zh`, `ja` | `auto` | Interface language (`--ui-lang` overrides). |
| `auto-update` | `yes`, `no` | `yes` | Check GitHub stable releases automatically. |

## Auto-update

Official releases (`v2026.12.3` and later) check stable GitHub Releases automatically (`auto-update=yes` by default). Pre-releases and drafts are ignored.

<p align="center"><img alt="Floating update notification pill on start screen" src="img/update-toast-en.png" width="860"></p>

- **Floating toast:** when a newer stable version is available, a pill appears on the start screen and for 12 seconds when opening a video file directly. Click **`×`** to dismiss it for the current session; the option remains available under **Settings -> Playback**.
- **Mandatory integrity check:** before replacing or running anything, `rpv` downloads `SHA256SUMS.txt` and verifies the SHA-256 digest of the downloaded file. Mismatched files are rejected and discarded cleanly.
- **How updates apply:**
  - **Linux AppImage:** atomically replaces the running writable `.AppImage` file and relaunches it (or opens the release page outside an AppImage).
  - **Windows:** downloads `rpv-setup.exe` and runs `--update --wait-pid <pid>` silently while preserving your existing `rpv.conf`, then reopens `rpv.exe`.

---

<a id="português"></a>

## Atalhos de teclado e janela

### Tela inicial

| Tecla | Ação |
|---|---|
| `Enter` / `Espaço` | Continua o vídeo mais recente do histórico |
| `Ctrl+O` | Abre o seletor de arquivos |
| `F` | Alterna tela cheia |
| `Esc` | Sai apenas da tela cheia (nunca fecha o app) |
| `Q` | Fecha o aplicativo |

### Durante a reprodução

| Tecla | Ação |
|---|---|
| `Espaço` / `P` | Pausa ou retoma |
| `Seta Esquerda` / `Direita` | Volta ou avança 5 s |
| `Seta Baixo` / `Cima` | Volta ou avança 60 s (ou rola painéis abertos) |
| `Tab` | Abre ou fecha o painel de áudio e legendas |
| `I` | Liga ou desliga o painel de diagnóstico |
| `#` / `J` | Alterna faixa de áudio / faixa de legenda |
| `V` | Mostra ou oculta a legenda |
| `U` | Troca o modo de movimento (`Desligado`, `Leve`, `Câmera`, `Completa`) |
| `M` | Silencia ou restaura o som |
| `9` / `0` | Diminui ou aumenta o volume |
| `<` / `>` | Episódio anterior ou próximo na mesma pasta |
| `Ctrl+O` | Abre outro arquivo |
| `O` | Fixa ou solta os controles |
| `F` | Alterna tela cheia |
| `Esc` | Fecha painel aberto, cancela contagem do próximo episódio ou sai da tela cheia (nunca fecha o app) |
| `Q` | Fecha o aplicativo |

### Controles de janela

A janela não usa barra de título do sistema: conta com botões de minimizar (`−`), maximizar/restaurar (`□`/`❐`) e fechar (`×`) no canto superior direito, movimentação arrastando o fundo vazio, duplo clique para maximizar/restaurar, redimensionamento pelas 8 bordas/cantos (Linux e Windows) e arrastar-e-soltar para abrir arquivos ou pastas.

## Arquivo `rpv.conf` e chaves

As alterações feitas no painel são salvas preservando comentários e ordem original em `~/.config/rpv/rpv.conf` (Linux) ou `%APPDATA%\rpv\rpv.conf` (Windows). Veja na tabela acima todas as chaves aceitas (`image-quality`, `image-neural`, `interp`, `pacing`, `hwdec`, `sub-style`, `auto-update` e demais opções).

## Atualização automática

A partir da `v2026.12.3`, os pacotes oficiais vêm com `auto-update=yes` e consultam apenas lançamentos **stable** no GitHub Releases (rascunhos e pre-releases são ignorados):

- **Aviso flutuante:** quando existe versão nova, a pílula aparece na tela inicial e nos primeiros 12 segundos ao abrir um vídeo direto. O `×` dispensa apenas na sessão atual, sem desligar o recurso em **Configurações -> Reprodução**.
- **Conferência obrigatória por `SHA256SUMS.txt`:** qualquer download é validado pelo hash SHA-256 antes de substituir o aplicativo ou rodar o instalador. No Linux substitui o `.AppImage` atomicamente e reabre; no Windows roda `rpv-setup.exe --update` em silêncio mantendo seu `rpv.conf`.
