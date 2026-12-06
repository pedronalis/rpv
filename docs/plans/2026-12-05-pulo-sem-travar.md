# Pulo sem travar a janela

Objetivo: ao pular (setas ou clique na barra), a janela não congela mais; a barra vai ao destino na hora, a imagem do quadro-chave aparece em até 0,1 s e a imagem exata entra quando fica pronta, idêntica à de hoje. Depois, encurtar a chegada ao destino só com ganho medido.

Estado da sessão espreme: `~/.cache/espreme/rpv/20261205/estado.md`. Worktree `~/dev/worktrees/rpv-espreme-20261205`, ramo `espreme/2026-12-05`.

## Fatos conferidos (05/12)

- A espera: `Playback::command` (`crates/rpv/src/playback_buffered.rs:458-522`) envia o comando e fica em laço de `recv_timeout(1 ms)` até o `Output::Reply` da geração nova. `App::seek_to` (`crates/rpv/src/main.rs:936`) chama isso na thread da janela; não há thread de render separada.
- O trabalhador (`decode`, `playback_buffered.rs:657`) roda `execute` → `Decoder::seek` (`crates/rpv/src/playback.rs:723-776`) inteiro, incluindo `advance(time)` = `pump(time, true, 16)`, antes de responder.
- Descarte de quadros não usados no pulo já existe (`cd34ba4`, `playback_video.rs:461-466`, `is_disposable_packet`), vale para CPU e placa, só H.264/HEVC, desligado quando a remoção de cadência está ativa (só arquivos 29,97). Os 4,3 s do Hi10 são anteriores a ele: medir de novo.
- `rpv-h264sw`: `set_threads` aceita 0..=4 e muda em execução (`src/lib.rs:1034-1048`); o player fixa 4 (`playback_video_cpu.rs:163,209`). `rpv-hevcsw` não tem setter depois de criado.
- Não existe registro da duração do pulo; só `rpv: busca=<t>` (`main.rs:946`).
- Hi10 disponível: `/media/SSD/Animes/[1985] D, O Caçador de Vampiros (Vampire Hunter D) - [BD 1080p DUAL].mkv`. x265 pela placa: Mushoku Tensei E02, pulo para 225,325 s (GOP de 10,218 s).
- Base: instalado em 05/12 = SHA-256 `b3136e64…` de `fix/interp-letras-3d` `d668ce7`; a ponta do ramo (`b6af7f8`) só acrescenta documentação. O ramo `espreme/2026-12-05` nasce de `b6af7f8` (13 commits além do `main`).

## Contratos

- `Playback::seek(t)` continua bloqueante e todos os chamadores atuais ficam como estão (`restore`, troca de faixa, `Start::Still`, modos de prova e `--dump-frame`).
- Novo `Playback::seek_async(t) -> Result<()>`: sobe a geração, envia `Command::Seek(t)`, volta na hora. Usado só por `App::seek_to`.
- Novo `Playback::seeking() -> Option<f64>`: destino pendente. `App::seek_by` soma o passo a ele quando existe, senão ao relógio.
- Trabalhador: o pulo vira operação em fatias dentro do laço de `decode`. `Decoder::seek` é dividido em `seek_begin(t)` (tudo até antes do `advance`), `seek_step(t) -> Done | More` (fatia limitada do `pump`) e `seek_end()` (desliga o descarte, devolve o estado de pausa). `Decoder::seek` passa a ser `begin` + laço de `step` + `end`, com o mesmo resultado de hoje.
- Entre fatias o laço consulta `commands.try_recv()`: comando mais novo encerra o pulo em curso (`seek_end`) e executa o novo.
- Nova saída `Output::Preview(generation, frame)`: enviada uma vez, com a primeira imagem decodificada depois do `seek_begin`. O fim continua sendo `Output::Reply(generation, Snapshot)`.
- Janela: a última imagem fica na tela até a prévia chegar; a prévia não conta como passo de reprodução para ritmo nem interpolação; ao receber o `Reply`, repetir o que `seek_to` faz hoje depois do pulo (`selection_clock`, `pace`, `interp`, `g.video_pts = None`).
- Enquanto `seeking()` for `Some`, o laço de eventos continua acordando mesmo pausado (hoje a pausa entra em `ControlFlow::Wait`).
- Registro ao concluir, em stderr: `rpv: busca=<t> previa=<ms> destino=<ms> pacotes=<n> descartados=<n>`; pulo cancelado registra `cancelada=<ms>`.

## Etapas

- [x] 0. Base e cópia de trabalho. Prova: `sha256sum ~/.local/bin/rpv` e `git worktree list`. Custo: 2 min.
- [x] 1. Registro da duração + "antes". Só o registro acima no caminho atual (comportamento igual), compilar, medir no Hyprland isolado em cópia do binário: Hi10 (pulo para o fim de um trecho longo) e Mushoku Tensei E02 (225,325 s, pela placa). Métricas: maior intervalo sem apresentação durante o pulo (CSV do `--log-timing`), `destino=<ms>`, 4 rodadas. Prova: tabela "antes" no estado. Custo: ~15 min de compilação em 4 núcleos + ~10 min no isolado.
- [x] 2. 🔍 Pulo sem bloquear, conforme os contratos. Testes escritos antes: o pulo volta em < 50 ms com trabalhador lento (`SlowSeek`); a janela continua apresentável durante o pulo; prévia chega antes do fim; pulo novo cancela o anterior sem travar nem vazar geração antiga; estado de pausa preservado; erro no meio do pulo chega à janela; `seek` bloqueante dá o mesmo `Snapshot` de antes (os testes `seek_parity_tests`, `seek_skip_tests` e `a_slow_seek_lands_on_its_target_and_keeps_the_pause_state` continuam verdes sem alteração). Prova: `python3 scripts/cpu-proof-guard.py --heavy -- cargo test --release -p rpv` + `cargo check --target x86_64-pc-windows-gnu -p rpv`; depois `/code-review high` (concorrência). Custo: ~20 min de máquina.
- [x] 3. Prova no cenário real e instalação. No isolado, mesmos arquivos e pulos da etapa 1, antes × depois intercalado: nenhum intervalo sem apresentação > 50 ms por causa do pulo; `previa` ≤ 100 ms com o arquivo em cache; imagem do destino igual (`--dump-frame`, 0/255); 5 setas seguidas terminam no destino certo; pulo pausado mostra a imagem do destino; Câmera e restauração seguem ligadas depois do pulo. Capturas da prévia e do destino em `.preview/pulo/`, conferidas uma a uma e abertas com `ostler open`. Instalar por cópia e troca de nome, volta em `target/installed-before-pulo/`, `scripts/warm-shader-cache.sh`, origem e SHA-256 no `handoff.md`. Custo: ~15 min no isolado.
- [x] 4. Encurtar a chegada ao destino, um candidato por vez, só com ganho acima do ruído e imagem idêntica:
  - Hi10 pelo processador: mais threads durante o pulo (teto 4 → até 8 em `rpv-h264sw`), medindo antes o teto num binário de teste.
  - x265 pela placa: usar o registro por fase para achar onde vai o tempo; candidato sai daí.
  - Fora: pular acabamento de imagem em quadro de referência (muda a imagem do destino).
  Prova: mesma medição da etapa 1, por candidato. Custo: 1 a 2 h por candidato, parte em fila.
- [x] 5. Fechamento: tabela antes → depois por sintoma, limpeza de worktree e builds de teste, `handoff.md` com `## Próximo`.

## Quem executa

Sessão Fable planeja e revisa. Implementação: subagente Fable, esforço medium, até 06/12; depois, Opus high. Medição e provas: Opus high. Leitura: Sonnet medium. Todo build e teste pelo `cpu-proof-guard.py --heavy`; prova de tela pelo `phase3-screen-guard.py` do checkout principal, no Hyprland isolado; saída 75 espera e repete.

## Riscos

- Outra sessão pode instalar de novo antes da etapa 3: conferir o SHA-256 do instalado e levar os commits para cima da origem nova antes de instalar. (Já aconteceu uma vez entre o plano e a etapa 0: `5328ef65…` virou `b3136e64…`, mesmo ramo.)
- Fila da placa ocupada pelas capturas de outra sessão: as etapas 1 e 3 podem levar horas de relógio.
- Som: brechas antigas do pulo (som velho durante o reposicionamento, arquivo mal intercalado) ficam como estão.

## Decisões

- Tomadas: prévia do quadro-chave + imagem exata depois (comportamento anunciado no roteiro público); pulo novo cancela o anterior; `seek` bloqueante preservado para os outros chamadores.
- Descartadas: pular acabamento de imagem em quadro de referência (muda a imagem do destino); thread de render separada (maior que o problema).

## Estacionamento

- Troca de faixa de áudio/legenda e abertura no meio do arquivo também esperam a decodificação com a janela parada; mesmo remédio, depois.
- AV1 de 10 bits pelo processador abaixo do tempo real (12,6 q/s medidos sob carga).

## Resultado (05/12)

| Sintoma | Antes | Depois |
|---|---|---|
| Maior parada da janela no pulo, Hi10 | 557-591 ms | 7-8 ms |
| Maior parada da janela no pulo, x265 | 136-158 ms | 7 ms |
| 5 setas seguidas, maior parada | 273 ms | 6 ms |
| Imagem exata do destino, Hi10 (mediana) | 598 ms | 404 ms |
| Imagem do destino | | idêntica (0/255) |

Etapa 4: Hi10 com 8 núcleos só no pulo ficou (`fdc32c3`). x265 pela placa: 0,08-0,26 s no isolado, sem candidato acima do ruído; os 1-3 s antigos não se reproduziram.

## Adendo (06/12): troca de faixa sem travar

Pedro, 06/12: "Pode seguir com tudo" (os dois itens do estacionamento; sem publicar).

### Contratos

- `Playback::select_audio(i)`, `select_subtitle(i)`, `cycle_audio()`, `cycle_subtitle()` e `show_sidecar()` voltam na hora quando há trabalhador; o índice novo já vale no handle (`audio_index`/`subtitle_index`), as legendas da faixa velha somem na hora, e a imagem na tela fica até a faixa nova pousar (`take_jump() == Some(Jump::Landed)`, sem `Preview`).
- O ciclo das faixas passa a ser calculado no handle, na mesma ordem de `Decoder::cycle_audio`/`cycle_subtitle`; índice que não existe no arquivo é recusado antes de mudar qualquer coisa.
- Trabalhador: todo comando reposiciona pelo caminho em fatias (`begin` escolhe as faixas e chama `seek_begin`); comando novo herda o relógio segurado do anterior. `Command::Audio`/`Subtitle` saem.
- `Decoder::select_audio`/`select_subtitle`/`restore` continuam bloqueantes (escolha + `seek`) para o caminho sem trabalhador e os testes.

### Etapas

- [x] A. Medir antes (instalado `7225957c`, isolado): troca de áudio e de legenda, Hi10 e x265. Prova: `medidas/tr-antes-*`.
- [x] B. 🔍 Implementar com testes (volta na hora, sem prévia, pousa onde estava, durante um pulo pousa no destino do pulo, índice inválido recusado, ordem igual à do decodificador). Prova: `cpu-proof-guard.py --heavy -- cargo test --release -p rpv` + check Windows; `/code-review high`.
- [x] C. Medir depois intercalado, instalar com volta, aquecer o cache, registrar no handoff. Feito 06/12: 104-153 → 7-10 ms (Hi10), 39-59 → 6-9 ms (x265); instalado `a4b618ba…`, volta `target/installed-before-faixa/`.

### Abertura no meio do arquivo: não entra

Medido: Hi10 retomado em 275 s leva 0,41-0,50 s decodificando até o ponto; x265 0,04-0,10 s. A janela nova mostra preto até a primeira imagem; assíncrona, mostraria o mesmo preto pelo mesmo tempo (ou o quadro-chave errado piscando antes da imagem certa). O único ganho seria aceitar tecla nesses 0,4 s. Abrir outro arquivo com a janela já aberta também congela, mas a maior parte é a abertura do arquivo em si, que roda na thread da janela: remédio maior, fica no estacionamento.
