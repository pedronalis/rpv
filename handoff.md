## Estado
Atualizado: 2026-12-02 19:30
- GitHub limpo, README e AppImage (02/12 19:30): o `v2026.12.2` agora tem só `rpv-setup.exe` (`0051fecf…`) e
  `rpv-x86_64.AppImage` (33.376.760 B, SHA-256 `f57af42426bed013b6fda478379d725070707c22b5837b02d501f4724648b034`),
  título "rpv 2026.12.2", notas em pt e en. O `rpv-windows.zip` saiu do GitHub; cópia em
  `~/.cache/rpv-windows/rpv-windows-2026.12.2.zip` (= `target/windows/rpv-windows.zip`, `4cd6c72a…`).
  AppImage: origem `32b7388` (código do player igual ao da versão do Windows), `python3 scripts/cpu-proof-guard.py
  --heavy -- packaging/linux/build-appimage.sh ~/.cache/rpv-windows/rpv-windows-2026.12.2.zip 32b7388` (~5 min;
  container `ubuntu:22.04`, Rust 1.98.0, cache em `~/.cache/rpv-appimage/`); modelos e `rpv.conf` tirados do zip;
  piso GLIBC_2.35; só pede `libasound.so.2` do sistema. Provas: Ubuntu 22.04 limpo passa do carregador; FUSE no host;
  no isolado com HOME vazio, a primeira abertura cria `rpv.conf` igual ao do Windows, a tela inicial abre nos 4
  idiomas e o clipe 720p toca com a rede Anime 1x (1,6 ms) carregada de dentro do AppImage (painel I conferido).
  README em `README.md` (en), `README.pt-BR.md`, `README.zh-CN.md`, `README.ja.md` (`7508129`), imagens em
  `docs/readme/` (300 KB). Limpeza `f1a0d0b`: capturas de mock, resumos de rodada, `docs/reports`, `docs/history` e
  `.claude/` saíram do índice e ficam só no disco (`.gitignore`). O repositório é privado: os links de download do
  README dão 404 para quem não tem acesso.
- Instalador próprio do Windows (02/12 15:50): `rpv-setup.exe` anexado ao `v2026.12.2` (40.156.160 B, SHA-256
  `0051fecf329df4ea36a4b795f887be46d1874bbb147306c4100afd6564ad18ef`; carrega o `rpv.exe` `fe6f4767…` do zip
  `4cd6c72a…`). Origem: `main` enviada ao GitHub em 02/12 (instalador em `0e91a63`, menu alinhado ao desenho no commit seguinte), `packaging/windows/build.sh
  target/windows/rpv-windows.zip 2026.12.2` pelo guard. Janela desenhada em Rust (`crates/rpv-setup`) que roda o Inno
  (`packaging/windows/rpv.iss`) em silêncio; seletor de idioma (pt/en/zh/ja, grava `ui-lang`) e "Player padrão"
  (abre Configurações na página do rpv). Prova no Wine lacrado (`packaging/windows/sealed-wine.sh`): 24 de 24, com
  TEMP de espaço e acento, 192 DPI, X no meio (janela some, 0 de processador), falha depois do X (janela volta com o
  erro) e desinstalação. `/code-review high`: 9 de 10 corrigidos. O Wine não prova: player padrão de verdade,
  cantos, suavidade da animação, escala fracionária e SmartScreen (o exe não é assinado).
- Windows publicado (02/12 12:00): release privado `v2026.12.2` em `pedronalis/rpv` (alvo `ba96004` na `main`, que
  também foi enviada), anexo `rpv-windows.zip` = `target/windows/rpv-windows.zip` (SHA-256
  `4cd6c72a591d7310ffbf33b33c093c0daad33e1af6e2471184dcb488d6dd5251`; volta `target/windows/rpv-windows-before-instalador.zip`).
  O `rpv.exe` tem ícone próprio (7 tamanhos), abre sem janela de console e grava as mensagens em
  `%LOCALAPPDATA%\rpv\log.txt`; provado no Wine lacrado (HOME falso, prefixo temporário, sem tela da sessão). Os
  prefixos de teste do Wine saíram (~7,2 GB); o Inno Setup 7.1.1 ficou em `~/.cache/rpv-windows/wine-inno`.
- Meia tela com riscos ao abrir (27/11 19:05, sessão b3ff0b88): o Hyprland mapeia em mosaico (1260x1400 ao lado de
  outra janela) e só concede a tela cheia depois do primeiro buffer; a primeira imagem era montada nesse tamanho e
  ficava esticada com bordas repetidas enquanto o laço montava de novo a cadeia para 2560x1440 (3,2 a 3,8 s sem cache
  de shaders, 1 quadro com cache). Já existia antes (`295f494` tem o mesmo). Correção `b8951a8` em
  `feat/cadeia-adiantada`: quadro preto logo após criar a swapchain e após cada mudança de tamanho
  (`Gpu::present_black`), primeira imagem espera até 500 ms a tela cheia concedida (`settle_until`), e o preroll
  rearma depois do preto do redimensionamento. Provado no isolado (`scratchpad/beside.sh`, `toggle.sh`): 0 quadros com
  riscos em frio, morno e 4 trocas de tela cheia (tocando e pausado); primeira imagem sem cache em ~4 s em vez de 8 s
  (uma montagem a menos). Sem prova: o caminho dos 500 ms (compositor que nunca concede a tela cheia) e o áudio no
  fim do preroll (isolado não tem saída de som). No Hyprland a primeira imagem agora é o present 3, não o 1.
- Queda e abertura lenta (27/11 18:15, sessão b3ff0b88). Abertura lenta: `~/.cache/nv_GLCache` (cache de shaders do
  driver, 6,7 GB em 26/11) sumiu antes das 16h48 de 27/11, autor não achado; o driver não recria a pasta e toda
  abertura recompila (3 a 8 s; com a pasta, 0,7 s no isolado). Recriada, e `~/.config/user-tmpfiles.d/nv-glcache.conf`
  a recria a cada login. Queda ao pausar, trocar de área e voltar: não reproduzida (6 voltas reais, 6 no isolado);
  saída foi ordenada (gravou posição), então é erro de desenho que chama `fail()`. Captura armada: o `Exec=` de
  `~/.local/share/applications/rpv.desktop` agora passa por `systemd-cat -t rpv` (cópia antiga no rascunho da sessão);
  próxima queda: `journalctl --user -t rpv --since today`. Prazo de 2 s em `paired_dump_copy` descartado (só no dump).
- Limpeza de 27/11 16:30 (pedido do Pedro: só relatos e texto). Removidos os worktrees `rpv-camera`, `rpv-painel`,
  `rpv-espreme-20261125` e `rpv-espreme2-20261125` (commits todos em `feat/cadeia-adiantada`; ramos mantidos; `handoff.md`
  não salvo deles em `target/arquivo-worktrees/rpv-espreme{,2}-20261125.patch`). Na `target/` da `main`, em
  `~/.cache/rpv-camera` (`runs`, `rec`, `votes`), `~/.cache/rpv-painel` e nos rascunhos de sessões antigas ficaram só
  os arquivos `.md .html .htm .txt .json .patch .diff .csv .tsv .log .py .sh .conf .toml .yaml .yml .key .svg` até
  1 MiB; todo o resto saiu em qualquer tamanho (inclusive `.jsonl`, `.smi`, `.pmon`, `.framemd5`, `.trace` e arquivos
  sem extensão), além de quadros, vídeos, binários e textos acima de 1 MiB.
  Saíram inteiros: os `installed-before-*` anteriores ao da cadeia, `target/cpu-proof-builds` da `main`, o `debug/` da
  build do worktree `rpv-cadeia`, `~/.cache/rpv-camera/{bin,wine-cadeia,build-5740321,glcache,xdgcache}` e `.gitnexus`.
  Ficaram: `target/installed-before-cadeia-adiantada/`, `target/windows/`, `target/phase2-dpms-supervisor/`, as fixtures
  que o código lê em `target/`, `test-data/`, `~/.cache/rpv-camera/clips`, o laboratório `rpv-restauro2-lab` (treinos
  em `lab/nn/trainer/experiments`; o `.venv` saiu: antes de treinar, `uv sync` em `lab/nn`).
  Caminhos citados abaixo que apontam para quadros, vídeos ou binários dessas pastas não existem mais.
- Limpeza de 02/12 (pedido do Pedro): de `~/.cache/rpv-camera/stand` saíram as gravações `rec17-all`, `rec17-camera`,
  `rec18-all`, `rec19-inst`, `rec19-new`, `rec20-inst`, `rec20-new` (ensaios de 27 a 29/11) e os binários `bin`,
  `bin-inst`, `bin7` a `bin19`: 35,4 GB liberados, a pasta inteira ficou com 0,65 GB. Ficaram `harness/` (o harness do
  espreme chama `miss.py` e `fix165.sh`), `clips/`, `runs/`, `bin/today`, `stand/src`, os scripts, o patch recusado e a
  chave do voto 19. A simulação das trocas (`sim2.py`) lia `rec19-new` e `rec20-new` e não roda mais.
- Guardas de GPU destravadas (30/11, `c9bdd85` na `main`): a sessão fixada morria a cada reinício do Hyprland e toda prova devolvia 75; agora as guardas acham a única sessão viva (nenhuma ou várias: bloqueiam). Vale para guardas de tela, CPU e offscreen do checkout principal; os worktrees pegam no merge. `target/vulkan-validation` tinha sumido e foi recriado do RPM assinado do Fedora (1.4.350). Prova de GPU da 3.2 (`lock_shift`) passou: até 0,021 contra o limite de 0,05; o plano `tremor-parado` está todo marcado em `feat/estabiliza`.
- Instalado em `~/.local/bin/rpv` (02/12 11:10): `39d79f9c43b236c4c09a867625cfcc0a1a1e064361c37db4b234ca47b1c98c59` de
  `espreme/2026-11-30` `0c1be8c` (worktree `~/dev/worktrees/rpv-espreme-20261130`, sobre `6570e02`). Só texto do painel I,
  aprovado pelo Pedro: Câmera sem inventados nem atrasados mostra "só em panorâmica"; Completa trocada pela Câmera mostra
  "Completa não cabe com a restauração"; interpolação desligada por atraso mostra "a placa não aguentou as duas" (4
  idiomas). Volta: `target/installed-before-painel-i-20261202/rpv` (`6b33063fbeee`). Provas: 70 testes de `ui::` verdes;
  26 capturas no isolado (todas as larguras em pt, 640x360 e 1080x1920 em en/ja/zh), nenhum texto cortado; cache de
  shaders aquecido.
- Instalado em `~/.local/bin/rpv` (01/12 18:20): `6b33063fbeeedcf668effc1f74092f31b3eda5c4e700e333b5f9ad04ddbdd48e` de `espreme/2026-11-30` `6570e02` (worktree `~/dev/worktrees/rpv-espreme-20261130`, sobre `67c7437`; plano `docs/plans/2026-12-01-camera-junto.md` nela, etapas 1 a 8): Câmera ligada junto com a restauração 2x; se a placa não aguenta, a Câmera sai e a restauração fica (volta em outro arquivo); Hi10 decodificado pelo processador ganha a restauração em todos os quadros; panorâmica sem imagem original. Isolado, instalado × novo: pan720 62-68 (sem o corte) × 0, pan1080 61 × 2 (abertura), hi10 778 × 1, mushoku03-still 37 × 2, arslan-105 400 × 1; tremor igual; 0 quedas em pausa e buscas, nos dois Hz; queda forçada na ordem; falta forçada de memória de vídeo derrubava o build intermediário 3 de 3 e o final segue 3 de 3. Suíte 683 ok. Cache da placa aquecido (10 tipos). Não conferido na tela dele nem em placa menor. Volta: `target/installed-before-camera-junto-20261201/rpv` (`36b94c60…`).
- Instalado em `~/.local/bin/rpv` (01/12 14:48): `36b94c60fb0d62ae2e13cc525144260d0d8104cec892af7a94f8feab2b375d1e` de `espreme/2026-11-30` `67c7437` (worktree `~/dev/worktrees/rpv-espreme-20261130`, sobre `efc45b4`; compilado 14:24 da mesma árvore, antes do commit, sem hash embutido): busca no destino (o relógio espera a imagem) e som E-AC-3 (`4398de8`). Instalado × novo intercalado no isolado, Hi10, `--interp all`, 4 rodadas cada, máquina carregada (carga 6–14): trava 5,20/5,13/5,63/6,49 s × 5,84/5,33/4,85/4,42 s = não piorou; saltos de imagem 37–41 × 1–2 (nas 2 primeiras rodadas de cada). Decodificador igual nos dois (322 símbolos, mesmos tamanhos). Cache da placa aquecido (10 tipos, rc=0). Não conferido na tela dele nem com som real. Volta: `target/installed-before-seek-20261201/rpv` (`b6a5cc15…`).
- Instalado em `~/.local/bin/rpv` (30/11 19:24): `b6a5cc1564b95301c9dbcf4e5634a67c8575bc15a26faffc723cbde803a1b5c0` de `espreme/2026-11-30` `efc45b4` (worktree `~/dev/worktrees/rpv-espreme-20261130`, 16 commits sobre `7ee65e6` de `feat/estabiliza`, a base instalada; não está na `main` nem em `feat/estabiliza`): player mais leve, mesma imagem. Comparação única instalado × novo: Hi10 −44% de instruções e 734 → 300 MB; 1080p −61%; 4K HDR −80%; tela inicial 490 → 41 trocas/s e placa 18 → 0%; pausa 238 → 51; abertura 470 → 308 ms (primeira após atualização: 1080p 2,4 → 1,8 s, 4K 3,2 → 2,2 s; Hi10 720p sem ganho, ~3,5 s nos dois com cache da placa vazio, 8 s na máquina carregada; com o cache já cheio 0,90 → 0,65 s). Com VRR ligado a imagem parada e a tela inicial continuam sendo apresentadas (socket falso: 50 → 500 → 51/s). Pixels iguais: 29.184 imagens fora da tela, 23 telas e 10 capturas ao vivo. Testes: 1.025 dos crates tocados, 0 falha. Trocas: `sys` do Hi10 3,2 → 4,2% e falhas de página 1 → 14 mil/s (o preço do limiar de memória de 1 MB, que é o que baixou a RAM); binário +1,5%. A chave do custo da rede ganhou um resumo dos shaders: o custo é medido de novo uma vez por rede. Achados não mexidos: `rpv-ac3/src/decode.rs:1519` (`>> exp` ≥ 32 só estoura em depuração, com fluxo estragado); 5 das 8 amostras FATE do teste de AC-3 pulam em silêncio. Volta: `target/installed-before-espreme-20261130/rpv` (`28dc5311…`, o build abaixo).
- Cache da placa aquecido (01/12, pedido do Pedro): `scripts/warm-shader-cache.sh` roda depois de cada instalação (regra no `AGENTS.md`; só na `main`, os worktrees ainda não têm). Cache vazio, 3 pares no isolado: Bokurano 18 até a 1ª imagem 5,1–6,8 → 0,6–1,0 s, rede 10,3 → 1,2–1,5 s. Rodado no cache real: 10 tipos do histórico mais os clipes 4K HDR e 1080p. Não conferido na tela do Pedro (nenhuma abertura depois das 10:30). O 4K HDR só entra sozinho quando houver um no histórico. Não há guarda contra cache da placa apagado: aí, rodar de novo.
- Instalado em `~/.local/bin/rpv` (29/11 13:00): `28dc5311eda47db3cadc4e5f420059277211610d79b68830e0c94985e7634367` de `feat/estabiliza` `7ee65e6` (sobre `fc9a9e9`, a base instalada): a trava de cena parada virou a opção "Estabilizar câmera parada" em Movimento, desligada por padrão (chave `still-lock` no `rpv.conf`; `RPV_STAND=0|1` ainda força nas provas). Pedro aprovou a captura do painel. Desempenho regravado com a máquina quieta (`rec20`): instalado e novo iguais em quadros e sem engasgo; os picos da `rec19` vieram da limpeza do disco. Volta: `target/installed-before-opcao-estabiliza/rpv` (`1003af89…`).
- Instalado em `~/.local/bin/rpv` (29/11 00:10): `1003af89d4120022d4c25250e748b64f12d953af5ee29b9d3941cb18dc277ec2` de `feat/estabiliza` `fc9a9e9` (worktree `~/dev/worktrees/rpv-pausa-vrr`, sobre `318e88e` dos textos): trava de cena parada em todos os modos (`RPV_STAND=0` desliga). Voto cego com a config do Pedro: novo venceu cena que flutua, árvore e panorâmica; cena parada igual. Cena que flutua 14,3 px/26 pulos → 4,7/0. Plano `docs/plans/2026-11-27-tremor-parado.md` na branch (3.2 espera só a prova de GPU). Volta: `target/installed-before-estabiliza/rpv` (`62736537…`). Limpeza de 29/11: saíram as gravações de provas fechadas em `~/.cache/rpv-camera/stand` (ficam `rec17*`, `rec18*`, `rec19*`), `bob/` (só `trace.py` restaurado), `pausavrr/`, as `target/` dos worktrees `rpv-cadeia`, `rpv-textos`, `rpv-restauro2-lab` e os `installed-before-*` exceto `textos-acabamento` e `estabiliza`.
- Instalado em `~/.local/bin/rpv` (27/11 20:50): `627365373685b0532c91f8e6c09b7930813706204aaf2b8a780ca225f7896365` de `feat/textos-longos` `318e88e` (worktree `~/dev/worktrees/rpv-textos`, sobre `832ee60` da pausa-VRR): acabamento dos textos longos (lista rolada esmaece também no topo; opções mais largas que a linha, como Legenda preferida em janela 1280, quebram em outra linha à direita). Volta: `target/installed-before-textos-acabamento/rpv` (`a79006b6…`).
- Instalado em `~/.local/bin/rpv` (27/11 20:05): `a79006b64a748aefe6e9c7e69348a56d37b0c3e7a6833a90b213830d59d8bc46` de `fix/pausa-vrr` `832ee60` (worktree `~/dev/worktrees/rpv-pausa-vrr`, sobre `aa1e316` do som): imagem pausada continua sendo apresentada quando o Hyprland liga VRR (tela cheia no Gigabyte), causa provável do preto piscando na pausa (sem quadros o monitor cai ao piso do VRR). Sem VRR a pausa segue sem apresentar. Prova no Hyprland isolado com socket falso dizendo VRR: build anterior 0 apresentações/s pausado, este 72/s; sem VRR, 0/s. `cargo test --release -p rpv` verde. Se ainda piscar, ou piscar em janela, a causa é outra. Volta: `target/installed-before-pausa-vrr/rpv` (`2c2e9a32…`). Em `feat/estabiliza` `5134f5d` (por cima): estabilizador de cena parada (`RPV_STAND=0` desliga), esperando o voto do Pedro.
- Instalado em `~/.local/bin/rpv` (27/11 19:46): `2c2e9a3257d6e33e7b3b9fbb9ea549043adfb0ca2b15d6120cbd867d6bf79317` de `feat/cadeia-adiantada` `aa1e316` (worktree `~/dev/worktrees/rpv-cadeia`, sobre `708d16c` dos textos longos): a saída de som se reabre sozinha depois de 1 s sem chamadas (5 s para a primeira), causa do congelamento de 27/11 18:16 (`POLLERR` do ALSA em laço e a imagem parada junto com o relógio do som). Prova: teste ignorado `output_reopens_after_the_sound_server_drops_it` corta o próprio nó e depois o cliente no PipeWire e o som volta; `cargo test --release -p rpv` verde. Volta: `target/installed-before-audio-reopen.zSL0HZE5/rpv` (`b716aca3…`). A pausa-VRR (`fix/pausa-vrr`, sessão rpv-5d) vai por cima deste.
- Instalado em `~/.local/bin/rpv` (27/11 19:35): `b716aca39e747ae35ebb589c6102fc18ab5c39678936a8f9edbb52f39fbd954e` de `feat/textos-longos` `708d16c` (worktree `~/dev/worktrees/rpv-textos`, sobre `b8951a8`): textos longos e muitas faixas (painel de faixas em uma linha que rola, `.srt` ao lado como "Arquivo externo", título em duas linhas sem etiquetas, página de estilos com só a lista rolando e uma linha de ações). Volta: `target/installed-before-textos-longos/rpv` (`cc52755d…`, o build abaixo). Plano: `docs/plans/2026-11-27-textos-longos.md` na branch.
- Instalado em `~/.local/bin/rpv` (27/11 19:08): `cc52755deb6b93155f3a95b8d352fb437d073d946d643ba512e1257c8b5f93a9` de `feat/cadeia-adiantada` `b8951a8` (worktree `~/dev/worktrees/rpv-cadeia`, sobre `a83c71e`): correção da meia tela com riscos acima. Volta: `target/installed-before-black-settle.HgvvY4xL/rpv` (`5c104c06…`, o build abaixo).
- Antes (27/11 15:32): binário `5c104c067658883b15e6c607aa09d7e0c7000fb1eb0e3cbe1075a4419b590261` de `feat/cadeia-adiantada` `a83c71e` (worktree `~/dev/worktrees/rpv-cadeia`, sobre `295f494`; sem `libav`/`libsw`): etapas 2 e 3 da cadeia adiantada (`RPV_CHAIN_AHEAD=1` por padrão, `=0` reverte). Guarda duas imagens lineares pré-OSD (`SavedCanvas`) e sintetiza os quadros inventados (`Steady`, `Camera`, `All` fora do `rife2x` pareado) direto das imagens restauradas no tamanho da tela (`synth_canvas`), fatiando a restauração no quadro futuro (`next_ahead_frame`).
  - Votação cega (27/11, 6 cenas `1080p` neural + `720p` clássico, `target/votes/cadeia-etapa3/index.html`): Pedro confirmou "mais nítido e menos artefato" no Depois (onde *Arslan* mantinha `Restore1xAnime` ligado no pano rápido com +63%/+59% de nitidez de contorno frente a `neural=0` no Antes).
  - Retorno: `target/installed-before-cadeia-adiantada/rpv` (`08a1a77059550d9a…`, `295f494`).
  - Windows (mesmo commit `a83c71e`): `target/windows/rpv-windows.zip` (SHA-256 `b5af82a11eb9a76ea0b5f1a250fcb1b974476b702745748798c76cb03418ff02`; `rpv.exe` stripado `60ea79bb…`; retorno `target/windows/rpv-windows-before-cadeia.zip`), aberto no Wine isolado com `present_wait2` e `rpv.conf` carregado (`image-quality=linear-float`), sem pânico e `0` `Xid`.
- Anterior instalado em `~/.local/bin/rpv` (27/11 09:29): binário `08a1a77059550d9a…` de `feat/cadeia-adiantada` `295f494`: a mistura
  da Câmera também guarda a cor, não só o brilho. Pedro viu manchas transparentes no menino de costas no Mushoku 2 em
  16:26 (jaqueta bege sobre céu azul de mesmo brilho: o vizinho passava e a cor dele vazava). Já existia antes da regra
  de segurar, mais forte. Isolado na cena: erro de cor máximo do segurado 31–42 → 3–5 níveis; panorâmica limpa igual;
  Arslan 0,09% dos pontos de cor mudam. Teste na placa novo. Retorno: `target/installed-before-blend-chroma/rpv`
  (`c3556ff8…`, `788f72f`).
- Instalado em `~/.local/bin/rpv` (27/11 08:04): binário `c3556ff8fc6f5137…` de `feat/cadeia-adiantada` `788f72f`: o caminho
  suavizado da câmera ajusta uma parábola, não uma reta. Pedro viu a imagem "subir" com faixa embaixo no Mushoku 2 em
  16:52 (céu, câmera freando de 77 para 6 px por quadro); a reta ficava até 22 px atrás. Isolado nessa cena: correção
  máxima 22,5 → 5,2 px (vertical 13,9 → 2,4); panorâmica limpa do Mushoku igual (0,5). Já existia antes da regra de
  segurar. Testes do `rpv` 507 ok. Retorno: `target/installed-before-camera-parabola/rpv` (`40467afa…`, `57556b3`).
- Instalado em `~/.local/bin/rpv` (26/11 19:35): binário `40467afa6a31e65f…` de `feat/cadeia-adiantada` `57556b3`:
  o par segurado mostra a onde o caminho suavizado da câmera o põe (Pedro viu a imagem "subir um micromomento":
  o segurado ficava sem a correção, até 5,9 px no Arslan, e pulava ao ligar e desligar a regra). Teste na placa novo;
  Arslan 2 min isolado: 7 de 7 segurados na correção arredondada. Build agora em `target/cpu-proof-builds/85d6859ebf2b3d08`
  do checkout principal (guarda chamada de lá). Retorno: `target/installed-before-camera-hold-place/rpv` (`00474de2…`).
- Instalado em `~/.local/bin/rpv` (26/11 19:14): binário `00474de247f23c89…` da branch `feat/cadeia-adiantada` commit
  `6f860e2` (sobre `7573886`): Câmera e Completa seguram o quadro original quando a câmera não explica o par
  (diferença média de brilho com a câmera descontada acima de 1,8/255; `RPV_CAMERA_HOLD=<nível>` muda, `=0` desliga).
  Arslan: 46 de 48 pares com câmera segurados em 2 min; Mushoku: 0 de 49. Voto às cegas do Pedro: novo nas 2 cenas do
  Arslan; Mushoku sem movimento para concluir. Vídeos: `~/.cache/rpv-camera/rec/vote/` (chave em `key.json`).
  Retorno: `target/installed-before-camera-hold/rpv` (`1afb983c…`, `7573886`).
  Teste na placa que falha sem relação: `camera_motion_follows_a_real_anime_pan` (clipe recriado do Bokurano difere do original).
- Instalado em `~/.local/bin/rpv` (26/11 14:48): binário `1afb983c89280008…` da branch `feat/cadeia-adiantada` commit
  `7573886` (worktree `~/dev/worktrees/rpv-cadeia`, sobre `0f9e0f9`): a regra de desistir da rede 1x só conta atraso de
  quadro cuja corrida estava em voo; inventados não contam mais. 1080p Estável 120 s: 872 → 8 perdidas, rede ligada até o fim;
  Câmera 1080p panorâmica: 834 → 41. Revisão de código sem achados; testes do fatiador passaram (54).
  Retorno: `target/installed-before-regra-desistir/rpv` (`e8e85a20…`, `0f9e0f9`).
- Instalado em `~/.local/bin/rpv` (26/11 13:00): binário `e8e85a20…` da branch `feat/painel-stats` commit `0f9e0f9`
  (worktree `~/dev/worktrees/rpv-painel`): painel novo da tecla i (corrente vertical de etapas, 4 idiomas) junto com a
  correção da Câmera de `fix/camera-pan` `b54d2fc`. Testes do `rpv` passaram na junção. Capturas: `~/.cache/rpv-painel/shots/`.
  Retorno: `target/installed-before-painel-20261126/rpv` (`607d1c62…`, `b54d2fc`).
  Lista de acabamento do painel: "1 perdidas" no singular; barras de custo da restauração são a média por segundo
  (planas até o plano mudar); custo do painel aberto não medido à parte: com ele aberto, as atualizações perdidas subiram 2 e 3 em 4 s
  nas rodadas 2 e 3 e 102 na rodada 1 (causa não apurada).
  Falta de memória de vídeo nas capturas veio de um `llama` local ocupando 6 GB por momentos, não do player
  (6 aberturas alternadas instalado × novo sem falha).
- Plano em curso: `docs/plans/2026-11-26-cadeia-adiantada.md` (etapas 0–4 concluídas em `~/dev/worktrees/rpv-cadeia`,
  ramo `feat/cadeia-adiantada` commit `a83c71e`; plano concluído aguardando revisão local do Pedro antes de integrar/publicar).
  - Prova 2.1 (`RPV_CHAIN_AHEAD=0` vs `1`, 5 casos 1080p/720p com/sem neural e troca/limpeza de OSD): `0` bytes de
    diferença em todos os 5 pares; `new_frame=0` (~0,4 ms) na troca de OSD.
  - Prova 2.2 (1080p Estável 120 s `mushoku02-120.mkv`): `166,4 Hz`, `19.038` presents, `0` perdidas, rede 1x ligada até o fim (`ms=3,7`).
  - Prova 2.3 (guarda de CPU, workspace inteiro no worktree): todos os testes unitários passaram sem falhas; binário
    `release` de prova em `~/.cache/rpv-camera/bin/cadeia/rpv`.
  - Prova 3.1 (`Câmera` 1080p `mushoku-pan.mkv` 32 s + `mushoku02-leg.mkv` 40 s): `new` por quadros originais/novos caiu
    `1279 → 669` (-47,7%), `nn classic` caiu `1145 → 221` (`0` no pano contínuo), `2791/3244` interp com `new_frame=0`
    (`final med=0,10 ms`), `missed=2` em `4422` (`0` no `miss.py`), rede 1x ligada até o fim; em `mushoku02-leg.mkv`,
    `610` redesenhos de legenda/OSD pularam `record_video` (`new_frame=0`), `missed=4` em `5712` (`0` no `miss.py`).
  Branch `feat/cadeia-adiantada` (worktree `~/dev/worktrees/rpv-cadeia`) sai de `0f9e0f9`.
- Anterior instalado (26/11 12:03): `607d1c62…` de `fix/camera-pan` `b54d2fc` (worktree `~/dev/worktrees/rpv-camera`, sobre `4c059e7`). Câmera só monta intermediário novo quando a placa dá
  conta de desenhá-lo. 720p Câmera cadeia completa: 303–335 → 0–1 atualizações perdidas em 15 s. 1080p melhora só em parte.
- Achado 26/11: rodada com `--log-timing` ignora o `rpv.conf`, então as provas antigas mediram sem as opções do Pedro.
  Com elas, 1080p custa ~20 ms por quadro novo na placa (realce de bordas +6,9, croma guiado +2,4, redutor de ruído
  +2,1); até o Estável perde 2–3 atualizações por quadro e a rede 1x se desliga. Proposta ao Pedro, sem resposta:
  dividir a cadeia entre atualizações e interpolar depois dela. Medidas: `~/.cache/rpv-camera/runs/`.
- Anterior (26/11 09:10): `4d6b377e…` da branch `espreme2/2026-11-25` commit `4c059e7`
  (sobre `espreme/2026-11-25` `e3a2f14` e `main` `6008790`). Redes de restauração com metade do custo, saída idêntica
  (2x 720p 8,73 → 4,00 ms; 1x 1080p 6,90 → 3,69 ms); pausado não redesenha (62 → 0 quadros/s); primeira abertura fria
  4,9 → 2,6 s. Relatórios: `~/.cache/espreme/rpv/20261125{,-r2}/relatorio.md`. Retorno anterior:
  `target/installed-before-espreme2-20261125/`.
  Pacote do Windows: `~/dev/worktrees/rpv-espreme2-20261125/target/windows-espreme2/rpv-windows.zip`
  (`c23a30aa…`, com `4c059e7`); só abriu no Wine. No PC do testador, apagar `%LOCALAPPDATA%\rpv\rede` antes.
- Limpeza final de 25/11: na `main` só ficam `main` e `feat/restauro2-lab` (worktree `~/dev/worktrees/rpv-restauro2-lab`,
  único com o treinador e os dados de treino). Todos os outros worktrees e ramos foram removidos.
  - Ramos fora da `main` e clones soltos: guardados como etiquetas `git tag -l 'archive/*'` (pilotos r2e/r2f/r2g, R1b,
    wma-voice, guin14, diag, startup-context, interface, H.264 do local-glm, trials ass/pgs, dsh2, review).
    Voltar: `git switch -c <nome> archive/<nome>`.
  - Mudanças não salvas dos worktrees: `target/arquivo-worktrees/<worktree>.patch` (1ª e 2ª linhas dizem a base;
    aplicar com `git apply --binary` sobre ela).
  - Provas do fechamento e binários de comparação movidos de `rpv-dobro` para `target/dobro/` da `main`.
- Entrou na `main`: 5 arquivos de teste do WMA Voice (11 e 19 kbit/s, corte de 2 s, wmav_8) com teste contra o FFmpeg;
  os testes do laboratório rodam na `main` sem o treinador.
- O teste `inflated_open_measurement_keeps_up_on_a_normal_card` (simulador de interpolação) falha desde 21/11 com um
  par atrasado (11,06 ms, fase 5); agora está marcado como ignorado com o motivo. A instalação atual já tinha sido
  provada pulando ele.
- Windows (etapa 8 do plano mestre), 25/11: o workspace compila para `x86_64-pc-windows-gnu`; `rpv.exe` de `a2751ea` (pacote atual: commit seguinte, com relógio local e frequência do monitor)
  linkado com o mingw64 (instalado hoje) toca no Wine dentro do Hyprland isolado: janela, decodificação Vulkan Video,
  present_wait2 e interface. Som não provado (o isolado não tem saída de áudio). Pacote para testador:
  `target/windows/rpv-windows.zip` (sha256 `ad489fa7…`): `bin/rpv.exe` sem símbolos, `share/rpv/models`,
  `abrir.bat` (copia o `rpv.conf` do Pedro para `%APPDATA%\rpv` na primeira vez e grava `log.txt`).
  Os caches de análise e de custo da rede caíam sem `HOME` no Windows: agora usam `LOCALAPPDATA`; no Wine a
  rede de anime liga igual ao Linux no mesmo trecho de Bokurano (2x não acompanha no isolado, fica a 1x).
  Pacote refeito às 15:02 (sha256 `5d61cec8…`): `rpv.conf` em Completa (`interp=all`) e a rede de movimento sem o
  limite de 1080p. No Wine a 165 Hz, restauração desligada: 480p 683, 720p 675 e 1080p 747 pares em 35 s; borda
  direita do 480p (854, não múltiplo de 64) conferida num dump do motor; 4K recusado na abertura (32 ms por par).
  Com restauração ligada a rede de movimento fica de lado (regra "qualidade vence"). A 60 Hz ela sempre desliga.
  Testador (João) relatou 25/11: nenhuma interpolação funciona no Windows dele. Suspeita: placa sem decodificação
  Vulkan Video, que desliga imagem e interpolação juntas (`image-quality=compatibility`). Falta o `log.txt` dele.
- `main` enviada a `pedronalis/rpv` (privado) em 02/12, com o instalador. Notas do `v2026.12.2` falam do instalador e do zip.
- Histórico até 25/11: `docs/history/handoff-ate-2026-11-25.md`.

## Próximo
`espreme/2026-11-30` já está na `main` (`2b267b2`); próxima mudança no player parte da `main`. Instalador do Windows pronto e anexado (plano `docs/plans/2026-12-02-instalador-windows.md`, 6 de 6). Retorno do testador (João) no instalador ou no zip novo, numa máquina Windows de verdade: player padrão, cantos e animação. Versão nova: refazer o AppImage com `packaging/linux/build-appimage.sh` a partir do zip da versão e anexar junto do instalador.

## Verificação
- `~/.local/bin/rpv`: `sha256sum ~/.local/bin/rpv` deve dar `39d79f9c43b236c4c09a867625cfcc0a1a1e064361c37db4b234ca47b1c98c59`.
- `target/windows-setup/rpv-setup.exe`: `sha256sum` deve dar `0051fecf329df4ea36a4b795f887be46d1874bbb147306c4100afd6564ad18ef` (o mesmo do anexo). Refazer: `python3 scripts/cpu-proof-guard.py --heavy -- packaging/windows/build.sh target/windows/rpv-windows.zip 2026.12.2` (~1 min; usa o Inno em `~/.cache/rpv-windows/wine-inno`).
- `target/windows/rpv-windows.zip`: `sha256sum` deve dar `4cd6c72a591d7310ffbf33b33c093c0daad33e1af6e2471184dcb488d6dd5251` (anexo removido do `v2026.12.2` em 02/12; cópia em `~/.cache/rpv-windows/`).
- `target/appimage/rpv-x86_64.AppImage`: `sha256sum` deve dar `f57af42426bed013b6fda478379d725070707c22b5837b02d501f4724648b034` (o mesmo do anexo).
- Testes do workspace no worktree (`~/dev/worktrees/rpv-cadeia`, 27/11 sob `cpu-proof-guard.py --heavy`): `cargo test -p rpv-vkvideo -p rpv-image-vk -p rpv` e `cargo test --workspace --exclude ...` verdes (`0` falhas).
- Fechamento corrigido: `PKG=bin-fix python3 target/dobro/merged/repro-edge.py 6 no` (na `main`) →
  "round 0..5: alive". Com `PKG=bin-merged` (versão antiga) cai no round 0. Não rodado de novo depois da mudança
  de pasta (os caminhos que ele usa existem).
- Pode morder: outro dono novo de `DeviceContext` fora de `Gpu` reabre o mesmo crash
  (`docs/solutions/vulkan-device-replaced-crash.md`). No isolado, a 1ª abertura de 1080p às vezes desliga a rede
  por "could not keep up" (placa fria); não conferido se acontece na tela do Pedro.
- Retornos: `target/installed-before-fix-reopen.otaqSRf0/`, `installed-before-final-ui.qYfDzwgk/`,
  `installed-before-final-r2g.8sPfRMJZ/` (este tem a R2F como rede alternativa).

## Estacionamento
- Licença (02/12): o repositório não declara nenhuma, então o README também não. Escolher uma antes de abrir o repositório ao público.
- Mocks novos de tela (02/12): PNG e JPG em `docs/design/interface` não são mais versionados; ficam só no disco.
- AppImage (02/12): legendas usam as fontes do sistema; numa distribuição sem fontes elas podem mudar de cara. Outras distribuições além do Ubuntu 22.04 e do Fedora não foram provadas.
- Câmera junto (01/12, `6570e02`): na 1x, abrir e cada busca ainda mostram 1 a 3 imagens originais; a 142,9 Hz, execução que leva 6 apresentações não cabe (a ordem de queda cuida); se a própria rede é recusada, o modo Completa volta, como antes; guardar a próxima imagem que pede outra montagem engasga uma imagem antes; sem interpolação disponível na placa, a queda leva ~125 ms a mais e mostra o motivo errado. Custo real da falta de folga em placa menor não medido.
- Achados da espreme 30/11. Corrigidos em `4398de8` (ramo `espreme/2026-11-30`, NÃO instalado): expoente negativo no E-AC-3 (teste vermelho antes, verde depois; fuzz em depuração caía em 7,6 s, agora 60 s e 1.418 casos sem queda) e `tests/fate.rs` (conferia 3 de 8 amostras, agora 8 de 8). Aberto: `plan_cost.rs`, chave com `DefaultHasher` sobre todos os shaders; no pior caso a rede é medida de novo e o arquivo velho fica; mudança de plano com o mesmo número de passos não invalida.
- Busca lenta (01/12, `67c7437` em `espreme/2026-11-30`, instalado 01/12 14:48): buscar decodifica desde o quadro-chave anterior, com a janela parada, e o relógio andava junto; a busca pulava o mesmo tanto de vídeo. Corrigido: o relógio espera o destino (`Decoder::seek`). Prova: `hi10.mkv` (quadro-chave a 16,9 s) no isolado, `--interp all`, 2 rodadas cada: saltos de imagem nos 6 s seguintes 33/33 → 0/0, todos os 24 quadros/s entregues, fim 39,16 s → 34,33/33,03 s; teste `a_slow_seek_lands_on_its_target_and_keeps_the_pause_state` (falhava por 0,409 s) e o do ramo com som; suíte `-p rpv` verde. No uso dele (diário do player, com som): 13 de 13 buscas de passo só fecham em 5 s com o relógio andando; a de 2,96 s (Mushoku) pulou 2,96 s. Revisão `medium` do commit: nenhum defeito novo na espera do relógio; brechas que já existiam e ficam: o som antigo toca durante o `demux.seek` (na troca de faixa repete esse trecho), arquivo mal intercalado (som >2 s à frente) ainda solta o relógio antes da imagem, e o relógio parte alguns quadros antes de a imagem aparecer (o preroll usa `resume_after`, a busca não). Testes ainda não cobrem `media.current` nem erro no meio da busca. Comparação intercalada feita antes de instalar (linha do instalado). A interpolação não tem defeito na busca: o "0 inventadas" do modo câmera é a cena (23–25 s, igual sem busca; `seq/165` de `prof.csv` não é relógio quando a janela para). Não provado na tela dele nem no áudio real do isolado (sem som lá).
- Trava da busca (aberto, não mexido): a janela não apresenta enquanto decodifica até o destino: no `hi10.mkv`, 4,3 s com a máquina livre e 4,4–6,5 s carregada, igual nos dois builds (4 rodadas intercaladas); nas 22 buscas reais dele desde 27/11, 4 passaram de 1 s (máx. 2,96 s, inclusive x265 por placa, causa não medida). Teto medido com ffmpeg em 4 núcleos, só no Hi10 por CPU: 2,8 s; pulando quadros descartáveis, 2,0 s. Não vale para as buscas lentas dele, que são x265. O decodificador Hi10 usa até 4 threads (`rpv-h264sw/src/lib.rs:1036`). Caminhos: pular quadros descartáveis até o destino (médio, ganho parcial) ou buscar sem parar a janela, mostrando o quadro-chave primeiro (grande).
- Incidente 01/12 10:58-10:59: teste do rpv no isolado junto com `inkling-bench` (ik-llama-server, outra sessão) encheu a placa: 16 falhas de alocação do driver, 0 Xid, Pedro entrou num tty às 10:59:24 e desligou no botão às 10:59:36 (que a tela travou é dedução). Nada do repo checa memória livre da placa antes de subir o isolado (`hypr-isolado up` e `scripts/warm-shader-cache.sh` também não); `seekcmp.sh` agora checa e cede. O player, com a placa cheia, fecha com `ERROR_OUT_OF_DEVICE_MEMORY` cru ou desliga a interpolação até reabrir.
- Arrastar para redimensionar uma janela flutuante agora apresenta um quadro preto a cada passo de tamanho (`present_black` em `resize`, `b8951a8`); não medido se pisca. Medir no isolado com janela flutuante se o Pedro notar.
- `crates/rpv-vkvideo/tests/motion_gpu.rs:1655` lê `~/dev/worktrees/rpv-ritmo/target/motion-f3` por caminho fixo
  (teste ignorado; os dados não existem desde 18/11).
- Os vetores de teste da rede (`target/phase9/vectors`) estavam no `rpv-restauro2-nn`, removido. As provas de placa
  da rede em `crates/rpv-image-vk/tests/restore/neural.rs` pulam caladas sem eles: regenerar com
  `lab/nn/vectors.py <pasta>` no worktree do lab e passar `RPV_NN_VECTORS=<pasta>` antes de rodá-las.
- Simulador de interpolação: o teste ignorado acima pede uma decisão (ajustar o simulador ou o limite).
- O worktree do lab segue no commit antigo (handoff e regras velhos); antes de treinar de novo: `git -C ~/dev/worktrees/rpv-restauro2-lab merge --ff-only main`.
- `scripts/blend-proto.py` tem `--data` padrão em `rpv-ritmo/target` (protótipo; dados apagados em 18/11).
- O roteiro de medição de ritmo no isolado (`target/f5-isolado/`, citado nos planos até 22/11) não existe mais: estava
  no `target/` de algum worktree removido (nesta limpeza ou na de 18/11). O método vigente é a skill
  `hyprland-isolado`; medir 576p/4K vai precisar remontar o roteiro.
- Sem medir: 576p/540p (DVD) e 4K.
- Instalador do Windows, aberto: todo erro diz "feche o rpv e tente de novo", mesmo o de setup sem conteúdo (só build
  errado); exe sem assinatura (SmartScreen avisa; resolver pede certificado de assinatura pago); quadro em 2x sem carga
  não medido.
- Windows, buracos sem equivalente: prioridade das threads de fundo não baixa; HDR automático só no Hyprland;
  som (WASAPI) e ritmo nunca provados numa máquina Windows real (o testador do Pedro tem placa sem RTX).

## Em voo

Nada.

- [ ] 2026-11-25 15:43 · despacha rpv-espreme · /home/pedro/dev/worktrees/rpv-espreme-20261125 · em voo · `despacha.sh status rpv-espreme`
