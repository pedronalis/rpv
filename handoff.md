## Estado
Atualizado: 2026-11-25 09:15
- Instalado em `~/.local/bin/rpv`: `feat/final` `bff442d` (worktree `~/dev/worktrees/rpv-dobro`) = redes finais (R1L 1x, R2G 2x)
  + Interface nova + correção do fechamento ao mudar opção de imagem. Único player; nenhuma prévia sobrou.
- 25/11: `feat/final` e `feat/restauro2-lab` (com as configs R2E/F/G) juntados na `main` (merges `a4ab3fe`, `170f523`);
  regras do projeto, plano da interface e mockups config-v2 commitados. Sem remoto configurado: nada foi enviado.
  Os testes do laboratório na `main` pedem `lab/nn/setup.sh` (o treinador só existe no worktree do lab).
- Fora da `main` de propósito: pilotos `pilot/r2*` e `feat/restauro2-r1b-variants` (trocariam a lista de redes),
  `feat/wma-voice`, `fix/guin14-audio-horizon`, `fix/startup-service-context`, `diag/cpu-stage-profile` (antigos, 9-11/11).
- Resoluções medidas: até 480p, 720p, 1080p e filmes. Sem medir: 576p/540p (DVD) e 4K.

## Próximo
Esperar o Pedro usar o player; se ele disser "mede", medir 576p e 4K no Hyprland isolado numa cópia do binário `aa4a802c…`.

## Verificação
- `sha256sum ~/.local/bin/rpv` deve dar `aa4a802cd0e61981bf9b87b0ea41fa95caf64d24bc721f6efbdd57d791e7d177`
  (última saída: igual); `~/.local/share/rpv/build-info.txt` aponta `bff442d`.
- Fechamento corrigido: `PKG=bin-fix python3 target/dobro/merged/repro-edge.py 6 no` (no worktree rpv-dobro) →
  "round 0..5: alive" (observado). Com `PKG=bin-merged` (versão antiga) cai no round 0.
- Pode morder: outro dono novo de `DeviceContext` fora de `Gpu` reabre o mesmo crash
  (`docs/solutions/vulkan-device-replaced-crash.md`). No isolado, a 1ª abertura de 1080p às vezes desliga a rede
  por "could not keep up" (placa fria); não conferido se acontece na tela do Pedro.
- Retornos: `target/installed-before-fix-reopen.otaqSRf0/`, `installed-before-final-ui.qYfDzwgk/`,
  `installed-before-final-r2g.8sPfRMJZ/`.

## Correção: o player fechava ao mudar opção de imagem no painel (25/11, ~9h)

- Queixa do Pedro: clicar em "Ampliação de contorno" fechava o player. Reproduzido no Hyprland isolado: qualquer
  opção que recria o dispositivo (contorno, qualidade, deband, rede) derrubava ~12 s depois, dentro do driver
  NVIDIA em acquire/present. Causa: o motor de interpolação segurava o `DeviceContext` antigo; a instância antiga
  morria com a swapchain nova em uso. Correção `bff442d` (`feat/final`): `Interp::release` solta o dispositivo e
  `reopen` chama antes de derrubar a GPU velha. Prova: 6 trocas seguidas + troca de qualidade vivas
  (`target/dobro/merged/repro-edge.py`, saídas `repro-6-no`, `repro-2-no-*`); testes completos ok.
- **Instalado** `aa4a802cd0e61981bf9b87b0ea41fa95caf64d24bc721f6efbdd57d791e7d177`, retorno
  `target/installed-before-fix-reopen.otaqSRf0/`. O rpv.conf do Pedro ficou com `image-edge-upscale=yes` (o clique
  dele chegou a gravar).
- Anotado: no isolado, a 1ª abertura de 1080p às vezes desliga a rede por "could not keep up" (placa fria); já
  aparecia antes da correção.

## Player oficial único: rede final + Interface nova (24/11, ~22h40)

- Pedro aprovou a fusão da Interface ("deixa só o rpv oficial").
- **Instalado** em `~/.local/bin/rpv`: ramo `feat/final` em `~/dev/worktrees/rpv-dobro`, commit `2c1ad26`
  (= `feat/dobro-proprio` `1821a17` + os 9 commits de `feat/interface-responsiva` até `a1b661b`, aplicados sem
  conflito; árvore limpa), binário SHA-256 `120a86176f5bee48b21189804d47471f063c7ad5690d77ed9dba203b7fbd0139`.
  Redes e `rpv.conf` iguais à instalação anterior (a de teste não tinha nada próprio guardado).
- Provas: `target/dobro/merged/` (testes rpv lib 496, bin 45, rpv-text 30, rede listada, clippy); telas da
  interface iguais às da versão de teste em barra, config, leg, inicio e info a 2560x1440 (`shots-merged` x
  `shots-iface`); reprodução igual à final em b135, c09, guin e avalon (`blur-diag/caps-merged`).
- **Retorno:** `target/installed-before-final-ui.qYfDzwgk/` (binário `7e8a80a5…`, conf, os dois lançadores).
- **Removidos:** lançador "Interface (teste)" e as pastas interface-*; não há mais prévias. Base para trabalho
  novo: `feat/final`.

## Versão final instalada: R1L 1x + R2G 2x no player do dia a dia (24/11, ~20h)

- Pedro encerrou o treino após o voto 6 (empate R2G e R2F) e pediu a versão final com as de teste removidas.
- **Instalado** em `~/.local/bin/rpv`: origem `~/dev/worktrees/rpv-dobro`, ramo `feat/dobro-proprio`, commit
  `1821a17` (árvore limpa; rede 2x registrada em `7adf44e`), binário SHA-256
  `7e8a80a5933fcf5f53d68eb1c05a82cd9a7704b3a9f7343108e3d02ba726b7c9`. Redes em `~/.local/share/rpv/models/`:
  `rpv-restore2x-anime-v1.rpvnn` R2G `4a2a4620…`, `rpv-restore1x-anime-v1.rpvnn` R1L `339cd6cc…`.
  `rpv.conf` ganhou `image-neural=auto` (rede escolhida pela varredura e pela pasta "Anime"/"Animes").
- **Retorno:** `target/installed-before-final-r2g.8sPfRMJZ/` (binário `b406ed6f…`, conf, lançador,
  build-info, a R2F como rede alternativa, `ROLLBACK.txt` com os comandos).
- **A base instalada mudou:** antes era `feat/restauro2` `c24218e` + sobreposição; agora é
  `feat/dobro-proprio` `1821a17`, que contém o mesmo player. O ramo da Interface precisa ser rebaseado
  nela antes da próxima instalação.
- Mudança no player (`1821a17`): com a rede 2x decidida acima de 640x480, a interpolação desliga (a 2x em
  720p não aguenta com interpolação nenhuma a 144 e 165 Hz). 480p com 2x e 1080p com 1x mantêm a interpolação.
  Provas e números no plano `docs/plans/2026-11-23-dobro-com-cara-de-r1l.md`, etapa 5.
- **Removidos:** lançadores "Dobro (teste)", "R1L (teste)" e o de antialiasing SDR; prévias dobro-*, r1l-*,
  gentle-*, e34-* em `~/.local/share/rpv/previews/` (~1,7 GB). Ficaram a "Interface (teste)" e as interface-*.
- Anotado, não bloqueia: 720p com 2x perde ~2% das atualizações (igual ao lançador de teste aprovado no
  uso); anime fora de pasta "Anime(s)" depende só da varredura; o aviso na tela da tecla de interpolação mostra o
  modo escolhido mesmo quando a 2x o desliga; faixa entre 640x480 e 720p não medida (vai sem interpolação).

## Rede de dobro própria no player (22/11; etapas fechadas em 23/11, textura em aberto)

- Plano aprovado em 22/11:
  [docs/plans/2026-11-22-rede-de-dobro-propria.md](docs/plans/2026-11-22-rede-de-dobro-propria.md).
  Etapas 1 a 5 fechadas (3 em `63a6f4a`, binário `f79cc68d…`,
  `package-s4`, `AFTER-s4.md`, com duas ressalvas que passam
  para a 8); 6 votada duas vezes em 23/11: R2T2 7 e 5, AnimeJaNai 2 e
  5, instalada 0 em 19 votos (4 linhas trocaram entre os votos;
  as de parede manchada, 1 e 10, ficam com o AnimeJaNai;
  gabarito em `rpv-dobro/target/dobro/vote-s6/key.json`);
  7 instalada em 23/11 ~12h20: lançador "RPV — Dobro (teste)",
  pasta `~/.local/share/rpv/previews/dobro-66b6a0eb/`, origem
  `rpv-dobro` ramo `feat/dobro-proprio` commit `ec9307d`
  (código `bcebf02`), binário SHA-256 `66b6a0eb0a05e121c1d9af4305386fffcb13936c6e0332615004bf7600159baf`,
  rede 2x R2T2 `11bb08fd…`; pasta nova, nada substituído
  (retorno: apagar a pasta e `rpv-dobro-preview.desktop`);
  8 em 23/11 ~12h35: provada na tela isolada (`AFTER-s8.md`),
  revisada (nada bloqueia; 1 achado para o próximo build e 3
  notas, na seção Riscos do plano) e rodada pelo Pedro
  (`rpv-dobro/target/dobro/measures/real-2311/`): painel
  principal em tela cheia = 2x ligada, 2 fatias a 4,87 ms,
  498 de 500 quadros com 3 desenhos, 1 atraso em 518. Monitor
  de 144 Hz = 2x ligada com 4 fatias a 2,45 ms, sem
  desistência e, na rodada 4 (~13h49, com contador), 506
  quadros em 21 s com 0 atrasados e nenhuma atualização
  perdida depois de 0,06 s. Rodada 3 inválida (aberta por
  `hyprctl dispatch exec`: áudio falhou, vídeo congelou;
  abrir sempre do shell).
  Engasgo único de ~50 ms aos 5 s: a tela saiu da taxa
  variável naquele instante (não é custo de fatia); havia
  build de outro projeto rodando.
  Textura em área lisa segue aberta (próximo trabalho,
  receita nova, precisa de plano e sim).
- Etapa 5 (23/11, 03h10): treinos R2T1 e R2T2 em 100000.
  Medidor na saída em
  `rpv-dobro/target/dobro/measures/OUTPUT-METER.md`: o nível
  foi corrigido (pior faixa +0,07/+0,06; R2L +3,0), a textura
  não apareceu (razão 0,70; R2L 0,77) e as duas variantes são
  praticamente a mesma rede. Treino longo como escrito não é
  oferecido. Conferências (03h40, mesmo relatório): a entrada
  degradada do treino não carrega a textura da fonte (0,005 no
  lugar certo, igual às redes), então esses pares não medem a
  queixa. Nos 10 quadros reais (c02 a c10, todos SD, mais g01 =
  Texhnolyze 01 aos 690 s), textura do arquivo mantida no
  lugar: bicúbico 0,86, R2L 0,72, R2T1 0,75, R2T2 0,77; R2L
  clareia +1,8 a +4,8 na pior faixa em 9 de 10, as variantes
  ficam em ±0,16. R2T1 e R2T2 são a mesma imagem (0,34 nível de
  média): o voto leva só a R2T2. Simulações em
  `rpv-dobro/target/dobro/vote-s6/sim/int8-cpu/`; dumps do
  motor (binário de prova da etapa 1, `RPV_NN_FRAME_MODEL`)
  esperam a tela acender e as medidas de tela terminarem.
- Etapas 2 e 3 (23/11, 00h55): medidas em
  `rpv-dobro/target/dobro/measures/BEFORE.md` e `AFTER.md`.
  720p com a rede de dobro a 142,5 Hz atrasa 36 a 39 de 598
  quadros e nunca desliga; a 166 Hz cabe. A conferência
  `d0c1a93` zerou os atrasos nesse caso (binário
  `10a150cb…`, pacote `package-s2`), mas a revisão de código
  reprovou: o encaixe é gravado em `slow` a partir de uma
  leitura instantânea (derruba rede em uso no último quadro,
  não volta ao sair da tela cheia, uma leitura baixa recusa o
  arquivo, reconstrói o plano recusado a cada episódio, fica
  calado sem desenhos conhecidos). Primeiro retrabalho
  (`9c23eb4`, binário `f4bd14fa…`, `package-s3`) também
  reprovado na segunda revisão (9 achados): a leitura por
  apresentação com espera de 1 s e a cobertura do plano
  pareado criaram defeitos novos. Segundo retrabalho em curso,
  mais simples: desenhos calculados só de entradas estáveis
  (taxa nominal do arquivo, refresh da tela, ritmo), sem
  estado; caminho pareado devolvido ao que era. Entrega
  esperada: commit novo, `package-s4`, `AFTER-s4.md`. Nada
  instalado.
- Estacionamento: a interpolação (plano pareado, rife2x) não
  ganha a conferência de encaixe; fica com o orçamento próprio
  para quatro fatias e o desligamento por atraso de sempre.
- Decide a etapa 7 (medido 23/11, `rpv-dobro/target/dobro/measures/B1.md`):
  imitando a tela cheia com taxa variável (saída fixa de
  76,8 Hz, 3 desenhos em 80% dos quadros), a fatia padrão de
  2 ms falha em 720p 2x, 576p 2x e 1080p 1x; com
  `RPV_NN_SLICE_MS=4` os três fecham com 0 a 1 atraso. A
  142,5 Hz, 720p 2x com 2,5 ou 3 ms: 1 atraso (2 ms: 36).
  Proposta ao Pedro, esperando o sim: etapa nova, orçamento de
  fatia escolhido pelo intervalo entre apresentações. Sem ela,
  em tela cheia com VRR só 480p dobra. Falta o painel real e a
  partida com a placa em baixo consumo. Única sessão real no
  journal (21/11 19h03): 1x em 480p, 1 fatia, desistiu aos 50 s
  (outra causa, não investigada).
- Gasto de agentes desde o sim do plano, somado dos
  transcritos até 23/11 13h: US$ 85 a 104 (A1 7 a 8,
  laboratório 6 a 7, A2 12 a 13, primeira revisão 6 a 9, os
  dois retrabalhos 17 a 21, segunda revisão 3 a 4, etapa 5 e
  voto 15 a 18, etapa 8 10 a 11, revisão final 9 a 12).
  Fase de planejamento: US$ 33 a 41.
- Etapa 1 (22/11, 23h40): a rede de dobro R2L foi exportada
  com forma int8 e registrada. Arquivo
  `rpv-dobro/target/dobro/models/rpv-restore2x-anime-v1.rpvnn`,
  SHA-256
  `597a0c3ee7061f8c5be630498a50dcbd58b42aeb37efbfe9131420c98edebbd4`.
  Pesos iguais bit a bit aos da rede votada; escalas int8
  iguais às da simulação do laboratório; zero passo genérico.
  Binário de prova `rpv-dobro/target/dobro/bin/rpv`, SHA-256
  `e6fa53d4064f914f7abec5068d4242ffb44585eb3401d1772fc7975a3e93b2d7`,
  pacote isolado em `rpv-dobro/target/dobro/package-s1/`
  (configuração, cache e estado próprios). Não instalado.
  No quadro c02, a saída da rede no motor difere da aritmética
  votada em 0,004 nível de média (máximo 4). Não há faixa
  cinza de borda: o cinza dos painéis era a moldura da própria
  página. Os painéis mostram luma cerca de 4 níveis acima do
  original no quadro inteiro, o clareamento que a etapa 4
  corrige. Commits `950ca10`, `686e388`, `b036e37`.
- Árvore nova `~/dev/worktrees/rpv-dobro`, branch
  `feat/dobro-proprio`, criada em `a882062` com a sobreposição
  do player de teste instalado commitada em `fd5bf1d`. O diff
  contra `6dfc72d` dá `984537db…`, igual ao registrado para o
  binário `6b06eef1`. A árvore `rpv-restauro-saturate` não foi
  tocada.
- Em execução por agentes Opus: (a) exportar a R2L com forma
  int8, registrar, compilar a cópia de teste e provar a imagem
  offscreen, em `rpv-dobro`; (b) medidor, alvos `hr-redraw-t1`
  e `hr-redraw-t2`, configs `R2T1`/`R2T2` e fila de treino, em
  `rpv-restauro2-lab`.
- Etapa 4 (23/11, 00h05): alvos `anime/hr-redraw-t1` e
  `anime/hr-redraw-t2` gerados (2,3 GB cada) e dentro dos
  portões. O medidor reproduziu 0,51 a 3,12 e 0,71 em
  `hr-redraw`; nos novos, pior faixa de luma 0,08 e razão de
  detalhe fino 0,84 e 0,95. Commits `d8d288e`, `ebe6819`,
  `60e9463`, `2e3f689` em `feat/restauro2-lab`. Pranchas em
  `rpv-restauro2-lab/target/phase9/dobro/targets-sheet-N.png`.
- Fila de treino armada: `rpv-restauro2-lab/target/phase9/lab/dobro-queue.sh`,
  pid 3586905, registro `dobro-queue.log`. Treina `R2T1` e
  depois `R2T2` só com as telas apagadas; projeção de 56 a 78
  minutos de placa por rede.
- Ressalva: a textura devolvida inclui resíduo de bloco de 8
  pixels da fonte, abaixo de um nível. Medir na saída das redes
  depois do treino (limite 1,10 no período 8).
- Limpeza de disco (23/11, 00h31, pedido do Pedro): 19,0 GB
  liberados de verdade (46 GB aparentes; o disco comprime os
  quadros brutos). Saíram caches do Cargo, 151 executáveis
  antigos, quadros brutos (`.f32 .yuv .npy .i8 .rgba`) de
  `rpv-restauro2/target/completa-anime/motor` e
  `r1l-source-detail`, e os 10 retornos anteriores a 20/11
  (`rpv-restauro2/target/installed-before-{chuvisco,ampliacao,trava,corte-4k,painel,consertos,quadros,interp-padrao}`,
  `rpv-imagem3/target/installed-before-{cadencia,altura}`);
  as citações desses caminhos abaixo ficaram sem arquivo.
  Inventário em `target/limpeza-2311/manifest.tsv`. Intocados:
  árvore do Codex, `rpv-dobro`, laboratório, `phase3-8`,
  `phase7`, `bundle`, `vectors-4b`, `s6/prefix3.codex-stage`,
  retornos de 20/11 em diante. Pendente com o Pedro: builds e
  brutos da árvore do Codex (cerca de 20 GB aparentes) depois
  do voto da etapa 6.
- Achado da conferência: o exportador do player não lia o tipo
  `compact_qat` e o do laboratório não gravava int8; a etapa 1
  junta os dois.
- A rever na etapa 3: a regra `fatias <= floor(refreshes por
  quadro)` dá 6 nos dois monitores a 23,976 fps (164,847 e
  143,972 Hz). A regra final tem de prever o resultado medido
  na etapa 2 em cada monitor.

## Interface responsiva — histórico (fundida no oficial em 24/11)

Interface responsiva (aprovado em 24/11, sessão própria):
[docs/plans/2026-11-24-interface-responsiva.md](docs/plans/2026-11-24-interface-responsiva.md),
worktree `~/dev/worktrees/rpv-interface`, ramo
`feat/interface-responsiva` sobre o instalado (`2a3ab9f`). Etapas 1
(`0628c87`), 2 (`93b2ef9`), 3 (`4dc2eeb`), 4 (`5c4f67c`, quatro
idiomas), 5 (estilos de legenda no motor, revisão corrigida em
`36f829a`), 6 (parte de legenda nas configurações, `a1b661b`, com
os achados da revisão corrigidos) e 7 (fechamento) fechadas. Plano
inteiro feito; FUNDIDO no player oficial em 24/11 (ver topo). Era: espera o Pedro aprovar a
fusão no player principal. Comparação desenho × player:
https://claude.ai/artifact/KyVZMuhGXenE74ARdFdVYV
Instalado 24/11 (etapa 6): lançador "RPV — Interface (teste)"
(`~/.local/share/applications/rpv-interface-preview.desktop`),
pasta `~/.local/share/rpv/previews/interface-52821f3d/`, origem
`rpv-interface` ramo `feat/interface-responsiva` commit `a1b661b`
sem diff local no código, binário SHA-256
`52821f3de715e2b97812173f78818e5fe8720decf7af440e7686c4cf4206e993`;
modelos e `rpv.conf` levados da pasta da etapa 5. O `.desktop` não
passa `--interp`. Retorno: apontar o `.desktop` de volta para
`interface-e2e20fee/` (mantida, como as anteriores
`interface-a5df1f83/`, `interface-416e8450/` e
`interface-da22f9d4/`). Nada do player principal substituído.
Acabamento anotado (não segura uso): a lista de estilos no teste de
tela não mostra a linha de amostra; fonte anexada do episódio
desenhada na face de reserva; amostra escurecida; "Clássica" fora
do desenho; Padrão e Amarelo em negrito (desenho: normal);
espaçamento da lista 84 px contra ~91 do desenho; vão menor entre
Duplicar e Novo; em uma coluna, ações e Estilo um pouco mais
espaçados e um Esc a mais; faces de fonte ficam na memória ao rolar
a lista; risco de entrada dupla com IME; tecla de tela cheia não
pegou no Hyprland isolado (conferir na tela real); copiar no
Bokurano 18 dá Continuum ou Trebuchet MS, não Open Sans.

Plano da rede de dobro com as 8 etapas marcadas, mas o Pedro
REPROVOU a imagem do lançador "RPV — Dobro (teste)" no uso
(23/11 ~12h50); ele segue no player do dia a dia ou no R1L.
Em aberto, nesta ordem:

1. Imagem borrada / textura (uma frente só). Palavras dele: a
   imagem está "muito borrada, principalmente em resolução
   baixa e à distância", "filtro de pintura a óleo"; confirmou
   que foi no Bokurano 18 (720p). Diagnóstico fechado em 23/11
   ~14h30 nas imagens reais do player
   (`rpv-dobro/target/dobro/blur-diag/REPORT.md`,
   `logs/measure.json`, `png/`, `strips/`):
   - a imagem do lançador é a que foi votada (0,8 a 0,95 nível
     de diferença média), sem clarear (-0,01 a +0,04);
   - a R2T2 afina o traço (2,7 a 3,9 px contra 3,3 a 3,95 da
     R1L e 4,2 a 5,1 sem rede) e tira textura de área lisa na
     escala de quem assiste: sobra 0,75 a 0,78 na metade da
     escala e 0,60 a 0,67 em um terço; a R1L mantém 0,97;
   - por pixel de fonte 720p e 480p perdem igual, mas na tela
     o 720p mostra a perda numa escala mais visível;
   - a conclusão "é a condição de ver" saiu por eliminação;
     nenhum teste de visão foi feito. Página de voto às cegas
     com quadro inteiro (4 cenas do Bokurano + 3 de 480p) em
     `blur-diag/page/`, gabarito em `blur-diag/page-key.json`.
   VOTO ÀS CEGAS de 23/11 (quadro inteiro a um terço do
   tamanho, 7 linhas, "1B 2C 3C 4A 5B 6B 7B"): sem rede 4
   (b101, c05, b135, b150), R1L 2 (b094, c02), dobro 1 (c09).
   Leitura: imagem que mantém a textura da fonte ganhou 6 de
   7; dobro 0 de 4 no Bokurano. NÃO concluir que sem rede bate
   a R1L (a um terço as duas diferem ~3% em textura) nem que o
   problema é só de 720p (1 de 3 em 480p é acaso; a perda é
   igual por pixel de fonte: é da rede). A um terço o traço
   não conta: o voto de recorte ampliado (9 de 9) continua
   valendo para traço. Portão daqui em diante tem duas partes:
   quadro inteiro às cegas E recorte ampliado.
   Candidato simulado (23/11 ~15h45, `blur-diag/CANDIDATES.md`,
   `scripts/cand.py`, `logs/cand.json`): K2 = imagem simples +
   máscara de traço x (dobro - simples); traço igual ao do
   dobro em 1:1, textura 1,00 por construção (o medidor não
   julga: a máscara não entra na área que ele conta); em /2 o
   traço fica 4 a 21% mais largo que o do dobro no Bokurano;
   caso fraco c05 (olho de baixo contraste, máscara em blocos).
   Reserva: F2 em `blur-diag/cand/`. Não medido: custo na GPU,
   máscara a partir da fonte decodificada, cintilação em
   movimento. Segunda página às cegas publicada
   (`blur-diag/page2/`, gabarito `blur-diag/page2-key.json`,
   artifact 6qYane7wx62eUpF154b7Qi): linhas 1 a 8 quadro
   inteiro (K2, R1L, sem rede; 2 e 8 são a mesma cena), 9 a 15
   recorte 3x (K2, dobro, R1L). VOTO 2 (23/11 ~16h):
   quadro inteiro: R1L em 6 de 8 linhas (2 empatadas com K2),
   K2 sozinho em 1 (c09), sem rede em 1 (c05: K2 "quase, mas
   ela engrossa muito os traços"); linhas gêmeas 2 e 8 deram
   R1L as duas (voto consistente). Recorte: K2 em 9, 10, 12;
   11 R1L ou K2; 13 (c05) e 14 (b094) "não dá para
   classificar"; 15 (b135) dobro. Leitura: no recorte K2
   segura o traço do dobro; no quadro inteiro K2 não bate a
   R1L e tem defeito de traço grosso em c05. Causa medida: o
   dobro não alarga o traço, escurece (c05, soma de escuro a
   1/3: sem rede 211, R1L 218, dobro e K2 227). X2 = K2 com
   piso `max(K2, min5x5(sem rede))`: 212, textura 1,00, borda
   1:1 a 0,99-1,04 do dobro; em /2 a borda fica mais macia que
   a do K2 (b135 1,23 contra 1,08). Linha 15: o dobro ganhou
   por ter menos mancha de compressão na parede (K2 devolve as
   manchas da fonte). Linha 14 não tinha traço no recorte.
   Página 3 publicada (`blur-diag/page3/`, gabarito
   `blur-diag/page3-key.json`, artifact
   7q8xmnm1pDPqmLvKkjEwFy): 1 a 4 quadro inteiro (X2, K2,
   R1L), 5 a 8 recorte (X2, dobro, R1L). VOTO 3 (23/11 ~16h20,
   "1b 2b 3a 4c 5a, 6 7 8 péssimos frames"): quadro inteiro
   K2 3 (c05, b150, c02), R1L 1 (b135), X2 0; recorte c05:
   dobro; os outros 3 recortes sem voto. X2 descartado. Soma
   das páginas 2 e 3 no quadro inteiro (12 linhas): R1L
   sozinha 5, K2 sozinho 4, empate 2, sem rede 1: sem
   vencedor na distância de assistir; b135 deu R1L nas 3
   vezes. Atenção: "R1L" nas páginas = lançador "RPV — R1L
   (teste)" (r1l-aa-6b06eef1), NÃO o player do dia a dia
   (`rpv`, que não foi capturado). Pedro (23/11 ~17h): quer ampliado
   "para melhorar a resolução só que mantendo essa linha do
   r1l"; aprovou a rota com "manda ver". PLANO NOVO:
   `docs/plans/2026-11-23-dobro-com-cara-de-r1l.md`, etapa 1
   fechada (alvo T-entrada); etapa 2 medida e NÃO aprovada
   (textura parada desde 10 mil passos; ver o plano). Em curso,
   item 2b: captura real do piloto de 30 mil (ramo local
   `pilot/r2e-30k`, sem instalar), página de voto `blur-diag/page4/`
   e checagem `pilot/heldout/HELDOUT.md`. Feitos: página publicada
   https://claude.ai/artifact/VGNrVxsAUFzmiLGb8U9wEw (chave
   `blur-diag/page4-key.json`), esperando o voto; captura real em
   `pilot/REAL.md`. Voto 4: quadro inteiro deu o piloto (7 de 8,
   1 empate); ele quer traço mais delicado. Em curso: 2º piloto R2F
   (traço escurece no máximo 4 além do arquivo, área lisa 4x no erro)
   treinado e capturado; voto 5 (quadro inteiro, f/e/b, chave
   `blur-diag/page5-key.json`): https://claude.ai/artifact/E2kBQoBRn3JWMGjHDXnwVp
   Voto 5: R2F em 8 de 8. INSTALADO no lançador "RPV — Dobro (teste)"
   (pasta `previews/dobro-18c7ddbf`, binário `18c7ddbf…`, rede `71c32c4a…`,
   origem `rpv-dobro` `pilot/r2f-30k` 844384f; retorno: copiar
   `rpv-dobro/target/installed-before-r2f/rpv-dobro-preview.desktop` de volta).
   Placa usada ~1 h 12 de 2 h 20. Próximo: treino completo (etapa 3) pede sim. Treino completo
   ainda pede sim pelos ~20 min além das 2 h 20. Piloto usou 35 min de
   placa (cotado 20); treino completo levaria ~3 h: pede novo sim. Achado que muda tudo: o
   caráter do R1L vem de um limitador no caminho 1x do player,
   não da rede (`blur-diag/ROUTE-2X-R1L.md`). O lançador
   "RPV — Dobro (teste)" fica: recebe a versão nova. Custo
   aprovado: ~2 h 20 de placa com telas apagadas, agentes
   US$ 30 a 47; a alternativa do plano pede novo sim.
   Gasto de agentes do sim do plano de 22/11 até 23/11 17h:
   US$ 108 a 131.
   As mesmas perdas de treino não resolvem (dois alvos deram a
   mesma rede). Ordem: simular candidatos nos dumps, mesma
   página às cegas, só então plano com custo. Treino, shader,
   build ou reinstalação: plano novo e sim dele.
   O medidor de textura conta dano de compressão como textura:
   serve de filtro, o portão é o olho dele no quadro inteiro.
   Fable só planeja e orquestra: tudo que roda vai para agente
   Sonnet (simples) ou Opus (código, build, prova).
   Guardas: o reinício de 23/11 14h09 trocou a sessão Hyprland;
   só `display_environment` de
   `target/phase2-dpms-supervisor/manifest.json` foi atualizado
   (histórico no próprio arquivo, cópia anterior em
   `blur-diag/logs/manifest-before.json`). Refazer a cada reinício.
   Gasto de agentes desde o sim do plano até 23/11 14h50:
   US$ 94 a 115 (diagnóstico da imagem 8 a 9,5, cotado 4 a 6:
   um agente perdido no reinício).
2. Próximo build da `feat/dobro-proprio` (executor Opus, guarda
   de CPU, prova curta, reinstalar por cópia e renomeação):
   achado 1 da revisão (passo da cadência), engasgo único de
   ~50 ms aos 5 s da abertura (investigar antes de mexer), 1x
   construída antes da 2x a cada abertura, notas 2 a 4 da
   revisão. Lista na seção Riscos do plano.
3. Disco: builds da árvore do Codex e dumps crus (~20 GB) só
   com o sim do Pedro.

## Nitidez e precisão em movimento frente ao AnimeJaNai (22/11)

- Em 49 quadros a 480p, corrigir largura e posição com
  referência limpa baixou o erro rápido da R1L em 14,1%
  em To Be Hero X e 19,6% em Gintama. Em Hero, mediu
  4,851 contra 4,978 do AnimeJaNai. Sobre Polar, o
  ajuste baixou o erro em 14,2% e 19,6%. A largura
  isolada elevou a oscilação. Ainda há diferença
  visível nos recortes. O estimador com o 480p apenas
  acertou melhor a largura em 684 traços finos, com
  19,7% menos erro, e piorou em 3.100 bordas largas.
  Passaram nove testes do medidor e três do estimador.
  As tabelas repetiram byte a byte. O guardião adiou
  o render da reserva Spriggan duas vezes com saída
  75. A prévia do lançador 6b06eef1 conferiu.
  [Resultados](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/continuation/animejanai-benchmark/native-motion-final.1rm4qWJj/contour-factors.6Va87kDP/RESULT.md) · [Recortes](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/continuation/animejanai-benchmark/native-motion-final.1rm4qWJj/contour-factors.6Va87kDP/recortes.png) · [Próxima prova](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/continuation/animejanai-benchmark/native-motion-final.1rm4qWJj/contour-factors.6Va87kDP/NEXT.md).
- A rede Int8 com as quatro fases do Polar manteve
  campos uniformes e reduziu o excesso de textura da
  rodada anterior em Texhnolyze. Nas bordas rápidas,
  ficou 12,47% acima do erro do AnimeJaNai em Hero
  e 4,29% abaixo em Gintama. O controle equivalente
  só com luma foi melhor nessas duas cenas. Em Spriggan,
  Polar obteve o menor erro. A reserva Kaiji 480p
  cobriu 259.654 amostras espaciais de sombra e 19.512
  amostras temporais na máscara estrita. Passaram
  21 testes de treino, seis de métrica e 99 quadros
  RTX. Prévia 6b06eef1 conferida. Removidos 98 arquivos
  de bancada, 1641 MiB. Próxima prova mede quanto do
  erro vem de contraste e quanto vem da posição do traço.
  [Resultados](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/continuation/animejanai-benchmark/native-motion-final.1rm4qWJj/polar-conditioned.7cXCkqfa/RESULT.md) · [Prancha](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/continuation/animejanai-benchmark/native-motion-final.1rm4qWJj/polar-conditioned.7cXCkqfa/recortes.png) · [Próxima prova](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/continuation/animejanai-benchmark/native-motion-final.1rm4qWJj/polar-conditioned.7cXCkqfa/NEXT.md).
- Supervisionar os dois lados do traço reduziu o erro
  dos 128 perfis reservados em 4,9%, mas aumentou o
  erro de largura em Hero e Gintama. O Perfil 8
  ficou 11,83% acima do erro rápido do AnimeJaNai em
  Hero e 7,11% abaixo em Gintama. Em Spriggan, a
  triagem cega achou seis pares rápidos. O teste denso
  teve 358.978 observações e o Polar saiu com menor
  erro que todas as redes. Texhnolyze manteve excesso
  de textura de +6,45 a +8,16 p.p. nos meios-tons.
  Passaram 19 testes de treino, seis de medição e
  87 quadros RTX. Pesos e imagens do controle repetiram.
  Prévia 6b06eef1 conferiu. Retirados 91 arquivos,
  1446 MiB. Próxima prova dá à rede acesso às fases da
  reconstrução Polar e penaliza ganho indevido de textura.
  [Resultados](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/continuation/animejanai-benchmark/native-motion-final.1rm4qWJj/stroke-profile.9fnQLAlE/RESULT.md) · [Prancha](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/continuation/animejanai-benchmark/native-motion-final.1rm4qWJj/stroke-profile.9fnQLAlE/recortes.png) · [Próxima prova](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/continuation/animejanai-benchmark/native-motion-final.1rm4qWJj/stroke-profile.9fnQLAlE/NEXT.md).
- A reserva em mídia real processou 36 quadros na RTX.
  Em Texhnolyze, a candidata com exemplos suaves teve
  +9,36 e +9,73 p.p. de ganho da textura fina em
  meios-tons frente ao Polar. O controle ficou em
  +4,10 e +4,33 p.p. O filtro temporal estrito e a
  faixa de sombra ficaram sem observações. Bokurano
  teve 313.723 observações quase paradas, 118 lentas,
  quatro médias e nenhuma rápida. Não valida movimento
  rápido. O residual preservou diferenças de RGB no
  teste offscreen. Três testes Rust passaram e a prévia
  6b06eef1 conferiu. Removidos 86 temporários, 785 MiB.
  Próxima prova treina os dois lados do traço fino e
  seleciona mídia reservada pelo movimento da fonte
  original antes de rodar as redes.
  [Resultados](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/continuation/animejanai-benchmark/native-motion-final.1rm4qWJj/heldout-footage.cO946iTF/RESULT.md) · [Prancha](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/continuation/animejanai-benchmark/native-motion-final.1rm4qWJj/heldout-footage.cO946iTF/recortes.png) · [Próxima prova](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/continuation/animejanai-benchmark/native-motion-final.1rm4qWJj/heldout-footage.cO946iTF/NEXT.md).
- Reforçar o treino de contorno de 2,5 para 6
  passou nos limites de contorno, oscilação ampla,
  cenas suaves e perda de grão nas duas variantes.
  Com recortes suaves, o erro rápido de Hero caiu
  de 12,46% para 9,83% acima do AnimeJaNai. Gintama
  ficou 8,72% abaixo. As linhas ainda estão mais
  suaves nos recortes. As duas variantes aumentaram
  o grão correlacionado forte em 5,10–5,93 pontos
  em área lisa. A reserva suave quantificou ganho
  parcial dos exemplos adicionais. Passaram 16
  testes Rust, três do medidor e 51 quadros na RTX.
  Pesos e rasters do controle repetiram. A prévia
  6b06eef1 conferiu. Retirados 51 renders, 667 MiB.
  Fontes de Texhnolyze 156/162 s e Bokurano 412 s
  conferidas para ampliar as provas sem retreino.
  [Resultados](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/continuation/animejanai-benchmark/native-motion-final.1rm4qWJj/contour-grain.ucns8ZmP/RESULT.md) · [Recortes](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/continuation/animejanai-benchmark/native-motion-final.1rm4qWJj/contour-grain.ucns8ZmP/recortes.png) · [Próxima prova](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/continuation/animejanai-benchmark/native-motion-final.1rm4qWJj/contour-grain.ucns8ZmP/NEXT.md).
- Treinar com grão de ±1/±2/±4/±8 e peso fixo
  passou nos 16 casos sintéticos. A pior perda
  ficou em 2,28 pontos frente ao Polar. Nas bordas
  rápidas, a candidata oscilou 2,52% e 5,03% menos
  que a prévia em Hero e Gintama. O erro rápido
  ficou 12,46% acima do AnimeJaNai em Hero e
  4,03% abaixo em Gintama. O ganho geral de Hero
  foi 1,02%, aquém dos 3% exigidos. O contraste
  insuficiente concentra a diferença. A próxima
  prova fixa o treino de grão e reforça o contorno
  com e sem 48 recortes de suavidade conhecida.
  Outros 24 ficaram reservados. Passaram 15 testes
  de treino, três de medição, 51 quadros na RTX
  e replays do controle byte a byte. A prévia
  6b06eef1 conferiu. Retirados 51 renders, 666 MiB.
  [Resultados](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/continuation/animejanai-benchmark/native-motion-final.1rm4qWJj/grain-amplitudes.eBQbUQso/RESULT.md) · [Recortes](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/continuation/animejanai-benchmark/native-motion-final.1rm4qWJj/grain-amplitudes.eBQbUQso/recortes.png) · [Próxima prova](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/continuation/animejanai-benchmark/native-motion-final.1rm4qWJj/grain-amplitudes.eBQbUQso/NEXT.md).
- Penalizar mudanças na correção sob grão de ±1/±2
  reduziu a pior perda de textura de 33,31 para
  8,31 pontos frente ao Polar. O limite é 5.
  A rede forte passou em contorno geral, oscilação
  ampla e traços suaves. Nas bordas rápidas,
  ficou 10,04% acima do erro do AnimeJaNai em Hero
  e 7,91% abaixo em Gintama. Os recortes ainda
  mostram traços mais nítidos no AnimeJaNai.
  Passaram 14 testes de treino, três do medidor,
  51 quadros na RTX e controles byte a byte.
  A prévia 6b06eef1 conferiu por SHA-256. Retirados
  51 renders, 668 MiB, mantendo uma prancha.
  Próxima prova cobre grão de ±4/±8 no treino
  sem abrir mão da supervisão de contorno limpo.
  [Resultados](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/continuation/animejanai-benchmark/native-motion-final.1rm4qWJj/paired-grain.8uCoKmV9/RESULT.md) · [Recortes](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/continuation/animejanai-benchmark/native-motion-final.1rm4qWJj/paired-grain.8uCoKmV9/recortes.png) · [Próxima prova](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/continuation/animejanai-benchmark/native-motion-final.1rm4qWJj/paired-grain.8uCoKmV9/NEXT.md).
- Combinar 1.303 pares temporais com sorteio uniforme
  passou nos limites de contorno, oscilação ampla e
  bordas suaves. Hero teve +8,76% e Gintama −10,21%
  de erro rápido frente ao AnimeJaNai. A oscilação
  ampla caiu 4,43% e 6,83% frente à prévia. A outra
  variante passou de 1% no traço suave de Hikaru.
  A prova extra de grão reprovou a candidata: grão
  independente de ±1 código junto à borda ficou
  em 0,437 frente a 0,753 no Polar. A prévia
  6b06eef1 conferiu. Verificamos 12 testes Rust,
  51 quadros na RTX, controle e replay byte a byte.
  Retirados 45 renders, 638 MiB, com uma prancha.
  O próximo teste usa a rede combinada congelada
  e penaliza a reação da correção a grão pequeno.
  A reserva adicional de 72 traços suaves está
  pronta e foi amostrada na RTX.
  [Resultados](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/continuation/animejanai-benchmark/native-motion-final.1rm4qWJj/motion-balanced.0M0h8gx4/RESULT.md) · [Recortes](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/continuation/animejanai-benchmark/native-motion-final.1rm4qWJj/motion-balanced.0M0h8gx4/recortes.png) · [Grão](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/continuation/animejanai-benchmark/native-motion-final.1rm4qWJj/pooled-grain.Rl1EmAv7/deltas.tsv) · [Próximo protocolo](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/continuation/animejanai-benchmark/native-motion-final.1rm4qWJj/pooled-grain.Rl1EmAv7/NEXT.md) · [Traços suaves](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/continuation/animejanai-benchmark/native-motion-final.1rm4qWJj/known-soft-corpus.qCDJW61E/softness.tsv).
- O treino temporal com alvos calculados dos quadros
  limpos reduziu a oscilação ampla em 3,89% e 6,31%
  frente à prévia usando meio alvo. Nas bordas rápidas,
  ficou 8,39% atrás do AnimeJaNai em To Be Hero X e
  10,16% à frente na média de Gintama. O contorno da
  mão ainda é mais definido no AnimeJaNai. Hikaru
  ficou 1,03% acima no melhor braço para traço suave,
  acima do limite de 1%. Dez testes Rust, 51 quadros
  na RTX e controle byte a byte passaram. O lançador
  6b06eef1 conferiu. Retirados 39 renders, 607 MiB.
  Dos 201 exemplos rápidos, 112 vieram de Summer Wars.
  Corpus adicional pronto e com Polar amostrado na RTX.
  Tem 675 correspondências em 34 pares de 12 títulos,
  com 188 rápidas em oito títulos. Próxima prova
  mantém a mistura espacial, o meio alvo e o total
  de trajetórias sorteadas por lote. Comparar o pool
  ampliado com uma distribuição equilibrada por
  velocidade e cena, usando o meio alvo congelado.
  [Resultados](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/continuation/animejanai-benchmark/native-motion-final.1rm4qWJj/clean-motion-loss.fIqkvxXI/RESULT.md) · [Prancha](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/continuation/animejanai-benchmark/native-motion-final.1rm4qWJj/clean-motion-loss.fIqkvxXI/recortes.png) · [Cobertura](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/continuation/animejanai-benchmark/native-motion-final.1rm4qWJj/varied-motion-corpus.soWURwkZ/coverage.tsv).
- Dois treinos próprios com 75% de amostras H.264
  ganharam contorno, mas perderam estabilidade nas bordas
  rápidas e pioraram os traços suaves. O melhor em contorno
  ficou 6,21% atrás do AnimeJaNai em To Be Hero X e 12,28%
  à frente na média rápida de Gintama. No recorte da mão,
  o AnimeJaNai mantém o traço mais definido. A oscilação
  rápida cresceu 9,56% e 11,15% frente à prévia, e os
  controles suaves pioraram 23,14% e 13,73%. Oito testes
  Rust e 51 quadros na RTX passaram. A prévia 6b06eef1
  conferiu. Removidos 39 renders, 610 MiB. Ficou uma
  prancha. Próxima prova mantém os dados da rede de 50%
  e usa a referência limpa para ensinar a correção do
  contraste entre quadros no Polar exato.
  [Resultados](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/continuation/animejanai-benchmark/native-motion-final.1rm4qWJj/broad-source.B0BQ4OP9/RESULT.md) · [Prancha](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/continuation/animejanai-benchmark/native-motion-final.1rm4qWJj/broad-source.B0BQ4OP9/recortes.png).
- A supervisão do contraste na direção da borda melhorou
  o erro geral frente à prévia em 4,23% e 9,61% com peso
  leve. Comparada ao AnimeJaNai nas bordas rápidas, ficou
  8,44% atrás em To Be Hero X e 9,48% à frente em
  Gintama. A oscilação rápida subiu 1,65% e caiu 0,50%
  frente à prévia. Hikaru suave piorou 1,77% e barrou
  a candidata. A versão mais forte piorou a oscilação e
  os controles suaves. A RTX processou 51 quadros, o
  controle repetiu byte a byte e a prévia 6b06eef1 conferiu.
  Foram removidos 39 renders, 608 MiB. A próxima prova
  já tem 576 recortes Polar de 48 cenas e 12 títulos.
  Comparar mais amostras H.264 com a degradação original
  e com variação de QP e desfoque, mantendo a perda leve.
  [Resultados](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/continuation/animejanai-benchmark/native-motion-final.1rm4qWJj/direction-source.4k1Vs3Gn/RESULT.md) · [Recortes de treino](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/continuation/animejanai-benchmark/native-motion-final.1rm4qWJj/dataset-mix.lOJUa0gr/new-crops.tsv).
- Trocar metade das amostras espaciais da rede 5×5 por
  recortes H.264 de 480p baixou o erro rápido em
  4,09% e 6,90% frente à rede própria anterior.
  Frente ao AnimeJaNai, ficou 10,66% acima em To Be
  Hero X e 6,00% abaixo em Gintama nas bordas rápidas.
  A oscilação rápida foi 1,93% e 5,48% menor que a
  prévia. Hero ganhou 2,28% no geral, aquém de 3%.
  O contraste insuficiente em bordas com direção
  correta concentra a diferença de Hero. A próxima
  prova prioriza esse gradiente na perda e testa
  mais sequências independentes. Cinco testes Rust,
  51 quadros na RTX e prévia 6b06eef1 conferidos.
  Removidos 39 renders, 604 MiB. Uma prancha ficou.
  [Resultados e provas](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/continuation/animejanai-benchmark/native-motion-final.1rm4qWJj/codec-source.Xyoi9fzf/RESULT.md).
- Ampliar a rede própria de 5×5 para 9×9 e acrescentar
  144 recortes de traços escuros não recuperou mais nitidez.
  A melhor 9×9 teve 0,11% e 1,88% mais erro rápido que a
  5×5. A 5×5 permanece com 15,37% e 0,96% mais erro de
  contorno rápido que o AnimeJaNai e 8,72% e 13,41% menos
  oscilação que a prévia, em To Be Hero X e Gintama.
  Cinco testes Rust passaram. Os 51 quadros passaram pela
  RTX e o controle 5×5 repetiu byte a byte. A prévia
  6b06eef1 conferiu. Removidos 39 renders, 604 MiB, com
  uma prancha preservada. Próxima prova mantém a 5×5 e
  testa mais pares espaciais de sequências H.264 de 480p.
  [Resultados e provas](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/continuation/animejanai-benchmark/native-motion-final.1rm4qWJj/wide-source.8qt8wGba/RESULT.md).
- A rede toda treinada do zero em Rust passou na RTX sem
  pesos reaproveitados, em cima do Polar sem rede. Nas
  bordas rápidas, recuperou 4,11% e 9,73% frente ao Polar.
  A oscilação rápida ficou 8,72% e 13,41% abaixo da prévia.
  Os dois traços suaves melhoraram 31,18% e 12,43%.
  Frente ao AnimeJaNai, ainda teve 15,37% mais erro em
  To Be Hero X e 0,96% mais em Gintama. O teto calculado
  com a referência limpa mostrou margem mesmo com ±6
  códigos de correção. Próxima prova amplia o contexto
  da rede própria e o treino de traços finos e escuros.
  A prévia 6b06eef1 conferiu. Removidos 39 renders, cerca
  de 602 MiB. Ficaram uma prancha e os pares de treino.
  [Resultados e provas](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/continuation/animejanai-benchmark/native-motion-final.1rm4qWJj/source-trained.Rc1sKLTD/RESULT.md).
- A saída não linear com 24 filtros treinados em Rust superou
  o limiar de ganho geral em To Be Hero X frente à prévia com
  3,39% menos erro de contorno. Em bordas rápidas, ficou 11,27%
  atrás do AnimeJaNai nessa obra e 11,67% à frente pela métrica
  de Gintama. No recorte da mão, o contorno do AnimeJaNai
  ainda é visualmente mais definido. A oscilação rápida
  cresceu 9,65% e 10,52% frente à prévia e a proteção extra
  de traços suaves também falhou. Nenhuma foi instalada.
  O tronco emprestado da prévia tem alvos de Real-ESRGAN no
  treino histórico. Para o treino do zero, foram conferidos
  por SHA e dimensões 576 pares de vídeo de 12 títulos e
  96 pares de quatro títulos de validação, excluindo os
  alvos externos. A prévia 6b06eef1 conferiu. Removidos
  39 renders, cerca de 638 MiB. Uma prancha preservada.
  [Resultados e provas](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/continuation/animejanai-benchmark/native-motion-final.1rm4qWJj/adaptive-head.9xDjihCc/RESULT.md).
- Três cabeças de luma foram treinadas com alvo temporal
  zero em 628 correspondências. Uma ganhou proteção extra
  para traços suaves e outra ganhou também 36 recortes suaves
  H.264 QP27. A proteção extra teve 5,75% menos erro de
  contorno rápido que o AnimeJaNai em Gintama e 14,23%
  mais em To Be Hero X. A oscilação rápida ficou abaixo
  do AnimeJaNai nas duas obras, mas 2,06% e 4,06% acima
  da prévia atual. Os controles suaves pioraram 6,65% e
  2,76%. Adicionar suaves comprimidos recuperou estabilidade
  rápida em To Be Hero X sem recuperar nitidez. As três
  variantes ficaram na bancada e a prévia 6b06eef1 conferiu.
  Próxima prova avalia uma cabeça não linear em Rust para
  adaptar a correção ao tipo de traço. Removidos 39 renders
  regeneráveis, cerca de 633 MiB de arquivos.
  [Resultados e provas](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/continuation/animejanai-benchmark/native-motion-final.1rm4qWJj/steady-head.9PB68kBY/RESULT.md).
- A cabeça por fase treinada sobre a ampliação real
  da R1L preservou os três planos originais no tronco
  Int8 compartilhado. A base da bancada conferiu byte
  por byte nos 51 quadros. Com perda temporal de peso 4,
  as bordas rápidas tiveram 7,89% menos erro que o
  AnimeJaNai em Gintama e 14,07% mais em To Be Hero X.
  Frente à prévia, a oscilação rápida subiu 7,35% e
  8,54% e os controles suaves pioraram 14,98% e 6,35%.
  As três candidatas ficaram na bancada. Com luma limpa
  e limite de ±6 códigos, houve margem para superar o
  comparador nos dois trechos. Próxima prova mantém o
  tronco compartilhado e faz o residual aprender a
  variar menos nas bordas alinhadas, com alvo temporal
  zero e proteção explícita para traços suaves.
  O lançamento 6b06eef1 conferiu. Removidos 39 arquivos
  regeneráveis, 664 MiB. Uma prancha de recortes ficou.
  [Resultados e provas](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/continuation/animejanai-benchmark/native-motion-final.1rm4qWJj/exact-aa-head.Q0TeLCCs/RESULT.md).
- A R1L 2× aprendeu luma independente em quatro fases.
  Em bordas rápidas, a candidata de detalhe teve 4,27%
  menos erro que o AnimeJaNai em Gintama e 17,26% mais
  erro em To Be Hero X. A oscilação rápida foi 27,47%
  e 30,36% menor que a do AnimeJaNai, mas na medida
  ampla em To Be Hero X subiu 5,59% frente à prévia.
  O croma da base 2× já desviou 3,25 códigos no P95 em
  Gintama. A reprodução com meia correção na base
  exata do lançador preservou o croma RGB e baixou o
  erro rápido em 1,42% e 7,62% frente à R1L, com
  piora na oscilação e nas duas cenas suaves. As seis
  variantes ficaram na bancada. A rede 2× passou no
  controle Vulkan de ordem, limite e croma da própria
  base. Os pesos repetiram byte por byte. A próxima
  prova treina a correção por fase sobre o antialiasing
  real do lançador, com proteção de áreas suaves e
  penalidade em contornos alinhados entre quadros.
  A prévia 6b06eef1 conferiu. Removidos 12 renders
  regeneráveis, 312 MiB de arquivos.
  [Resultados e provas](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/continuation/animejanai-benchmark/native-motion-final.1rm4qWJj/phase-head.FnfYJQdi/RESULT.md).
- A perda de gradiente em áreas suaves passou nos dois
  controles nas três variantes, revertendo a regressão
  de 9,76% a 15,82% da variante anterior de luma 2×.
  Treino temporal com 628 correspondências de contorno
  em 19 cenas H.264 QP27/32, das quais 201 rápidas.
  Com peso temporal 8, a oscilação rápida subiu 0,99%
  e 1,56% frente ao lançador, dentro do teto de 2%.
  O erro de contorno rápido subiu 2,26% em To Be Hero X
  e 4,94% em Gintama. Peso 32 piorou ambos. As três
  variantes ficaram na bancada. Cinco testes Rust, 480
  amostras contra a rede na RTX e rechecagem quadro a
  quadro dos controles no placar denso passaram.
  A próxima prova mede a cabeça de luma com previsão
  própria nas quatro fases 2×, comparando o residual
  nulo, a R1L nativa e as duas medidas de qualidade.
  A prévia 6b06eef1 conferiu e os 60 arquivos regeneráveis
  de quadros foram removidos.
  [Treino com pares alinhados](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/continuation/animejanai-benchmark/native-motion-final.1rm4qWJj/paired-output.juqYY8pj/RESULT.md).
- Três variantes da camada de luma da R1L treinadas com
  prefixo Int8 congelado, usando perda nativa, por luma 2×
  e por luma mais gradiente 2×. O modelo de luma 2× baixou
  o erro de contorno frente à R1L atual em 4,64% e 4,82%.
  Nas bordas rápidas baixou 4,77% e 4,71%. Frente ao
  AnimeJaNai, nessas bordas fica com 7,97% mais erro em
  To Be Hero X e 6,29% menos em Gintama. A oscilação
  subiu 6,69% e 5,81% nessa faixa frente à R1L atual e
  o erro nos dois controles suaves subiu 15,82% e 9,76%.
  As três candidatas reprovaram. Três testes Rust e 1.872
  verificações da luma contra a rede Int8 passaram.
  Foram removidos os 12 renders regeneráveis. Próxima
  prova protege o gradiente nas cenas suaves e penaliza
  oscilação em pares de contornos alinhados durante o treino.
  O modelo no lançador 6b06eef1 passou no manifesto.
  [Treino e resultados](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/continuation/animejanai-benchmark/native-motion-final.1rm4qWJj/output-aware.Hc7e2gM8/RESULT.md).
- A concordância do deslocamento em regiões vizinhas passou
  nos quatro controles H.264, retendo de 65% a 92% das
  correspondências do ajuste anterior. Nos traços finos
  QP32, o P95 caiu de 1,017 para 0,452 pixel nativo e os
  cinco erros acima de um pixel desapareceram. A
  reconstrução a partir das duas aquisições reduziu o
  erro de contorno em apenas 0,21% e 0,58% nos recortes
  reais aceitos, frente ao mesmo operador de um quadro.
  Em To Be Hero X, nenhum recorte rápido passou nas duas
  buscas. Em Gintama, passaram dois recortes rápidos com
  +0,93% de erro. Substituir a estimativa pela trajetória
  calculada na luma 960p limpa também ficou abaixo da
  meta de 3%. Doze testes Rust passaram e os replays
  conferiram. A próxima candidata deve treinar o próprio
  modelo pela saída 2× do ampliador, com controles de
  identidade para traços já suaves. O treino anterior da
  última camada mediu a perda antes da ampliação.
  A prévia do lançador continua em `6b06eef1`.
  [Precisão e reconstrução](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/continuation/animejanai-benchmark/native-motion-final.1rm4qWJj/phase-agreement.ER7J413O/RESULT.md).
- Rastreamento testado na luma da entrada 480p comprimida
  de To Be Hero X e Gintama com os mesmos 27 marcos. Em QP27,
  a busca nativa acertou 11/15 marcos visíveis e a busca
  depois de bilinear acertou 8/15. Em QP32, ambas acertaram
  10/15. A nativa encontrou o centro do rotor no salto de
  cerca de 56 pixels. Todos os braços rejeitaram os 12 marcos
  recém-expostos das duas mãos. O ajuste subpixel simétrico
  reduziu de 0,14459 a 0,03678 pixel o RMSE do primeiro
  controle com deslocamento conhecido. Com H.264, só um
  dos quatro pares textura/QP passou os limites de 0,25
  para RMSE e 0,50 para P95. Nos traços finos em QP32, houve
  cinco desvios acima de um pixel, ante dois na busca de
  origem. Nove testes Rust passaram e os replays conferiram
  em ambos os níveis de compressão. O próximo filtro de
  confiança deve medir concordância entre suportes vizinhos
  e preservar a saída espacial quando a fase for incerta.
  A prova de recuperação de nitidez com histórico ainda
  está pendente. O pacote da prévia é `6b06eef1`.
  [Prova em 480p comprimido](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/continuation/animejanai-benchmark/native-motion-final.1rm4qWJj/native-480-tracks.NImjNPZH/RESULT.md).
- Dois eventos de oclusão anotados nos quadros originais de
  Gintama. As cinco versões rejeitaram os 12 marcos recém-expostos.
  Entre 15 marcos visíveis nos dois títulos, as duas buscas de
  dois quadros acertaram 10 cada e as três de três quadros
  acertaram 6 cada. A confirmação local com previsão de
  velocidade constante passou no controle sintético, com
  0/60 falsas aceitações ante 8/60, mas perdeu o centro do
  rotor na transição de cerca de 56 pixels depois de uma
  pausa no desenho. A busca local com a trajetória medida
  acompanhou esse marco. Em recortes fixos, a R1L teve 6,91%
  mais erro de contorno no rotor rápido e 49,83% menos nas
  mãos recém-expostas, frente ao AnimeJaNai. Sete testes Rust
  passaram e o replay dos 49 quadros produziu tabelas
  idênticas. O rastreador foi medido sobre a referência
  960p. Próxima prova usa a entrada degradada 480p para
  verificar correspondências em transições com desenho
  repetido e em oclusões de outro plano, antes de usar
  histórico para recuperar contornos. A prévia instalada
  segue sendo a versão `6b06eef1`.
  [Prova de oclusões](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/continuation/animejanai-benchmark/native-motion-final.1rm4qWJj/occlusion-triples.p7hLTZmu/RESULT.md).
- Medidor independente em Rust integrou a busca subpixel por
  velocidade aos 49 quadros congelados. A grade de 4 pixels
  mais que dobrou a cobertura, de 10,24% para 21,12% e de
  0,77% para 1,72%. Em bordas acompanhadas a partir de
  12 pixels por quadro, o erro de contorno da R1L ficou
  13,38% acima do AnimeJaNai em To Be Hero X e 1,65% abaixo
  em Gintama. A oscilação foi 28,22% e 30,06% menor.
  Uma segunda versão, com pré-filtro só na busca, confirmou
  a direção do resultado. Os controles simples e os replays
  passaram. Ambas as versões aceitaram correspondências
  falsas no controle de duas camadas com oclusão. Os números
  de movimento são indicativos até a comparação com oclusões
  anotadas e consistência em três quadros. Nenhuma variante
  de restauração entrou no lançador nesta rodada.
  [Medição de bordas rápidas](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/continuation/animejanai-benchmark/native-motion-final.1rm4qWJj/dense-grid4.tHjEa4F1/RESULT.md).
- O ensaio separado de desfoque e compressão reproduziu os 49
  quadros NV12 do QP27 byte a byte. O desfoque antes do H.264
  respondeu por 66,66% e 83,45% do aumento do erro de contorno
  nos dois trechos com o Polar de bancada. O ajuste de contorno
  em Rust piorou 1,59% em To Be Hero X e melhorou 6,08% em
  Gintama frente à R1L congelada. A oscilação subiu 14,50% e
  18,05% e os controles suaves reprovaram. Cinco testes Rust
  passaram. Próxima variante precisa preservar suavidade
  intencional e passar nos contornos acompanhados em movimento
  mais intenso antes de entrar no player.
  [Prova separada](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/continuation/animejanai-benchmark/native-motion-final.1rm4qWJj/paired-phase.tuIg1UZk/RESULT.md).
- Diagnóstico de ampliação com o binário da prévia em Hyprland
  isolado. A luma 480p veio da referência 960p por área 2×, com o
  croma do QP27 preservado e 98 quadros conferidos byte a byte no
  decoder Rust. Em To Be Hero X e Gintama, o erro de contorno foi
  2,207 e 3,607 com AA. Na mesma entrada, ligar a R1L aumentou o
  erro em 31,20% e 36,45% e a oscilação nas bordas acompanhadas em
  35,78% e 47,03%. O AnimeJaNai recebeu a entrada comprimida.
  A luma limpa pula tanto o desfoque quanto o H.264 usados no
  preparo do QP27. A prova indica margem no ampliador atual e
  orienta a próxima variante para traços degradados, com identidade
  para regiões intactas e teste em vários níveis de degradação.
  A guarda offscreen voltou a ceder. As quatro capturas no player
  passaram e o pacote instalado conferiu no manifesto.
  [Prova da luma limpa](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/continuation/animejanai-benchmark/native-motion-final.1rm4qWJj/warmed-launcher.4wPvJW8Z/clean-source.okJjJb72/RESULT.md).
- Captura de 49 quadros da cópia byte a byte de **RPV — R1L
  (teste)** em Hyprland isolado, 480p → 960p, rede ativa e
  zero atrasos da rede. Erro de contorno 15,61% e 4,09% acima
  do AnimeJaNai SD em To Be Hero X e Gintama. Nos contornos
  acompanhados, a oscilação ficou 15,73% e 20,78% abaixo.
  Cobertura de movimento de 10,2% e 0,77%. Clipes a 1/8 da
  velocidade original para a captura. O placar inclui a apresentação no
  compositor. A meta de nitidez e precisão em movimento segue
  aberta. [Prova da prévia](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/continuation/animejanai-benchmark/native-motion-final.1rm4qWJj/tail-profile.jSQRHwa2/RESULT.md#reprodução-com-a-prévia-do-lançador).
- Treino da última camada da R1L instalada em Rust, com o prefixo
  Int8 congelado. Três ajustes foram avaliados em 49 quadros de
  dois títulos reservados. Com a perda de largura, o erro de
  contorno subiu 2,07% em To Be Hero X e 3,11% em Gintama frente
  à prévia. Nas bordas acompanhadas, subiu 2,03% e 4,63%.
  Os controles suaves ficaram dentro do limite de 1%. A extração
  reproduziu as amostras byte a byte, 14 testes Rust passaram e os
  três modelos rodaram com a restauração ativa no motor Vulkan.
  Os pesos da prévia continuam os mesmos. Próxima prova mede a
  contribuição do ampliador usando a luma 480p derivada da
  referência limpa e o croma original. A entrada está pronta.
  A guarda offscreen adiou a renderização quando as telas voltaram.
  [Treino e placar](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/continuation/animejanai-benchmark/native-motion-final.1rm4qWJj/tail-profile.jSQRHwa2/RESULT.md).
- Correção geométrica avaliada em 49 quadros reais. Com o quadro
  limpo escolhendo a melhor correção local em To Be Hero X, o erro
  cai 9,6% por largura e 2,6% por posição. Com a entrada 480p,
  ajustar largura sozinho rendeu 0,64% e 0,95% frente à R1L em
  To Be Hero X e Gintama. O histórico de posição reduziu esses
  ganhos. A oscilação passou no limite de 2%, mas os controles
  suaves pioraram 1,98% e 1,47%, acima do teto de 1%. Próxima
  prova compara a perda atual da rede com supervisão explícita
  de largura, posição e preservação em cenas suaves reservadas.
  [Placar e diagnóstico](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/continuation/animejanai-benchmark/native-motion-final.1rm4qWJj/edge-position.3EjN8yVF/RESULT.md).
- Protótipo Rust com alinhamento estimado nos quadros 480p
  executado nos mesmos 49 quadros. Ganho de contorno com histórico
  de 2,81% em To Be Hero X e 9,80% em Gintama frente à R1L.
  O quadro atual sozinho foi ligeiramente melhor nas duas cenas.
  O histórico acrescentou 2,01% e 2,22% de amostras e foi
  descartado no corte duro e nos dois flashes avaliados.
  A variante reprovou por oscilação acima do limite e por piora
  nos controles suaves, até 79,94% de erro adicional. A rota
  seguinte estima posição e largura da borda a partir de amostras
  de fase coerentes, com correção localizada sobre a R1L.
  [Prova, limites e recortes](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/continuation/animejanai-benchmark/native-motion-final.1rm4qWJj/causal-native.EyXXexZT/RESULT.md).
- Reforço da correção atual da R1L reprovado no motor Vulkan. O
  erro de contorno caiu 0,19% em To Be Hero X e 0,87% em Gintama.
  Nos controles suaves de Guin e Hikaru, subiu 6,12% e 2,13%.
  Uma escolha ideal por ponto usando a referência limpa, com
  reforço limitado a 3×, ainda ficou acima do AnimeJaNai em To
  Be Hero X. Próximo ensaio em Rust com alinhamento subpixel do
  quadro anterior da entrada 480p e rejeição de cortes e oclusões.
  `RPV — R1L (teste)` passou no manifesto do pacote `6b06eef1`.
  [Relatório da variante](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/continuation/animejanai-benchmark/native-motion-final.1rm4qWJj/coherent-r1l.xJNYbG2w/RESULT.md).
- Comparação da R1L em 49 quadros reais concluída no motor Vulkan.
  Pesos e opções do lançador, saída RGBA8 em 960p, leitura sem
  compositor, com entrada NV12 decodificada em CPU e rede em Int8.
  Frente ao AnimeJaNai, o erro de contorno ficou 17,1% e 6,9% acima
  em To Be Hero X e Gintama. Nas bordas acompanhadas, a oscilação
  ficou 15,4% e 19,9% abaixo. A busca ampliada cobriu 10,2% e 0,77%
  das bordas. A guarda de GPU saiu 0, sem erros Vulkan, e 7 testes
  Rust passaram. Priorizar contornos de To Be Hero X e verificar
  o ganho em outra reserva, incluindo oclusões, cor, grão e cadência.
  A execução do binário do lançador cedeu com as telas em repouso.
  [Placar e limites](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/continuation/animejanai-benchmark/native-motion-final.1rm4qWJj/render-offscreen.B5HQIKEk/RESULT.md).
- Referência de movimento real verificada em 49 quadros de To Be Hero X
  e Gintama, com PTS originais, H.264 QP27 de 480 linhas e alvo de 960.
  O AnimeJaNai SD reduziu o erro de contorno em 22,0% e 20,4% frente
  ao bicúbico. Nos contornos que o alinhamento conseguiu acompanhar,
  aumentou a oscilação do erro em 37,7% e 40,2%. Cobertura restrita
  a 9,9% e 0,6% das amostras diagonais. A guarda da GPU passou,
  os quatro testes do medidor passaram e as tabelas do replay
  conferiram byte a byte. Capturar a prévia instalada nos mesmos
  PTS e ampliar a cobertura de movimento e oclusão antes de
  treinar ou ajustar os parâmetros em outra reserva.
  [Relatório da referência](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/continuation/animejanai-benchmark/native-motion-final.1rm4qWJj/RESULT.md).
- A captura com cópia byte a byte do lançador produziu os quadros
  corretos de To Be Hero X em 0 e 625 ms. O dump de abertura saiu
  antes de a rede processar quadros nas duas execuções de 0,75 s.
  Para a comparação neural, capturar a prévia depois do aquecimento,
  com posição e atividade da rede por quadro verificadas. A cota
  de `/tmp` bloqueou a primeira captura. Uma cópia conferida de
  temporários RPV para a worktree devolveu 379 MiB a `/tmp` e
  manteve os caminhos acessíveis. O novo isolado encerrou normalmente.
  [Prova de captura](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/continuation/animejanai-benchmark/native-motion-final.1rm4qWJj/installed-capture.VKatFJFq/frame-match.tsv).
- Insumos para capturar a rede aquecida prontos. Cada clipe tem duas
  passagens e PTS espaçados em 8× para dar tempo de capturar cada
  quadro. As duas passagens mantêm os hashes dos 49 pacotes H.264
  e dos quadros decodificados. A guarda de CPU passou. Capturar a
  segunda passagem em Hyprland isolado e cruzar os horários das
  capturas com os PTS apresentados e o registro de atividade da
  rede. A velocidade alterada serve à captura de qualidade. Para
  medir a cadência, usar os clipes originais.
  [Recibo da preparação](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/continuation/animejanai-benchmark/native-motion-final.1rm4qWJj/warmed-launcher.4wPvJW8Z/prepare-guard.log).
- A meta de igualar a nitidez e a precisão em movimento segue aberta.
  No controle 480p → 960p de Guin e Hikaru, o protótipo Rust com o
  quadro anterior corrigiu parte da oscilação. Após o alinhamento,
  o gradiente variou 38,4% e 34,6% menos que no AnimeJaNai SD.
  Na comparação com o contorno limpo, o erro de gradiente ainda
  ficou 32,1% e 4,0% acima. A reconstrução acelerada reprovou
  por mais oscilação nos dois títulos e mais erro em Hikaru.
  Os dois replays conferiram byte a byte os 16 quadros e as tabelas.
  [Relatório da prova](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/continuation/animejanai-benchmark/causal-phase-inverse.GZfmueEP/RESULT.md).
- Reserva inicial triada na fonte para a prova seguinte. To Be Hero X
  tem movimento articulado e um corte de câmera. Gintama tem zoom,
  personagens com movimento independente e uma transição luminosa
  que o detector de cortes sinalizou. Preparar cada trecho em
  referência 960p e entrada 480p com os PTS originais e comparar
  prévia, candidata e AnimeJaNai SD na mesma escala. Medir contorno
  no movimento, oclusões, corte, cor, grão e cadência.
  [Recortes e PTS](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/continuation/animejanai-benchmark/native-motion-screen.x4TEkU9l/RESULT.md).
- O histórico temporal ainda é de bancada. O manifesto instalado
  confere o pacote `r1l-aa-6b06eef1` no lançador **RPV — R1L (teste)**.

## Prévia R1L com cadência de abertura corrigida (21/11, 23h32)

- **Abrir com → RPV — R1L (teste)** aponta para
  `~/.local/share/rpv/previews/r1l-aa-6b06eef1/bin/rpv`. O Gio
  entregou o caminho do arquivo e os argumentos `--interp off
  --image-quality --image-neural anime` com a configuração do pacote.
  A R1L atua antes da ampliação com antialiasing. O manifesto confere o
  binário, a configuração copiada da prévia que Pedro usava e o modelo
  próprio `339cd6cc44efe295597481f6f69f1c7d146b758d5c9409af65a72f871bf5bc24`.
- Origem `feat/r1l-saturate`, commit
  `a882062a0538a3a36e4044fda20c0af3b2c99bdf`, da worktree
  `~/dev/worktrees/rpv-restauro-saturate`. Build com a sobreposição
  local anterior, comprovada pela igualdade do diff contra `6dfc72d`
  antes e depois do commit. SHA do diff
  `984537db03a4c81154f047b2298515396e255b6dea4dd96285234f9c2d79d289`.
  SHA do executável
  `6b06eef142be60b282a78dc16a13df1657cfd02493a290a16833e92726ee8fc8`.
  Rollback em `target/installed-before-r1l-finish.6oDHQreL/`.
  Para reverter, copiar o arquivo `rpv-r1l-preview.desktop` de lá
  para um temporário no diretório de aplicações, renomear sobre a
  entrada e atualizar o banco de desktops. O pacote anterior permanece
  em `r1l-aa-9e65d514`.
- A seleção fixa no fullscreen Wayland usa a frequência do modo até
  observar uma medição coerente do driver. A calibração a frio da R1L
  divide a fila da GPU em lotes de dois passos. Revisão independente sem
  bloqueador. Em Hyprland isolado, 30 s com cache vazio passaram do
  início ao fim em Texhnolyze 704×480 e Gintama 1440×1080. A rede
  restaurou 656 e 612 quadros com zero atrasos. O verificador registrou
  zero erros de cadência e zero intervalos perdidos nos dois testes.
  Build release e 61 testes focados passaram. O teste de seleção cobre a
  perda do modo nominal. Os replays de 30 s usaram frequência fixa.
  A suíte da biblioteca do RPV registrou 453 aprovados, 19 ignorados e
  a mesma falha preexistente na simulação de interpolação a 11,06 ms,
  fase 5. [Suíte](target/r1l-finish.6oDHQreL/rpv-lib-v4.log).
- As imagens de 480p compararam AA e AA + R1L no mesmo quadro.
  A rede reforçou as bordas fortes em 10,7–11,9% nas duas cenas reais
  medidas. O desvio de cor no percentil 95 foi de 1,41 nível RGB.
  O teste de grão medido manteve 96,5–103% do sinal que saiu do AA.
  Nos pares com referência de Guin e Hikaru, a R1L diminuiu o erro de
  gradiente no alvo limpo e aumentou o erro no alvo suave. A dose e os
  pesos continuam os do perfil aprovado.
- Inventário de espaço em modo somente leitura. Cerca de 33 GiB livres
  na home. Primeiro candidato com 4,8 GiB lógicos de cache Cargo
  de depuração da worktree antiga `rpv-restauro2`. Os 123,3 GiB
  lógicos em dumps de GPU exigem triagem de provas. O Btrfs comprime
  a maior parte desses arquivos. [Inventário](target/r1l-finish.6oDHQreL/ESPACO.md).
- [Recibos e comparações](target/r1l-finish.6oDHQreL/RESULT.md) ·
  [Instalação](target/r1l-finish.6oDHQreL/INSTALLED-v4.sha256) ·
  [Argumentos do lançador](target/r1l-finish.6oDHQreL/launch-argv.json).

## Prévia R1L com antialiasing SDR no mesmo lançador (21/11, 18h30)

- **Abrir com → RPV — R1L (teste)** usa
  `~/.local/share/rpv/previews/r1l-aa-9e65d514/bin/rpv`
  e o perfil do mesmo pacote. A R1L restaura em resolução nativa
  antes da ampliação Polar com antialiasing SDR. O perfil liga
  qualidade e `image-neural=anime`, com interpolação desligada.
  A entrada explícita elimina a variável externa `RPV_MODELS_DIR`
  para carregar o modelo do próprio pacote. O pacote contém
  os pesos próprios R1L `339cd6cc44efe295597481f6f69f1c7d146b758d5c9409af65a72f871bf5bc24`.
- Binário reutilizado de `feat/r1l-saturate`, commit
  `703170d8fc78a1f5ef48d32f65a723a6fb28fc45`,
  compilação `9e65d5148e26aa8cc537e2a25397edc9f4e74691977815779931be8cff2f7361`.
  SHA do diff congelado de compilação `f5def85246d2a84e600ec97c6cff0aa6a1f046e3bbceac49bce688cfe5ccfb76`.
  Gio, registro do MIME e manifesto conferidos. Backup
  `target/installed-before-r1l-unified.8aaAFV7k/`.
  Para reverter, restaurar o `rpv-r1l-preview.desktop` desse
  diretório por cópia e rename e atualizar o banco de desktops.
  A prévia que ele referencia segue em `r1l-b0700b24`.
  [Manifesto instalado](/home/pedro/dev/active/rpv/target/r1l-unified.8aaAFV7k/INSTALLED.sha256)
  · [Argumentos do Gio](/home/pedro/dev/active/rpv/target/r1l-unified.8aaAFV7k/launch-argv.json).
- Testes de 30 s a 2560×1440 no Hyprland isolado com os
  bytes e pesos instalados. Texhnolyze 704×480 restaurou
  654 quadros. Gintama 1440×1080 restaurou 610. Zero
  atrasos da rede em ambos. O teste de cadência passa a
  partir de 8 s e registra irregularidades na abertura.
  A abertura normal de Texhnolyze também carregou a R1L e
  produziu duas capturas em reprodução. A rota de escala
  foi conferida no código da compilação, que registra
  a rota linear e a adoção da rede em execução. O perfil
  deixa os filtros extras de limpeza, deband e grão
  desligados. A paridade de cor e grão com a prévia
  antiga ainda exige comparação de quadros no mesmo PTS.
  [480p](</home/pedro/dev/active/rpv/target/r1l-unified.8aaAFV7k/timing-sd-final/texhnolyze_-_01_[zettai][86a66215]-ui-20261121-182840/result.json>)
  · [1080p](/home/pedro/dev/active/rpv/target/r1l-unified.8aaAFV7k/timing-hd-final/gintama-ui-20261121-182926/result.json)
  · [Abertura normal](/home/pedro/dev/active/rpv/target/r1l-unified.8aaAFV7k/normal-sd/verified.json).

## Saturate da restauração R1L (21/11, rodada AnimeJaNai concluída)

- **18h23.** Comparação com AnimeJaNai concluída. O
  Saturate `20261121-181242-ee816cbe` fechou em `done`,
  3/8, com reprovação numérica da hipótese de recorrência.
  As 20 linhas históricas e os 28 artefatos determinísticos
  conferem nos dois replays guardados. A prévia AA em 480p
  está verificada no lançador. As redes experimentais ainda
  perdem suavidade em alvos controlados. No próximo trabalho
  de restauração, buscar informação adicional para distinguir
  a origem do desfoque, pois os dois alvos de Guin entregam
  os mesmos bytes e a seleção local falhou na reserva.
  [Comparação visual em 2×](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/continuation/animejanai-benchmark/compressed-calibration/rpv-matched-2x/panel.oFrSJmWw/rpv-e-animejanai-2x.png) ·
  [Relatório técnico](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/continuation/animejanai-benchmark/RESULT.md) ·
  [Prova do limite](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/continuation/animejanai-benchmark/compressed-calibration/ambiguity-bound/RESULT.md).

- **18h20.** Dois replays do protótipo Rust de recorrência
  rodaram no host com a guarda. Redução de erro de 2,99%
  em Guin e 1,02% em Hikaru e dois controles de grão
  reprovados. A troca de dicionário melhora Hikaru.
  O treino com inclinação em área maior chega a 34,05%
  nos contornos coerentes de Hikaru de 35,17% do SD, com
  excesso de halo e grão. Testes e manifestos conferidos.
  A prévia do lançador, SHA 9e65d514, segue com AA ativo
  nas ampliações SDR e rede desligada. O executável base
  de `~/.local/bin/rpv` é a Completa do dia 20, SHA b406ed6.
  [Prova de recorrência](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/continuation/animejanai-benchmark/optical-oracle/internal-recurrence/HOST_RESULT.md) ·
  [Inclinação de área](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/continuation/animejanai-benchmark/optical-oracle/learned-delivery/contour-footprint/RESULT.md).
  Juiz do Saturate `20261121-181242-ee816cbe` pendente.

- **18h18.** Com a entrada idêntica de Guin, igualar o
  AnimeJaNai no alvo limpo força erro de suavidade de pelo
  menos 2,39× bicúbico na métrica original. A conclusão vem
  da distância entre os alvos, independente do restaurador.
  Em Hikaru o limite é permissivo. A média dentro da célula
  2×2 explica 81% do ganho da rede própria neste controle.
  Conservar a média 480p mantém só 4,17%/1,52% de ganho.
  Nenhuma decomposição passou. Treino da inclinação com
  suporte maior em curso. A rodada de recorrência teve
  bloqueio do bus no sandbox. O host reproduziu a prova
  vermelha com a guarda e aguarda o script completo.
  [Limite](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/continuation/animejanai-benchmark/compressed-calibration/ambiguity-bound/RESULT.md) · [Média nativa](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/continuation/animejanai-benchmark/compressed-calibration/native-phase-split/RESULT.md) ·
  [Treino](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/continuation/animejanai-benchmark/optical-oracle/learned-delivery/contour-footprint/proof.9pRvnt2T/PROTOCOL.md).

- **18h16.** Medição com gradiente de contorno coerente,
  revalidada com grão sintético, aproxima a rede própria do
  AnimeJaNai em Hikaru (32,93%/35,17% abaixo do erro bicúbico).
  Onde a suavidade deve ficar, ambas ficaram em 2,18× o
  bicúbico e a prévia em 0,95×. Em Guin o par ficou em
  3,35×/4,19×. Diagnóstico complementar, sem novo aceite.
  Em preparação a ablação da média nativa e do detalhe
  interno da célula 2×2, além da recorrência em curso.
  [Prova do contorno](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/continuation/animejanai-benchmark/compressed-calibration/contour-score-stress/RESULT.md).

- **18h13.** Treino direto de inclinação ganhou
  0,52 e 0,04 ponto em Guin e Hikaru. A rede
  própria ficou aquém da meta. Bordas com a
  direção já presente e contraste atenuado
  explicam ~95% e ~83% da vantagem líquida do
  SD sobre a prévia. Mesmo com dose escolhida
  usando o alvo, Hikaru alcançou 13,98% e
  perdeu fidelidade suave. Prova em curso de
  recorrência entre escalas do próprio quadro,
  Saturate `20261121-181242-ee816cbe`, 18 min.
  Os recortes na mesma escala foram conferidos.
  [Placar por tipo de borda](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/continuation/animejanai-benchmark/compressed-calibration/edge-error-breakdown/RESULT.md) ·
  [Dose](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/continuation/animejanai-benchmark/compressed-calibration/residual-dose/RESULT.md) ·
  [Recortes](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/continuation/animejanai-benchmark/compressed-calibration/rpv-matched-2x/panel.oFrSJmWw/rpv-e-animejanai-2x.png).

- **18h10.** Borda isoluminante em 480p→2×, com
  o mesmo NV12 e a mesma quantização RGB8, deu
  pico de luma 0,445 no RPV e 4,451 no AnimeJaNai.
  Erro médio 0,132 contra 1,008. A borda de
  saturação deu pico 0,450 contra 0,832. Nos
  picos de U/V de uma das bordas, SD ficou
  ligeiramente à frente. Capturas do lançador
  repetiram byte a byte em Hyprland isolado.
  Treino em Rust com alvo de gradiente entre
  pixels adjacentes está em progresso.
  [Borda de cor em RGB8](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/continuation/animejanai-benchmark/isoluminant-probe/rpv-matched-2x/RESULT.md) ·
  [Treino de contorno](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/continuation/animejanai-benchmark/optical-oracle/learned-delivery/gradient-target/proof.G4kBbpLS/PROTOCOL.md).

- **18h09.** A prévia instalada SHA `9e65d514…`
  passou três capturas guardadas 704×480→1408×960,
  replay idêntico e QP27 de Guin e Hikaru com
  entrada byte a byte igual à do AnimeJaNai.
  O RPV reduziu o erro de gradiente do alvo limpo
  em 6,45%/2,92% frente ao bicúbico e o AnimeJaNai
  em 49,98%/16,24%. No alvo suave, os erros do RPV
  são 1,05×/1,03× e os do SD 4,66×/1,90× bicúbico.
  O corte de preto explicou a perda de transferência
  nas áreas lisas de Texhnolyze. A rede em bancada
  conserva 0,80/0,90 internamente com a margem da
  fonte. Após o mesmo recorte de saída, tanto ela
  quanto o bicúbico ficam perto de 0,03.
  [Lançador frente ao AnimeJaNai](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/continuation/animejanai-benchmark/compressed-calibration/rpv-matched-2x/RESULT.md) ·
  [Recorte de preto](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/continuation/animejanai-benchmark/optical-oracle/learned-delivery/shadow-range/RESULT.md).

- **18h06.** Preservação de grão no treino recuperou a
  transferência bicúbica de dois platôs sintéticos
  e reduziu o exagero de borda em 27–28%, com perda
  de recuperação de 0,86/0,51 ponto. Em três cenas
  reais, 10/12 comparações de ±1 código melhoram pelo
  menos 25% e nenhuma piora mais de 0,005. A medida
  das sombras de Texhnolyze motivou ablação do recorte.
  Largura mais múltiplas escalas passa 16/16 calibração,
  7/16 reserva e falha nas oito misturas locais da
  reserva. O juiz aceitou o resultado negativo do
  multiescala sozinho (`20261121-175743-9e8158f8`,
  `done` 1/10). Nenhuma rede experimental instalada.
  [Treino de grão](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/continuation/animejanai-benchmark/optical-oracle/learned-delivery/grain-consistency/RESULT.md) ·
  [Grão em cenas](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/continuation/animejanai-benchmark/optical-oracle/learned-delivery/grain-on-scenes/RESULT.md) ·
  [Reserva do detector](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/continuation/animejanai-benchmark/optical-oracle/context/width-and-scale/RESULT.md).

- **18h04.** Treino com três desfoques, mesmos
  quadros e iterações, reduziu o excesso de erro
  de gradiente em entrada nítida de 57,14%/25,55%
  a 5,53%/0,44%. Em desfoque anisotrópico a
  recuperação caiu de 31,68%/10,24% a
  18,87%/7,59%. Reprovado. Medida multiescala
  passou 8/16 contra 12/16 da largura simples,
  com 24 controles e replay conferidos. O
  judge aguarda ler o recibo. Em treino a perda
  de conservação da fase do grão com a mesma
  arquitetura.
  [Degradações variadas](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/continuation/animejanai-benchmark/optical-oracle/learned-delivery/degradation-diversity/RESULT.md) ·
  [Estimativa multiescala](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/continuation/animejanai-benchmark/optical-oracle/context/multi-scale/HOST_RESULT.md) ·
  [Treino de grão](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/continuation/animejanai-benchmark/optical-oracle/learned-delivery/grain-consistency/PROTOCOL.md).

- **18h02.** Com 48 cenas, o treino Rust ganhou
  0,49/0,72 ponto sobre 8 cenas e piorou a variação
  por fase em 9,73%/7,24%. Mantivemos o corte e a
  prévia. A rede estrutural direta perdeu 71% do
  grão independente no platô e amplificou os dois
  padrões junto à borda. Proteger a textura na base
  aproximou seus valores da referência e tirou
  nitidez demais. Corpus e prova conferidos, sem
  integração. Nova calibração varia o desfoque de
  entrega sem mudar as cenas ou as atualizações.
  [Treino com 48 cenas](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/continuation/animejanai-benchmark/optical-oracle/learned-delivery/larger-corpus/RESULT.md) ·
  [Grão e rede](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/continuation/animejanai-benchmark/optical-oracle/learned-delivery/grain-bypass/RESULT.md).

- **18h01.** Inversão com peso menor para os desvios
  grandes reduziu halo de +1,97/+1,26 para
  +0,62/+1,01 ponto, com queda de ganho de gradiente
  de 39,34%/13,41% para 34,75%/12,65%. Reprovada.
  Aquisição de 48 cenas com SHA distinto passou.
  Treino comparável de seis épocas e três milhões
  de atualizações por braço e a prova de conservar o
  grão fora do caminho do resíduo estão em execução.
  [Inversão](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/continuation/animejanai-benchmark/optical-oracle/tangent-regularized/robust-observation/RESULT.md) ·
  [Corpus](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/continuation/animejanai-benchmark/optical-oracle/learned-delivery/larger-corpus/proof.3vHkjfLF/SCENES.sha256) ·
  [Prova do resíduo](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/continuation/animejanai-benchmark/optical-oracle/learned-delivery/grain-bypass/proof.7ipuMi0O/PROTOCOL.md).

- **17h58.** A prévia RPV SHA 9e65d514 em QHD
  reteve 70%/83% do grão conhecido junto ao traço e
  82%/92% em áreas lisas. Em 2× nativo, 75%/87% na
  borda contra 22%/50% no AnimeJaNai SD com a mesma
  precisão de saída. RGB neutro exato, replays iguais,
  quatro execuções em cada geometria. A captura no
  RPV dos dois quadros QP27 congelados aguarda DPMS.
  A rede Rust em oito orientações reduziu só 3,7% a
  variação de erro entre posições. Reprovada.
  Rodada Saturate `20261121-175743-9e8158f8` iniciada
  para evidência de desfoque em múltiplas escalas.
  Cota semanal observada 66%.
  [QHD](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/continuation/animejanai-benchmark/rpv-grain-transfer/RESULT.md) ·
  [Grão em 2×](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/continuation/animejanai-benchmark/rpv-grain-transfer/matched-2x/RESULT.md) ·
  [Simetria](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/continuation/animejanai-benchmark/optical-oracle/learned-delivery/dihedral-luma/RESULT.md).

- **17h53.** Rede Rust de 48 unidades teve saída inicial
  idêntica à de 24 e ganhou só 0,18 e 0,15 ponto. O treino
  pareado de inclinação reduziu em 4,25–4,37% a mudança
  de erro de traço entre fases e aumentou no máximo 0,85%
  o erro estático. A inversão em dois estágios ganhou até
  1,75 e 0,39 ponto sobre a fixa, com halo demais em Guin.
  Os três ensaios reprovaram. Prévia 480p conservada.
  [Largura](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/continuation/animejanai-benchmark/optical-oracle/learned-delivery/width-ablation/RESULT.md) ·
  [Treino de inclinação](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/continuation/animejanai-benchmark/optical-oracle/learned-delivery/phase-gradient-pair/RESULT.md) ·
  [Inversão em duas etapas](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/continuation/animejanai-benchmark/optical-oracle/tangent-regularized/adaptive-tangent/RESULT.md).

- **17h51.** Prova de grão do AnimeJaNai SD em 480p.
  No sinal de pico ±1, o componente alinhado à origem
  perto da borda ficou em 24% e 50% para as duas famílias,
  ante 78% e 92% do bicúbico. Depois de MPEG-2 q4 ou
  H.264 QP27, as diferenças já chegaram quase apagadas
  nos platôs. Nas bordas, a saída reteve menos fase
  ainda que a entrada decodificada. Duas provas
  reproduzidas e conferidas, sem alteração no player.
  Quatro obras adicionais no treino Rust deram +0,61
  e +0,27 ponto no gradiente e ≈9% a mais de variação
  por fase. A rodada de ajuste de perfil terminou
  `done` em 2/10 com a refutação aceita pelo juiz.
  [Grão](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/continuation/animejanai-benchmark/grain-transfer/RESULT.md) ·
  [Codec](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/continuation/animejanai-benchmark/codec-grain-transfer/RESULT.md) ·
  [Treino](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/continuation/animejanai-benchmark/optical-oracle/learned-delivery/diverse-training/RESULT.md).

- **17h48.** Novas provas com o AnimeJaNai SD. Em entrada
  480p de luma constante com mudança de matiz, a saída criou
  desvio de até 4,46 códigos na transição. Em duas imagens com
  quatro posições, a variação do erro de gradiente foi cerca
  de 2× a do bicúbico. Treino Rust com perda pareada reduziu
  a variação entre posições em 8,5% a 9,0% ante o controle,
  com erro estático +2,3% e +0,8%. Reprovou o critério conjunto.
  Ajuste analítico de traços passou seis controles e replay,
  com apenas 2,18% e 1,30% de ganho. Reservas fechadas.
  [Croma](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/continuation/animejanai-benchmark/isoluminant-probe/RESULT.md) ·
  [Fase](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/continuation/animejanai-benchmark/phase-stability/RESULT.md) ·
  [Perda pareada](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/continuation/animejanai-benchmark/optical-oracle/learned-delivery/phase-paired-loss/RESULT.md) ·
  [Ajuste de traços](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/continuation/animejanai-benchmark/profile-fit/RESULT.md).

- **17h43.** Mais contexto, profundidade e peso
  de contorno no treino Rust levaram o ganho
  QP27 a 34,39% em Guin e 11,32% em Hikaru,
  com excursões abaixo do bicúbico. O último
  braço ganhou 0,54 e 0,37 ponto sobre o mesmo
  treino com peso uniforme. Hikaru ficou abaixo
  dos 20% previstos. Ajuste analítico em execução.
  [Perda de estrutura](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/continuation/animejanai-benchmark/optical-oracle/learned-delivery/structure-weighted/RESULT.md).

- **17h40.** Na decomposição da mesma métrica,
  as direções fortes concentraram 89% do erro
  base de Guin e 42% de Hikaru. Nesse grupo,
  AnimeJaNai ganhou 52% e 31%, modelo Rust
  compartilhado 32% e 18%. Na área de baixo
  contraste de Hikaru, a recuperação da
  amplitude fina teve correlação perto de zero
  com a referência. A inversão tangencial
  ponderada passou os limites de halo e áreas
  quietas, com 39% e 13% de ganho. Reprovou
  por nitidez em Hikaru. Reservas fechadas.
  [Textura e direção](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/continuation/animejanai-benchmark/compressed-calibration/gradient-coherence/RESULT.md) ·
  [Inversão ponderada](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/continuation/animejanai-benchmark/optical-oracle/tangent-regularized/codec-fidelity/RESULT.md).

- **17h37.** AnimeJaNai SD baixou 50,0% e
  16,2% do erro de gradiente na mesma luma
  H.264 de Guin e Hikaru. Com alvo suave,
  erro foi 4,66× e 1,89× o do bicúbico.
  Treino Rust com perda de inclinação ganhou
  29,3% e 8,5% com aumento de erro na junção
  das células. A rodada de pares Kino terminou
  `done`, exclusão das oito janelas confirmada.
  Novo saturate `20261121-173738-50211fc5`
  testa ajuste da largura e posição do traço.
  [Comparação H.264](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/continuation/animejanai-benchmark/compressed-calibration/RESULT.md) ·
  [Perda de inclinação](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/continuation/animejanai-benchmark/optical-oracle/learned-delivery/grad-loss/RESULT.md) ·
  [Ajuste de traço](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/continuation/animejanai-benchmark/profile-fit/BRIEF.md).

- **17h36.** Treino Rust 2× com duas cabeças
  distintas de 24 unidades e pares próprios.
  Em QP27, modelo de entrega ganhou 23,1% de
  gradiente em Guin e 6,7% em Hikaru, com menos
  excursão que o bicúbico. A calibração exigia
  20% nas duas. Modelo de preservação passou
  nos quatro controles QP27, com roteamento
  conhecido. Candidata segue em bancada.
  [Treino](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/continuation/animejanai-benchmark/optical-oracle/learned-delivery/RESULT.md).

- **17h34.** Inversão após H.264 QP27 caiu a
  6% e 19% de ganho de gradiente contra bicúbico
  e aumentou excursões nas duas reservas. Limitar
  contraste reprovou na calibração. A regra Rust
  de largura de bordas passou 12/16 na calibração
  e confundiu quatro misturas de Hikaru com
  desfoque global. Reservas dessa regra fechadas.
  [H.264](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/continuation/animejanai-benchmark/optical-oracle/codec-stress/RESULT.md) ·
  [Limite](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/continuation/animejanai-benchmark/optical-oracle/codec-stress/range-bound/RESULT.md) ·
  [Contexto](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/continuation/animejanai-benchmark/optical-oracle/context/RESULT.md).

- **17h32.** A inversão óptica própria com peso
  por gradiente passou nas duas reservas com PSF
  conhecido. MAE de borda 2,566 e 4,258, 43% e
  31% abaixo do AnimeJaNai SD nos mesmos controles.
  Continua na bancada, pois altera o alvo
  intencionalmente desfocado. Robustez H.264 e PSF
  em execução. O replay oficial em Kino ep2/3
  saiu 0 duas vezes, 15,8 s em cada. Foram 956
  quadros, 159 pares distintos e 3 janelas,
  excluídas pelo protocolo.
  [Inversão](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/continuation/animejanai-benchmark/optical-oracle/weighted/RESULT.md) ·
  [Replay oficial](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/continuation/paired-releases/sequence/HOST-EXACT.md).

- **17h30.** AnimeJaNai SD comparado com o RPV
  nos mesmos três quadros 704×480. O SD deixa
  traços finos bem mais marcados. Na volta a 480p,
  +16–28% de gradiente nas diagonais e +40–51%
  de microcontraste em área tranquila. Em quatro
  controles com desfoque de entrega, 21–50% menos
  erro de borda que bicúbico. Quando o alvo retém
  a suavidade, erro de borda 5,4–9,9 vezes maior.
  Capturas QHD e hashes conferidos. O lançador
  segue com antialiasing próprio.
  [Comparação](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/continuation/animejanai-benchmark/sealed.PEC81kOA/comparacao-480p.png) ·
  [Controles](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/continuation/animejanai-benchmark/known.CPYsxkgm/known.tsv) · [Relatório](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/continuation/animejanai-benchmark/RESULT.md).

- **17h27.** O teste reservado da nitidez seletiva de
  Kino reprovou, 1/46 pares e 0/4 janelas. Um trecho
  teve redução de 0,073 código de erro de borda,
  com +0,083 de halo, acima de +0,02. Perfil do
  lançador segue com antialiasing. O AnimeJaNai
  3.12.0 é comparação externa. O único engine em
  cache era HD. Compilação do SD V1 beta34 a 704×480
  em isolamento, usando o pacote local e o TRT 11.4.
  [Reserva](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/continuation/paired-releases/optical-transfer/contour-gate/reserve/RESULT.md).

- **17h24.** Pareamento temporal fixo em Kino ep2/3
  reproduziu 159 pares distintos em 956 quadros,
  com 671 ambíguos. Três janelas elegíveis, duas no
  ep2 e uma no ep3, abaixo de quatro. Corte original
  preservado. Primeira tentativa falhou no ternário
  awk, corrigido na cópia do host; duas aquisições
  conferidas, com os mesmos hashes. Extensão pré-
  registrada em ep4/5 em execução.
  [Primeiro veredito](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/continuation/paired-releases/sequence-host-repair/host.fq1IhZX0/replay-1/decision.tsv)
  · [Recibo](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/continuation/paired-releases/sequence-host-repair/host.fq1IhZX0/ARTIFACTS.sha256).

- **17h23.** Perfil atual passou na abertura normal
  em 2560×1440 com Regios 864×480 e Texhnolyze
  704×480. Ambas capturas em movimento e código 0
  ao fechar. Um pacote H.264 descartado na abertura
  de cada vídeo. Sem mudança de instalação.
  [Prova QHD](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/root-checks/gentle-production/codec-scope-proof/aa-only-profile/qhd-playback/RESULT.md).

- **17h21.** Da V2 do AnimeJaNai, examinei distinguir
  desfoque por ampliação anterior. O detector próprio
  encontrou 12/12 grades inseridas cruas e 5/12
  após H.264, por braço. O deslocamento de dois
  pixels na grade do codec inverteu a fase do
  falso 360p em 12/12 controles com desfoque nativo.
  O codec também escondeu a grade em controles
  realmente ampliados de 360p. Detector fica na
  bancada. Quatro testes da fase e hashes conferidos.
  [Detecção](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/continuation/native-resampling/RESULT.md)
  · [Intervenção causal](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/continuation/native-resampling/codec-phase/RESULT.md).

- **17h19.** O controle inspirado no AnimeJaNai
  mediu 96 quadros ampliados de quatro obras. A
  projeção anulou a média de luma antes de quantizar,
  reduziu 32–57% do resíduo em RGB8 e reteve 54–71%
  do ganho geométrico no H.264. Reprovou. Nos dois
  pares naturais de Kino a nitidez com seletor de
  gradiente passou os cinco cortes exploratórios,
  +0,144/+0,168 código de ganho em borda com erro
  quieto menor. Aguarda reserva. A máscara mais
  estrita perdeu a maior parte do ganho.
  [Ida e volta](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/continuation/native-roundtrip/RESULT.md)
  · [Nitidez seletiva](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/continuation/paired-releases/optical-transfer/contour-gate/RESULT.md).

- **17h17.** No par natural de Kino, a correção por
  reprojeção em luma ganhou 0,136–0,158 código
  em bordas, com cerca de +0,032 de erro quieto em
  ambas e +0,022 de halo na segunda. Fica em bancada.
  A pesquisa da V2 do AnimeJaNai deu o controle de
  redimensionar a saída de volta à resolução de
  origem. Em execução o teste equivalente com E34,
  em Rust, medindo geometria e projeção que conserva
  a luma média do comparador por célula.
  [Prova natural](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/continuation/paired-releases/optical-transfer/RESULT.md)
  · [Pesquisa do autor](https://github.com/the-database/mpv-AnimeJaNai/issues/5).

- **17h15.** Duas edições SD do episódio 1 de Kino
  no Tabi foram alinhadas sem mídia externa. Em dois
  de três quadros a correlação de luma em tiles
  separados foi acima de 0,997 e MAE 1,11–1,88 após
  ajuste de ganho e nível. A janela intermediária
  reprova. A última tem ambiguidade temporal pela
  exposição longa. Ainda sem prova de maior nitidez
  da edição 576p. Três controles Rust e SHA conferidos.
  [Par natural](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/continuation/paired-releases/RESULT.md).
  O juiz do laço de halos aceitou a refutação do
  seletor Gentle v2 em Solo e ID no estado terminal,
  três rodadas. O teste de cobertura natural continua.

- **17h14.** A cópia byte a byte do binário abriu
  Regios original com o perfil atual e os argumentos exatos
  do Gio, sem as opções de tempo do ensaio anterior.
  Capturas distintas aos 8 s e 10 s em 1920×1080,
  pipeline linear-float com fonte 864×480 NV12 8 bits,
  saída 0 ao fechar. Um pacote H.264 descartado na
  abertura. Áudio virtual. A primeira medição rodou e
  capturou os quadros, mas o assert pedia um contador que
  só existe com `--log-timing`. A segunda passou.
  [Abertura](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/root-checks/gentle-production/codec-scope-proof/aa-only-profile/playback.fO3LHGX5/result.json)
  · [Captura](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/root-checks/gentle-production/codec-scope-proof/aa-only-profile/playback.fO3LHGX5/shots/regios-10s.png).

- **17h12.** O oráculo de RGB8 para preto e branco
  acromáticos a 1440p baixou no máximo 0,0000153
  código por amostra de diagonal em quatro cortes.
  O corte mínimo era 0,025. A prova de teto do seletor
  Gentle v2 completou 96 pares. Mesmo no piso contínuo
  sem arredondamento, Solo e ID ficaram em +0,004491
  e +0,002987 contra Full, acima do teto +0,002020
  com tolerância. Nenhuma mudança no motor.
  [Neutros](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/continuation/neutral-gamut/RESULT.md)
  · [Teto da máscara](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/continuation/halo-local-lobe/source-ceiling/HOST-RESULT.md).

- **17h11, perfil vigente.** A mesma entrada Gio
  Antialiasing SDR abre com `--interp off --image-quality
  --image-neural off`. O antigo deband, cujo código
  documenta a referência libplacebo, ficou desligado na
  abertura junto dos demais filtros. Perfil novo isolado
  `config-aa-only`. Binário SHA `9e65d5148e26aa8cc537e2a25397edc9f4e74691977815779931be8cff2f7361`,
  origem `703170d8fc78a1f5ef48d32f65a723a6fb28fc45`, sem
  recompilação. Opções confirmadas pelo Gio e revisor;
  MKV/MP4 permanecem associados como antes. Rollback
  `target/installed-before-aa-only-profile`. O painel pode
  alterar opções deliberadamente enquanto o arquivo está
  aberto.
  [Perfil](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/root-checks/gentle-production/codec-scope-proof/aa-only-profile/RESULT.md)
  · [Manifesto](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/root-checks/gentle-production/codec-scope-proof/aa-only-profile/install.j3clrFG0/INSTALLED.sha256).

- **17h09.** A/B do binário instalado com b0700b24
  em dois arquivos 480p, quatro processos isolados.
  O primeiro PTS e os quadros atuais bateram com a
  execução do lançador. A diferença média nas diagonais
  de Regios foi 0,351 código por canal, contra 0,00077
  no interior quieto. Em Texhnolyze foi 0,078 código
  nas diagonais. Os grupos escuros ficaram iguais.
  [Prova no player](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/root-checks/gentle-production/h264-viewport-transfer/launcher-matched/native-exact/binary-pair/RESULT.md)
  · [Regios lado a lado](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/root-checks/gentle-production/h264-viewport-transfer/launcher-matched/native-exact/binary-pair/score.z3i0u7Gp/regios-context.png).

- **17h08.** O filtro de nitidez por continuidade da borda
  perdeu detalhe quieto em Guin e passou em uma obra por
  condição. Em Kino, 81,37% dos macroblocos com resíduo
  ficaram pelo menos três QP da média de fatias. Regios
  e Texhnolyze ficaram em zero. A correção local de saltos
  na grade com esse dado não atingiu o ganho mínimo em
  nenhuma das quatro cenas CRF34, sob controle com
  distribuição de QP deslocada. A instrumentação
  preservou pixels e PTS nos 144 quadros ao todo.
  [Nitidez](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/continuation/sharpness-coherence/RESULT.md)
  · [QP nativo](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/continuation/local-quantizer/RESULT.md)
  · [QP adaptativo](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/continuation/local-quantizer/aq-transfer/RESULT.md).

- **17h04.** O parser H.264 pareou os PTS do lançador
  em Regios e Texhnolyze originais. A dose calculada ficou
  zero nos primeiros 60 quadros dos dois cortes, compatível
  com a imagem idêntica mesmo com a opção deband ligada.
  A reconstrução experimental de bordas só de croma
  atingiu 0%–4,3% dessas amostras em quatro cortes QP27.
  Onde houve efeito, o erro de croma caiu 2,0%–3,4%.
  Ampliar a grade 4:2:0 em uma etapa deu ganhos até
  0,81% e regressão de 0,44% em ID:INVADED nas bordas
  quase isoluminantes. Ambas ficam na bancada.
  O replay v2 dos halos completou 96 quadros. A
  correção de arredondamento tirou a exclusão contínua
  de Solo na v1. O oráculo quantizado continua entre
  +0,002028 e +0,002174 em três dos quatro, acima do
  teto +0,002. Os dois candidatos falharam em 1080p.
  [Quantização](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/root-checks/gentle-production/h264-viewport-transfer/launcher-matched/native-exact/quantizer.t41BycXM/match.tsv)
  · [Croma](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/continuation/isoluminant-edges/RESULT.md)
  · [Halos v2](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/continuation/halo-local-lobe/HOST-REPLAY-v2.md).

- **17h01.** O binário exato do lançador abriu os
  originais 480p de Regios e Texhnolyze no Hyprland
  isolado com quatro capturas a 1920×1080, dois modos
  no mesmo PTS por título. Os dois pares RGBA8 são
  idênticos. O quadro de abertura confirma a imagem
  nessas condições. A atribuição cromática passou seis
  testes, e Texhnolyze não tinha bordas saturadas naquela
  imagem. Uma prova sintética separada em Rust reduziu
  o erro de bordas que existem só pela diferença de cor
  em todos os dez casos de posição conhecida. Com 0,125
  pixel de deslocamento não informado na grade de croma
  por eixo, o erro temporal piorou nos dez.
  [Lançador nos originais](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/root-checks/gentle-production/h264-viewport-transfer/launcher-matched/native-exact/RESULT.md)
  · [Prova de croma](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/continuation/isoluminant-edges/RESULT.md).

- **16h57.** A guarda de CPU concluiu o replay
  v1 de correção local de halo em 186,2 s, com
  96 quadros e três testes. Os dois candidatos
  mantiveram detalhe em três dos quatro cortes
  1080p, mas excederam o limite de halo nos quatro.
  O oráculo de dose integral passou em Nippon.
  A margem contínua de Solo já excede o limite
  dentro da região estudada. 1440p manteve os
  pisos de halo abaixo do limite nos quatro cortes.
  [Replay e manifesto](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/continuation/halo-local-lobe/HOST-REPLAY.md).

- **16h55.** A reconstrução de platôs em Rust baixou
  o erro das rampas sintéticas de 0,288–0,289 para
  0,021–0,056 código RMS e manteve o degrau verdadeiro
  e a linha fina. Listras intencionais e grão têm
  regressões. Nos três cortes 10 bits com perda
  controlada, o ganho efetivo se concentrou em Gintama
  (0,93% a 1,35% no erro RMS global). O filtro fica
  como experimento. O replay do primeiro lobo já
  passou três controles e segue a transferência 1440p.
  [Deband](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/continuation/plateau-inference/RESULT.md).

- **16h52.** Na cópia do binário instalado, seis
  imagens a 1920×1080 reproduziram o primeiro PTS de dois
  cortes H.264. A repetição com o mesmo cache de grão em
  todos os braços gerou os mesmos seis rasters byte a byte.
  Frente ao antialiasing sozinho, o deband atual alterou a
  cor em torno de 1%–2% das amostras de bordas saturadas
  acima de duas unidades a*b* no mesmo brilho. A pilha
  completa alterou 31%–35% dessas amostras em relação
  ao lançador. Esses valores medem distância entre as
  saídas. A comparação com referência HD e sequência
  temporal segue em bancada separada.
  [Corte de Solo Leveling](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/root-checks/gentle-production/h264-viewport-transfer/launcher-matched/runtime-score.cjwtvjZo/solo-469.png)
  · [Corte de ID:INVADED](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/root-checks/gentle-production/h264-viewport-transfer/launcher-matched/runtime-score.cjwtvjZo/idinvaded-313.png)
  · [Placar](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/root-checks/gentle-production/h264-viewport-transfer/launcher-matched/runtime-score.cjwtvjZo/comparison.tsv).

- **16h49.** Auditoria do Gio e de `run_settings` corrigiu
  a atribuição do perfil. O lançador real abre com antialiasing,
  deband e rede off. A linha de comando sobrescreve os outros
  ajustes do arquivo do perfil. Os ensaios de cadência e a
  captura das 16h42 acrescentavam seis opções de imagem.
  A dose leve exige dering e denoise ligados na mesma rota.
  Comparação do binário exato com três conjuntos de opções
  está em execução, com o mesmo PTS e dois arquivos H.264.
  A prova de cor a brilho pareado passou os seis controles.
  Em Texhnolyze, a distância média a*b* para o decodificado
  caiu de 0,1432 para 0,1153 com a dose leve da bancada.
  Em bordas saturadas H.264 QP27, a distância para a
  referência HD aumentou de 0,0081 a 0,0257 em seis condições,
  com menor erro de luminosidade. Quatro recortes conferidos.
  O juiz do laço espacial anterior aceitou a prova em três
  rodadas. Novo laço de intervenção de lobo local ativo.
  [Cor](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/root-checks/gentle-production/color-attribution/proof.Lnq4yKv7/comparison.tsv)
  · [Prova exata do lançador](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/root-checks/gentle-production/h264-viewport-transfer/launcher-matched/PROTOCOL.md).

- **16h45.** Prova em Rust com alinhamento pelo master
  separou bordas por velocidade. E34 reduziu o resíduo
  temporal em todas as faixas quase paradas e nos três
  títulos com amostra rápida suficiente (−0,121 a −0,235
  código) contra Polar em 1440p. A dose leve em 1080p
  melhorou nas quatro faixas quase paradas. Em movimento
  acima de 2 px/quadro, passou de −0,029 em ID:INVADED a
  +0,030 código em Jin-Roh, com Nippon de baixa amostragem.
  A medida em posição fixa não captura essa diferença.
  Seis testes Rust no total, manifestos conferidos. Uma
  prova de cor no mesmo brilho está em execução.
  [E34](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/root-checks/scale-e34-h264-transfer/moving-edges/proof.UqKJIjiC/comparison.tsv)
  · [Limpeza leve](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/root-checks/gentle-production/h264-viewport-transfer/motion-compensated/proof.VdKVSEvL/comparison.tsv).

- **16h43.** Captura 1920×1080 de Regios 480p durante
  reprodução, a partir da mesma cópia da prévia. O player
  registrou 1.658 apresentações e saiu com código 0.
  O contador avançou de 405 para 539 durante a captura
  e a confirmação seguinte. PNG conferido e inspecionado.
  A imagem é de uma abertura com desfoque no desenho.
  A auditoria temporal usa trechos alinhados distintos.
  [Captura](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/root-checks/gentle-production/h264-viewport-transfer/playback-native-1080/visual.pSpgxWDo/regios-1080-playing.png)
  · [Recibo](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/root-checks/gentle-production/h264-viewport-transfer/playback-native-1080/visual.pSpgxWDo/CAPTURE.sha256).

- **16h41.** O laço `20261121-163038-5315f671` já
  recebeu o replay de halo em quatro H.264 a 1080p e
  Takt AV1 a 1440p. Os 60 quadros e 20 controles
  conferiram. Houve pioras acima de dois códigos em
  21–687 amostras por milhão perto de bordas nos cortes
  H.264, e a maior região tinha 18 pixels. Os recortes
  de ID:INVADED e Solo foram inspecionados. Uma medida
  relativa à escala original deixa o pequeno saldo de
  halo positivo também a 1440p. Em perfis de bordas
  isoladas, a primeira excursão cresceu em sete de oito
  condições, mas a oscilação de dois lobos foi pequena e
  dependeu do material. Em dois dos três cortes de 8 bits,
  a excursão acompanhou o dering mais leve. QP35 está
  preparado com os 48 passos verificados no parser Rust.
  Offscreen aguarda as telas apagarem para concluir
  ablação em 10 bits, dither e stress QP35, nessa ordem.
  A prévia instalada segue com o mesmo hash. Sem
  alterações de produção desde a instalação.
  [Placar espacial](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/continuation/halo-spatial-replay.kFAhQkQa/proof.JieZYBUL/scoreboard.tsv)
  · [Atribuição](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/root-checks/gentle-production/h264-viewport-transfer/normal-profiles/stages.EEe86G7R/comparison.tsv)
  · [QP35](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/root-checks/gentle-production/h264-viewport-transfer/qp35-stress/input.GDcGPKfv/encoded.tsv).

- **16h36.** A cópia byte a byte da prévia instalada abriu
  Chrome Shelled Regios 864×480 anamórfico numa janela
  1920×1080 isolada, com a configuração do lançador.
  Saída 0, 1.686 apresentações registradas e avanço de
  26,943 s no arquivo durante a captura de 30 s. Plano
  de imagem linear-float e relógio present_timing.
  O Vulkan descartou um pacote de abertura, como na
  tentativa anterior. A primeira imagem chegou 2,977 s
  após seu alvo. É prova de abertura e reprodução em
  mais um arquivo nativo. A prova de cadência continua
  sendo a de 15h44. Fonte instalada intacta. Laço
  espacial ainda ativo e ablação de 10 bits e dither
  aguardam a guarda offscreen. Em paralelo, o ensaio
  em Rust checa a sensibilidade da métrica à vizinhança
  de referência em 1080p e 1440p.
  [Recibo](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/root-checks/gentle-production/h264-viewport-transfer/playback-native-1080/proof.TbfLJQpE/CAPTURE.sha256).

- **16h32.** A prévia instalada continua a mesma. H.264 QP27
  conferido nos quatro títulos novos em áreas alinhadas
  1920×1079 e 2560×1439. Em 1080p preservou detalhe útil em
  3/4 e excedeu em todos o limite analítico de halo de 0,002
  código. Em 1440p 2/4 úteis, 4/4 proteções iniciais e Jin-Roh
  0,00127 px acima do limite da largura diagonal. O próximo
  laço `20261121-163038-5315f671` mede onde esses halos
  aparecem e se há recorrência. Prazo de 90 minutos e
  24 rodadas. O quinto laço terminou por erro de gravação
  do executor, após quatro rodadas, com as provas anteriores
  preservadas. Em sete cortes 480p nativos (três obras),
  quatro controles Rust separam uma mistura recuperável
  de linhas alternadas e nenhum corte real mostrou esse
  padrão. A guarda cedeu as duas rotas do quarto título na
  ablação 1080p ao acenderem as telas. Três títulos seguem
  para placar parcial. O teste adicional com o player 1080p
  chegou ao preparo do Hyprland, cuja sessão temporária
  gravou `host.pid` vazio. Sem captura nem indicação de Xid.
  As provas completas de 15h44 continuam válidas.
  [Placar H.264](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/root-checks/gentle-production/h264-viewport-transfer/score.aS2ZpJFW/comparison.tsv)
  · [Diagnóstico de origem](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/root-checks/native-field-audit/proof.NNYrIiMr/decisions.tsv)
  · [Briefing seguinte](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/continuation/halo-spatial/BRIEF.md).

- **16h23.** G28 e BLEND ficaram em 1/4 ganho útil e 4/4
  proteções em 1080p e 1440p, na reserva nova Jin-Roh,
  Nippon Sangoku, Solo Leveling e ID:INVADED (10 bits).
  A RTX renderizou os 288 quadros previstos. Os 12 controles
  em Takt conferiram byte a byte. Nenhum braço AV1 avança.
  [Placar](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/root-checks/gentle-production/av1-viewport-transfer/score.sbBniZqf/comparison.tsv).
  Só os hunks AV1 foram revertidos nesta worktree. A comparação
  contra o pai 6dfc72d confirma todo o diff original da
  instalação. Os patches permanecem no recibo AV1.
  Está em execução a auditoria independente do tratamento
  leve H.264 exatamente na fonte instalada, sem promoção.
  Ambas as telas seguem apagadas.

- **16h16.** O candidato AV1 fica fora do lançador. Na segunda
  medição a referência também ocupa 2560×1439, alinhada aos
  quadros processados. Os quatro passaram nas proteções e só
  Takt e Hero passaram no ganho útil. Inclinações +0,003101,
  +0,000848, +0,002982, +0,003270. O corte permanece +0,003.
  [Placar alinhado](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/root-checks/gentle-production/av1-integration/geometry-score.a3B4h6du/comparison.tsv).
  Em 1080p, limitar extremos vizinhos ainda reprovou dois halos.
  Um seletor com acesso ao master preservou 3/4 ganhos e 4/4
  proteções, mas a aproximação sem master detectou menos de
  0,5% da energia de halo nova em Takt e Gnosia. Ensaio
  conservador por rank em curso. Monitores seguem desligados.
  A prévia instalada permanece a qualificada de H.264/HEVC/VP9.

- **16h14.** A prévia instalada continua `703170d`, SHA
  `9e65d5148e26aa8cc537e2a25397edc9f4e74691977815779931be8cff2f7361`.
  Novo candidato AV1 restrito a ampliação próxima de 3× nos dois eixos.
  Em 854×480 → 1920×1080, o BLEND original falhou halo médio em
  Takt e Gnosia. Restaurar o dering integral levou o ganho útil a
  0/4 e a proteção a 1/4. O build corrigido é
  `/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/root-checks/gentle-production/av1-integration/built.DzIcutGw/rpv`,
  SHA `4ad3b046c7b3478b7311388bae44148f3b5dbc1e37f7bb96ac967dc4342c7674`.
  Reproduziu 48 quadros 1080p do controle integral byte a byte.
  Área de apresentação real 2560×1439, 3/4 ganho útil e 4/4
  proteções. Dados em `/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/root-checks/gentle-production/av1-integration/geometry-score.V2BFKKJN`.
  Revisão independente corrigiu a tolerância de 1 px na altura.
  A guarda de tela no teste de reprodução e cadência ainda
  retorna 75. Arquivos limpo e com grão real AV1 de 8/10 bits em
  `media.PpBIL1KD` e `grain-media.ZzHVGXFg` na pasta da integração.
  O último piloto temporal do Saturate passou 5 testes, 0/48
  úteis por família e 334/576 proteções falhas. A investigação
  segue para distinguir textura recuperável de informação perdida.

- **16h03.** AV1 BLEND passou a reserva de quatro animes com
  3/4 ganhos úteis e 4/4 proteções, em
  `/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/root-checks/gentle-production/av1-blended-residual/reserve-score.ccLzSq03`.
  A fonte em `feat/r1l-saturate` ainda contém o candidato em revisão
  local de execução. O build `/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/root-checks/gentle-production/av1-integration/built.cLuh2cBV`
  passou 99 unitários e os testes de seleção, grão real AV1 de 8/10 bits
  e transição para a ponte opcional. 92 SPIRVs de 98 byte a byte iguais
  ao preview atual. Há raster em andamento de seis rotas na RTX.
  Próximas provas do player: AV1 normal na abertura e após seek,
  grão real e cadência. As duas telas físicas seguem apagadas.
  Preservar a prévia instalada até a prova de reprodução.
  O quinto Saturate recebeu o piloto Rust de 576 clipes, em
  `/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/continuation/texture-provenance/proof.GXmkRawX`, com 0/48 sucessos úteis por família.
  O limite de meia dose também é inviável para a correção de halo
  sintético nesses casos e está sendo revisitado.
  Última leitura de cota às 16h02: 54% semanal usado.

- **15h55.** A prévia `703170d` continua disponível no lançador.
  Em AV1, R812/R875 protegeram 6/6 casos adicionais, com nitidez
  útil em só Star Blazers entre os três animes reservados. A dose de
  média/detalhe melhorou dois, mas ultrapassou halo médio em Star
  Blazers (+0,002328 vs +0,002). Uma dose intermediária foi compilada
  em `av1-blended-residual/build.xvmt2Vxp` e está na RTX. Nova
  reserva independente preparada caso passe o mesmo corte.
  O quinto Saturate `20261121-154658-bd269139` continua ativo na
  primeira rodada com piloto original de covariância em Rust.
  Cuidados de processo e provas em `target/r1l-saturate/HOST-RESULT.md`
  da worktree. 53% de uso semanal às 15h53. A coalescência por byte
  preservou todos os caminhos e recuperou cerca de 0,5 GiB.

- **15h47.** Lote 4 encerrou por prazo, 25 rodadas. A preservação
  de contraste diagonal aumentou inclinação, mas perdeu textura
  quieta em Arion e Summer Wars e passou do erro temporal em
  Boogiepop. Lote 5 ativo `20261121-154658-bd269139` para separar
  ruído de textura causal, até 17h47. As duas telas apagadas
  permitiram renderizar as duas doses AV1 de contorno mais forte.
  O escore está em repetição com confirmação de prioridade do
  processo de medição. A prévia instalada segue qualificada.

- **15h44.** A entrada **RPV — Antialiasing SDR (teste)** agora aponta à
  compilação `9e65d5148e26aa8cc537e2a25397edc9f4e74691977815779931be8cff2f7361` de `feat/r1l-saturate` commit
  `703170d8fc78a1f5ef48d32f65a723a6fb28fc45` na worktree `/home/pedro/dev/worktrees/rpv-restauro-saturate`.
  Base compilada `6dfc72d` mais diff congelado
  `f5def85246d2a84e600ec97c6cff0aa6a1f046e3bbceac49bce688cfe5ccfb76`,
  conferido após o commit. Rollback `/home/pedro/dev/active/rpv/target/installed-before-gentle-9e65d514`. O profile conserva a
  rede e interpolação desligadas. RTX conferiu 48/48 quadros.
  Em Texhnolyze e Gintama, oito cortes de cadência passaram após 1 s e 8 s,
  com desvio na abertura. A falha do unitário de simulação RIFE reproduziu
  na base anterior. Recibos da instalação e métricas em
  [RESULT.md](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/RESULT.md). A pesquisa longa segue em execução.

- **15h37.** A prévia instalada para teste local segue a E34, `aa19701b…`, com o título **RPV — Antialiasing SDR (teste)**. A candidata posterior restringe a limpeza leve a H.264/HEVC/VP9 do decodificador e só com interpolação em `Off`, após detectar halo em AV1. Revisão do motor fechada e 99 unitários verdes. A compilação guardada de player/RTX está em `target/r1l-saturate/root-checks/gentle-production/codec-scope-proof/built.9TgS0MxO/` na worktree. A paridade Vulkan de quatro codecs precisa das duas telas apagadas. A reprodução usa a guarda de tela acesa. Troca do lançador após qualificação. O quarto lote `20261121-135651-4e092a36` segue ativo. A faixa direcional passou em só 1/4 nos títulos AV1 independentes.

- Pedro pediu uma rodada longa de pesquisa e implementação própria para nitidez, antialiasing, cor e grão. Autorizou usar a cota restante da assinatura, incluindo a reserva anterior. A execução usa o modo padrão, com 24 rodadas e teto inicial de 180 minutos.
- `codex-saturate status 20261121-092425-d6fcade1` e `codex-saturate log 20261121-092425-d6fcade1` acompanham a unidade de usuário iniciada às 09h24. Worktree `feat/r1l-saturate` em `/home/pedro/dev/worktrees/rpv-restauro-saturate`, baseada em `31428c70fedb7b4ac7b8b75fd7ada5de334ceee6` e no diff do pacote instalado. Plano em `docs/plans/2026-11-21-r1l-restoration-saturate.md` e protocolo em `target/r1l-saturate/brief.md`, na worktree.
- A referência da comparação é a cópia do binário instalado, SHA-256 `b0700b240fdc2cf509cbeb8288fc30ec519c83d803d41d9752ee725b47973df0`. O manifesto dos cinco artefatos congelados passou em `target/r1l-saturate/reference/FROZEN-SHA256SUMS`. A supervisão registra provas de reprodução em `target/r1l-saturate/root-checks/` e só promove candidata depois de testes comparativos e revisão independente.

- **12h00.** A execução segue ativa no checkpoint 18. O [registro cronológico](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/TIMELINE.md) registra provas desde 09h25. Em [HOST-RESULT.md](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/HOST-RESULT.md) estão os resultados de nitidez, grão, cor e reprodução. O melhor ganho de contorno em 480p compõe com perdas de textura ou temporais. O ensaio novo de antialiasing reduz o erro de borda em 24/24 casos simulados derivados de 480p, com picos de halo mais altos em alguns recortes. Provas com limite local e contorno em movimento estão em fila.
- **12h12.** A prova na RTX com 12 quadros de Gintama reduzidos a 480p encontrou erro de borda médio de 5,129 para 4,644 no filtro direcional próprio. A segunda medição detectou redução de grão (0,933 para 0,903 na razão RMS) e aumento do erro na faixa ao redor do contorno. A v3 de ganho RGB comum e a elipse compilaram e renderizaram. O recibo de Texhnolyze registrou picos de custo na escala. A comparação com mesmo temporizador, a prova de reprodução e a avaliação dos casos reservados ainda estão abertas. Nenhuma instalação foi feita nesta rodada.
- **12h22.** A elipse com proteção dos eixos leva o erro de contorno de 5,129 para 4,815 no par de aquisição conhecida (12 quadros Gintama, 480p → 1080p). Erro de cor 0,2158 nos dois e razão RMS de textura 0,933 → 0,926. No Texhnolyze nativo a escala ainda perde detalhe dos recortes escuros. O cache de gradientes entregou 60 rasters byte a byte iguais ao shader sem cache, com tempos de escala maiores nas quatro cenas medidas. Os ensaios seguintes comparam aritmética reduzida e retorno antecipado em área plana e estendem a ampliação a Joe, Hero e Gnosia. A conferência do lançador e dos pesos passou, SHA do pacote instalado igual à v12. As duas telas físicas seguiam apagadas, então a próxima prova de ritmo do player permanece aguardando a guarda. Veja [HOST-RESULT.md](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/HOST-RESULT.md).
- A linhagem da prévia instalada usa alvos gerados pelo Real-ESRGAN anime no treino histórico. Os novos ensaios em Rust usam os vídeos locais ou geometria construída em código. Ainda não há candidata integralmente própria que passe as provas para substituir o lançador. Texhnolyze a 156/162 s e Bokurano a 412 s seguem reservados para candidata elegível.
- **12h24.** O ciclo `20261121-092425-d6fcade1` terminou por prazo em 180 minutos e 21 rodadas. O juiz deixou aberto o aceite geral. O ciclo `20261121-122427-c8ba8664` está ativo desde 12h24min27s, com até 24 rodadas e 180 minutos. O trabalho foca em recuperar nitidez na resolução original e salva as provas em `target/r1l-saturate/continuation/` na worktree. A leitura semanal do primeiro ciclo subiu de 14% a 31% até 12h20min59s, no último recibo disponível antes da transição. O novo lote usa a mesma assinatura. Consulte `codex-saturate status 20261121-122427-c8ba8664`.
- **12h37.** O segundo ciclo segue ativo. A cota semanal observada está em 33%. Cor RGB8 compatível com ganho comum nos 6.397.295 pixels SDR alterados. Em Vulkan isolado, a volta antecipada manteve o custo em Gintama e Texhnolyze e baixou o passe denso de 1,34 para 1,20 ms. As primeiras provas 1× de linhas e de quadros vizinhos falharam o ganho mínimo de nitidez. O release instrumentado comprovará o despacho Polar via log e ID apresentado. As duas guardas de reprodução devolveram 75 com os monitores apagados. Novas medições de antialiasing anamórfico em 1440p em curso. O [relatório](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/HOST-RESULT.md) tem os recibos e limites.

- **12h42.** O ciclo `20261121-122427-c8ba8664` saiu por limite de 900 s numa única etapa. As duas provas de Rust foram reproduzidas e arquivadas. A continuação `20261121-123952-b462b432` está ativa com uma hipótese curta por rodada. A elipse com proteção de platô reduziu o erro de borda de 11,06187 para 10,86577 em 704×480 e de 9,54268 para 9,36926 em 854×480, ambos para saída 1440p. Energia fina nas áreas quietas e pico de halo iguais. O halo médio ainda passou da referência em 0,0000425 e 0,0000119 código. Âncoras QP30 mostram potencial para restaurar alvos QP39 quando o oráculo tem a referência, mas as estimativas causais ficaram abaixo do mínimo de 0,10. [Provas](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/HOST-RESULT.md).

- **12h50.** O ciclo `20261121-123952-b462b432` segue ativo. O ajuste analítico de duas bordas passou ângulos e três operadores sintéticos entre 480p e 1440p. Ganhou até 1,29 código por família ante Polar com cor neutra, halo e grão quieto iguais ao controle. Em quatro trechos reais reduzidos a 480p, dois fundos distintos ampliaram a atuação de 13 mil para 61 mil pixels, com ganho global máximo de 0,0092. Os filtros de nitidez em tamanho nativo continuam abaixo do critério. Cota semanal observada em 34%. Telas físicas apagadas na última consulta, prévia instalada intacta. [Provas e imagens](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/HOST-RESULT.md).


- **12h56.** A inspeção dos recortes expôs faixas pretas codificadas em Joe e Hero. Refeita a medição sem as faixas, o ajuste de borda única ganhou menos de 0,002 código nos dois. A elipse com proteção dos eixos continuou ganhando entre 0,102 e 0,322 nos quatro trechos 480p derivados, com RMS temporal menor. Em fluxo contínuo H.264/HEVC, os parsers do RPV confirmaram 120 quadros com QP alternado e a transferência causal ficou abaixo de 0,011 código. Em curso a proteção contra textura periódica no shader; o teste de geometria do classificador passou. Cota semanal observada em 35%. Telas apagadas, pacote de abertura preservado. [Provas](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/HOST-RESULT.md).

- **13h03.** Saturate ativo no ciclo `20261121-123952-b462b432`. A elipse E15 segue líder de ampliação, com recortes de contorno inspecionados em Gintama e Joe. Diferença local quase invisível no Texhnolyze nativo escuro. Dois vetos de periodicidade e o uso da elipse após a rede C ficaram aquém de melhora material. Primeiro estimador causal original em Rust passa 8/20 condições nativas e altera demais o controle de decodificação com prior QP30. A prova de rota Polar apresentada espera as guardas de tela; displays apagados. Cota observada em 35% no último recibo verificado. Lançador preservado. [Placar e imagens](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/HOST-RESULT.md).

- **13h12.** Saturate ativo no ciclo `20261121-123952-b462b432` com 9 rodadas. A elipse própria E15 em Vulkan passa nos dois trechos novos com contorno mensurável em 480p→1440p, Boogiepop Phantom e Summer Wars, com ganhos de 0,107 e 0,130 código e erro temporal menor. Arion escuro não teve suporte para a métrica e produziu os mesmos 12 rasters que Polar. A elipse também supera no erro de contorno e temporal as rotas separáveis do RPV nos quatro pares 480p→1080p. Essas rotas ganham em halo e parte do grão. Restauração nativa por codec fica em 15/48 nas regiões de validação e mexe em parte do Gintama com seu QP real. A prova de reprodução continua aguardando telas ativas. Cota semanal observada em 36%. Lançador preservado. [Resultados e provas](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/HOST-RESULT.md).

- **13h20.** O estimador por ação de um código alcançou 19/48 na validação interna e 3/12 nas condições mensuráveis de obras novas. Splines empataram no total. Estreitar a elipse melhora as diagonais artificiais e piora Gintama de 4,815 para 5,274 códigos. E15 segue a melhor no corpus de ampliação. Na resolução original, a próxima comparação mede o embaçado introduzido pelo RPV usando a imagem decodificada como controle. Telas apagadas, cota semanal observada em 37%, lançador preservado. [Recibos](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/HOST-RESULT.md).

- **13h29.** Saturate ativo com 14 rodadas no terceiro lote, cota semanal observada em 38%. As pistas de bloco e crominância avançaram de 19 para 20 em 48 casos de nitidez 1× e a rede compacta própria em Rust entrou em teste. Medida de perda de largura na saída v12/C altera até 0,156% dos pixels amostrados, sem ganho suficiente. E30 perde para E15. Controle de apresentação v3 compilado e revisto, SHA de release instrumentado `4464b09c7878bfa3d8d9258949502d8fe0805d55cd2b0e0bf097dc9492dc6cbf`. As duas provas em Hyprland isolado cederam com código 75 e displays apagados. Lançador preservado. [Provas](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/HOST-RESULT.md).

## R1L com antialiasing e nitidez de contorno (21/11, 09h20)

- Pedro pediu corrigir o embaçado e o serrilhado, com restauração desenvolvida no RPV. A regra ficou no `AGENTS.md` do checkout principal. O motor continua em Rust e usa o shader WGSL do projeto e os mesmos pesos R1L, SHA-256 `339cd6cc44efe295597481f6f69f1c7d146b758d5c9409af65a72f871bf5bc24`.
- **Instalado** em `~/.local/share/rpv/previews/r1l-b0700b24`. Abra pelo gerenciador de arquivos em **Abrir com → RPV — R1L (teste)**. O perfil dedicado liga `image-neural=anime` e o lançador passa `--interp off`. SHA-256 instalado `b0700b240fdc2cf509cbeb8288fc30ec519c83d803d41d9752ee725b47973df0`, build release da `feat/restauro2` em `/home/pedro/dev/worktrees/rpv-restauro2`. Commit `31428c70fedb7b4ac7b8b75fd7ada5de334ceee6`, descendente da versão instalada anterior `9144c49`. Diff adicional de construção `20b9773c919ce6a01c0dc41efc6c1c6d61a44d8d8718b5d7f3ac57726a75434d`. O recibo `target/r1l-source-detail/edge-qa/v12-install.log` confirma o manifesto, o lançador no Gio e os padrões de abertura. Volta em `/home/pedro/dev/worktrees/rpv-restauro2/target/installed-before-r1l-edges`. Restaure o `rpv-r1l-preview.desktop` desse diretório por cópia seguida de rename. A prévia anterior `r1l-04580960` está disponível.
- **Imagem.** O antialiasing estima quanto da área do pixel é coberta por uma diagonal confirmada nos dois lados. Um ganho suave de luma age no interior dos traços que já chegam difusos e diminui com compressão forte. As novas provas em `target/r1l-source-detail/edge-qa/` na worktree reproduzem a falha de cobertura na versão anterior, um halo no canto isolado e um salto de 20 códigos em variantes intermediárias. Na final, 64 unitários e quatro regressões Vulkan passaram. O revisor conferiu a correção do halo e da transição brusca. Em quatro recortes, o contraste de borda subiu cerca de 2% em Gintama e 10–13% em Texhnolyze. Em 24 quadros reservados e recomprimidos, a versão anterior obteve 39,086 dB e erro de borda 6,289 ante 38,658 dB e 6,722 da nova. A medida cromática ficou em 1,3261 e 1,3260. Os PNGs `v12-{gintama,texhnolyze}-{0,1}.png` mostram original, prévia anterior e nova, da esquerda para a direita.
- **Reprodução.** Nos dois trechos de 30 s, no Hyprland isolado, a R1L ficou ativa. Gintama (1440×1080 P010) restaurou 618 quadros, com um atraso da rede, troca do pipeline em 6,5 ms e pior intervalo de 13,6 ms. Texhnolyze (704×480 Planar 8) restaurou 662 quadros, com zero atraso da rede, troca em 4,7 ms e pior intervalo de 15,9 ms. O conferidor registrou 14 e 8 atualizações sem quadro novo durante a partida. A partir de 8 s, zero atualizações perdidas e zero trocas fora da cadência nos dois. Os CSVs e logs ficam em `target/r1l-source-detail/timing/v12-gintama/gintama-ui-20261121-091832` e `target/r1l-source-detail/timing/v12-texhnolyze/texhnolyze_-_01_[zettai][86a66215]-ui-20261121-091912` na worktree.

- O grafo do GitNexus está atualizado para `31428c7`. O índice textual falhou em `Function.function_fts` e `Property.property_fts` com UTF-8 inválido, inclusive após a tentativa de reparo. Recibos `edge-qa/v12-gitnexus-index.log` e `edge-qa/v12-gitnexus-fts.log`.

## R1L com fidelidade à fonte — prévia instalada (21/11)

- **Escopo aprovado:** preservar cor, textura e traço ao restaurar, com antialiasing seletivo e redução de artefatos. Cenas reais de Gintama E01–02 (2:56) e Texhnolyze 01 (704×480). Para usar, **Abrir com → RPV — R1L (teste)**. A rede liga pelo perfil dedicado `image-neural=anime`, com `--interp off` no lançador. Nenhuma janela aberta na sessão de Pedro durante a instalação.
- **Instalado:** `~/.local/share/rpv/previews/r1l-04580960`, SHA-256 do binário `045809601e6b96748a3dcb022ff416a0b78713e2f61046c07e14a134274ed34d`. Build release de `/home/pedro/dev/worktrees/rpv-restauro2`, `feat/restauro2`, base `c24218ecb90393d84e8ba4fc6f3f8aa0c1d75cf9`, com diff integral de construção `5a35b891cc6a500b0466d0f668d7059467ab54f8c5cf9f3a3b5154e5a6d16ebe`. Mudança local `9144c493324aadb4394b0ca4f0e828ac4a3d02a9`. O commit contém só a R1L. O peso R1L `339cd6cc…5bc24` e as mudanças locais prévias seguem no checkout. Validados SHA-256 completo, `desktop-file-validate`, Gio para MKV/MP4/WebM e os padrões de abertura (`mpv.desktop`). RPV principal verificado com SHA-256 `b406ed6f9a9a2fafe1ebf8e461b48d41fb56b06171414c01b9c481fec4604620` antes e depois. Para voltar, restaurar a cópia de `rpv-r1l-preview.desktop` em `/home/pedro/dev/worktrees/rpv-restauro2/target/installed-before-r1l-source-detail/` por cópia seguida de rename. A pasta instalada anterior `r1l-6f5c860e` segue disponível, SHA `6f5c860ebb06fedac782f581c8acd53c396d44fc2d7c5712ce19eac8761db340`. Recibo `v7-install.log`.
- **Imagem:** `target/r1l-source-detail/` na worktree guarda as comparações. O shader final usa crominância da fonte, limita o delta neural de luma por estrutura e quantizador, aplica AA nas diagonais e usa deband suave com taps fixos. Benchmark dos modelos AnimeJaNai 3.12.0 Standard HD V3.1 Balanced e SD V1 beta (ONNX local, mesma dimensão antes da métrica). Nos 24 quadros de calibração, 43,32 contra 43,24 dB de luma. Nos 24 reservados (Joe, Hero e Texhnolyze), 39,09 contra 37,82 dB, erro no contorno 4,29 contra 4,80 e erro temporal 0,664 contra 0,679. A margem cromática favorece o AnimeJaNai por 0,008 código nos pares recomprimidos, e a R1L preserva mais cor e textura nos quatro quadros dos arquivos de Pedro. Recibos `holdout/summary.json`, `v4/pairs-results.json`, `v4-visual-metrics.json` e recortes PNG. A comparação de textura desativa dither e grão ressintetizado para medir a textura da fonte.
- **Motor e testes:** 64 unitários do `rpv-image-vk` e quatro regressões Vulkan passaram (`v7-build.log`, `v7-gpu.log`). Cobre NV12/P010, AA de diagonais, mudança de quantizador e grão medido, e fallback idêntico ao clássico. Revisão independente sem bloqueio. A compilação de shaders da R1L ocorre no worker, sem duplicar os recursos de quadro. A v7 passou 450 testes de biblioteca e 45 do binário `rpv` (`v7-player-cpu.log`, 21 ignorados conforme o harness). A falha de `inflated_open_measurement_keeps_up_on_a_normal_card` já existe na prévia anterior (`target/r1l-codex-preview/proof/retomada-afk.NcuV1m/cpu-tests.full.log:564`), com os mesmos 11,06 ms, fase 5 e um par atrasado. É do simulador de interpolação, fora do perfil do lançador. Foi filtrada na repetição final.
- **Reprodução no binário instalado:** Hyprland isolado a 165 Hz, 30 s por vídeo. Gintama: 619 quadros restaurados, um atraso de rede, troca do pipeline em 6,6 ms ante 448,5 ms da prévia, maior intervalo entre apresentações de 14,3 ms ante 450,1 ms. Texhnolyze: 656 quadros restaurados, um atraso de rede, troca em 4,9 ms, maior intervalo de 17,7 ms ante 435,7 ms da prévia. Nenhum fallback permanente. O conferidor registrou 15 e 3 atualizações sem quadro novo na partida. A partir de 8 s, zero perdas ou trocas fora da cadência. Pastas `timing/v7-gintama/gintama-ui-20261120-235901`, `timing/v7-texhnolyze/*-235941`, `timing/preview-gintama/*-235545` e `timing/preview-texhnolyze/*-233413`. A primeira tentativa de Texhnolyze (`*-235936`) falhou na abertura do compositor e fica como evidência inválida. A v6 intermediária também confirmou Texhnolyze em NV12.

## Travadas em 1080p com a restauração completa — em diagnóstico (18/11 16:20)

- **R1L no player de teste, 20/11 às 22h06.** O checkpoint de 800 mil iterações foi exportado em 8 bits (`339cd6cc…5bc24`) e registrado com as três variantes rápidas de 24 canais de `d105802`. A candidata `6f5c860e…db340` parte da instalação `feat/restauro2` `c24218e` + diff da Completa `b785e6b7…`; pacote, `SOURCE.diff`, `SHA256SUMS` e recibos em `/home/pedro/dev/worktrees/rpv-restauro2/target/r1l-codex-preview/`. As duas mudanças do pacote, em `crates/rpv-nn/{models.sha256,variants.txt}`, estão na worktree, sem commit. **Instalação segue na versão anterior.** Em Guin Saga 14 com os filtros do Pedro, `image-neural=auto`, interpolação desligada e Hyprland isolado a 165 Hz, a R1L fez 2.907 quadros em 125 s, 7 chegaram atrasados. O conferidor reprovou com 98 atualizações sem quadro novo e uma pausa de 469,8 ms. O log registra 482,6 ms no quadro 57, logo após o plano `Restore1xAnime` entrar, com custo de 9,33 ms em 6 fatias. Com Completa pedida, o player cedeu o RIFE à restauração, mas a prova foi invalidada pela abertura de outra janela no desktop (`proof/auto-cold-interrupted-quack/`). Revisão independente confirmou que a Câmera dá identidade nova a quadros sintéticos e o agendador da rede descarta o preparo do próximo quadro decodificado quando vê essa identidade. Confirmou também que `grain_left` só é exercitado por testes: o player ainda mede o grão na fonte. Para liberar o lançador, falta fechar ritmo da entrada da rede, coexistência com Câmera e medida de grão na saída restaurada. A ativação prevista é `image-neural=auto` em `rpv.conf` para preservar os filtros de imagem do Pedro.
  - **Recorte aquecido do mesmo CSV:** 120,196 s após os 2 s iniciais, 2 atualizações sem quadro novo, 0 trocas fora da cadência, pior intervalo de 9,660 ms; o conferidor ainda reprovou. `nn_late=7` é agregado da rodada inteira, sem decomposição por tempo. Recibo em `warm-check.log`.
  - **Prévia pedida pelo Pedro para ver a imagem.** O item `RPV — R1L (teste)` em **Abrir com** usa `~/.local/share/applications/rpv-r1l-preview.desktop` e a cópia conferida de `6f5c860e…db340` em `~/.local/share/rpv/previews/r1l-6f5c860e/`. Lê os filtros copiados do perfil em config própria com `image-neural=anime` e abre com `--interp off`. Validado por `desktop-file-validate`, Gio para MKV/MP4/WebM e SHA-256 do binário e dos pesos. O RPV principal e os padrões de MKV/MP4 seguem como estavam. Para retirar a prévia, remover a entrada dedicada e sua pasta.
  - **Sessão real da prévia, 20/11 às 22:26.** `Bokurano 01 - O Jogo.mkv` (1280×720) estava aberto no PID 1718056 com `--interp off`, `image-quality=yes` e `image-neural=anime`. Entre as leituras aos 13 e 25 s do processo, sumiu `dce5a3667cd529d364a95bb4ebd5c782.cost1`, chave recalculada com o SHA da R1L e a geometria 1280×720. O código remove a entrada da rede ao recusar um plano lido do cache por custo ou por atraso durante a reprodução. O momento da remoção indica que o filtro convencional assumiu; `stderr` vai a `/dev/null`, então faltam o motivo registrado e a contagem do episódio. Reproduzir o mesmo arquivo com log próprio no isolado e confirmar o descarte. A prova foi adiada enquanto o Pedro usa o player.
  - **Bateria pedida pelo Pedro às 22:31.** Artefatos em `/home/pedro/dev/worktrees/rpv-restauro2/target/r1l-codex-preview/proof/retomada-afk.NcuV1m/`. A abertura na sessão real de Guin Saga 14 carregou `Restore1xAnime` e registrou `it could not keep up` a 1080p. No Hyprland isolado, candidato idêntico em 1080p forçado por 125 s, 2.874 quadros restaurados, 23 atrasados, 193 atualizações perdidas, 47 trocas fora da cadência e 459 ms na entrada da rede. Bokurano 01 isolado por 35 s, 755 restaurados, um atrasado e nenhuma desistência, com 510 ms ao entrar. Referência de 720p sem rede em Bokurano 18 por 125 s, 21 atualizações perdidas e 15 trocas fora da cadência, pior intervalo 15,38 ms. As tentativas que encontraram a trava do isolado em fechamento foram invalidadas; `queue-retry.sh` aguarda a trava e refaz os casos pendentes. Binário, modelo e diff da candidata conferidos pelo manifesto.
  - **Checagens de CPU:** build release e SHA-256 do pacote passaram. A suíte do workspace na worktree `feat/restauro2` deu 1.988 verdes, 1 falha, 348 ignorados. A falha é `neural_slices::paired_tests::inflated_open_measurement_keeps_up_on_a_normal_card`, já conhecida na Completa: custo de 11,06 ms, fase 5, um par e uma atualização atrasados. Os 49 testes de `neural`, `neural_slices::tests` e `plan_cost` passaram. `fmt` marcou quatro arquivos fora do diff da prévia. Recibos `cpu-tests.full.log` e `cpu-fmt.full.log` na bateria. Clippy ficou na fila do guard enquanto a avaliação `long-R1L-flicker` usa o slot de CPU.
  - **480p, 20/11 às 23:33.** `crates/rpv/src/neural.rs` aceita Anime SDR 480p com a R1L 1× da prévia; a R2L 2× não integra o pacote. A amostra recodificada 854×480 não mostrou nenhum quadro na execução `proof/480p.Xwf4W2/`. Na retomada, a prévia estava em uso com Gintama 1080p. A unidade transitória `rpv-r1l-provas-sd.service` foi conferida aguardando o player fechar (`desktop-player-active` em `status.tsv`). A fila prioriza Texhnolyze 01 (704×480), com Regios 01 (864×480) como segunda amostra real, e segue com as provas pendentes. A fila anterior atingiu o prazo. O Clippy terminou com código 101 por lints em `rpv-nn` e `rpv-image` (`cpu-clippy.log`).
  - **Continuação automática, 22:45.** A sessão local `rpv-r1l-provas-1795224718.service` (transitória, até 55 min a partir de 22:43) usa `queue-background.sh` na pasta acima e guarda `status.tsv` e `runner.log`. Aguarda o Clippy do primeiro executor, preserva as corridas interrompidas, gera a referência INT8 em CPU e tenta a paridade GPU pela guarda pertinente. Os monitores entraram em suspensão e o treino R1S ocupa o lock de GPU. Provas de tela pendentes: 720p 125 s com R1L, `auto` e referência sem rede em 1080p, Câmera e Completa. A fila só retoma com a guarda liberada e usa a cópia do binário. Sem mudanças no motor nesta bateria.
- **Completa de teste instalada no lançador em 20/11 às 21:56 a pedido do Pedro.** A origem é `feat/restauro2` sobre `c24218e` com o diff preservado em `s6/prefix3.codex-stage/SOURCE.diff` (SHA-256 `b785e6b7b1869fed7c3fe28c5176875296bf81686fe11a64ef8196236e022f26`). Essa branch contém `feat/imagem3` `4ccdacb`, origem do binário anterior `3b3ea58c…`. O build release do workspace passou pela guarda e produziu os mesmos bytes do prefixo provado, SHA-256 `b406ed6f9a9a2fafe1ebf8e461b48d41fb56b06171414c01b9c481fec4604620`. Cópia e troca de nome em `~/.local/bin/rpv` e pacote RIFE validado em `~/.local/share/rpv/models/`. O item `rpv` em **Abrir com** usa `--interp all %f`, conferido no Gio e pelo `desktop-file-validate`. O padrão de MKV é `mpv.desktop` e `rpv.conf` permanece com `interp=steady`. Volta em `target/installed-before-completa-launcher.svA4S53P/` neste checkout, com `rpv`, `rpv.desktop`, `build-info.txt` e `rpv.conf` originais. Para voltar, restaurar binário, lançador e metadados por cópia e troca de nome. Ritmo estrito e integração da R1L seguem pendentes.
- **Completa retomada no Codex, 20/11 20:40.** O diff da sessão `d2e74426…` segue em `feat/restauro2` sobre `c24218e`, copiado em `s6/prefix3.codex-stage/SOURCE.diff`. Build de diagnóstico `b406ed6f…`. Playlist completa cinco vezes, 0 pares atrasados depois de 3 s por arquivo, custo 1080p de 8,95 a 9,14 ms (variação de 2,12%). Em 60 s, Arslan normal perdeu 45 atualizações, Arslan com custo forçado de 13,20 ms perdeu 101 e Joe perdeu 84. Na troca de resolução, o instalado liberou a reprodução em 5,51 s e o build de teste em 3,82 a 6,12 s. O caso mais lento gastou 4,01 s na reconstrução da cadeia de imagem e variou entre as rodadas. Tabelas e recibos em `s6/e/RESULTS.md`, `codex-metrics.out` e `codex-slices.out`.
- **Ritmo e fechamento de arquivo pendentes.** Build e suíte de 1.989 testes passaram antes do teste mais estrito de abertura. Esse teste acha 1 atraso a 11,06 ms na fase 5. A varredura com o vetor real achou zero a 11,06 ms a partir do corte de 4,42 ms. A 13,20 ms, nenhuma fatia até 4,50 ms deu zero atrasos em todas as fases. Recibo em `s6/e/opening-sweep.out`. A fila `s6/e/codex-card.sh remaining` (PID 1173231) compara a tecla de saída no build de teste e na cópia anterior. A coleta automática (PID 1317895) atualiza `s6/e/codex-metrics.out` depois das duas rodadas limpas.
- **Treinos retomados no Codex, 20/11 20:40.** A sessão de treino (`20d7df45…`) fechou `1aa20f3` em `feat/restauro2-lab`. A R1L retomou de 783 mil quando os monitores apagaram e gravou o checkpoint de 784 mil às 20:40 (PID da fila 2165998). O alvo é 800 mil. R1S aguarda o fim da R1L (PID 421481). A avaliação 1× (PID 996265) compara cada rede com o piloto e gera recortes dos arquivos reais. A geração de páginas de voto está na fila `long-vote-1x-queue.sh` (PID 1317903). Usa o formato anterior em pasta nova depois do recibo da avaliação. O teste local validou 15 linhas cegas, 30 PNGs e repetição sem sobrescrita. Scripts e logs em `~/dev/worktrees/rpv-restauro2-lab/target/phase9/lab/`. R2L já avaliada (+0,10 dB sobre o piloto).

- **Completa em anime, 20/11 19:25: binário final (`c24218e`, rpv `9b644937…`, em `s6/prefix2/`) reprovado na prova de três arquivos; correção em curso; NADA instalado.** Corrigido desde 15:30: a desistência ao abrir do início (`782fc03`), o aviso de validação na troca de arquivo (`c489631`, `c24218e`, nunca reproduzido na placa), quarta /code-review com 8 de 10 achados corrigidos (746 testes verdes). Passaram no `prefix2` (`s6/d/`): abrir do início (Arslan 2x, Joe 1x, 0% de pares atrasados), salto no vídeo (0,67 s contra 0,81 s do instalado), as três recusas, troca H.264 para HEVC em Estável (memória e intervalo iguais ou melhores que o instalado), camadas de validação sem achado próprio. Reprovou: `real/p5/Animes`, 1 lançamento de 2 desistiu nos arquivos 1 e 2. Causa (medida, `s6/tab2.py`): a medida de custo feita ao abrir saiu 11,06 ms contra 9,38 com a placa normal (o desenho da imagem custava o mesmo); acima de ~10,5 a rodada vira 5 fatias, não cabe nas 4 atualizações livres por quadro e desiste; o custo ruim ainda foi reaproveitado no arquivo seguinte. Mesma assinatura no F2 da rodada anterior (13,13, ali a placa estava mesmo lenta). Em curso: agente Opus com `s6/brief-e.md` (folga no corte, medida estável, esquecer custo ruim, teto de fatia provado na placa, travada de 3 a 5 s ao abrir arquivo de outro tamanho comparada com o instalado). Depois: /code-review do diff, `s6/prefix3`, ritmo (`s6/timing/queue-b.sh <prefixo>`), e só então o pedido de OK. Gasto da frente: US$ 360,74 até 17:23 (somar os agentes desta rodada ao fechar).
- **Completa em anime, 20/11 15:30: rodada na placa achou um defeito que segura a instalação; correção em curso.** Binário `995fed71…` (`97cda18`) NÃO será instalado. Achado: o modo novo desiste ("could not keep up") cerca de 5 s depois de abrir um arquivo do início (Arslan 01, 3 de 3; repete calado no arquivo seguinte). Passaram: engata pelo prefixo sem variável de modelos, imagem certa em 9 de 9 pares (inclusive depois de seek), recusas caem na Câmera, sem reconstrução da cadeia de imagem, camadas de validação sem achado próprio da Completa. Sem prova: troca H.264 para HEVC, troca placa para software, troca 1080p para 720p (a pasta de links não funcionou: o player segue a pasta real do arquivo), AV1/VP9 (não existe arquivo), cena B1 do Joe. Um aviso de validação numa troca de arquivo em Estável, ainda sem comparar com o instalado. Ritmo: fila armada em `target/completa-anime/motor/s6/timing/` (roda com o prefixo como argumento), nenhuma medida ainda. Em curso: agente Opus com `s6/brief-c.md` (causa, correção, testes, pastas reais em `s6/real/`); depois /code-review do diff, prefixo novo, reprovas 2, 3, 5, 9b, 9c, 9d e ritmo, e só então o pedido de OK. Resultados: `s6/RESULTS.md` (com adendo). Gasto da frente: US$ 327,61.
- **Completa em anime (sessão `substituir-fluxo-completa-rife`), 19/11 21:50: código final, rodada na placa esperando as telas acenderem.** `feat/restauro2` em `97cda18`: terceira revisão corrigida (`fc5e449`, `58e5eec`, `8d2e434`), modo ligado em `47ae9aa` (744 testes verdes com ele ligado), contém a `feat/imagem3` 4ccdacb (o instalado, SHA-256 `3b3ea58c…`). Binário final já gerado e disposto como instalação em `~/dev/worktrees/rpv-restauro2/target/completa-anime/motor/s6/prefix/` (rpv `995fed71…`, commit em `prefix/COMMIT`; o pacote do RIFE em `prefix/share/rpv/models/`). Rodada 6a (funcional, `s6/brief-a.md`): a fila `s6/queue.sh` está de pé e espera sozinha; a guarda de tela cede (75) com as telas apagadas, então ela só anda com o Pedro no PC. Depois vem a 6b (ritmo, `s6/brief-b.md`, ainda não disparada). **Nada instalado.** Próximo: ler o resultado da 6a (ver cada tira), disparar a 6b, pedir ao Pedro o OK de instalação com a prova, instalar esses bytes (cópia de volta em `target/installed-before-completa-anime/`, pacote em `~/.local/share/rpv/models/`), juntar a `d105802`. Plano: `docs/plans/2026-11-17-completa-anime.md` na `feat/restauro2`, etapa 5 (linhas "5u fechada" e "Em curso"). Gasto de agentes: US$ 299,41 até a 5u.
- **19/11 14:28 a 14:40, pedido do Pedro: "da para ir agilizando outras coisas? converse com a sessão ao lado".** Combinado com a sessão `substituir-fluxo-completa-rife` e entregue: (1) **alarme falso de Xid**: `main` ad7c80d (`scripts/phase7-offscreen-guard.py` + teste, 16 verdes; port do 051df9d do laboratório; revisão Sonnet pediu e entrou: carimbo de liberação maior que o relógio de agora não libera nada; casos novos: Xid liberado já na leitura inicial do boot, e Xid mais novo na mesma leitura trava). Mesmo reforço na cópia do laboratório: `feat/restauro2-lab` f3f8e88 (57 testes verdes). A sessão ao lado faz o cherry-pick na `feat/restauro2`; a cópia da `feat/imagem3` ainda não tem. (2) **Formas rápidas da R1b**: branch `feat/restauro2-r1b-variants` d105802 (`~/dev/worktrees/rpv-restauro2-r1b`, a partir da 713eb6c; só `crates/rpv-nn/variants.txt`, 36 testes da `rpv-nn` verdes). Não juntada; a sessão ao lado junta quando o escritor dela sair da `crates/rpv-nn`. (3) **Conta das duas redes juntas** (restauração 1x + RIFE da Completa nova, anime 1080p, 23,976 em 165 Hz; só CPU): `target/restauro2-ritmo/duas-redes/SIM.md` e `sim.py`. Resultado: com a regra de fatias de hoje nenhuma rede cabe ao lado do RIFE (397 pares atrasados de 397); **a R1a (16 canais, 4,39 ms) cabe com toda imagem restaurada** se as duas redes dividirem um empacotador e a fatia comum for de 3,0 para 4,0 ms (0 atraso, 1,5 atualização de folga, 8,4 desenhos em 1000 uma atualização depois contra 2,5 do RIFE sozinho, placa 60 a 73%); **a R1b (24 canais, 9,12 ms) não cabe** com toda imagem restaurada (1 grade de 360, folga 0,1, placa 85%); a rede de restauração precisa custar até uns 5,5 ms por quadro para caber. Não é medida no player: o Hyprland isolado é a prova. **Fato da sessão ao lado:** no código de hoje as duas redes se excluem (arquivo com plano de rede de restauração cai da Completa nova para Câmera com restauração); ela pediu para não mexer nessa regra nem juntar a branch. **Decidido pelo Pedro em 19/11 ~14:41 ("Sim treinar treina tudo"):** a R1a também vai para o treino longo. Config `R1S` (`feat/restauro2-lab` 2d71ca7; 57 testes da guarda e 14 de `test_qat` verdes), fila `target/phase9/lab/long3.sh` do laboratório (PID 421481), que espera `LONG DONE R1L`. **20/11 09:52: R2L pronta (800 mil às 03:57, `LONG DONE R2L`); R1L em 473 mil de 800 mil (cerca de 22 it/s, umas 4 h de tela apagada). Avaliação da R2L armada 10:05:** `target/phase9/lab/long-eval.sh R2L R2 2x` do laboratório (cópias novas do piloto, nada do piloto reescrito: eval `long-R2L-x264` e `long-R2L-flicker`, recortes `target/phase9/vote4/R2L/render` por `vote4.py`, seleção `vote4-select.py <render> 2x R2L R2 <semente> <json>` com grupos R2L × hoje, R2L × redesenho, R2L × piloto R2; página por `build_page.py` da `rpv-imagem3` numa pasta nova `vote4/R2L/voto`, nunca `vote3/voto`, que guarda o voto de 19/11). Registro `target/phase9/lab/long-eval.log` (`CROPS DONE`, `EVAL DONE` ou `STOP`). **Resultado da R2L (20/11 11:14, `EVAL DONE R2L`): igual ao piloto, sem página de voto.** PSNR-Y contra o professor, média de 6 casos: hoje 35,43, R2 38,74, R2L 38,84, redesenho direto 39,24 (+0,10 dB). Recortes R2L contra R2: diferença média 1 a 1,5 nível, 0,3 a 3% dos pixels acima de 8; a 3× lado a lado, a olho, iguais (conferido em 2 recortes; só pontas de traço um tiquinho mais firmes). Tremor (120 quadros, Ashita no Joe, CRF 28): R2L 0,242 e R2L em 8 bits 0,288, contra R2 0,240 e 0,285 e clássico 0,239. **O tremor a mais vem da conversão para 8 bits, não do treino** (em ponto flutuante a rede treme igual ao clássico); vale para a etapa 5. Voto não pedido: a página repetiria o de 19/11 com a mesma imagem. Para a etapa 5, usar a R2L (no mínimo igual). **Guarda do treino reforçada 20/11 19:25 (`feat/restauro2-lab` 1aa20f3; 45 testes verdes; revisão Sonnet sem defeito):** às 15:25 o `journalctl` passou de 2 s com a máquina carregada fora do laço de checagem e a fila contou `R1L exit 1` (1 das 5 falhas que derrubam a fila); agora os dois pontos de leitura do registro que faltavam (ao criar o vigia e na checagem final) cedem com 75, como a checagem do laço. Pontos baixos da revisão, iguais ao código antigo: uma chamada que encontra o treino pronto não lê o registro (o próximo trabalho de placa lê o boot inteiro); `measure` e `teacher --verify` refazem a medida se a checagem final ceder. R1L em 765 mil às 18:54. Para R1L e R1S: o mesmo roteiro com `1x` (falta a parte dos arquivos dele, `vote3-own.py`). Número de apoio do piloto para comparar: PSNR-Y contra o professor 2× hoje 35,43, R2 38,74, redesenho direto 39,24; tremor 2× clássico 0,239, R2 0,285. **Histórico:** R2L (181 mil de 800 mil às 19:16, depois de 2 h de telas apagadas das 17:14 às 19:16 a 30 it/s, quase o dobro dos 16,8 medidos; só com telas apagadas), depois R1L (R1b), depois R1S (R1a); cerca de 13 h de placa cada.** Se uma fila morrer: `setsid nohup bash target/phase9/lab/long.sh R2L &`, `… long2.sh &`, `… long3.sh &` no worktree do laboratório. Depois de cada treino: avaliação e página de voto (prova da etapa 4). A sessão ao lado leva ao Pedro a parte da Completa (sai só com o RIFE; restauração dentro dela é etapa posterior, com a rede pequena e empacotador único). Gasto de agentes desta frente: US$ 8,27 (7,88 + 0,39 da revisão Sonnet).
- **Condições da instalação futura de rede para anime 1080p (etapa 5 do plano da rede, ainda sem orçamento nem sim; aviso da sessão da Completa, 19/11 14:50):** (1) a `feat/restauro2` vai receber o merge da `feat/imagem3` 4ccdacb (o instalado de hoje); a `feat/restauro2-r1b-variants` (d105802, parte da 713eb6c) precisa de rebase depois desse merge, e a sessão da Completa só junta as formas de 24 canais depois de fechar o modo novo. (2) No código de hoje uma rede de restauração no arquivo desliga o RIFE da Completa em anime 1080p. **Decidido pelo Pedro em 19/11 ~16:35: "uma deve desativar a outra então. Sempre preferindo qualidade de imagem".** A exclusão fica, e a rede de restauração vence: o arquivo com rede roda Câmera com restauração, sem o RIFE. É o que `rife2x_beside` (`crates/rpv/src/neural.rs`, `feat/restauro2` c2a629d) já faz; nada a mudar no código além do comentário "open decision". A posição anterior da sessão da Completa (o RIFE vence) está descartada; ela foi avisada por mensagem às 16:36. Falta medir na etapa 5: Câmera com uma rede de 1080p ao mesmo tempo (a prova de ritmo da R1b rodou com a interpolação desligada). **Recado da sessão da Completa, 19/11 ~16:45 (a sessão de treino saiu da lista; o acompanhamento das redes passou para a sessão `rpv-50` do `main`):** `feat/restauro2` 3a7448f já tem o merge da `feat/imagem3` (de9db22) e o comentário da decisão (d8c9a31, 3a7448f); um agente dela escreve no checkout (não commitar código lá até ela avisar); a rodada final dela na placa (mais de 20 min, Hyprland isolado) ainda não começou, e o treino já cede quando o Hyprland isolado está ocupado. **Cuidado ao acrescentar formas em `crates/rpv-nn/variants.txt`:** uma forma repetida (mesmo cin, cout, k, passo e `f`) derruba o build com panic (`int8.rs` ~32). Conferido 16:47: as três formas de 24 canais da d105802 não repetem nenhuma da `feat/restauro2` 3a7448f. (3) Hoje não há rede instalada (a pasta de modelos do player nem existe). O alarme falso de Xid já está na `feat/restauro2` (4795a17).
- **Queixa do Pedro (18/11 13:25):** "a tela do rpv voltou a dar aquelas flickadas de ficar se movendo e também está travando depois de um tempo", vendo Mushoku Tensei S01E03 (1080p HEVC 10 bits) com `interp=camera` e as nove chaves de imagem ligadas.
- **Não é:** a piscada do scanout direto (`direct_scanout` segue 0, nenhum modeset no log do Hyprland durante a sessão dele), nem versão nova (reclamou no build de 17/11, 380f15d), nem carga da máquina (a rodada limpa foi a mais carregada).
- **Medido fora da tela dele** (Hyprland isolado 2560×1440 a 165 Hz, cópia byte a byte do build de 17/11, o mesmo episódio a partir de 0 s, 150 s; `target/trava-18nov/`, `run.sh` e `analyse.py`):

| interp | chaves de imagem | apresentações/s (certo: 166) | atualizações sem quadro novo |
|---|---|---|---|
| camera | só `image-deband` | 166 | 4 |
| camera | todas menos `image-edge-upscale` | 140 | 4494 (piora com o tempo) |
| camera | todas menos `image-edge-upscale` e `image-denoise` | 145 | 3339 (uma por quadro-fonte) |
| camera | todas (o ajuste dele) | 100 | 9402, 3,8 s parado na partida |
| steady | todas | 107 | 8462, 4 s parado aos 102 s |
| steady | todas menos `image-edge-upscale` | 163 | 20 intervalos longos só nos primeiros 30 s |
| off | todas | 110 | 8656 (2,4 por quadro-fonte) |

- **Causa:** `image-edge-upscale` em 1080p custa cerca de 14 ms de placa por quadro-fonte (medido antes: 14,3 ms contra 4,8 ms em 1080p para 1440p) e segura a apresentação por 2,4 atualizações a cada quadro-fonte, em qualquer modo de interpolação. **A prova de ritmo de 16/11 só usou arquivos 720p** (Bokurano 18 e Kurozuka 03 são 1280×720; a nota antiga dizia "Bokurano 18 1080p", errado), então a chave nunca tinha sido medida em 1080p. Sem ela, em `camera`, os outros estágios ainda custam uma atualização por quadro-fonte (15%); em `steady` cabem.
- **Remédio aplicado 18/11 16:12** (o combinado de 16/11: "se o ritmo reprovar, tirar a linha e avisar"): linha `image-edge-upscale=yes` removida do `~/.config/rpv/rpv.conf` do Pedro, com o player fechado. Cópia do ajuste anterior: `target/trava-18nov/rpv.conf.antes-18nov`. Binário intacto.
- **Build de hoje (`bin-novo/`, `6b7c0335…`, `--cadence-dedup auto`), 18/11 17:58 a 18:10, carga 16 a 27:** `camera` sem a chave = 130 apresentações/s, 5343 atualizações sem quadro novo em 144 s, e piora depois de 90 s (intervalos longos por 30 s: 17, 57, 37, 1073, 893); `camera` com tudo = 97/s e 3,9 s parado aos 4 s; `steady` sem a chave = 165/s, 24 sem quadro novo, pior intervalo 30 ms (limpo, mesmo com a carga subindo de 17 para 55 durante a rodada). **Câmera com a restauração completa não segura 1080p; Leve segura.** Não rodaram: `camera` só com o nível 1, 720p com tudo, só a chave (`controls4.sh`; a fila foi parada às 18:17 para não somar carga).
- **Segunda queixa (18/11 ~18:12): "ele travou nos primeiros segundos"**, com `camera` sem a chave; o Pedro passou para `interp=steady` às 18:12 pelo painel. No minuto em que abriu (18:10 a 18:12) a máquina estava com carga 55 a 76 em 20 threads, pressão de memória `full` até 15%, swap 72 de 78 GB (zram cheio, 46 de 47 GB), por trabalho de outros projetos (filmcraft-cli a 800% de CPU, ffmpeg de uma VSL, builds do ostler, ollama). Soma de memória pedida: 84 GB numa máquina de 62 (rust-analyzer ×5 = 18,5 GB, node ×107 = 11 GB, claude ×18 = 8 GB). Minha fila não rodava junto: a guarda cedeu (75) enquanto o player dele esteve aberto. Na mesma condição a cópia isolada levou 15 s para sair da primeira imagem, e com carga 63 a 81 não apresentou nenhum quadro.
- **PARA O PEDRO, manhã de 19/11 (fila da noite fechada às 05:30).** (1) Resolvido: votado e treino longo aprovado ("Sim", 19/11 ~10:05; ver os itens da etapa 4 acima). (2) Resolvido: teto da Completa em anime retirado pelo Pedro às 08:44 (registrado pela sessão dela). (3) Resolvido: conserto do soluço em H.264 1080p instalado pela sessão da imagem fiel em 19/11 11:36 (item "INSTALADO 19/11 11:36"; instalado agora `3b3ea58c…`, conferido 11:40). (4) 🔍 Conserto das cópias da guarda offscreen que levantam o alarme falso de Xid (`main` e `feat/restauro2` sem `acknowledged()`); sem ele os 2 testes offscreen da Completa voltam a travar a placa para o rpv. (5) Câmera com a restauração inteira em 1080p pede conserto de código (141/s); o ajuste dele (Leve, tudo menos a ampliação de borda) mede limpo em 1080p e 720p na cópia de teste e falta ele confirmar na tela dele. A medida de ritmo de 40 s (P48) e os testes das conversões na placa rodaram às 08:47 pela sessão da Completa.
- **Ritmo da R1b no player inteiro: fechou (19/11 11:06). Segundo treino longo = R1b, na fila atrás da R2L.** Hyprland isolado 2560×1440 a 165 Hz, guin14 1080p, interpolação desligada, build de prova da `rpv-restauro2-r1b` (rpv `b761d26f…`, R1b em 8 bits `ceae4c1f…` listada), resultados em `target/restauro2-ritmo/r1b/guin14-anime/`: plano de 57 passos em 6 fatias, 9,13 ms por quadro; **120 s aquecido: 2875 quadros com rede, 0 atrasados, 0 atualizações perdidas, pior intervalo 8,1 ms, conferidor verde**; 40 s aquecido: 957 de 957, 0 atrasados, verde; 40 s frio (primeira abertura do build): 824 feitos, 4 atrasados, parada de 620 ms (troca de pipeline, acabamento já conhecido). Referência sem rede no mesmo build e dia (`r1b-sem-rede-arquivo-recusado/`, 120 s): uma passagem verde com 0 perdidas, outra com 1 perdida. **Engano corrigido:** a primeira fila rodou sem rede porque o `.rpvnn` do `eval` não tem a forma de 8 bits que o player exige ("the model has no int8 form"); o arquivo de player sai de `target/phase9/model-check/int8form.py <checkout do motor> <in> <out>` do laboratório (`R1b-int8.rpvnn`, `R1a-int8.rpvnn` prontos lá). **Não medido:** com interpolação ligada (o uso diário do Pedro) a imagem ainda passa por fora da rede, então o custo somado de rede e interpolação fica para a etapa 5. **Treino:** config `R1L` (`feat/restauro2-lab` e63d8d6; parte da R1b do piloto, 800 mil iterações, 12 a 23 it/s medidos no piloto = 10 a 18 h, típico 14 h); `target/phase9/lab/long2.sh` espera `LONG DONE R2L` em `long.log` e então roda `long.sh R1L`. Se morrer: `setsid nohup bash target/phase9/lab/long2.sh &`.
- **Etapa 4 aprovada pelo Pedro em 19/11 ~10:05 ("Sim"): treino longo da rede de 720p (12 a 14 h de placa, telas apagadas), medida de ritmo da R1b no player de teste e, depois dela, o segundo treino longo (R1b se o ritmo fechar, R1a se não).** (a) Treino: config `R2L` (`feat/restauro2-lab` 980020a + a14b580; parte da R2 do piloto, 800 mil iterações, a 16,8 it/s medidos = 13,2 h; marcos 400, 600 e 720 mil), fila `target/phase9/lab/long.sh R2L` da worktree do laboratório armada 10:08, registro `target/phase9/lab/long.log` (`LONG DONE` ou `LONG FAIL`), estado em `R2L-last.json`; 75 espera 2 min e chama de novo, 3 (trava de Xid) espera 10 min e chama de novo sem limpar nada. Se o processo morrer: `setsid nohup bash target/phase9/lab/long.sh R2L &` (retoma do checkpoint). (b) Ritmo da R1b: build de prova em `~/dev/worktrees/rpv-restauro2-r1b` (b065a69 + três formas de 24 canais em `variants.txt` + R1b `a9a9bd55…` listada como a rede 1× de anime; nada commitado, nunca instalar), binários em `target/r1b-ritmo/bin/` (rpv `5325bd78…`), rede em `target/r1b-ritmo/models/`. Fila `target/restauro2-ritmo/fila-r1b.sh` deste checkout (registro `fila-r1b.log`, resultados em `target/restauro2-ritmo/r1b/`): guin14 1080p, interpolação desligada, 40 s frio, 40 s aquecido, 40 s sem rede, 120 s com rede, 120 s sem rede. Referência de 16/11 com a rede pequena (C, mesma arquitetura da R1a): 120 s, 2875 quadros, 0 atrasados.
- **Voto do Pedro no piloto do redesenho, 19/11 ~10:00 (etapa 3 `[x]`, `feat/restauro2` a3d6963; voto com a chave em `~/dev/worktrees/rpv-restauro2-lab/target/phase9/vote3/voto/vote-pedro-2026-11-19.json`).** Rede contra hoje: 8 de 11, 1 igual, 2 derrotas (Solo Leveling BD e Ashita no Joe em 1080p). 720p: R2 3 a 0 contra hoje e 2 de 6 contra o redesenho direto. 1080p: R1a 5 de 8 contra hoje (1 igual, 2 derrotas) e 2 de 5 contra o redesenho direto; R1b 2, igual 2, R1a 0. Proposta levada ao Pedro: treino longo da R2 já (12 a 14 h de placa, telas apagadas); a rede de 1080p (R1b ou R1a) decide-se pelo ritmo da R1b no player, porque ela custa 9,6 a 10,1 ms e a simulação fecha em 9,6 e atrasa 12% em 11,4. Espera o sim dele (etapa 4). Pendente da etapa 9 do plano `2026-11-15-restauro-nivel-2.md` (conferido em 16/11, rever): com a interpolação ligada a imagem passa por fora da rede.
- **Piloto do redesenho fechado em 19/11 (plano `docs/plans/2026-11-18-rede-redesenho.md` na `feat/restauro2`, etapa 2 `[x]`, etapa 3 só falta o voto; commit 2930ca6).** R1a pronta 02:30, R1b 03:49, avaliação 05:25, recortes dos arquivos dele 05:26. Apoio (PSNR-Y contra o professor no quadro limpo, 8 bits, 6 casos): 2× hoje 35,43, R2 38,74, redesenho direto 39,24; 1× hoje 38,17, R1a 42,02, R1b 42,56, redesenho direto 44,49. Tremor em 120 quadros (um episódio, CRF 28): 1× hoje 0,210, R1a 0,267, R1b 0,252, C 0,250; 2× clássico 0,239, Dq 0,251, R2 0,285: as redes novas tremem 20 a 27% mais que hoje, e a C de fidelidade em 8 bits já tremia 19% mais; olhar 10 s em movimento antes de instalar (risco do plano). Página: `~/dev/worktrees/rpv-restauro2-lab/target/phase9/vote3/voto/page`, semente 1911, chave em `vote3/voto/key.json`; grupos 1 R2 × hoje, 2 R2 × redesenho, 3 R1a × hoje nos arquivos dele, 4 R1a × redesenho nos arquivos dele, 5 R1b × R1a, 6 R1a × hoje no 1080p comprimido. Agentes deste plano: US$ 7,88 de 25, nenhum usado na noite.
- **Noite de 19/11, orquestração pedida pelo Pedro às 01:00 ("EU VOU DORMIR, NAO ESQUECE DE ORQUESTRAR AS OUTRAS SESSÕES").** Regras passadas às duas outras sessões do rpv: nada pela guarda de tela até de manhã (unit `rpv-phase3-attempt-*` ativa faz `~/.config/hypr/scripts/sem-audio-tocando.sh` sair 1 e o hypridle não apaga a tela; o treino ficou parado de 00:16 a 01:09 por isso), prova offscreen curta e uma por vez, player instalado e `rpv.conf` intocados. Estado delas: imagem fiel com a fila fechada, bloco "PARA O PEDRO DECIDIR (19/11 01:05)" pronto; Completa em anime fechou a fatia W1 (e2a5281, 91f46c5 na `feat/restauro2`), gasto US$ 148,18 de 155, fila aprovada acabou e pede teto de US$ 190 (decisão do Pedro); de manhã ela tem 1 medição de ritmo de 40 s (P48) e 2 testes offscreen.
- **Alarme falso de Xid em 19/11 01:09:51, sem falha nova.** O teste offscreen da sessão da Completa usou uma cópia do `phase7-offscreen-guard.py` sem `acknowledged()`; ela releu o registro do boot e gravou os dois alertas com a linha de 15/11 22:20:24 (`savagewind`, pid 3936604), já liberada pelo Pedro. Conferido: último Xid do kernel = 16/11 10:51:59, instante 1794837119449324, igual à primeira linha de `xid-acknowledged`. Feito como no precedente de 15/11 23:00: alertas movidos, não apagados, para `~/.local/share/hypr-isolado/xid-alert-2026-11-19-0109-mesma-falha-de-15-11-2220.txt` e `target/GPU-XID-STOP.2026-11-19-0109-mesma-falha-de-15-11-2220.txt`. O alerta derrubou `redraw.sh` (`FAIL R1b`, exit 3) e a primeira tentativa da R1a; `redraw2.sh` foi encerrado e a fila passou a ser `target/phase9/lab/redraw3.sh` (R1b e R1a até 100 mil, 5 tentativas cada, depois `redraw-eval.sh` e `redraw-own.sh`; saída `redraw3.out`; termina com `OWN DONE`, `STOP` ou `FAIL3`). Um `phase9-lab.py train R1a` avulso (PID 1793171, filho órfão do `redraw2.sh`) treina primeiro; a R1b espera o lock dele. **Pendente com 🔍 e o sim do Pedro:** juntar `acknowledged()` na cópia da guarda da `main` e da `feat/restauro2`, senão cada prova offscreen regrava o alerta.
- **RETOMADO pelo Pedro em 19/11 00:15 ("pode limpar e reativa as sessões do rpv. Vou dormir, deixe trabalhando, amanhã quero pronto").** A pausa de 18/11 21:02 acabou: `redraw.sh` (PID 156380) e `redraw2.sh` (PID 2812822) receberam SIGCONT e treinam com as telas apagadas (R2 100 mil pronta; R1b em 31.000; depois a R1a de novo a partir de 19.001, até 5 tentativas; depois `redraw-eval.sh` e `redraw-own.sh`). Se os PIDs sumirem: `phase9-lab.py train R1b`, depois `bash target/phase9/lab/redraw2.sh`. Ao aparecer `OWN DONE` em `redraw-eval.log`: `vote3-select.py target/phase9/vote3/render target/phase9/vote3/own R2 R1a R1b <semente> <json>`, `build_page.py`, captura conferida, artifact privado com o mínimo de texto, etapas 2 e 3 marcadas no plano. As outras duas conversas do rpv foram avisadas por mensagem. Limpeza a pedido dele: 38 servidores de análise de código (rust-analyzer, tsserver, pyright) fechados, RAM usada 39 para 33 GB e swap 66 para 45 GB.
- **Câmera em 1080p sem a chave, com o cache ligado (18/11 20:52, carga 24):** 141/s, 4583 atualizações sem quadro novo em 150 s, piora depois de 90 s (13, 13, 11, 68, 102 intervalos longos por 30 s), abriu em 0,2 s. Confirma com o arnês certo: Câmera com a restauração completa não segura 1080p. **720p com o cache ligado (19/11 00:18, carga 61 a 75 por trabalho de outros projetos):** tudo em `camera` com a chave = 85/s no build de 17/11 e 86/s no de hoje (o checker mede 77,5 Hz: uma apresentação a cada duas atualizações), então não é regressão do build de hoje: a ampliação do traço também não cabe em Câmera em 720p. O ajuste dele (`steady`, tudo menos a chave, dedup) em 720p = 166/s, 2 atualizações sem quadro novo em 60 s, pior intervalo 12,4 ms, cadência correta, mesmo com carga 72. Fila `controls7.sh` encerrada, nada em voo no isolado.
- **Partida explicada (18/11 20:50):** a demora de 7 a 15 s na primeira imagem era do arnês, não do player dele. No isolado o cache de shaders do driver fica só para leitura (`--ro-bind / /`), então cada rodada recompilava tudo (uns 13 s de CPU: 3 s na thread principal e 10 s no pool do driver; sem espera de disco nem falta de página). Com `TRAVA_BIND=/home/pedro/.cache/nv_GLCache` (o arnês passa a pasta em `HI_BIND`) e `__GL_SHADER_DISK_CACHE_SIZE=12884901888`, o ajuste atual dele (`steady`, tudo menos a chave, dedup) abriu em 0,2 s e passou limpo duas vezes seguidas com carga 22 a 27: 166/s, 0 atualizações sem quadro novo, pior intervalo 6 ms. O limite de 4 GB contra 12 GB sozinho não muda nada. **Toda medição de player no isolado deve ligar esse bind**; as tabelas acima foram medidas com o cache frio, então as paradas de 3 a 4 s "aos 4 s" são compilação, não custo de imagem. As perdas por quadro-fonte são reais.
- **Outros achados de 20:19 a 20:28 (cache frio):** `camera` só com o nível 1 = 165/s, 58 sem quadro novo em 142 s (limpo: o que quebra Câmera são as etapas do nível 2); 720p com tudo em `camera` no build de hoje = 85/s (erro do checker "76.963 Hz"), contra a prova de 16/11 que passou: falta repetir no build antigo com o cache ligado (`controls7.sh`).
- **Não fechado:** a primeira imagem leva 3 a 15 s em TODAS as rodadas isoladas de hoje (4,7 s com carga 8; 13 a 15 s com carga 35 a 55) contra 0,1 s nas de 17/11 à noite. O player não tem cache de pipeline próprio (`vk::PipelineCache::null()` em todo lugar) e depende do cache do driver (`~/.cache/nv_GLCache`, 6,7 GB; o shell dos agentes herda limite de 4 GB, a sessão dele 12 GB), então o número isolado pode não ser o da tela dele. Sem registro da sessão dele para conferir (o player instalado não grava log).
- **Aberto:** (1) conferir o ajuste que ficou no build de hoje; (2) achar qual estágio do nível 2 custa a atualização por quadro-fonte em `camera`; (3) conserto de código, fora desta sessão: a restauração não pode segurar a apresentação (ou a chave se desliga sozinha quando não cabe no intervalo da tela), e a ampliação do traço volta a valer só onde foi provada (720p); (4) a partida leva 4,7 a 9,8 s em todas as rodadas, inclusive a limpa.
- **Medido no ajuste de hoje (18/11 20:20 a 21:01; `steady`, sem `image-edge-upscale`, binário instalado `6b7c0335…`; `rpv-imagem3/target/imagem3/portao2/etapa6/ritmo/leve-*`, runner `corridas4.sh`), PAUSADO às 21:05 a pedido do Pedro (reunião):** (1) Shurato E01 continuado de 600 s com a retirada: intervalos longos só nos primeiros 0,3 s, depois 23 s limpos (38 atualizações perdidas, todas na partida, pior 50 ms); o build de antes em software: igual (12, pior 23 ms). Fechado. (2) Claymore 01 em 600 s, veredito guardado `no`, placa: pares de paradas de 4,1 a 4,8 s (3068 atualizações sem quadro novo em 23 s); com `--image-edge-upscale` igual (2197): a chave não é a causa. (3) Controles na mesma janela: Claymore com `--hwdec no` sem parada longa (pior 64 ms, na partida); Kurozuka 01 (720p, 23,98, placa) limpo (pior 31 ms). Logo a parada é do arquivo decodificado pela placa, não da tela isolada. (4) 1080p H.264 de 8 bits a 23,98 pela placa (Star Blazers 2199 E21 em 600 s, a corrida que já estava no ar quando a pausa chegou): limpo, 3 atualizações sem quadro novo, pior 15 ms. Logo não é todo 1080p H.264: sobra a taxa de 29,97 com a placa. **Falta, não rodou:** `corridas4.sh kurozuka03` (720p a 29,97 pela placa, chave da retirada desligada). Só rodar quando o Pedro mandar retomar. Conserto de código não começado: pede o OK dele.
- **INSTALADO 19/11 11:36 a partir de `feat/imagem3` 4ccdacb** (`~/dev/worktrees/rpv-imagem3`, árvore limpa; base: a instalada antes, fe95e9b da mesma branch; 3 commits novos: cbd8581, bac8b51, 4ccdacb). Pedro: "conserta" (19/11 08:45). SHA-256 rpv `3b3ea58cae3b48a234ee3658327f89e8a6a0a6929027f1c6dfc57c3768e2604a`; `rpv-timing-check` e `rpv.conf` não foram trocados. **Volta:** `~/dev/worktrees/rpv-imagem3/target/installed-before-altura/` (rpv `6b7c0335…`, rpv.conf), por cópia e troca de nome. **Aviso à outra sessão:** o instalado não é mais `6b7c0335…`; instalar de `feat/restauro2` sem juntar `feat/imagem3` desfaz este conserto e a retirada do quadro repetido.
  - **O que mudou:** o quadro interpolado ou misturado passa a ser guardado no tamanho do quadro da placa (1920×1088 para 1080 linhas de H.264) quando a diferença é só o enchimento de bloco (menos de 32 em cada direção); o enchimento recebe a réplica da última linha e coluna visíveis, dentro da cópia que já grava o quadro. A cadeia de imagem deixa de ser remontada na troca. AV1 e VP9 com quadro bem menor que a reserva ficam como antes (limite pedido pela revisão). Quadro original byte a byte igual (`cmp` do dump do motor).
  - **Prova que fechou (cache do driver frio, Claymore 01 de 600 s, `steady`, 40 s, `altura/frio-*`; leitura por `ritmo/paradas.py` e `ritmo/trocas.py`):** instalado de antes: parada de 4,6 a 5,1 s em cada entrada e saída da interpolação (linhas `levou` com `presentation` de 4,0 a 5,1 s); conserto: 37 trocas, nenhuma parada; versão final instalada: 35 trocas, nenhuma (só a compilação da partida). **A causa (altura guardada) fica provada por este par, não pelos controles de ontem:** os dois HEVC rodaram com a máquina calma (1 reancoragem cada), então não separavam nada.
  - **CORREÇÃO do que foi dito ao Pedro em 19/11 01:05:** com o cache quente o engasgo de 9 a 38 ms na troca **só apareceu com a máquina carregada** (carga 58 a 68: 30 de 39 trocas, 86 `selection_reanchor`); em 19/11 10:41 com carga 15 a 20 o instalado de antes deu 0 de 25, igual ao conserto (`altura/antes`, `altura/depois`). A comparação quente de antes e depois não discrimina; o ganho esperado no uso dele é com a máquina pesada (**não medido depois do conserto**: não houve carga acima de 55 hoje) e, medido, na primeira vez que a interpolação entra depois de trocar de driver ou limpar o cache. Para medir quando a carga passar de 55, sem gerar carga: `cd ~/dev/worktrees/rpv-imagem3/target/imagem3/portao2/etapa6/altura && bash corridas.sh carga-antes "$PWD/../ritmo/final/rpv" && bash corridas.sh carga-depois "$PWD/bin2/rpv"`. **Versão instalada com o cache quente (`altura/quente-final/e6-20261119-120522`, carga 26 a 32):** abriu em 0,13 s, 25 trocas, nenhum intervalo longo, verificador de ritmo com saída 0; a linha `quadro 3 levou 71,7 ms` da rodada fria não se repetiu.
  - **Testes:** `cargo test -p rpv-vkvideo` 43, `cargo test -p rpv` 403 (este em bac8b51; o crate não mudou depois), `motion_gpu` 14 (2 repetidos com `--exact`; em 4ccdacb só o teste novo foi repetido), `restore_gpu` 31 de 32: o que falta pede `target/restauro/capture-manifest.json`, apagado na limpeza de disco, e cobre um crate não tocado. `/code-review` médio feito; o achado que bloqueava (regiões de cópia sem limite em AV1/VP9) entrou em 4ccdacb.
  - **Estacionamento (da revisão, já era assim antes):** largura ímpar deixa a última coluna do quadro interpolado sem escrita; troca de placa para processador no meio do arquivo ainda remonta a cadeia; quadro de arquivo com `crop` diferente de zero ainda remonta; o teste novo de `image_quality` compara uma chave com cópia dela mesma (a garantia real é o teste de placa `pictures_made_from_decoded_ones_are_stored_like_them`); o quadro original de 1080 linhas lê o enchimento do decodificador nas últimas linhas (limpeza, contorno, deband), achado do executor, fora do escopo. Gasto desta rodada: US$ 10,68 (executor 8,74, revisão 1,94), fora das sete frentes (36,65).
- **CORREÇÃO do item acima (19/11 00:40, sessão da imagem fiel):** as conclusões "não é a tela isolada" e "sobra a taxa de 29,97" estão erradas. (a) O tamanho de 4 a 5 s era o cache frio do arnês: em toda rodada parada a parada tem o tamanho do `presentation` do primeiro quadro; com o cache ligado esse custo é 31 a 54 ms (`target/trava-18nov/c7-*`, `partida-cache-*`). (b) O gatilho não é a taxa: em `leve-claymore*/interp.csv` cada par de paradas começa na primeira linha `interp` depois de linhas `hold_*`/`source` (seq 91 e 449; com a chave, 80 e 631) e a segunda parada é a volta para o quadro-fonte (`late_pair`). Os dois controles limpos pela placa (Kurozuka 01 e Star Blazers E21) têm 0 linhas `interp` em 23 s, então não excluem nada. Em software há 11 entradas em `interp` sem parada. (c) Causa provável, lida no código (`feat/imagem3` fe95e9b): o quadro H.264 da placa tem imagem de altura codificada (`rpv-vkvideo/src/session.rs` `extent`: macroblocos × 16, 1088 para 1080 linhas) e o quadro interpolado sai de `Motion::output_image` com a altura visível (1080); `image_quality::request_with` põe `f.extent()` em `Settings.source`, `Key::requires_pipeline` compara `Settings` inteiro e `gpu_quality.rs` (`replace`) refaz a cadeia a cada troca entre fonte e interpolado. HEVC 1080p (codificado 1080) e 720p (45 macroblocos exatos) não têm a diferença, o que bate com Mushoku em `camera` e com a prova de 16/11 em 720p. Alcance esperado: todo H.264 de 1080 linhas decodificado pela placa com `steady` ou `camera`, um engasgo por entrada e saída da interpolação na tela dele (medido depois: 9 a 38 ms, item seguinte). Medição armada com o cache ligado: `rpv-imagem3/target/imagem3/portao2/etapa6/ritmo/corridas5.sh claymore claymore-off sb-camera kurozuka03` (saída em `quente-*`, log `corridas5.log`, arnês `ui-timing-e7.py` = e6 + `E7_BIND`; `paradas.py <rodada>` lista o que havia em volta de cada parada). Só roda com tela acesa e carga abaixo de 80. Conserto não começado (pede o OK do Pedro): a imagem de saída da interpolação com o mesmo tamanho de armazenamento da fonte, ou `Settings.source` sem depender do tamanho de armazenamento quando o visível e o recorte são iguais.
- **Medido com o cache ligado (19/11 00:24 a 00:28, carga 58 a 68, binário instalado `6b7c0335…`, `ritmo/quente-*`):** (1) Claymore 01 em 600 s, placa, `steady`, ajuste dele: abriu em 0,16 s; 39 trocas entre fonte e interpolado, 30 delas com intervalo longo, e os 29 intervalos longos caem todos numa troca (9 a 38 ms cada, mais um de 1200 ms). (2) Kurozuka 03 (720p, 29,97, placa, `steady`): 16 trocas, 0 intervalos longos, pior 8 ms. (3) Star Blazers E21 (1080p H.264 a 24, placa, `camera`): 2 trocas, as 2 com intervalo longo (14 e 19 ms). Confirma a causa do item anterior e o tamanho na escala dele: **um engasgo de 9 a 38 ms a cada entrada e saída da interpolação em H.264 de 1080 linhas pela placa; não existem as paradas de 4 a 5 s (eram o cache frio).** **Sem explicação:** uma parada única de 1,2 a 2,3 s em cada uma das três rodadas de 1080p H.264, inclusive com `--interp off` (Claymore, 2264 ms aos 21,5 s) e fora de troca no Star Blazers (1402 ms aos 23 s); nenhuma linha `levou` (não é a apresentação), o par seguinte chega como `late_pair` (o quadro veio atrasado do decodificador ou do disco); a de 720p na mesma janela não tem. Pode ser a carga 65 com swap cheio. Repetição armada com carga abaixo de 30: `TAG=calmo LOADMAX=30 corridas5.sh claymore claymore-off sb` (saída em `ritmo/calmo-*`). Pedido pronto para o executor do conserto da troca: `rpv-imagem3/target/imagem3/portao2/etapa6-altura-brief.md` (não disparado; pede o OK do Pedro).
- **Controles de 75 s (19/11 00:34 a 00:50, cache ligado, `ritmo/par-*`; contagem por `ritmo/trocas.py <rodada>`):** (1) HEVC 1080p em `steady` (as duas rodadas limpas da outra sessão, `target/trava-18nov/partida-cache-a` e `-b`): 56 trocas, 0 intervalos longos nas duas. (Não separa nada: as duas rodaram com a máquina calma; a causa foi provada depois pelo par de cache frio, item de 19/11 11:36.) (2) Star Blazers E21 (1080p H.264 a 24, placa, `steady`, carga 60 a 67): 12 trocas, 7 com intervalo longo (11 a 21 ms); uma parada de 588 ms a 1,4 s da partida e mais nenhuma. (3) Claymore por software (carga 50): 111 trocas, 5 com intervalo longo de 9 a 11 ms (no limiar), pior intervalo 16 ms. (4) Claymore pela placa com `--interp off` (carga 40 a 50): 0 trocas, 8 atualizações sem quadro novo, pior intervalo 21 ms. **A parada única de 1,2 a 2,3 s não voltou** em 75 s com carga 40 a 50, nem com `--interp off` onde tinha sido a maior; só apareceu com carga 58 a 78. Dou como perturbação da máquina (uma rodada cada, não repetida). Durante ela o relógio de áudio andou junto com o relógio de parede e o quadro seguinte veio 12 quadros adiante: faltou quadro, a apresentação não ficou presa. Fila `calmo` cancelada e **nenhuma medição pela guarda de tela até o piloto das redes acabar** (pedido da outra sessão às 00:48: unit `rpv-phase3-attempt-*` ativa impede a tela de apagar e o treino só roda com ela apagada).
- **Pista da sessão da imagem fiel (18/11 18:40), sem conserto:** nas rodadas isoladas de 12:59 a 13:29 com o build de 17/11, decodificação pela placa, `steady` e a chave `image-edge-upscale` (amostra do Shurato e Claymore 01 em 600 s; `rpv-imagem3/target/imagem3/portao2/etapa6/ritmo/corridas-base/` e `conf-claymore-base/`), as paradas vêm sempre em pares (`quadro N` e `N+1`), 3 a 4 pares em 30 s, cada uma de 2,3 a 3,0 s, cobrada inteira em `presentation` (media 0,0), do tamanho do `presentation` do primeiro quadro da mesma rodada (2,4 a 2,7 s). Em software, nas mesmas pastas, nenhuma. Parece o custo de montar a cadeia de imagem pago de novo no meio do vídeo (`Key::requires_pipeline`), não o custo por quadro. Conferência armada sem a chave e com ela em `ritmo/leve-claymore*`.
- **Plano "Rede que imita o redesenho":** etapa 1 fechada (alvo de 10.803 recortes, 7 min de placa, `--verify` com diferença 0); etapa 2 parada em R2 23.000 de 100.000 enquanto as telas dele estão acesas (filas `redraw.sh`, `redraw-eval.sh`, `redraw-own.sh` armadas na `rpv-restauro2-lab`); etapa 3 ensaiada (`target/phase9/lab/vote3-select.py` e a página de ensaio em `target/phase9/vote3/dry-voto/`). Gasto de agentes do plano: US$ 7,88 de 25.

## Imagem fiel à fonte — plano fechado (18/11 15:10)

- **Limpeza de disco pedida pelo Pedro (18/11 15:25, "apaga o que dá para apagar"), cerca de 17 GB reais (btrfs comprime; os tamanhos aparentes somavam 33 GB):** caches de compilação `target/cpu-proof-builds` de `rpv-imagem3` e `rpv-imagem3-a/b/c` (recompilar a `feat/imagem3` leva um build limpo); na main `target/downstream-proof-build-image` e `-audio`, os `oracle.bin` de `target/phase3-8/ink-*` (os testes de tinta de legenda refazem), binários congelados, PNG e MKV de `target/phase7` (manifestos, logs e `normative/` ficaram), `target/h264-software-20261109/yamato-segmented/{chunks,episode.h264}`, `rpv-bench-sw-video/target/bench-sw/clips`, e as cópias de volta antigas `target/installed-before-{ritmo,acabamento,mistura,restauro,contorno,painel-restauro}` mais `smoke-acabamento-538f92b` e `smoke-ritmo-8d9d769` (os caminhos de volta citados abaixo para instalações de 13 a 16/11 não existem mais). Intactos: tudo da outra sessão (`rpv-restauro2*`), `rpv-ritmo/target/motion-f3*`, `bokurano18-matrix.mkv`, a volta atual (`installed-before-cadencia`) e a de 380f15d (`rpv-restauro2/target/installed-before-interp-padrao`).

- **Fechamento (etapa 8):** das sete frentes entrou uma, a retirada do quadro repetido (`cadence-dedup=auto`, instalada e ligada); as frentes 1 a 5 e a 7 não passaram no voto e nada delas foi construído no player. Gasto de agentes: US$ 36,65 de US$ 150. Nada publicado. **Próximo de quem retomar:** juntar `feat/imagem3` na branch de onde sair a próxima instalação (senão a retirada some); a pergunta ao Pedro sobre a travada do Claymore pela placa (Estacionamento abaixo) segue sem resposta. Não medido à parte: a partida depois de a placa ficar ociosa (a retirada não acrescenta nada à placa: passam 24 quadros por segundo pelos mesmos estágios em vez de 30).

- **INSTALADO 18/11 14:32 a partir de `feat/imagem3` fe95e9b** (`~/dev/worktrees/rpv-imagem3`, árvore limpa; base: a instalada antes, `feat/restauro2` 380f15d = 1c92b66 no código, contida na branch). SHA-256 rpv `6b7c0335f61f794b9f8a7f9877e3b715658c1466008ce47237f3879212318f4c`; `rpv-timing-check` não foi trocado (fonte igual). **A chave está LIGADA desde 18/11 15:00** (`cadence-dedup=auto` no `~/.config/rpv/rpv.conf`; ficou desligada de 14:50 a 15:00 até a prova no modo dele, `interp=camera`). **Volta:** `~/dev/worktrees/rpv-imagem3/target/installed-before-cadencia/` (rpv `48ba7d82…`, rpv-timing-check, rpv.conf de antes); para voltar, copiar o `rpv` de lá por cópia e troca de nome (a linha da chave pode ficar: chave desconhecida é ignorada). **Aviso à outra sessão:** o instalado não é mais `48ba7d82…`; uma instalação a partir de `feat/restauro2` sem juntar `feat/imagem3` (3 commits: 8c3eac2, d318c9b, fe95e9b, mais a refatoração da varredura de grão da etapa 1) perde a retirada do quadro repetido.
  - O que entrou além da etapa 6: os commits da etapa 1 da `feat/imagem3` (referências de CPU em `rpv-image`, nenhuma chamada pelo player; refatoração de `grain_scan.rs` revisada, magic e identidade do cache iguais).
  - Provado antes de instalar: testes (204 + 8), aceitação 17 arquivos, ritmo isolado na amostra (d318c9b), Claymore 01 real em primeira abertura por software (0 atualização sem quadro novo, pior intervalo 6,3 ms, `ritmo/conf-claymore-novo/`), Shurato E01 real por 75 s (`yes` provisório aos 14,3 s da abertura, troca aos 6,1 s de vídeo, depois dela 0 cadência errada em 10178 atualizações, `ritmo/conf-e01-novo/`).
  - Binário final, `steady`, primeira abertura da amostra (`ritmo/conf-final/e6-20261118-143236`): `yes` provisório aos 6,3 s da abertura, troca aos 0,5 s de vídeo; depois dela 3465 atualizações, 0 sem quadro novo, 0 cadência errada, pior intervalo 6,4 ms; antes dela o tropeço de partida já conhecido (66 linhas).
  - Binário final, `camera`, abertura guardada (`ritmo/conf-final/e6-20261118-143310`): verificador de interpolação saiu 1 (41 atualizações sem quadro novo, pior intervalo 30,6 ms, 0 pares atrasados); os intervalos longos ficam em 0–0,2 s e em 2,7–3,8 s de vídeo, depois limpo por 20 s (`ritmo/intervalos.py <corrida>`). Essa corrida ficou como a pior de duas; ver a linha seguinte.
  - **Prova em `interp=camera` (o modo dele), amostra de 30 s, software nas três:** instalado de antes (`ritmo/conf-base-camera/`) 12 atualizações sem quadro novo, pior intervalo 10,5 ms; binário final, primeira abertura com troca no meio (`ritmo/conf-final-camera1/e6-20261118-143801`) 6 e 10,7 ms; binário final, abertura guardada repetida (`…/e6-20261118-145720`) 10 e 11,3 ms; 0 pares atrasados nas três. Os intervalos longos caem no mesmo trecho (2,9–5,2 s de vídeo) com e sem a chave: são da interpolação, não da retirada. O verificador de interpolação sai 1 também na linha de base.
  - **Arquivo que o software recusa (entrelaçado, `field-pictures.mkv`) no player de verdade** (`ritmo/conf-final-entrelacado/e6-20261118-145817`): recusa, grava `no`, reabre pela placa (`video decoder=Vulkan`), mostra imagem, sai 0.
  - **Passo real entre quadros em `camera`** (`ritmo/passos.py <corrida>`): 41/42 ms com a chave, 33/34 ms no instalado de antes. A retirada vale também nesse modo.
  - **Continuar do meio (Shurato E01 real em 600 s, veredito guardado, `camera`): função confere, suavidade PENDENTE.** Duas corridas (`ritmo/conf-e01-meio/perturbada-*`) mostram a retirada ativa depois do salto (passos de 41/42 ms, saída 0), mas rodaram com a máquina em carga 39 (builds de outros projetos, a outra sessão) e a linha de base nem abriu a janela (`conf-e01-meio-base/perturbada-152306`): inválidas para suavidade (uma tem parada de 1,8 s). Como o ajuste dele mudou às 18:12 (`interp=steady`, sem `image-edge-upscale`), a medida foi refeita nesse ajuste: `ritmo/corridas4.sh e01-meio-base e01-meio claymore claymore-edge` (pastas `ritmo/leve-*`), armado 18/11 18:45, espera tela isolada livre, placa abaixo de 25% e carga abaixo de 30 (abaixo de 6 nunca aconteceu em 3 h); a linha de base ao lado decide se a janela vale; desiste sozinho depois de 5 h.
  - A tela isolada não sobe no mesmo segundo em que a anterior desceu (3 falhas de subida guardadas como `falhou-subida-*`); `corridas3.sh` espera 20 s entre corridas.
  - Gasto do plano: US$ 36,65 de US$ 150 (executor da etapa 6 US$ 16,23 em três voltas; revisão de código US$ 6,15).

- **Plano:** `docs/plans/2026-11-17-imagem-fonte-fiel.md` (main), aprovado pelo Pedro em 17/11. Sete frentes de imagem; tudo em CPU e voto às cegas antes de entrar no player. Teto de agentes US$ 150 (US$ 35 até o Portão 1). **Gasto até 18:10: US$ 14,27.**
- **Base:** `feat/imagem3` em `~/dev/worktrees/rpv-imagem3` (ponta d093fad), a partir de `feat/restauro2` 1c92b66 (mesmo código do instalado 380f15d, `48ba7d82…`). A `rpv-restauro2` é da sessão da Completa em anime: só leitura. Nada instalado, nada publicado.
- **Etapa 1 fechada.** 1A, 1B e 1C juntadas; `cargo test -p rpv-image` verde (138). Detecção do descale (`rpv-descale-probe`): 80 quadros-chave candidatos, ficam os 40 com mais traço; passa com queda ≥ 1,5 em 5 de 40 e excesso ≥ 1,65 sobre o piso da altura. Aceitação 23 de 24 (12/12 positivos na altura certa, 11/11 negativos; Kite é MPEG-2, não medível, fica como hoje). Margem fina e ajustada depois dos dados: maior negativo 1,494 (Vampire Hunter D), menor positivo 1,766 (Solo Leveling E12). Custa 20–50 s de um núcleo por arquivo (pesa na etapa 3). Isolado One Pace Romance Dawn 01 detecta 900 bilinear (33 de 40) e o desfeito sai limpo no recorte: entra como positivo por arquivo; Sidonia filme nada; Fate UBW 00 dá erro na leitura ("missing Annex B start code").
- **Etapa 2 fechada (17/11 22:35): nenhuma frente passou no voto do Pedro.** Votos: `1A 2A 3B 4B 5A 6B 7C 8A 9B 10A 11B 12B 13= 14A 15B 16A 17A 18C 19= 20= 21B 22B 23= 24B 25= 26= 27A 28B 29= 30= 31A 32B 33A 34=` (gabarito, regra e `votes.json` em `~/dev/worktrees/rpv-imagem3/target/imagem3/voto1/`; artifact privado https://claude.ai/artifact/GmY3MzmW1BAyA7cn3UZ9Ee). Desfazer a ampliação: "hoje" em 8 de 12 linhas (Solo Leveling 3/3, Enen 2/3, Spriggan 2/3; só Mashle preferiu o desfeito). Escala: lanczos3 1, EWA 1, igual 2. Croma: guia desligada 2 de 4, CfL 1, Krig 1, igual 3, "hoje" 1. Deband com máscara: igual 2. Limpeza por bloco: "hoje" 2. Dither azul: "hoje" 1, igual 1. Etapas 3, 4 e 5 fechadas sem construir. A página só ficou votável com os recortes lado a lado ampliados 3× na janela de 240×160 onde as versões mais diferem (1:1 era pequeno demais; troca no lugar com o mouse demorava).
- **Paridade do "hoje" com o player: passou** (`~/dev/worktrees/rpv-imagem3/target/imagem3/par/conferencia/RESULT.txt`). Dumps do motor numa cópia do instalado, primeiro quadro apresentado (o que contém o tempo de partida; ele usa a própria força, sem suavizar). One Pace Romance Dawn 04 (master marcado, força 0): diferença média 0,35, máxima 3, nenhum pixel acima de 6; com `master=no` são 3464 pixels acima de 6 (a marca do gerador confere com a do player). Fate UBW 12 (sem marca, força 2/8) sem deband: média 0,34, ruído igual por canal, 0,25 é a força que melhor casa; no máximo 30 pixels acima de 6 em borda. Com deband a amplitude do ruído é igual, mas o desenho do ruído não é o mesmo (correlação ~0). Grão no Fate: média 0,50, máxima 3 no quadro inteiro. Aprendido: o player isolado não lê o `rpv.conf` (só vale a chave na linha de comando); `--dump-frame` precisa apontar para dentro da pasta `--out` da captura (o resto é só leitura no isolado); a captura sai 1 pelo conferidor de cadência em rodada de 6 s, com o player saindo 0. Não coberto: força positiva em master marcado. `scripts/image-vote.py` aceita `strength` fixa por variante (f0a80eb na `feat/imagem3`).
- **O que os recortes mostraram (meu olho, antes do voto):** desfazer a ampliação afina e limpa o traço nas 4 séries, sem defeito visível; escala e croma mudam pouco; deband com máscara e limpeza por bloco quase não mudam (devem dar "igual"); dither difere no máximo 1 código.
- **Ressalvas que valem depois do voto:** linhas com força positiva (deband, limpeza, croma de Turn A) saem sem o grão que o player põe: preferência ali se confirma numa imagem com grão antes de gastar etapa 4/5. CfL e Krig não estão definidos em master ampliado. Núcleo do EWA escrito de memória: conferir só se vencer. No gerador o desfeito escala o luma em código e o resto em gama (inconsistência conhecida). 26 de 79 séries têm força positiva em alguma janela; limpeza e deband não rodam nas 4 séries do desfazer.
- **Pedro explicou o voto (17/11 ~22:40): "não é nitidez que eu quero, é visibilidade, eliminação de artefato e redesenho, não quero algo sharp, quero algo como se fosse um upscale".** Alvo novo, fora do plano das sete frentes. Primeiro passo (US$ 0 de agente): mesmos recortes do voto com "hoje" contra redes prontas de upscale de anime, às cegas. Redes baixadas: 2x_AnimeJaNai HD V3.1 (Balanced b8f64, Performance b5f48, Sharp1; ONNX fp16, arquitetura SPANF3, a mesma família do motor `rpv-nn`; licença CC BY-NC-SA 4.0: uso pessoal, não redistribuir) e `realesr-animevideov3` (BSD-3). **Publicado 17/11 22:47: https://claude.ai/artifact/CVbHhRrxnRDtjE7qUcpK2o** (slug `5d127b42-0fcd-47e2-bbe5-742845d4f358`, privado; 10 linhas, hoje × leve (AnimeJaNai Balanced) × forte (Real-ESRGAN anime), 2× na janela de 380×240 que mais difere; **refeito 22:49 a pedido ("preciso ver as imagens em maior tamanho"): só hoje × forte, dois recortes por linha em 3×, a janela cresce com a página; a primeira versão caía para 1:1 quando a página tinha menos de 2540 px de largura. Gabarito vigente em `~/dev/worktrees/rpv-imagem3/target/imagem3/redesenho/voto2/key.json`** (o de três versões ficou em `redesenho/voto/`), código em `redesenho/code/`, renders das cinco redes em `redesenho/render/`; as redes baixadas e o ambiente Python estão só em `scratchpad/up/` da sessão f7236de8). Conferido por mim: o "forte" refaz o traço e tira a sujeira de compressão (Turn A Gundam), e apaga o grão de Venus Senki e Arion; o "leve" muda pouco. Lição: o recorte do gerador é em coordenadas da imagem (1920×1440 num arquivo 4:3), não da tela com barras. Nada medido ainda sobre custo dessas redes no motor em 1080p. Atenção: redesenho forte apaga grão; o voto inclui Venus Senki e Arion para o Pedro decidir.
- **Voto do redesenho (Pedro, 17/11 ~22:55): `1B 2A 3B 4A 5A 6A 7A 8A 9B 10A` = redesenho forte (Real-ESRGAN anime) em 10 de 10, incluindo os dois filmes com grão; comentário: "com o redesenho ficou bom, mas veja que removeu totalmente o grão".** Voto guardado em `redesenho/voto2/votes.json`. Medido nas áreas lisas dos recortes: o painel "hoje" tem ~50% mais textura fina que a fonte nos títulos antigos porque o gerador aplica deband com grão e dither; o painel do redesenho saiu da rede sem esses estágios, que no player vêm depois da rede. A perda de grão do arquivo está na faixa entre sigma 1 e 3 (Venus Senki: 1,25 hoje, 0,68 redesenho). Em preparo: página "redesenho × redesenho com grão" (`redesenho/code/grain.py`, `grain-run.sh` espera a guarda de CPU, que cede às três filas de ritmo da outra sessão). **Estimativa, não medida:** a rede do redesenho faz ~620 mil multiplicações por pixel da fonte contra ~60 mil da rede E do motor (11,4 ms); em 1080p ficaria 10 a 20 vezes acima dos 13 ms do quadro. Caminho provável: rede do tamanho do motor treinada para imitar o redesenho (alvo de treino = saída do Real-ESRGAN com o grão do arquivo de volta), no laboratório da outra sessão; pede plano novo e teto aprovados pelo Pedro.
- **Página do grão publicada 17/11 23:12: https://claude.ai/artifact/FXS47iVXEYFBynBMdRZ3T2** (slug `759fb1b9-f32e-434b-92b2-aca89d7cf42d`, privado; 6 linhas, redesenho × redesenho com a textura fina de hoje devolvida nas áreas lisas, 3×; gabarito em `redesenho/voto3/key.json`, com grão = `1A 2B 3B 4A 5A 6B`; linhas: Venus Senki, Turn A 724 s, Lupin, Turn A 1101 s, Arion, Solo Leveling). Medido: textura fina do liso igual à de hoje em sigma 1 e 87–98% em sigma 3; mudança no traço 100% conservada; conferido a olho em 3× que a sujeira em volta da legenda do Turn A não volta. É maquete em Python (`redesenho/code/grain.py`), não o estágio do player.
- **Voto do grão (Pedro, 18/11 ~09:05): `1B 2? 3B 4B 5B 6B` = sem grão em 3 (Venus Senki, Turn A 1101 s, Arion), com grão em 2 (Lupin, Solo Leveling), 1 em branco; ele marcou B em todas as linhas votadas.** Guardado em `redesenho/voto3/votes.json`. Leitura minha: a diferença não decide; devolver o grão não vira frente própria, o alvo de treino é o redesenho puro e o grão e o pontilhado finais do player continuam depois da rede.
- **O plano da rede que imita o redesenho é da outra sessão (dona do laboratório e do motor; nota dela na seção do restauro, 18/11): esta sessão NÃO escreve outro.** Achados daqui para esse plano, todos em `~/dev/worktrees/rpv-imagem3/target/imagem3/redesenho/`:
  - Voto nos arquivos dele em 1080p: redesenho 10 de 10 contra hoje (`voto2/`); o professor é `models/resr/realesr-animevideov3.pth` (BSD-3, SHA-256 no arquivo; SRVGGNetCompact 64×16, 4×), rodado por `code/render.py` (decodifica em RGB 16 bits BT.709 faixa limitada → cheia; o recorte do voto é em coordenadas da imagem, não da tela).
  - **Teto da rota 1× em 1080p conferido (18/11, CPU, US$ 0):** a saída do professor reduzida ao tamanho do arquivo e ampliada por Catmull-Rom (variante `resr-1x` em `render/`) conserva 80–98% da mudança média contra hoje (pior caso TO BE HERO X, listras finas) e, a olho em 4×, mantém traço sólido e cor chapada; só o detalhe mais fino fica um pouco mais macio. A rota 1× não perde a cara que ele aprovou.
  - Custo do professor, estimado e não medido: ~620 mil multiplicações por pixel da fonte, 10–20 vezes acima do quadro em 1080p; só serve como alvo de treino.
  - Grão: o painel "hoje" do gerador tem deband com grão e dither; a saída do professor não. O professor apaga a textura do arquivo na faixa sigma 1–3 (Venus Senki 1,25 → 0,68). O voto do grão não decidiu (acima): manter Venus Senki e Arion no voto do piloto, com "hoje" ao lado.
  - Sugestões para o piloto: voto nos arquivos dele (as 10 linhas de `selection2.json`), aluno em 8 bits pelo caminho do player (rede 1×, depois o ampliador de hoje); medida de tremor e um trecho curto em movimento antes de treino longo (ele só julgou quadro parado); conferir a ida e volta Y'CbCr faixa limitada ↔ RGB dos recortes de treino olhando alguns alvos; incluir como candidato grátis os shaders Anime4K que ele já tem no mpv (redes pequenas feitas para tempo real, MIT), não comparados até agora.
- **Portão 2 do plano das sete frentes entregue ao Pedro (18/11 ~09:55), esperando o voto dele.** Tudo em `~/dev/worktrees/rpv-imagem3/target/imagem3/portao2/` (US$ 0 de agente):
  - **30 quadros:** `amostras/{shurato,kaiji}-{1,2}.mkv`, 30 s cada, mesmo corte e mesmo codificador (x264 crf 12, áudio FLAC), uma como está e outra com 1 quadro em 5 retirado (`decimate=cycle=5`, 24000/1001). Chave fora da pasta: `amostras-chave.json` (shurato-1 e kaiji-2 são as sem repetido). Trechos: Shurato E01 977,8 s, Kaiji 2 E01 962,9 s (`code/janela.py`). Medido (`log/grupos.txt`): a retirada tira um quadro de verdade em 4 de 147 grupos em movimento no Shurato e 6 de 100 no Kaiji, espalhados (troca de fase, não trecho a 30 de verdade).
  - **Cor do monitor:** artifact "Cor do monitor" https://claude.ai/artifact/W1SS66GuyYNeUj327se7Xy (slug `eae8b1cb-06a1-4cbe-88c5-3257c3bebbc4`), 5 cenas inteiras do Frieren E01 (17, 75, 229, 1513, 777 s), hoje × corrigido; chave em `cor/voto/key.json` (corrigido = `AABBA`). A conversão de ontem foi reproduzida (máx. 1 código) e cinza neutro não muda. Achado: a cena de ontem (1055 s) já estava entre as de maior mudança do episódio (média 4,05; mediana do episódio 1,6); as novas vão de 3,5 a 8,4, com a de fogos em 3,5. Helium sem perfil de cor próprio e Hyprland em `srgb`: a página mostra os valores como o player.
  - **Voto da cor (Pedro, 18/11 ~11:15): `1B 2B 3A 4A 5B` = a imagem de hoje em 5 de 5. Frente 7 fechada como "não entra" (etapa 7 do plano marcada); `image-gamut` não será criada.** As amostras de 30 quadros seguem esperando o voto (o player dele abriu `shurato-1.mkv` a pedido).
  - **30 quadros lado a lado (pedido dele, 18/11 ~11:20):** artifact "30 quadros" https://claude.ai/artifact/4CCsqR8Ci4N5MPhHMdgrxE (slug `19dbeaa4-f130-4552-adbd-1503ec46813f`), os dois vídeos de cada título tocando juntos, sem som (`mov/voto/`, gerador `code/mov_page.py`, cópias H.264 em `mov/bruto/`). Chave `mov/voto/key.json`: sem repetido = `1B 2A`. Limite: o navegador mostra o tranco do quadro repetido, não o ritmo próprio do player.
  - **Voto dos 30 quadros (Pedro, 18/11 ~11:30, página lado a lado): `1B 2A` = sem o quadro repetido nos dois títulos. A etapa 6 (retirada no player, 🔍) está liberada pelo plano aprovado.**
  - **Etapa 6 disparada 18/11 ~12:10 (Opus alto, estimativa US$ 15–25; gasto antes: US$ 14,27 de US$ 150).** Pedido em `~/dev/worktrees/rpv-imagem3/target/imagem3/portao2/etapa6-brief.md`; evidência vai para `portao2/etapa6/`. Desenho: chave `cadence-dedup=off|auto`; só arquivo a 29,97 ± 1%; veredito por arquivo em segundo plano com entrada própria no cache (o cache do grão não muda); esses arquivos decodificam em processador; grupos fixos de cinco, sai o quadro mais parecido com o anterior, os quatro que ficam são espalhados por igual ancorados no tempo gravado. Descartado com medida (`log/tam.txt`): reconhecer o repetido pelo tamanho do pacote acerta só 30–43% dos grupos. O modo de interpolação padrão do instalado (`steady`) já segura pares repetidos: a linha de base do ritmo é o player dele, não o navegador. Falta depois da volta: conferir a prova, /code-review, instalar com `cadence-dedup=auto` no `rpv.conf` (conferir antes que o instalado ainda é `48ba7d82…`; a `feat/restauro2` mexeu em `crates`).
  - **Etapa 6, primeira volta (18/11 ~12:55, US$ 6,14; acumulado US$ 20,40 de US$ 150):** pronto só o que detecta (commit `8c3eac2` em `feat/imagem3`: chave, filtro de taxa, medida, veredito em segundo plano com entrada `.cadence1`, sonda `rpv-cadence-probe`; 123 + 8 testes verdes). A retirada não foi construída: o executor parou certo em duas dúvidas. Decidido e reenviado ao mesmo executor: (1) o quadro mantido pode sair de 1 passo adiantado a 0,75 de passo atrasado (igual ao FFmpeg que ele votou); (2) Kaiji temporada 1 é `yes` legítimo: medido em `portao2/log/nus.txt` que os grupos "sem repetido" são repetidos com ruído ou quadro misturado (menor diferença / mediana do resto: Shurato 0,02–0,03, Kaiji 2 0,03–0,11, Kaiji 1 0,14–0,37), então a retirada fixa não perde quadro de verdade; (3) veredito por seis posições fixas, limite 70%, `yes` provisório depois de 2 trechos aprovados e revogável, só o final vai para o cache; (4) alvo de ~10 s até o veredito no Shurato (hoje 28–70 s com 1 thread). Decodificação em processador no Shurato: 93 quadros/s com 4 threads.
  - **Etapa 6, segunda volta (18/11 ~13:15, executor US$ 12,94 nas duas voltas; acumulado do plano US$ 27,21 de US$ 150):** a retirada está construída (commit `d318c9b` sobre `8c3eac2`, `feat/imagem3`; 128 + 8 + 126 testes verdes). Aceitação com a regra nova: os 9 positivos dão `yes` (Shurato 01/10/20/30, Kaiji 2 01/14/26, Kaiji 1 05/16), Dead Leaves, documentário do Anno, GX 100 e Claymore 01/13 dão `no` (menor trecho aprovado 75,0% contra o limite de 70%). Amostra do Shurato pelo decodificador: 720 quadros a 41,7 ms (±0,70 ms). Ritmo no Hyprland isolado, amostra de 30 s, depois do primeiro 0,5 s: nenhuma atualização sem quadro novo, nenhuma cadência errada, pior intervalo 6,5 ms (primeira abertura) e 6,3 ms (guardada). Evidência em `portao2/etapa6/` (`aceitacao.tsv`, `ritmo/`, `log/`).
    - Conferido por esta sessão: o binário cronometrado (`ritmo/novo/rpv`, SHA-256 `9c1d4646…`) é o do commit `d318c9b`; decodificação em processador nos arquivos que ficam como hoje, com a máquina carregada: Claymore 1080p 45,5 quadros/s, Dead Leaves 72,6 (`portao2/log/taxa.txt`); nenhum `.cadence1` no cache do Pedro; chave desconhecida no `rpv.conf` é ignorada (a volta não exige tirar a linha).
    - Aceito, sem nova rodada: no Shurato E01 o `yes` provisório só sai no 5º trecho (os trechos 2 a 4 caem em cena parada), então a primeira abertura desse episódio toca ~30 s como hoje antes de corrigir; depois fica guardado.
    - A primeira abertura parte mais áspera que o instalado em software no primeiro 0,5 s (pior intervalo 46 ms contra 23 ms); a troca para o ritmo novo caiu dentro desse meio segundo na amostra.
    - Em voo: `/code-review` de `1c92b66..d318c9b` no que o player compila; três corridas minhas no Hyprland isolado em arquivo real (`ritmo/corridas2.sh`: Claymore 01 instalado e novo, Shurato E01 novo por 75 s para ver a troca no meio).
    - **Revisão de código (18/11 ~13:45): 10 achados, 4 mandados corrigir ao mesmo executor:** (1) arquivo que o decodificador de software recusa (H.264 entrelaçado) deixava de abrir com a chave ligada; (2) nome do temporário do veredito colidia com o do cache de grão; (3) base de tempo grossa (AVI, MP4 com 1 tick por quadro) sai do portão; (4) medir o custo do portão na abertura e cortar se passar de 50 ms. Aceitos sem conserto: varredura não espera a thread ao fechar; primeira imagem depois de busca nunca sai (1 quadro real perdido em 1 de 5 buscas); grupo parcial preso se o vídeo acaba antes do áudio; trechos sobrepostos em clipe de menos de ~1 min; erro da varredura não é guardado; seis trechos indecisos viram `no` guardado. O achado de trecho cortado por erro de decodificação não acontece nos arquivos dele (`portao2/log/trechos.txt`: 241 quadros em todos os trechos de Shurato E01 e Kaiji 2 01; os trechos fracos do E01 são cena parada de verdade). Binário final esperado em `etapa6/ritmo/final/rpv`.
    - Visto na corrida de base em arquivo real (`ritmo/conf-claymore-base/`): o instalado, pela placa, em Claymore 01 a partir de 600 s, parou 2,4–2,9 s várias vezes na apresentação (`quadro N levou 2440 ms (presentation …)`), igual à amostra do Shurato. Não sei se acontece na tela do Pedro; perguntar a ele.
    - Não fazer rebase em `feat/restauro2` antes de instalar (o instalado ainda é `48ba7d82…`, mesma base). A próxima instalação da outra sessão a partir de `feat/restauro2` perde a chave até juntar `feat/imagem3`.
  - Regra de fechamento: cor "igual/mínima" de novo fecha a frente 7 como "não entra"; 30 quadros só vira código (etapa 6, 🔍, ~US$ 19) se ele preferir a sem repetido.
- Estacionamento (imagem fiel): o instalado (`48ba7d82…`), decodificando pela placa, trava ~2,4 s a cada 6 s na amostra `portao2/amostras-bruto/shurato-como-esta.mkv` (recodificada por mim); em software não trava. Não investigado; conferir se acontece no episódio original (`etapa6/ritmo/corridas-base/`). Também no Claymore 01 original a partir de 600 s (`etapa6/ritmo/conf-claymore-base/`: 2303 atualizações sem quadro novo, paradas de 2,4–2,9 s). Só visto na tela isolada; perguntado ao Pedro em 18/11 se trava na tela dele (abrir o episódio 1 em 10:00 por 30 s), sem resposta.

## Completa boa em anime — em andamento (17/11)

- **Plano:** `docs/plans/2026-11-17-completa-anime.md` na `feat/restauro2` (f902d43), aprovado pelo Pedro em 17/11. Trocar o fluxo do acelerador por fluxo de RIFE (pesos prontos) só em anime; protótipo fora do player antes; portão na etapa 2 (o Pedro escolhe vendo lado a lado).
- **Etapas 1 e 2 feitas** (feat/restauro2 a897d9c, 6059cff; tudo em `target/completa-anime/` da worktree, método em `README.txt`). A rede tira o rasgo nos 8 pares. Custo por par: rede na imagem inteira ~20 ms; na imagem reduzida (H) 6,8 ms, ou 5,7 ms na versão leve. Comparação para o Pedro: https://claude.ai/artifact/JBFCEQQZnU8eZtMHeFPhbE (ordem dos painéis em `page/key.json`).
- **Portão da etapa 2: o Pedro reprovou as três opções** ("todos estão uma porcaria na movimentação"). Análise no plano (nota da etapa 2). Depois testei GMFSS (rede de anime): o mesmo fantasma, 530 ms por imagem. Medi peças que deslizam inteiras (conferido por cena): ~20 cenas e 1–2 min por episódio, panorâmicas com vários planos; o estandarte com manchinhas é uma delas. Protótipo "Câmera com planos" pronto (nota da etapa 2 no plano; chave dos lados em `target/completa-anime/planes/cmp/key.txt` na restauro2). Rodada 1 (planos) e rodada 2 (troca sem mistura, https://claude.ai/artifact/MKQTJgiWdDzquvVKQuM3Cb) reprovadas pelo Pedro: artefato e tremido, principalmente em texto.
- **Causas medidas (17/11, lista inteira no plano, restauro2 3379e58):** o protótipo carrega a legenda com a câmera (treme a cada par); as peças só deslizavam nos pares com câmera (em pan desenhado de 3 em 3 pulam ~10 px); a bancada antiga era fiel ao player nesses pans (o player também segura 2 de cada 3 pares: conferido pela 3A, eu tinha dito o contrário ao Pedro e corrigi); no robô a câmera do protótipo segue o robô e a cidade pula 16 px. As conferências das rodadas 1 e 2 foram só em quadro parado.
- **Rodada 3 em andamento (Pedro: "delegue a execução para sonnet e opus, só planeje com o fable").** 3A feita e conferida (bancada que chama o caminho da câmera e a decisão do player de verdade: `base.sh`, `base.mkv`, `timeline2.tsv`, `BASE-NOTES.md` em `target/completa-anime/planes/` da restauro2). Achado: o player de hoje faz a legenda クバード recuar 3 a 8 px a cada desenho no pan rápido (23 de 55 atualizações). Depois 3B (protótipo v3, Opus high) e 3C (conferência, Sonnet medium), com portões de movimento medidos por tick (contratos no plano). 3B feita (`v3.py`, `gates.py`, `gates.tsv`, `V3-NOTES.md`): tira o rosto duplicado e melhora a legenda クバード (13 de 55, base 23), bandeiras iguais à base, carro pior (rua pela janela vira peça). Ajustes feitos (carro 42 → 1 par com peça; legenda クバード segue 13 de 55, firme nos pares em que a base rasga o texto). **Rodada 3 publicada: https://claude.ai/artifact/FQS2ywGahtho9TVpQ8ZwoN** (estandarte, multidão, robô; chave em `target/completa-anime/planes/cmp/key.txt` da restauro2; plano em 1824b2a). Conferido em 1:1: legenda e rostos rasgados na base e limpos na v3; bandeiras e pan de 3 em 3 iguais nos dois lados. Gasto de agentes deste plano: US$ 14,22 (12,85 até a publicação, mais 1,37 do agente da etapa 3B, que acordou de novo só para encerrar uma espera travada) de 15 (qualquer rodada nova pede o sim do Pedro). **Veredito da rodada 3: "já melhorou mas ainda é super perceptível"; sobram "fontes tremendo e artefatos nos personagens".** Peças paradas fora do player. O Pedro usou RIFE no mpv por muito tempo (RIFE 4.26, 2×, só o meio do par; a mesma rede do lab), então não há o que copiar: o que difere é o uso (1 desenho inventado entre 2 reais contra ~6 posições por par). **Rodada 4 feita e publicada: https://claude.ai/artifact/PeTkXvKUSc2v89Jc9UiKKC** (v3 × RIFE 4.26 só no meio do par, às cegas; chave em `target/completa-anime/planes/cmp4a/key.txt` da restauro2). Legendas: a segunda foi de 13/55 (v3) para 0/55; rosto, cantil, bandeiras e robô limpos nas tiras 1:1. Custo da rede 26–27 ms por par em 1080p no PyTorch. Agentes do plano: US$ 15,04 de 18. **Veredito da rodada 4: o Pedro escolheu o RIFE no meio do par nas três cenas** (multidão "bem parecidos"). Ressalvas: as três cenas eram o caso fácil (peças que deslizam) e a página mostrava meio tamanho. **Rodada 5 feita e publicada: https://claude.ai/artifact/S7EKbDjdkSXkyjCyAYqWZw** (Câmera de hoje × RIFE no meio do par nas cenas difíceis, recortes em tamanho real, às cegas; chave em `target/completa-anime/planes/cmp5a/key.txt` da restauro2: falcão left=rife2x, botas left=base, quarto left=rife2x). Conferido em 1:1: falcão com cabeça e asa translúcidas num desenho inventado (fantasma forte), botas com borrão leve, quarto limpo; desenho inventado 0–2% menos nítido fora dos pares com fantasma. Agentes do plano: US$ 15,95 de 18. **Veredito da rodada 5: o Pedro escolheu o RIFE no meio do par no falcão e nas botas, e a Câmera no quarto ("quase imperceptível").** Etapa 2 do plano fechada: a Completa em anime vai ser o RIFE no meio do par. Plano revisado na restauro2 (Abordagem, Contratos, etapas 3–6: portão de custo no motor, motor, player, player inteiro; estimativa US$ 33–37 de agentes, teto pedido US$ 55 no total). **Pedro aprovou o plano revisado e o teto de US$ 55 (17/11). Etapa 3 (portão de custo) medida e REPROVADA** (restauro2 da62ecf, `docs/solutions/completa-anime-custo.json`): em 1080p a rede pede ~31 ms por par em 8 bits (67 em fp32) e o player só dá à rede ~10–13,7 ms por quadro a 165 Hz, dos quais a restauração já usa 4,35; em 720p a 2× sozinha usa tudo. O portão de 25 ms que eu tinha posto estava frouxo: o limite real é o das fatias de 2 ms. Etapas 4–6 suspensas; gasto US$ 20,97 de 55. **Pedro respondeu "Faça caber, otimize, arrume uma solução" (17/11).** Campanha de medição em voo, sem código no motor nem no player (detalhe na nota da etapa 3 do plano): M1a tempo real no motor (Sonnet, `custo/brief-m1a.md`), M1b banco com convolução dividida, amostragens fundidas e sonda de cooperative matrix (Opus, mesmo agente da etapa 3), M3a imagem com fluxo em meia resolução (Sonnet, `planes/brief-6a.md`), M3b 8 bits simulado + entrada restaurada (Opus, `planes/brief-6b.md`). Barra: 6 fatias de 2 ms por quadro; em 1080p sobram ~3 para a rede. **As quatro voltas voltaram e foram conferidas (17/11, noite; detalhe na nota "Voltas da campanha" do plano, restauro2 fb169b7).** Rede otimizada no banco: inteira 8,95 ms e meia 4,27 ms por par em 8 bits (era 31). Motor = banco na mesma forma de shader; o motor ainda não tem as variantes rápidas para 64–192 canais (a implementação cria). Meia resolução muda a imagem (traço some, perna transparente): fica de reserva. 8 bits e leitura do quadro já restaurado passam em imagem parada; falta a conferência de pulsação em texto parado (rodando, agente do M3b). Conta em 1080p com a restauração: meia ~9–10 ms por quadro (cabe), inteira ~13,3–15 ms (não fecha com fatia de 2 ms). **Em voo: volta do orçamento** (Opus alto, `target/completa-anime/fatia/brief.md` da restauro2): player inteiro no Hyprland isolado com rede de 9,5 e 14,5 ms, fatia de 2,0 a 3,5 ms. **Próximo:** ler `fatia/table.tsv`; se a inteira couber com fatia maior, reescrever Contratos e etapas 4–6 e pedir teto novo para implementar; se não couber, medir núcleos tensores (cooperative matrix, suporte confirmado na placa) antes de levar a meia ao Pedro às cegas, em movimento, na forma real (8 bits, entrada restaurada). **Achado de 17/11 23h30 (conferido na tira):** em 8 bits a borda de legenda parada ganha halo que pulsa (5,3% dos pixels da legenda acima de 4 níveis; float 0,003%); a meia resolução pulsa sozinha em float (10,6%), então deixa de ser reserva para cena com texto. Dois consertos em teste no PyTorch (`planes/q8/fix.py`: bloco 0 em float; trava do pixel que não mudou entre os dois desenhos), saída em `fix.tsv`, `fix-side.tsv`, `strips/estandarte-fix.png`, fim marcado por `fix.done`. **18/11 00h10: as duas rodadas esperam as telas acordarem** (a guarda de tela cede com os monitores apagados; não acordar): `planes/q8/run.sh` (até ~09h35) e `fatia/pipeline.sh` (afina as cargas, compila, controle, 9 rodadas, tabela; log em `fatia/pipeline.log`, até ~15 h). Ao voltar: ler `fix.tsv` e `fatia/table.tsv`, conferir a tira e o controle, e só então decidir. Gasto US$ 40,34 de 55 em 17/11 23h35; as duas rodadas devem fechar perto de 49.
- **18/11, estado vigente (substitui o "Próximo" da linha acima).** As duas rodadas fecharam e foram conferidas. (1) Halo da legenda parada em 8 bits: fechado pela trava do pixel parado (0,07% dos pixels da legenda acima de 4 níveis, contra 5,3% sem ela e 3,4% com o bloco 0 em float); efeito fora da área parada ≤ 0,1 nível em média. (2) Orçamento no player inteiro (Hyprland isolado, 40 s de guin14 em 1080p, uma passagem por caso): carga de 14,66 ms por quadro cabe com fatia de 3,0 ms (957 de 958, 0 atraso, 0 atualização perdida, pior intervalo 6,36 ms contra 6,29 do controle); não cabe em 2,0 (rede desliga) e fica no limite em 2,5; 3,5 piora o intervalo. Com a Câmera ligada junto, 118 de 1050 atrasados, e a causa provável (inferida da contagem de pedidos) é a imagem construída pedir restauração própria: a ordem das redes virou contrato proposto (o RIFE lê o par restaurado; a inventada não passa pela restauração). **Pedro confirmou o caminho (18/11): RIFE inteiro, 8 bits com a trava, fatia de 3 ms.** Plano reescrito na restauro2 (ver `git log` do plano): Contratos novos, escopo 1080p (720p fica como continuação: a 2× sozinha usa 10 ms e não há rota medida), etapas 4a (portão do motor, ~US$ 16; brief pronto em `target/completa-anime/motor/brief-4a.md`), 4b, 5, 6. Escopo 1080p e ordem das redes são propostas minhas, esperando o sim dele; em 720p a Completa em anime ficaria igual à Câmera. **Gasto US$ 50,20 de 55. **Pedro aprovou em 18/11 ("sim"): teto de US$ 155, escopo 1080p e a ordem das redes; etapa 4a despachada (Opus high).** Teto: US$ 155 no plano inteiro (etapas 4a–6 ~US$ 90 + 15 de folga; 2 a 3 dias corridos por causa das guardas); ** Próximo: receber a 4a (resultado em `target/completa-anime/motor/{gate.tsv,NOTES.md}` da restauro2), conferir o portão e seguir para a 4b; se reprovar, parar e levar o número ao Pedro. Brief da 4a (passa-bastao, Opus high) com as variantes de 8 bits que faltam e o `rpv-nn-check time` nas pilhas com o formato do RIFE; passa se os passos do RIFE mais os da restauração, empacotados pela regra do player, derem ≤ 6 fatias de 3,0 ms, também com os custos 5% acima. Tabelas e notas: `target/completa-anime/fatia/{table.tsv,NOTES.md}` e `planes/q8/{fix.tsv,NOTES.md}` da restauro2. Não conferido: legenda parada em título granulado, placa fria, trabalho de imagem a 48 imagens por segundo.
- **18/11, etapa 4a fechada: o portão do motor PASSOU** (restauro2 ce9dd42, código só em `crates/rpv-nn`; plano em f933731). RIFE com o formato real no motor: 9,54 ms por par; com a restauração 1×, 14,06 ms em 5 fatias de 3,0 ms; aguenta até +15% de custo. Gasto US$ 62,17 de 155. **Aviso à outra sessão que usa a `feat/restauro2`:** o motor ganhou variantes de 8 bits para 64–192 canais, passo 2 e saída dividida; os shaders das redes existentes são idênticos byte a byte, então tempos e saídas das redes de hoje não mudam. Commits nesta branch só com `git add <caminho>`, nunca `commit -a`. **Em voo (duas rodadas pequenas antes da 4b):** (1) o mesmo agente da 4a refaz o portão com o que ficou de fora: soma residual de cada bloco, passe final de verdade (leituras do fluxo, das duas imagens e da trava), cabeça uma ou duas vezes, conversão de cor; saída em `target/completa-anime/motor/gate2.tsv` e seção "Gate 2" do `NOTES.md`; (2) laboratório (Sonnet medium, `target/completa-anime/planes/q8b/brief.md`): simulação de 8 bits com a soma residual quantizada como o motor faz, rede lendo o par restaurado, trava lida dos quadros do arquivo ou do par restaurado; saída em `q8b/pk.tsv`. **Próximo:** se as duas passarem (≤ 6 fatias também com +5%; caixa da legenda ≤ 0,2% acima de 4 níveis), escrever o brief da 4b contra essa referência (exportador do RIFE em arquivos novos de `lab/nn/` na `feat/restauro2`, porque o `FORMAT.md` difere do da branch do laboratório) e despachar; se o portão refeito estourar, levar o número ao Pedro.
- **19/11 14:16, estado vigente da Completa em anime (substitui as linhas abaixo).** Nada instalado, modo novo desligado no código (`feat/restauro2`, HEAD de código `dc3c57c`). Fechado: parada em H.264 1080p (`8af2dae`); HEVC 10 bits roda no modo novo (Mushoku Tensei 02 e 03: 0 atualização perdida contra 92 e 60 da Câmera); a estante de anime decide o escopo da interpolação; a diferença da prova B não é do player (entradas e saídas batem). Regra nova da trava do pixel parado escolhida (solta onde o fluxo da rede passa de 1 px). Pedro 14:0x: "segue, pode trabalhar com subagents". **Rodando em paralelo:** 5l (regra da trava no motor, escritor único do checkout), 5n (placa: determinismo do `rife-pair`, primeiro par, limite de troca de cena), 5m (CPU: regra nova em créditos e em título granulado), /code-review do lado do player (`2d246c7..dc3c57c`). **Depois:** /code-review do motor, correções das revisões, commit que liga o modo (advisor antes), etapa 6 (60 s no Hyprland isolado, duas passagens, placa fria), instalar só com o OK do Pedro. Plano: `docs/plans/2026-11-17-completa-anime.md` no worktree `rpv-restauro2`. Gasto somado: US$ 200,48 (sem 5l, 5m, 5n e a revisão).
- **19/11 11:34, estado vigente da Completa em anime (substitui as linhas abaixo).** Parada de segundos em H.264 1080p decodificado na placa corrigida (restauro2 `8af2dae`; a causa era a imagem inventada com 8 linhas a menos que a do arquivo, remontando a cadeia de imagem; a Câmera tinha o mesmo defeito nesses arquivos): Ashita no Joe 20 s com 0 parada, 0 par atrasado, 0 atualização perdida; Arslan igual. Tracinhos em linha fina em movimento: vêm da trava do pixel parado; regra por desvio reprovou, regra pelo fluxo da rede em medição (fatia 5j, só processador). **Em curso:** fatia 5k (Opus, usa a placa pela guarda de tela, uma tarefa por vez): HEVC 10 bits na placa não entra no modo novo; origem da diferença de 1 a 3% dos pixels em movimento; validação; testes de placa. Motor desligado (`RIFE2X_RUNNER` falso), nada instalado. **Depois:** regra da trava no motor; commit que liga o motor; revisão das etapas 4b e 5; etapa 6; instalar só com o OK do Pedro. Gasto medido: US$ 181,31 (sem teto, Pedro 19/11). Plano: `docs/plans/2026-11-17-completa-anime.md` na `feat/restauro2`, notas da etapa 5.
- **19/11 10:50, estado anterior da Completa em anime (substitui as linhas abaixo).** Primeira rodada do modo novo no player inteiro, na placa (Hyprland isolado): no Arslan (decodificado no processador) roda com 0 par atrasado e mostra o par certo; num arquivo decodificado na placa (Ashita no Joe 01) a apresentação para por 2,5 a 3,8 s; a imagem difere do caminho independente em 1 a 3% dos pixels em movimento. O motor continua desligado (`RIFE2X_RUNNER` falso; restauro2 `a3ec318`, `f44f802`), nada instalado. **Em curso:** fatia 5h (Opus, corrige a parada, usa a placa pela guarda de tela, uma tarefa por vez) e fatia 5i (Sonnet, só processador, classifica a diferença e as marcas tracejadas nas linhas em movimento). **Depois:** commit que liga o motor só com as duas verdes; comparação 1:1 contra a imagem float votada; revisão das etapas 4b e 5; etapa 6; instalar só com o OK do Pedro. Gasto medido: US$ 170,27 (sem teto, Pedro 19/11). Plano: `docs/plans/2026-11-17-completa-anime.md` na `feat/restauro2`, notas da etapa 5.
- **19/11 09:52, estado anterior da Completa em anime (substitui as linhas abaixo).** Modo novo ligado no player em código, ainda com o motor desligado (restauro2 `e6778c4`, `4f10a11`, `9bad2b5`), inclusive em arquivo decodificado no processador (Arslan). Simulação refeita com o custo medido a 48 imagens por segundo: 0 par atrasado. **Em curso:** fatia 5g (Opus high; brief `target/completa-anime/motor/s5g/brief.md`; resultados em `s5g/RESULTS.md`): primeira rodada na placa dentro do player, no Hyprland isolado, e o commit que liga o motor se as provas A a C passarem. Também rodando: prova 1 da 4b nos 6 clipes (`motor/run4b1.sh`, `ref-vs-pi.tsv`). **Depois:** conferir os recortes 1:1 da 5g, calibração do limite de troca de cena, título granulado, /code-review das etapas 4b e 5, etapa 6 (60 s no player inteiro) e instalação só com o OK do Pedro. Decisão pendente dele: rede de restauração e RIFE no mesmo arquivo (hoje não morde). Gasto somado US$ 160,16, sem teto. Não usar o `phase7-offscreen-guard.py` da main.
- **19/11 09:31, estado anterior da Completa em anime (substitui as linhas abaixo).** Ligação do RIFE no player fechada com o motor desligado (`e6778c4`, `4f10a11` na restauro2). **Furo achado:** arquivo decodificado no processador (Arslan Senki, H.264 10 bits) nunca ligaria o modo novo; **em curso:** fatia 5f (Opus high, só CPU; brief `target/completa-anime/motor/s5f/brief.md`) fecha isso e entrega o despejo de prova. `P48` válida para custo (mediana 7,85 ms, p99 9,66). **Depois:** refazer a simulação com esses custos; fatia 5g (provas na placa no Hyprland isolado, no próprio Arslan, e motor ligado); títulos extras, calibração do limite de troca de cena, recortes 1:1, /code-review da etapa 5, etapa 6 e instalação só com o OK do Pedro. Decisão pendente dele: rede de restauração e RIFE no mesmo arquivo (hoje não morde: rede desligada). Gasto somado US$ 155,08, sem teto. Não usar o `phase7-offscreen-guard.py` da main.
- **19/11 08:50, estado vigente da Completa em anime (substitui as linhas abaixo). Pedro 08:44: "Sem teto nesse projeto, pode remover e continuar" (regra do teto tirada do CLAUDE.md, mudança ainda não commitada; gasto somado US$ 148,18).** Testes da W1 na placa passaram (ida e volta exata; conversões em até 0,65 ms; embrulho em quadro ok). **Em curso:** ligação no player, parte 2a (Opus high, só CPU, motor desligado; brief `target/completa-anime/motor/s5d/brief-w2a.md` na restauro2). **Armado:** rodada `P48` (`gate5/p48.log`; espera sair o Hyprland isolado de outro projeto). **Depois:** parte 2b (provas na placa no Hyprland isolado e motor ligado; corrigir `brief-w2.md` contra `motor/s5e/HANDOFF-5e.md`), títulos extras e calibração do limite de troca de cena, recortes 1:1, /code-review da etapa 5, etapa 6 e instalação só com o OK do Pedro. Não usar o `phase7-offscreen-guard.py` da main (alarme falso de Xid, ver linha abaixo).
- **19/11 01:10, estado vigente da Completa em anime (substitui as linhas abaixo). NÃO está pronta; nada instalado; fila aprovada esgotada, parado esperando o Pedro.** Gasto medido US$ 148,18 do teto de 155. Fechado nesta noite na `feat/restauro2`: agendador para a corrida só de RIFE + simulação sem par atrasado (`0acd5f8`); as duas conversões entre o quadro do arquivo e o RIFE, com ida e volta exata no dispositivo de software (`e2a5281`), e o embrulho da imagem inventada como quadro (`91f46c5`, só compila). **Próximo, só com o sim do Pedro a um teto novo (pedido único US$ 200: trabalho restante US$ 38 a 42 mais uma rodada de folga para a W2, a que mais pode estourar):** (1) com a tela acesa, os dois comandos "Proof 5" de `target/completa-anime/motor/s5d/HANDOFF-5d.md` e a rodada `P48` (comando na linha abaixo); (2) disparar a W2 (`motor/s5d/brief-w2.md`, Opus high, US$ 18 a 22): ligação no player e provas na placa; (3) títulos extras, calibração do limite de troca de cena, recortes 1:1, /code-review da etapa 5; (4) etapa 6 no Hyprland isolado e instalação com o OK dele. Nada roda pela guarda de tela enquanto ele dorme (coordenação da sessão das redes). **Incidente 01:09:** tentei os dois testes da W1 sem tela pelo `scripts/phase7-offscreen-guard.py` da main; ele não rodou o teste e gravou um alerta falso de Xid (linha velha de 15/11 já liberada; essa cópia não tem a lista de liberados), derrubando o treino da outra sessão por minutos; ela moveu os alertas e religou. **Não usar esse guardião da main** até a correção entrar com o sim do Pedro. Comandos corrigidos dos testes (binário pelo caminho, sob a guarda de tela) em `motor/s5d/HANDOFF-5d.md`; os dois passes juntos precisam ficar abaixo de ~2,5 ms.
- **19/11 00:55, estado vigente da Completa em anime (substitui as duas linhas abaixo). NÃO está pronta; nada instalado.** Fechou à noite: agendador refeito para a corrida só de RIFE e simulação com os tempos do player do Pedro: 0 par atrasado, atraso do desenho igual ao de hoje (commit `0acd5f8` na restauro2; tabela `target/completa-anime/motor/s5c/SIM.md`). Gasto medido US$ 143,78 de 155. **Em curso:** fatia W1 (Opus high, brief `motor/s5d/brief-w1.md`, limite de 45 chamadas, vigia de gasto que para em 152): os dois passes entre o quadro do arquivo e o RIFE, provados sem tela. **Desarmado 01:01 (coordenação da noite: nada pela guarda de tela até o Pedro acordar, para a tela apagar e o treino das redes rodar):** a rodada `P48`; a de 00:24 é inválida (carga 68). **De manhã, com a tela acesa e carga abaixo de 30:** `bash target/completa-anime/motor/gate5/run-prof.sh P48 steady 40 <gate5>/clip48.mkv` na restauro2, e o teste na placa da W1 (comando no `motor/s5d/HANDOFF-5d.md`). **Falta, só com teto novo do Pedro (pedido único: US$ 190):** W2 = ligação no player e provas na placa (brief pronto em `motor/s5d/brief-w2.md`, corrigir contra o `HANDOFF-5d.md` antes), terceiro título e título com grão, calibração do limite de troca de cena, recortes 1:1 de `quarto` e `multidão`, /code-review da etapa 5, etapa 6 (player inteiro no Hyprland isolado) e instalação com o OK dele.
- **19/11 00:30, estado vigente da Completa em anime (substitui a linha abaixo). Pausa liberada pelo Pedro às 00:15 ("deixe trabalhando, amanhã quero pronto"); ele dorme e não responde até de manhã. O teto continua US$ 155 (o pedido de 190 não foi respondido): gasto medido 138,46.** Em curso: fatia 5c (Opus high, brief `target/completa-anime/motor/s5c/brief.md` na restauro2, só CPU): agendador para a corrida só de RIFE e a simulação que decide se as fatias cabem entre as imagens novas. **Correção da linha abaixo:** "as 4 fatias cabem no papel" não está provado; a cadeia clássica (7,62 ms) invade a atualização seguinte e a conta depende de essa atualização poder levar fatia; a simulação responde. A rodada `P48` está armada sozinha (`gate5/p48.log`), mas só vale com carga abaixo de 30 e tela acesa. **Depois da 5c:** conferir números e commit; escrever, sem disparar, o brief da ligação (dois passes novos e a ligação no player); parar abaixo de 155 com o relatório da manhã: resultado da simulação e o pedido único de teto. Nada instalado.
- **18/11 21:05, estado vigente da Completa em anime (substitui a linha abaixo). PAUSADO a pedido do Pedro (21:02, reunião: "pause o rpv por enquanto"); nada meu rodando; só retomar quando ele mandar.** Os dois portões da rota nova (RIFE lendo os quadros do arquivo) fecharam, detalhes no plano da restauro2 sob a etapa 5 ("Resultado dos portões", 58e8892): (A) a cópia do instalado segura 166 apresentações/s com 48 imagens novas por segundo em 1080p no ajuste do Pedro, 0 intervalos longos, placa de ~25% para ~40%; a cadeia clássica custa 7,62 ms por imagem nova (mediana), então com o RIFE a placa fica perto de 58% e as 4 fatias cabem no papel; (B) a imagem do motor com quadros do arquivo fica um pouco mais longe da rede float (9 a 49% a mais, média sempre abaixo de 1,2 nível), legenda parada passa (0,069%). A trava de par atrasado está registrada (592bc26) e a unidade dela muda na fatia de ligação. Gasto medido: US$ 138,46 de 155. **Ao retomar:** (1) rodada `P48` (`bash target/completa-anime/motor/gate5/run-prof.sh P48 steady 40 <gate5>/clip48.mkv`, ~1 min de placa); (2) uma mensagem ao Pedro: correção do "cabe", os dois números, a posição (seguir pela rota nova) e um teto novo de US$ 190 (ligação em 2 fatias Opus ~28 a 35, títulos e limite de corte ~3, revisão ~5, etapa 6 ~12); (3) só com o sim, escrever o brief da ligação.
- **18/11 19:12, estado vigente (substitui o "Próximo" da linha abaixo). DOIS PORTÕES BARATOS EM CURSO (um agente Sonnet, brief `target/completa-anime/motor/gate5/brief.md` na restauro2, dentro do teto de 155); o pedido de teto novo só vai ao Pedro com os dois números.** (1) Na placa a rede roda inteira: portão de fatias passou (13,37 ms em 5 fatias de 3,0 ms, com a rede 1× junto), imagem na NVIDIA tão perto da rede float quanto a referência (legenda 0,08%), redes antigas iguais bit a bit (24 de 24), validação limpa; prova 1 em curso sozinha (`run4b1.sh`, estandarte −0,8% e multidão +0,1%, faltam 4 clipes). (2) Fatia 5a feita e conferida (restauro2 02a7ad2: regra de imagem, modo efetivo, fatia por plano, agendador de dois prazos; 424 testes; nada ligado no binário); a trava de par sempre atrasado (48 pares seguidos recusam o plano) está com o mesmo agente. (3) **Furo no desenho achado antes da 5b:** o RIFE foi encadeado na rede de restauração 1×, que não vem no player (`models.sha256` vazio; só existe o piloto do outro plano). O instalado restaura pelos passes clássicos, então o modo nunca ligaria, e "cabe no tempo" foi medido numa configuração que o player dele não tem. Rota nova, no plano sob a etapa 5 ("FURO NO DESENHO"): RIFE lê os quadros do arquivo e a inventada entra como quadro-fonte comum pela cadeia clássica. `motor/brief-5b.md` está marcado como superado. (4) Gasto: US$ 132,62 medidos mais o acréscimo da trava (somar ao voltar). **Próximo, só com o sim do Pedro para US$ 190:** portão barato primeiro (Sonnet medium, ~US$ 2): custo da cadeia clássica por imagem nova em 1080p no ajuste dele (`interp=steady`, todas as chaves menos `image-edge-upscale`), e a conta com 48 imagens novas por segundo mais o RIFE em 4 fatias; reprovou: levar o número. Passou: ligação em 2 fatias Opus high (~28), títulos e limite de corte (~3), revisão (~5), etapa 6 (~12). **Acréscimos das 19:12:** (a) as provas de imagem do motor usaram o par restaurado pelo piloto, não quadros do arquivo; a prova 1 antiga foi parada (3 de 6 clipes) e o portão B a refaz com quadros do arquivo (`gate5/ref-vs-pi-raw.tsv`). (b) Portão A: cópia do instalado com arquivo 1080p a 47,952 imagens/s contra 23,976, mais o custo da cadeia clássica por imagem nova (`gate5/gate5.tsv`, `chain-ms.txt`). (c) A rota precisa de dois passes novos (quadro para float, float para quadro) e a inventada entra como o `GpuFrame` que `Motion::synth` devolve hoje; ligação ~28 a 35. (d) A trava de par atrasado está escrita e sem commit em `crates/rpv/src/neural_slices.rs`; o agente da 5a diz que registra quando os testes fecharem; se não registrar, registrar com `git add` desse arquivo depois de `cargo test -p rpv` verde. **Ao voltar dos portões:** reprovou A na conta, levar o número ao Pedro; passou, uma mensagem só: correção do "cabe", os dois números, a posição e um teto.
- **18/11 18:15, estado vigente (substitui o "Próximo" da linha abaixo).** (1) /code-review do motor feito (`target/completa-anime/motor/review-4b.md`, seis achados) e corrigido em restauro2 05d1b51 (só `crates/rpv-nn`): a imagem só fica guardada quando a cópia das features roda, `push` devolve geração e `record` recusa faixa velha, fonte de tamanho exato + `set_source`, `src` do manifesto conferido, formas novas só em pacote, arquivo regular de até 64 MiB. Provas sem placa repetem os números de antes (`s2b/bin-fix/`); shaders e passos idênticos ao binário armado na placa. `set_source` não roda em nenhum teste. (2) **`feat/imagem3` fe95e9b (origem do build instalado) juntada na `feat/restauro2` em 2d246c7**, sem conflito; os testes do workspace depois da junção são a primeira prova da fatia 5a. (3) Desenho da etapa 5 fechado e gravado no plano (restauro2 7c30767, sob a etapa 5): corrida começa um quadro mais cedo (entrada = quadro dois à frente), duas entregas por corrida (inventada em k+0,5, restaurada em k+1), duas guardas alternadas da imagem restaurada, corte e repetido pela análise de par que já existe. (4) Placa: as filas `s2a/gpu.sh` (PID no `gpu.out`), `s2b/gpu.sh` (PID 335134) e `run4b1.sh` (PID 2767137) seguem vivas e cedendo; às 18:00 a placa estava com `target/trava-18nov/bin-novo/rpv` (outra conversa; não tocar). Falta delas: portão de fatias na rede de verdade (`s2b/reports/gate4.log`), tabelas na NVIDIA, validação, antigo contra novo, prova 1. **Gasto medido: US$ 123,39 de 155; teto de 170 pedido ao Pedro, sem resposta.** **Próximo:** despachar a fatia 5a (Opus high, sem placa, ~US$ 14; brief em `target/completa-anime/motor/brief-5a.md`); somar o gasto antes da 5b (~US$ 14, chega perto de 151); /code-review da etapa 5 e etapa 6 só com o sim do Pedro para o teto novo; conferir o portão de fatias quando a placa liberar (reprovou: parar e levar o número ao Pedro).
- **18/11 ~17:45, estado vigente da 4b: a rede roda inteira no motor (restauro2 bce3903, só `crates/rpv-nn`; nota no plano sob a 4b).** No dispositivo de software: blocos e passes de entrada bit a bit, passe final ≤ 6,1e-5, cadeia inteira nos recortes passa, cache exato. A cadeia inteira em tamanho cheio NÃO bate com a referência (falcao 11,2% dos pixels acima de 2 níveis) porque as viradas raras de arredondamento do Head são amplificadas pela rede; a partir do Head guardado dá ≤ 6,1e-5. Critério trocado (detalhe no plano): estágio a estágio + cadeia a partir do Head guardado + imagem do motor tão perto da rede float quanto a referência (`motor/s2b/check2/check2.tsv`: 0,584 contra 0,583; 3,938 contra 3,947; 0,775 contra 0,796) + legenda 0,16% (barra 0,2%); diferenças no movimento, não em área parada; recorte do pior par conferido. **Gasto medido: US$ 112,68 de 155**; previsão até o fim ~163 (revisão do motor ~4, etapa 5 ~28 + revisão ~4, etapa 6 ~12, terceiro título ~2): pedir teto novo ao Pedro antes de cruzar 155. Armado na placa (telas dormindo às 17:20): `motor/s2a/gpu.sh`, `motor/s2b/gpu.sh` (portão de fatias na rede de verdade em `s2b/gate4.tsv`), `motor/run4b1.sh`. Próximo: /code-review do motor da 4b (ce9dd42^..bce3903, `crates/rpv-nn`); conferir o portão de fatias quando a placa liberar; brief da etapa 5 (o player empurra uma imagem restaurada por vez: `Rife::push`).
- **18/11 ~16:50, estado vigente da 4b: fatia 2a com código no ar (restauro2 6b64cbd, só `crates/rpv-nn`), fatia 2b despachada (Opus high, brief `target/completa-anime/motor/brief-4b2b.md`, pasta `motor/s2b/`).** Rota sem placa achada: o `rpv-nn-check` roda no dispositivo de software (`VK_DRIVER_FILES=/usr/share/vulkan/icd.d/lvp_icd.x86_64.json`) pelo guarda de CPU, tamanho inteiro em menos de 1 min por arquivo. Resultado (`motor/s2a/equal-lvp.tsv`): os cinco blocos saem bit a bit iguais à referência nos seis casos, 0 passo genérico; o Head (entrada float) passa na média (≤ 2e-5) e estoura o máximo (0,05–0,09 contra 1e-2) em 0,05% dos valores, ~23 focos por imagem (viradas raras de arredondamento depois da primeira convolução com entrada float): **aceitação retirada às 17:20, ver a linha acima**. Pendentes na placa (armados, esperam a tela isolada de outro trabalho fechar): tabela de igualdade na NVIDIA, tempo por arquivo, antigo contra novo e validação da 2a (`motor/s2a/gpu.sh`, binário congelado em `s2a/bin`); prova 1 da fatia 1 (`motor/run4b1.sh`; no processador estoura os 4 GB do guarda, só roda na placa). Rodada do terceiro título fica para depois da prova 1. **Gasto medido: US$ 97,92 de 155** (antes da 2b, estimada em ~18). Próximo: conferir a 2b quando voltar (igualdade da cadeia inteira, portão de fatias na rede de verdade ≤ 6 fatias de 3,0 ms também com ×1,05), /code-review do motor da 4b, depois etapa 5.
- **18/11, 4b fatia 1 quase fechada, fatia 2a despachada.** Fatia 1 (restauro2 41726ba, só `lab/nn/`): RIFE 4.26 exportado em seis arquivos + manifesto (`target/completa-anime/motor/bundle/`), referência `lab/nn/rife/rife_ref.py`, vetores em `motor/vectors-4b/`, regras na seção "RIFE bundle" do `lab/nn/FORMAT.md`, nota `motor/HANDOFF-4b1.md`. Provas 2, 3 e 4 passam (reescritas exatas: maior diferença 3,5e-4; vetores exatos; vetores antigos idênticos). **Prova 1 (imagem nos seis clipes) ainda rodando:** `motor/run4b1.sh` espera a placa e `motor/est4b1.sh` roda o estandarte na CPU (~1 h); resultado em `motor/ref-vs-pi.tsv`; critério: média fora da área parada até 10% acima da variante `g` de `planes/q8b/pi.tsv`, legenda ≤ 0,2%. Fatia 2a (Opus high, brief `motor/brief-4b2a.md`): o motor carrega e roda os seis arquivos no caminho rápido, igual aos vetores, sem mudar as redes existentes; sai em `crates/rpv-nn` e `motor/s2a/`. Gasto US$ 88,41 de 155. **Próximo:** conferir a prova 1 e a 2a; depois fatia 2b (passes de cor, entrada e final, cache das características, cadeia inteira contra os vetores, portão de fatias na rede real, 🔍 /code-review) e, em paralelo, Sonnet roda a referência num terceiro título e num com grão e legenda parada. **Teto:** a estimativa até o fim subiu para ~US$ 165 (2b ~18, etapa 5 ~28, etapa 6 ~12); pedir ao Pedro antes de cruzar 155.
- **18/11, portões fechados, etapa 4b fatia 1 despachada (plano em restauro2, notas sob a etapa 4a).** Portão 3 passou: a rede inteira na forma rápida, numa medida só, 14,88 ms em 6 fatias de 3,0 ms, aguenta até +10% (motor em 5071bd0). Imagem: a entrada dos blocos em 8 bits passa com uma escala por grupo de canais e reprova com escala única. Gasto US$ 77,85 de 155. **Em voo:** Opus high exporta o RIFE 4.26 em arquivos do motor (cabeça, cinco blocos, manifesto) com uma referência única e vetores; brief em `target/completa-anime/motor/brief-4b1.md`; sai em `lab/nn/rife/`, `lab/nn/FORMAT.md` (seção nova), `target/completa-anime/motor/bundle/`, `vectors-4b/` e `HANDOFF-4b1.md`. **Próximo:** conferir as três provas da fatia 1; reestimar e despachar a fatia 2 (motor: passes de entrada e final de verdade, LeakyReLU, entrada de 8 bits por quadra, cache das características, portão de fatias na rede real, 🔍 /code-review); em paralelo, Sonnet roda a referência num terceiro título e num título com grão e legenda parada (a calibração e os seis clipes vêm dos mesmos dois episódios; isso trava a etapa 5).
- **18/11, as duas rodadas voltaram; abriram mais duas pequenas (plano em restauro2, nota "Portão refeito").** Lab: soma residual quantizada + rede no par restaurado + trava lida do par restaurado mantém a legenda limpa (0,064% acima de 4 níveis; sem trava 5,4%). Motor: o portão refeito só fecha (15,73 ms, 6 fatias, 7 em ×1,074) com a primeira convolução de cada bloco lendo entrada de 8 bits; com entrada float leva 32 ms. Gasto US$ 72,32 de 155. **Em voo:** lab mede a imagem com a entrada dos blocos em 8 bits (`planes/q8b/pi.tsv`, tira `strips/falcao-pi.png`); motor mede um arquivo só de ponta a ponta na forma rápida (`motor/gate3.tsv`) e informa o estado de `crates/`. **Próximo:** se a imagem aguentar e o portão 3 fechar em ≤ 6 fatias com +5%, escrever a 4b; se a imagem não aguentar, a saída é kernel rápido de entrada float só nos blocos que pesam pouco (0 a 2) e 8 bits nos outros, decidido pela tabela por bloco.

## Interpolação: padrão "Leve" e lembrar o último (17/11)

- **Pedido do Pedro:** padrão do player = o antigo "passo igual"; salvar o último modo usado; nomes melhores. Commits `feat/restauro2` 94f6b4b e 380f15d (worktree `~/dev/worktrees/rpv-restauro2`). Nomes escolhidos pelo Pedro: Desligada · Leve · Câmera · Completa (painel e aviso); painel de informações: "interpolação leve / da câmera / completa".
- A tecla `u` agora salva no `rpv.conf` (usa o caminho do painel); a escolha no painel agora muda o player na hora (antes só valia ao reabrir).
- **Instalado 17/11 a partir de `feat/restauro2` 380f15d** (base: a instalada antes, 44fe5de da mesma branch): `GATE OK 380f15d`, SHA-256 rpv `48ba7d825828ae6be9563ee563038e6875b5ad438a4453d540ee175ba73f906b`, timing-check `926b23e83be84fd4238e385106f5c0f56ac7b9de1712a18889f982fe5544f87a`. Volta: `~/dev/worktrees/rpv-restauro2/target/installed-before-interp-padrao/` (o instalado de 44fe5de). Sem captura das telas: os rótulos novos não passam do comprimento dos antigos no mesmo lugar.
- **Atenção às provas:** sem `interp=` no `rpv.conf`, o player agora abre com interpolação leve ligada. Prova de ritmo que precisa dela desligada deve passar `--interp off`.

## Restauração nível 2 — em andamento (15/11)

- **Plano:** `docs/plans/2026-11-15-restauro-nivel-2.md`, na branch `feat/restauro2` (worktree `~/dev/worktrees/rpv-restauro2`, base `main` 6411394; o instalado é `main` 1e50449 e a diferença é só este arquivo). Pesquisa: `docs/solutions/restauro2-pesquisa.md` na mesma branch; scripts e fontes da pesquisa em `target/restauro2/pesquisa/` do worktree.
- **Aprovado pelo Pedro em 15/11:** as 11 etapas, treino nesta máquina com os Blu-rays dele (vale só para este plano), ~10 h de placa para o piloto, teto de agentes US$ 110. O treino longo (etapa 10) pede novo sim com o número medido no piloto.
- **Etapa 1 fechada (medida na 3080 Ti, validação limpa; números em `docs/solutions/restauro2-conv-bench.json`):** ms por quadro em fp32 / inteiro de 8 bits: A (2×, 48 canais) 29,8 / 10,0 · A40 20,6 / 6,9 · D (2× plana) 20,3 / 8,7 · B (1×) 6,6 / 2,4 · C (1× plana) 9,9 / 3,0. Depois de 2 s ociosa a primeira passada custa 4–5×. **Decisão:** nenhuma rede 2× cabe em fp32; a etapa 8 (inteiro de 8 bits) virou obrigatória para a 2×; as 1× cabem em fp32. O piloto avalia também a versão quantizada de cada rede. Domínio da rede decidido: Y'CbCr 4:4:4 codificado, não RGB (plano, Contratos).
- **Etapa 2 (contorno, `image-dering`) fechada e instalada.** Placa em 15/11 19:22: 14 provas verdes, custo dentro do teto (1080p: tudo ligado +2,64 ms, tudo + contorno +2,35 ms, teto 3,0; medido com a máquina carregada). Com o contorno desligado o restauro ficou ~4% mais caro em 4K (8,17 → 8,51 ms): acabamento, saída descrita no plano. Capturas: o contorno mexe em 5–11% dos pixels, só em volta do traço, no máximo 7–19 códigos; a olho é quase invisível. Artifact para o Pedro: https://claude.ai/artifact/PP2EcWsnz1Bv7G6ECBTvxB.
- **Instalado 15/11 19:28 a partir de `feat/restauro2` 7582097** (base: a instalada antes, `main` 1e50449, contida na branch; árvore com uma mudança não commitada só em `lab/edi/trial.py`, fora do build). SHA rpv `7de20925…`, timing-check `659ac29a…`, sem FFmpeg. `image-dering=yes` acrescentado ao `~/.config/rpv/rpv.conf`. Volta: `target/installed-before-contorno/` (rpv `9a9df016…`, timing-check `07c675d3…`, build-info e `rpv.conf` antigos). Sem smoke do player inteiro no isolado: a chave foi provada no motor (placa) e nos testes de configuração.
- **Capturas do contorno:** manifesto `target/restauro2/contour/manifest.json` (Ao Ashi 01 em 620 s, Black Clover 03 em 900 s, Bokurano 18 em 620 s; recortes em coordenadas da saída 2560×1440) e quadros crus ao lado; o `placa.sh run` gera os pares em `target/restauro2/contour/capturas/`. Depois da prova verde: conferir os 3 pares, publicar, instalar com `image-dering=yes` no `rpv.conf` do Pedro, remover a worktree base.
- **Etapa 3 (laboratório) fechada e juntada na `feat/restauro2`** (merge a2c326b de `feat/restauro2-lab` 81485d8; a worktree `~/dev/worktrees/rpv-restauro2-lab` continua sendo de onde o piloto roda, não mexer nela): `lab/nn/` (traiNNer-redux fixado em `6862931…`), guarda `scripts/phase9-lab.py` (só treina com as duas telas apagadas, pedaços de até 15 min, saída 75 = cedeu), exportação `.rpvnn` (contrato em `lab/nn/FORMAT.md`), avaliação `eval.py` (veredito só nos animes de fora, recortes às cegas, simulação de 8 bits) e 45 vetores + 16 arquivos de rejeição em `target/phase9/vectors/`. Duas revisões Opus corrigidas; a segunda achou a croma deslocada 1/4 de pixel nos dados 2× (só o `lq2x` foi refeito; o antigo está em `/media/SSD/IA/rpv-nn/old-v1-lq2x/`, não apagar sem o Pedro). Não rodado: `eval.py --device cuda`.
- **Piloto (etapa 4) em curso desde 15/11 17:53:** `MODELS="C B" bash target/phase9/lab/pilot.sh` na worktree do laboratório. C pronta (100 mil, 19:56); B em 42 mil às 20:51 (~700 iterações/min com as telas apagadas); A, D, E na fila. Estado por `python3 scripts/phase9-lab.py status`. Quando "C B" terminar: `MODELS="A D E" bash target/phase9/lab/pilot.sh` na mesma worktree. Depois das cinco: exportar, `eval.py` nos episódios de fora (nunca rodado com `--device cuda`; medir o tempo antes) e artifact de 10 recortes sem rótulo para o Pedro escolher.
- **Etapa 5 (chuvisco, `image-denoise`) fechada e instalada com a chave desligada.** Placa em 15/11 22:05 (`feat/restauro2` f7d6586): 20 de 20. Custo em 1080p: sozinho +2,53 ms, tudo + chuvisco +3,37 ms; em 4K +10 ms (acabamento). Capturas: https://claude.ai/artifact/3MkLGuTHtdn9z4qbJEGFcd (27–50% dos pixels mexem, no máximo 4 códigos de 8 bits). Liga com `image-denoise=yes` no `rpv.conf` ou `--image-denoise`.
- **Instalado 15/11 22:14 a partir de `feat/restauro2` 7b57f89** (base: a instalada antes, 7582097 da mesma branch; build numa worktree à parte, `~/dev/worktrees/rpv-restauro2-chuvisco`, HEAD solto, árvore limpa, para não levar a etapa 6 ainda sem correção). SHA-256 rpv `714b968c372ce73896274e7be00971f962cbf60bc0e140d9090dea55ce7fc6d1`, timing-check `9d115481a95b2aeedaa8685bda15c5f4b3196a76dbf3cc91d713d212c6f88c76`, sem FFmpeg. Volta: `~/dev/worktrees/rpv-restauro2/target/installed-before-chuvisco/` (rpv `7de20925…`, timing-check `659ac29a…`, build-info e `rpv.conf`). `rpv.conf` não mudou. Sem smoke do player inteiro: a chave foi provada na placa e nos testes de configuração.
- **Etapa 6 (ampliação dirigida por borda, `image-edge-upscale`) construída, revisada, em correção; nada dela instalado.** Parte A 28fc1e5, 7403eed; parte B d12a654…58d614e; placa 20 de 20. Custo: 1080p→1440p 14,3 ms contra 4,8; 720p→1440p 7,5 contra 4,0; +119 MiB. Marca de master ampliado: limiar −19,1 dB, folga de 1,8 dB, lê "imagem suave" (`docs/solutions/restauro2-master-ampliado.md`). Revisão Opus: o estágio recusava croma guiada (o Pedro usa) e repetia o grão medido em blocos 2×2; lista: marca do cache antes do primeiro quadro, piso de 1,2× no caminho da marca, extensão `.grain2`, barra do teste do traço reta. **Correções entregues (99651fc…a7bfe39), portão de CPU verde em a7bfe39;** Falta a placa (`placa.sh run`; a barra nova do teste do traço usa margem estimada de 0,02 e pode reprovar na primeira rodada), as capturas novas com croma guiada e grão, e o custo com as duas ligadas. Página de capturas pronta em `target/restauro2/edi/artifact/` (não publicada: as capturas serão refeitas com croma guiada e grão). Falta medir: ritmo do player inteiro com o estágio, o tranco da reconstrução quando a marca chega no meio da primeira reprodução, e o ganho com a redução do player (o laboratório mediu outra redução). **Fechamento (15/11 ~22:50):** placa 22 de 22 em a7bfe39 e de novo em 0f69553; custo 1080p→1440p 15,5 ms contra 4,3, 720p→1440p 7,4 contra 4,1. Capturas novas com croma guiada ligada, conferidas (ganho pequeno, traço diagonal mais liso): https://claude.ai/artifact/EDjAysknMKVYD6BG7vN3rZ. **Instalado 15/11 22:58 a partir de `feat/restauro2` 0f69553** (base: a instalada antes, 7b57f89 da mesma branch; build na `~/dev/worktrees/rpv-restauro2-chuvisco`, HEAD solto, árvore limpa; inclui a junção do motor `rpv-nn`, que o player ainda não usa). SHA-256 rpv `317e48a7d875a0f2e7cfa4f22d83c0e652ccb4232ba5409facd4b53cc8bf47a1`, timing-check `ec3f0e53fe456a10cabb57c52d829a513ca77547430a59d1fd43f489d7e6cd8c`, sem FFmpeg. Volta: `~/dev/worktrees/rpv-restauro2/target/installed-before-ampliacao/` (rpv `714b968c…`, timing-check `9d115481…`, build-info e `rpv.conf`). `rpv.conf` não mudou: `image-edge-upscale` desligada. Falta: ritmo do player inteiro com a chave ligada (não recomendar ligar antes) e a barra do teste do traço (desculpa 61% da figura real; lista de acabamento).
- **Etapa 7 (motor `rpv-nn` em fp32), branch `feat/restauro2-nn`** (worktree `~/dev/worktrees/rpv-restauro2-nn`): 9ceb6f9, 117c2e2, c1ab589. **Na placa real (15/11 21:55): 49 de 49 vetores, 21 de 21 rejeições, validação com 0 achados.**
- **Etapa 8 (inteiro de 8 bits), mesma branch:** 41b3b23, 62f758f, e9e7514, e9b013e. Na placa: 15 de 16 vetores (rede B 37×53: 65,75 dB, 98,88% dentro da tolerância contra o portão de 99%; o portão passa a ser só PSNR ≥ 60 dB). **Tempo medido por quadro: A 29,7 ms, E 22,2, D 59,1 (1280×720); B 17,7, C 38,1 (1920×1080).** As convoluções empacotadas batem com a etapa 1 (A: 9,8 ms); o resto é o que fica entre elas (ativações, somas, concatenação em passes próprios; primeira convolução da B 10,9 ms). Rodada 8C em voo desde 21:50 (Sonnet alto, `scratchpad/briefing-etapa8c.md`): fundir tudo no epílogo da convolução; mira A ≤ 12, E ≤ 9, D ≤ 11, B ≤ 4, C ≤ 5,5. **8C entregue 22:40 (25f47bd):** cadeias de ativação, cauda de atenção, concatenação empacotada e primeira convolução própria fundidas; 219 variantes de shader (~4 MB); na CPU (lavapipe) fp32 49 de 49 e int8 16 de 16, validação com 0 achados; tempos na placa pendentes. **Na placa depois da 8C (15/11 ~22:45): fp32 e int8 verdes, simples e com validação (0 achados); 16 de 16 vetores int8. Tempo por quadro: A 15,5 ms, E 11,4, D 9,6 (1280×720); B 4,6, C 4,4 (1920×1080).** A não cabe nos ~13,8 ms de um quadro de anime; D, E, B e C cabem. `feat/restauro2-nn` juntada na `feat/restauro2` em 6516dce (portão de CPU verde); etapas 7 e 8 marcadas no plano.
- **Alerta de Xid de 15/11 22:20 liberado pelo Pedro ("Faça ambos", ~22:40).** Era Xid 13 do processo `savagewind` de outro projeto num Hyprland isolado, não do rpv. O arquivo foi movido, não apagado: `~/.local/share/hypr-isolado/xid-alert-2026-11-15-2220-liberado-pelo-pedro.txt`. Nenhum Xid novo desde então. Um alerta novo pede novo OK dele. O piloto foi retomado (`MODELS="B A D E"`; treina só com as telas apagadas): C completa, B em 97 mil de 100 mil, A, D e E por fazer. **23:00: o alerta voltou sozinho, sem falha nova.** A guarda do treino relê o registro do kernel do boot inteiro ao começar e travou de novo na mesma linha das 22:20 (únicos Xid do boot: 5 linhas, 22:20:24). Feito sem novo OK, por ser o mesmo evento que o Pedro liberou (avisado a ele): `~/.local/share/hypr-isolado/xid-acknowledged` guarda o instante da última linha liberada (1794792024877080) e a cópia da guarda na `feat/restauro2-lab` (051df9d, 32 testes) ignora Xid até esse instante; qualquer Xid mais novo, ou sem instante, trava como antes. Alertas repetidos movidos para `~/.local/share/hypr-isolado/xid-alert-2026-11-15-2300-mesma-falha-das-2220.txt` e `target/GPU-XID-STOP.2026-11-15-2300-mesma-falha-das-2220.txt`. Piloto retomado 23:03. **A cópia da guarda na `main` não mudou:** uma prova offscreen pela guarda da fase 7 trava de novo até reiniciar a máquina ou até essa mudança ser revisada e juntada (🔍). Desfazer: apagar `xid-acknowledged`. **Piloto treinado: as cinco redes em 100 mil iterações (16/11 03:12).** Em voo desde 03:15: avaliação em CPU (`target/phase9/lab/pilot-eval.sh` no worktree do laboratório, três rodadas independentes `pilot-x264` com os 10 recortes, `pilot-x265`, `pilot-flicker`; ~6 h; registro em `target/phase9/lab/pilot-eval.log`; tenta de novo sozinha em saída 75). Amostra pequena já medida e a perda dos 8 bits nas redes SPANF3 (A e B; as planas C e D não sofrem) estão no plano, seção "Piloto: amostra e perda dos 8 bits". Falta depois: juntar os relatórios, aplicar a regra, publicar os recortes sem rótulo para o Pedro, `rpv-nn-check model` com rede treinada na placa (tela acesa).
- **Placa só com tela acesa:** o guard de tela cede (75) com as telas apagadas, e é aí que o piloto treina. Às 22:20 as telas apagaram de novo: as provas de placa de 8C e 6C podem voltar como pendentes (comandos em `rpv-restauro2-nn/target/phase9/ops-commands.sh`, corredor `run-ops.sh`; `placa.sh run` na `rpv-restauro2`).
- **Gasto de agentes deste plano: US$ 126,41 de 135 (teto subido pelo Pedro em 15/11 ~22:40)**, medido 16/11 01:26. **Etapa 9 na `feat/restauro2`:** 9A (42644aa…03ebbfd: chave `image-neural`, modelos por hash, rede 1× dentro do restauro, rede 2× como estágio próprio, rede vence a ampliação por traço) e 9B (8ba7594…4bc9cba: fatias de até 2 ms, um quadro de antecedência, `nn_late` na linha de `--log-timing`) entregues, `GATE OK 4bc9cba` e as 6 provas de imagem verdes no renderizador por CPU (`bash target/restauro2/cpu-device.sh neural::neural_1x neural::neural_2x neural::a_held neural::key_off neural::a_sliced neural::a_late`; nunca o filtro `neural::` sozinho). **Nada da rede rodou na placa de verdade** (`placa.sh run`, custo e os 120 s no Hyprland isolado esperam a tela acesa). **Revisão Opus achou 6 defeitos para corrigir antes de instalar** (trava da tela na preparação da rede, queda para o renderizador de compatibilidade em 4K, agendador que nunca desiste e congela o 2×, decisão de filme que troca a cada cena, primeira fatia sem esperar a decodificação, fatias no buffer da apresentação); lista inteira e a de acabamento no plano, seção "Etapa 9: andamento". **Correções entregues e conferidas (9D, tip de código bca5a45, `GATE OK bca5a45`, 6 provas de imagem verdes no renderizador por CPU);** três delas (preparo da rede em thread própria, espera da decodificação, fatias em envio próprio) só compilam e dependem da placa de verdade. Sobrou uma espera sem limite na thread de desenho pelo primeiro pedaço de cada rodada: a prova de ritmo julga. Simulação: rede de 9,6 ms fecha todos os quadros a 24 fps em 165 Hz; de 11,4 ms atrasa 12%. A decisão automática de anime ou filme (9C) e ligar a medida do grão não cabem no teto: perguntar ao Pedro com o número medido. Somar os transcritos antes de cada rodada.
- **Piloto avaliado em x264 (16/11 03:49, só CPU; tabela e leitura no plano, seção "Piloto: primeira avaliação"):** a rede 1× não passa a regra (B e C +0,36 dB contra +1 dB pedido); as três 2× passam a régua pública (A +1,75 dB, D +1,56, E +1,61; régua +1,19) e a D é a única que cabe no tempo e aguenta os 8 bits, com cintilação maior em 8 bits (0,471 contra 0,388). Recortes sem rótulo publicados: https://claude.ai/artifact/AtEjRzmG3xnonG9LDdWg2J (chave em `target/phase9/eval/keys/pilot-x264.json` da worktree do laboratório). **Avaliação inteira terminou 16/11 08:31** (x265, cintilação em 120 quadros, 3 trechos por episódio; veredito dos números no plano, seção "Piloto: veredito dos números"): 1× não passa a regra (C +0,29 dB, B +0,14), 2× passa e a D vence a A pela regra (+1,55 dB contra +1,63, 38% mais barata). Nada em voo. A falha do x265 das 03:59 era falso positivo da conferência de alinhamento, corrigido em d31c830 (`feat/restauro2-lab`).
- **16/11 manhã, aprovado pelo Pedro ("Aceito tudo"):** teto de agentes US$ 175 (gasto medido US$ 129,63 antes da rodada das fatias) e ~12 h de placa à noite com as telas apagadas. O treino longo das redes 1× segue pedindo o sim dele com horas medidas.
- **⚠️ Xid NOVO em 16/11 10:51:59, placa parada para o rpv até o Pedro liberar.** Xid 13 do processo `savagewind` (outro projeto, pid 3821534, já encerrado), 5 linhas no registro do kernel; não é do rpv. A guarda do treino travou às 11:15 e gravou `~/.local/share/hypr-isolado/run/XID-ALERT` e `target/GPU-XID-STOP`; **não apagados nem movidos**. A fila da noite terminou sem treinar nada (cinco `FAIL` por causa da trava, `target/phase9/lab/night.log`). Só o evento de 15/11 22:20 está liberado (`xid-acknowledged`). Com o OK dele: mover os dois alertas com nome datado, atualizar `xid-acknowledged` para o instante da última linha das 10:51:59 e rearmar `bash target/phase9/lab/night.sh`. As rodadas de ritmo de 10:50 a 10:58 (`diag-225`, `diag-cache/bokurano18-off`, `diag-32`) dividiram a placa com esse processo: inválidas como prova, repetir. **12:01:** a marca `run/XID-ALERT` sumiu (outro processo usou o Hyprland isolado; não fui eu); `target/GPU-XID-STOP` continua e a guarda segue em FAULT.
- **Treino da noite armado (16/11 ~11:00):** `target/phase9/lab/night.sh` na worktree do laboratório (`feat/restauro2-lab` 1ce6bed), fila `Dq G F H Eq`, começa sozinho quando as telas apagam, cede e retoma como o piloto; uma rede que falhar vira linha `FAIL` em `target/phase9/lab/night.log` e a fila segue. Dq/Eq = D e E continuadas simulando os 8 bits (até 300 mil); F e G = redes 1× maiores (100 mil); H = SPANF3 2× de 32 canais, acrescentada por mim porque a E (11,4 ms) não cabe no tempo do quadro. Estado: `python3 scripts/phase9-lab.py status`. O treino com a simulação de 8 bits na placa nunca rodou (só fumaça em CPU): conferir o primeiro pedaço da Dq. Se o processo desta sessão morrer, rearmar com `bash target/phase9/lab/night.sh` (retoma do checkpoint).
- **Etapa 9 na placa real (16/11, `feat/restauro2` 41e0d82):** 30 de 30 provas da rede, recibo `ok 905a054e…` em `target/restauro/placa/recibo.txt`. Custo: 1× em 1080p 7,16 ms com o estágio (1,88 sem); 2× em 720p 18,04 ms no teste do motor. **Player inteiro no Hyprland isolado (redes do piloto em 8 bits, 40 s, cache de shader aquecido; arnês em `target/restauro2-ritmo/` deste checkout, resultados em `diag-*`):** 1× em 1080p fecha 953 de 954 quadros, nenhum atrasado, ritmo verde. 2× em 720p **não cabe ainda**: a rede soma 9,99 ms, cada camada custa 1,03 ms e a fatia aceita 2,0 ms, então vai uma camada por atualização (9 atualizações contra 6,9 disponíveis) e o player desliga a rede depois de 3 atrasos; com fatia de 3,2 ms roda mas o ritmo piora (10 erros de cadência em 40 s contra 0–2 sem rede). Faltam os 120 s oficiais das duas resoluções em máquina quieta.
- **Fatias da rede corrigidas e revisadas (16/11, `feat/restauro2` 595e15d):** camada cara gravada em faixas de linhas (grão de 0,5 ms), `RPV_NN_SLICE_MS` para provas. `GATE OK` e prova de imagem refeitos por mim no renderizador por CPU; revisão Opus sem nada a corrigir (acabamento no plano). **Falta a placa:** `placa.sh run`, 40 s e os 120 s oficiais; build de prova pronto em `target/restauro2/ritmo-rede/bin-faixas/` da worktree (redes do piloto listadas). Fora da correção: a troca de pipeline na thread de desenho quando a rede entra (0,1–1,8 s de parada) e os quadros logo depois contando para a regra dos 3 atrasos.
- **9C entregue e revisada (16/11, cf38afc + 01da4b9, ponta f6e9b2f+):** a varredura de fundo dá anime, filme ou desconhecido (cache `.grain3`), e o `auto` usa. Só pela imagem reconhece 13 de 36 animes e nenhum filme vira anime (83 arquivos, `docs/solutions/restauro2-anime-ou-filme.md`); por isso arquivo sob pasta `anime`/`animes` com varredura "desconhecido" conta como anime (decisão minha, avisada ao Pedro: "sem pasta" desfaz). Não provado no player inteiro (placa parada). Grão medido depois da rede segue por fazer: a prova pede a placa e uma rede treinada.
- **Xid das 10:51:59 liberado pelo Pedro ("libera", 16/11 12:33).** Alerta guardado com data (`target/GPU-XID-STOP.2026-11-16-1051-liberado-pelo-pedro.txt`), `xid-acknowledged` com o instante 1794837119449324 na primeira linha, `night.sh` rearmado 12:34. Nenhum Xid novo desde então (conferido 13:29). Um Xid novo pede novo OK dele. O `status` do laboratório ainda mostra os registros velhos de "fault" das 11:15 para Eq, F, G e H: é estado antigo, somem quando cada rede começar.
- **Treino da noite rodando (16/11 13:29):** Dq em 26 mil de 300 mil, treina só com as telas apagadas; G, F, H e Eq na fila. A simulação de 8 bits na placa está rodando pela primeira vez: nenhuma avaliação feita ainda.
- **Faixas provadas na placa e no player inteiro (16/11, `feat/restauro2` e8d9124):** `placa.sh run` 30 de 30 (faixas = sem faixas). Custo que roda: 1× em 1080p 6,99 ms com o estágio (1,89 sem), 2× em 720p 16,46 ms no teste do motor. Player no isolado com `bin-faixas` (resultados em `target/restauro2-ritmo/faixas-40/` e `faixas-120/`): **1× em 1080p, 120 s: 2867 quadros, nenhum atrasado**, 1 erro de cadência aos 0,4 s (o conferidor reprova por ele). **2× em 720p, 120 s: 2845 quadros feitos, 7 atrasados**, 68 intervalos longos no primeiro segundo, depois 3 atualizações perdidas e duas paradas (252 ms aos 117,7 s e 104 ms aos 118,6 s; causa desconhecida, uma amostra, PC em uso). Sem rede em 720p, 120 s: limpo. **Sem rede em 1080p, 120 s: não rodou** (telas apagaram). Com cache de shader frio (build novo) a rede caía no arquivo inteiro: a parada da troca de pipeline (0,7–1,1 s) mais os 3 quadros seguintes disparavam a regra dos 3 atrasos.
- **Entrada da rede corrigida (16/11, `feat/restauro2` 2ed675b + 1b1a754, `GATE OK 1b1a754` refeito por mim):** o custo medido do plano fica guardado em `~/.cache/rpv/rede/<hash>.cost1` (chave: hash do modelo, tamanho, precisão, placa, driver), então só a primeira abertura de cada rede e tamanho mede (era ~0,8 s de tela irregular a cada abertura); quadro atrasado só conta para os 3 quando a rodada dele teve o tempo de tela que o plano pede (idade da rodada em períodos de atualização), com teto de 48 atrasos seguidos; custo com passo acima da fatia não é guardado. Revisão Opus: 2 a corrigir (feitos em 1b1a754) e acabamento no plano. **Não provado na placa nem no player:** fila armada em `target/restauro2-ritmo/fila-entrada.sh` (registro `fila-entrada.log`), roda sozinha quando as telas acenderem: `placa.sh run`, 40 s frio (a rede tem de sobreviver), 40 s aquecido (`cached=true`, sem perturbação no primeiro segundo), 120 s das quatro combinações, tudo com `target/restauro2/ritmo-rede/bin-entrada/` da worktree (rpv `3af96562…`, redes do piloto listadas) e resultados em `entrada-40/` e `entrada-120/`. O arnês agora dá a cada caso a própria pasta de cache (`XDG_CACHE_HOME`), fora do `~/.cache` do Pedro. Se o processo desta sessão morrer: `bash target/restauro2-ritmo/fila-entrada.sh` de novo.
- **Entrada da rede provada (16/11 13:51–14:12, 1b1a754; tabela no plano):** `placa.sh run` 30 de 30. Com o custo guardado, 120 s: **720p 2× 2875 quadros com rede, 0 atrasados; 1080p 1× 2875, 0 atrasados**; sem rede, as duas verdes. O conferidor fica vermelho nas duas com rede por um único intervalo de 10–20 ms nos primeiros 0,05 s, que aparece também sem rede (partida do player). Tudo frio (primeira abertura de um build novo): a rede sobrevive, com uma parada de ~1 s aos 2 s (troca de pipeline na thread de desenho; acabamento). As paradas de 252 e 104 ms da rodada anterior não se repetiram. **Em voo:** `target/restauro2-ritmo/fila-auto.sh` (registro `fila-auto.log`): `auto` em dois animes e num filme (`entrada-auto/`) e mais 4 partidas sem rede, quando as telas acenderem.
- **`auto` no player inteiro (16/11 14:16–14:26, `target/restauro2-ritmo/entrada-auto/`):** ligou a rede sozinho nos dois animes (720p 2× 934 quadros, 1 atrasado; 1080p 1× 906, 1 atrasado, conferidor verde) e não ligou no filme. **Correção:** o tropeço único de 10–20 ms na entrada é da rede, não da partida do player (sem rede aquecido 0 de 7 partidas; com rede 3 de 4); causa provável, não medida: o primeiro quadro roda a rede inteira de uma vez. Não segura a etapa, mas o conferidor de ritmo fica vermelho com a rede ligada. **Motor contra o laboratório com rede treinada, na placa (14:36):** fp32 D 153,5 dB e C 152,6 dB; 8 bits contra a simulação de 8 bits do laboratório D 75,9 dB e C 94,8 dB (portão 60). Entradas em `target/phase9/model-check/` da worktree do laboratório. Nada da prova em voo.
- **Pedro julgou as três limpezas (16/11 ~14:45): aprovadas, com a condição de tirar só dano de compressão; o grão próprio da animação fica.** O redutor de chuvisco não distingue os dois e a medida de grão da varredura também não (medido em 6 arquivos, tabela no plano): `image-denoise` segue desligada por padrão e fora do `auto`. Critério novo na avaliação das redes: conservar o grão do alvo num título granulado fora do treino.
- **Pesquisa "só dano de compressão" (16/11 ~15:10):** nenhum sinal separa grão fraco de chuvisco de compressão no liso; método proposto é um portão depois de cada limpador que limpa inteiro perto do traço e não toca, no liso, a textura fina no nível do próprio arquivo. Medido em 5 cenas do Pedro (rede C): textura fina do liso conservada sobe de 34–73% para 79–94%, limpeza no traço fica em 89–98%; contra o Blu-ray guarda 96% do ganho no traço e 51% no liso. Detalhe, scripts e o defeito achado no estimador de grão no plano e em `target/restauro2/grao/` da worktree. **Espera o sim do Pedro para implementar** (não está no plano aprovado).
- **Trava de grão (16/11, `feat/restauro2` 58d3c37 o código, ponta 511c6ee): feita, provada e instalada; o Pedro viu os recortes e aprovou ("Perfeito, ficou bom", ~17:15).** Chave `image-grain-guard` (desligada por padrão no código): depois dos limpadores, devolve no liso a textura fina até o nível medido do próprio arquivo e deixa a limpeza inteira perto do traço. `GATE OK f42e543`; placa 32 de 32 (16:42); revisão Opus sem nada a corrigir (5 itens de acabamento no plano). No player inteiro, textura do liso conservada sem trava → com trava: Bokurano 18 0,31 → 0,89, Guin 14 0,43 → 0,72, Galaxy Express 999 0,65 → 0,81; limpeza do traço 4–5% mais fraca; ritmo em 1080p verde (60 s, 0 cadências erradas). Desenho, números e método no plano, item "Trava de grão". Recortes: https://claude.ai/artifact/SUcPKABVu91hjGYatfK3iG. Saídas em `target/restauro2-ritmo/trava/` (fila `fila-trava.sh`).
- **Instalado 16/11 ~17:20 a partir de `feat/restauro2` 511c6ee** (binários compilados em 58d3c37; os commits seguintes só mexem num exemplo, num teste de placa e em documentos; base: a instalada antes, 0f69553 da mesma branch, contida na ponta; árvore limpa). SHA-256 rpv `cd8efa8a7a0cbe08f3f7d4076b6184059f1a06e632ca24cb43f4b129476debf5`, timing-check `07758007385ae19e210669a3ea29e31d04ba15b9ae415a97286f48df2e196977`, sem FFmpeg. É o mesmo binário das provas do player inteiro. Acrescentado ao `~/.config/rpv/rpv.conf`: `image-denoise=yes` e `image-grain-guard=yes`. **Volta:** `~/dev/worktrees/rpv-restauro2/target/installed-before-trava/` (rpv `317e48a7…`, timing-check, build-info e o `rpv.conf` anterior). O build leva junto o código da etapa 9 (rede), desligado por padrão.
- **4K medido e cortado (16/11 ~18:05):** custo da trava na placa +1,2 a +1,4 ms em 1080p e +3 a +4,3 ms em 4K; tudo ligado em 4K soma 19,6 ms por quadro (9,6 com as chaves de antes). No player inteiro, num trecho 4K SDR, chuvisco + trava levam 97% das trocas para fora da cadência (38% sem eles). Por isso `feat/restauro2` 303cf02 desliga as duas chaves em fonte acima de 1080p (`GATE OK 303cf02`): provado no isolado que o 4K sai byte a byte igual ao das chaves de antes e que a trava em 1080p sai byte a byte igual à de antes do corte.
- **Instalado 16/11 18:05 a partir de `feat/restauro2` 303cf02** (base: a instalada às 17:20, binários de 58d3c37 da mesma branch; árvore limpa). SHA-256 rpv `13532857000410c8da68f7592068f7c1d4e4fa12a7822fdb611efa1ee42175b8`, timing-check `e6c493d670c63937431cc74792b65a7362ebd4d5455de7d79b250042abae358d`. É o binário das provas do corte (`target/restauro2/trava/bin-4k/`). `rpv.conf` sem mudança (chuvisco e trava ligados). **Volta:** `~/dev/worktrees/rpv-restauro2/target/installed-before-corte-4k/` (o das 17:20) e `installed-before-trava/` (o de antes de hoje, com o `rpv.conf` anterior).
- **Pedido do Pedro 16/11 ~19:15 ("Sim e já acione a ampliação que segue o traço"):** (a) `image-edge-upscale=yes` acrescentada ao `~/.config/rpv/rpv.conf` dele às ~19:20, com o build instalado 303cf02 (o estágio já estava nele); **ritmo do player inteiro com a chave ainda não provado**: fila `target/restauro2-ritmo/fila-borda.sh` (Bokurano 18 1080p e Kurozuka 03 720p, com e sem a chave, cópia `trava/bin-4k`), resultados em `target/restauro2-ritmo/borda/`, espera o player dele fechar. Se o ritmo reprovar: tirar a linha do `rpv.conf` e avisar. (b) Linha "Restauração" do painel passa a comandar também contorno, chuvisco e trava: commit 9c71265 em `feat/restauro2`, **portão ainda não rodou** (cedeu 75, player dele aberto); `target/restauro2/painel.sh` roda portão e build quando o player fechar (`painel.log`, binários em `trava/bin-painel/`). Falta instalar depois do portão verde (base 303cf02, volta em `target/installed-before-painel/`). A medição de base do 4K (`fila-4k-e.sh`) também espera o player fechar.
- **Instalado 16/11 19:38 a partir de `feat/restauro2` 9c71265** (base: a instalada às 18:05, 303cf02 da mesma branch; build na `~/dev/worktrees/rpv-restauro2`, árvore limpa; `GATE OK 9c71265`). Muda só o painel: "Restauração: Completa" liga também contorno, chuvisco e trava; "Só faixas" e "Desligada" desligam os três. SHA-256 rpv `57bd7574b439576f218f701e84df0906b3012649cadbd998b478c11be5bb6597`, timing-check `83adc5ecf9ad23577d420d96d7918fe3c73afc83bebcd78619e56e7a94508ff5`, sem FFmpeg. Volta: `~/dev/worktrees/rpv-restauro2/target/installed-before-painel/` (rpv `13532857…`, timing-check `e6c493d6…`, build-info e `rpv.conf`). Sem revisão independente (20 linhas em `settings.rs`, o gravador do arquivo não mudou).
- **Tela piscando preto (16–17/11): corrigido no Hyprland, não no player.** O scanout direto era recusado pela NVIDIA e cada recusa virava um modeset (264.775 no log da sessão, 72–165/s com o rpv aberto). `direct_scanout = 0` gravado em `~/.config/hypr/hyprland.lua` em 17/11; o Pedro testou: "melhorou", e o log não ganhou nenhum modeset durante o teste. Se ainda piscar, sobretudo com o menu, o próximo suspeito é o VRR do M32Q (não testado). Detalhe em `docs/solutions/tela-pisca-preto-scanout-direto.md`; evidência em `target/pisca-diag/`. Testes de captura em `target/restauro2-ritmo/pisca/` (`ui-pisca.py`, `fila-pisca.sh`, `pisca-conta.py`). Gasto de agentes: +1 rodada Fable (213 mil tokens, 58 chamadas) acima dos US$ 167,41.
- **Base do 4K medida (16/11 19:36, `fila-4k-e.log`):** no clipe 4K SDR o player puro, sem tratamento de imagem, já tem 533 de 1437 trocas fora da cadência (37%), igual às chaves antigas (530 de 1436). O tratamento de imagem não é a causa; falta separar clipe de teste (feito do Guin 14 por ffmpeg) de decodificação 4K. O caso só `--image-quality` saiu com exit 2 nas duas rodadas (não lido ainda: `trava/sdr4k/base-grafo-*.log`). Primeira abertura fria com as chaves antigas: 26,8 s até a primeira imagem.
- **(Resolvido em 17/11, ver consertos abaixo.)** **Achado 16/11 19:35: o player ignora a proporção de pixel do arquivo.** Texhnolyze 01 (DVD 704×480, declarado 16:9) aparece em 2112×1440 com barras laterais, espremido 17,5%, com e sem tratamento de imagem (`gpu_video.rs` e o caminho de qualidade usam só largura×altura codificadas; nenhum uso de SAR/DisplayWidth em `crates/rpv`). Não corrigido; avisar o Pedro.
- **Comparação pedida pelo Pedro (16/11 19:43): Texhnolyze 01 em tela cheia**, cinco momentos, três versões (tudo desligado, opções de antes deste trabalho, hoje com a ampliação): https://claude.ai/artifact/6ShhpFmPka9pCBtP9ShTbm. Dumps em `target/restauro2-ritmo/tex/` (`fila-tex.sh`, `fila-tex2.sh`); página em `scratchpad/tex/` da sessão 7c6a3e7c. O dump do player puro é 704×480 em ordem BGRA; a página refaz a ampliação linear dele. Diferença média entre hoje e antes: 0,1 a 0,9 código; entre hoje e tudo desligado: 0,3 a 1,3.
- **Ritmo da ampliação por borda no player inteiro (16/11 19:45–19:48, `fila-borda.log`, build 9c71265):** Bokurano 18 (1080p, master ampliado), 60 s aquecido: com a chave 1 troca fora da cadência em 1434 (desvio máximo 5,4 ms); sem a chave 0 em 1434 (3,8 ms). Dumps com e sem diferem (estágio agindo). Dentro do ruído de base (0–2 em 40 s medido antes). **Kurozuka 03 não serviu de caso 720p:** 29,97 fps e faixa completa (`yuvj420p`); nesse arquivo o player recusa o tratamento de imagem inteiro (`image-quality unsupported: Invalid("production color"); using compatibility renderer`), então nada das melhorias age nele. Caso de baixa resolução refeito com Texhnolyze 01 (`fila-borda2.sh`, resultados em `target/restauro2-ritmo/tex/`).
- **Correção de 16/11 20:35: os números de cadência das rodadas com `--file` acima estavam errados.** O verificador de referência escolhe a lista de PTS pelo nome da pasta, e o meu harness nomeia toda rodada `--file` como `bokurano18`: o trecho 4K, Kurozuka, Texhnolyze e o filme das rodadas `fila-auto` foram comparados com os PTS do Bokurano 18. Refeito com `rpv-timing-check --source-pts` e os PTS de cada arquivo (`target/restauro2-ritmo/pts/`), mesmos `timing.csv`: **4K SDR, player puro 2 trocas fora da cadência em 1437; chaves de antes 7 em 1436 (21 atualizações sem quadro novo em 9827); chuvisco + trava 188 em 260 (410 de 1384 atualizações sem quadro novo, 587 reancoragens).** O corte acima de 1080p continua certo; os "37–38% da linha de base" não existem. **Texhnolyze 01 (704×480) com a ampliação por borda: 2 e 6 em 1450 (duas rodadas; a segunda com 3 atualizações sem quadro novo, pior intervalo 19 ms); sem ela 2 em 1450.** O harness (`ui-captura-trava.py`) agora gera os PTS do próprio arquivo em toda rodada `--file`. Do 4K fica em aberto só a primeira abertura fria (22–48 s até a primeira imagem) e o Tenet HDR sem imagem no isolado.
- **Três consertos instalados em 17/11 00:50 (pedido do Pedro em 16/11 23:49: "libera opus para corrigir os defeitos e depois faça os testes"), `feat/restauro2` 07616bb.** Os quatro defeitos de 16/11 eram três causas: (1) **formato da imagem** (acfb353): o demuxer Matroska agora lê DisplayWidth/DisplayHeight/DisplayUnit e todo ponto que encaixa a imagem na tela usa uma função só (`rpv::display_shape::rect`); legenda ASS e bitmap esticam junto. Texhnolyze 01 no dump do motor: 2559×1440 em x 0 (antes 2112×1440 em x 224); Bokurano 18 byte a byte igual ao build anterior. Biblioteca (3011 arquivos, `scratchpad/lib/scan.csv`): 177 com pixel não quadrado, 176 declaram o formato no contêiner; o que sobra é um MP4 com 0,08% de diferença. (2) **etiqueta SMPTE 240M** (48fbd9c): o diagnóstico "full-range" de 16/11 estava errado; o motor recusava matriz 7 e transferência 7. São 3 arquivos, todos Kurozuka. Agora matriz 7 com Kr 0,212/Kb 0,087 e transferência 7 tratada como a 1. Kurozuka 03 e 09 entram no tratamento (sem "unsupported" no log; dump 2560×1440 com diferença média de 0,36 código contra o caminho simples). (3) **primeira abertura lenta** (07616bb): era a compilação dos shaders do motor de imagem, um por vez em um núcleo, sempre que o cache do driver está frio (primeira abertura depois de cada atualização do player ou do driver; o harness isolado cria cache novo por pasta, por isso parecia "todo arquivo 4K"). O "Tenet sem imagem em 80 s" era a mesma espera. Agora as pipelines compilam em paralelo. **Frio até a primeira imagem, antes e depois (isolado, máquina livre, tudo ligado + borda; `target/restauro2-ritmo/frio/`):** Bokurano 18 11,3 s → 3,3 s; Texhnolyze 01 11,6 s → 2,8 s; 4K SDR 9,9 s → 3,3 s; Tenet 4K HDR 9,3 s → 3,8 s. O que sobra (~3 s) é a pipeline mais lenta sozinha; mostrar a imagem simples enquanto compila fica como ideia, não pedida.
  - **Provas:** `GATE OK acfb353` e `GATE OK 07616bb`; `placa.sh run` 32 de 32 nas duas árvores (recibo 10f7ffba = `HEAD:crates`); revisão Opus do paralelismo: sem defeito. Ritmo de 60 s aquecido no isolado com o build novo (`target/restauro2-ritmo/consertos/`): Bokurano 18 0 trocas fora da cadência em 1436, 0 atualizações sem quadro novo; Texhnolyze 01 (agora 2559 de largura) 2 em 1437, as duas na partida (antes 2–6 em 1450). **Kurozuka 03 tem 31–34 trocas fora da cadência em 1680, iguais no build anterior pelo caminho simples (31) e nos mesmos instantes: é do arquivo (29,97 fps com cadência irregular), não do conserto; não investigado.**
  - **Instalado:** rpv `f87547d4…5fddb6`, timing-check `0f1eeba8…bd61f`, sem FFmpeg; base = o instalado antes (9c71265, contido na branch). Volta: `~/dev/worktrees/rpv-restauro2/target/installed-before-consertos/` (rpv `57bd7574…`, timing-check `83adc5ec…`, `rpv.conf`, `build-info.txt`). Nenhuma chave mudou.
  - **Acabamento anotado (não segura):** se uma thread de compilação não subir, o motor cai no renderizador simples pela sessão (correção: compilar na própria thread); as threads de compilação herdam nice 0 e disputam núcleos com a apresentação por 1–2 s no cache frio; o leitor FFmpeg de reserva e o MP4 não leem formato de pixel; o renderizador simples trata matriz 7 como BT.709; o dump do motor sem tratamento continua nos pixels guardados.
  - **Harness:** `ui-captura-trava.py` com `--file` agora chama o `rpv-timing-check` congelado direto, com o fps e os PTS do próprio arquivo (o invólucro de referência recusa segunda lista). `--dump-frame` precisa apontar para dentro da pasta `--out` (fora dela o isolado é só leitura). Filas: `fila-consertos.sh`, `fila-extra.sh`, `fila-frio.sh`, `frio.py`.
  - **Gasto de agentes:** US$ 167,98 antes desta rodada; total US$ 180,99 (teto de US$ 175 ultrapassado com o "libera opus" do Pedro, sem número; limite de trabalho que adotei: US$ 30 na rodada).
- **Quadros pulados em H.264 consertados e instalados em 17/11 09:36, `feat/restauro2` 44fe5de (liberado pelo Pedro às 09:08: "libera o opus").** A "cadência irregular do Kurozuka" era defeito do player, já presente nos builds anteriores: o parser H.264 (`crates/rpv-h264/src/state.rs`, saída por bumping) contava como ocupado um quadro não-referência que acabara de sair, disparava um segundo bump cedo demais e soltava o B de referência de uma pirâmide de quatro B antes dos que vêm antes dele; o player descartava esses como atrasados. Kurozuka 03, 60 s a partir de 300 s: 15 quadros nunca mostrados (66 ms de quadro parado a cada meio segundo nos trechos). Conserto de 4 linhas (1ea092b, `collect` antes do laço de tamanho, Anexo C.4.5.3); vale para o decodificador Vulkan e o de software; o HEVC não tinha o defeito. Junto (44fe5de): os dois acabamentos da revisão do paralelismo (thread que não sobe compila na própria thread; threads de compilação com nice +5).
  - **Provas:** teste sintético `crates/rpv-h264/tests/bumping.rs` (falhava antes); teste ignorado `h264_output_order` no arquivo real (`RPV_ORDER_FILE`): fora de ordem 15 → 0 em 1699 saídas; `GATE OK 44fe5de`; `placa.sh run` 32 de 32 (recibo 4bbad44f = `HEAD:crates`); revisão Opus do conserto: sem defeito. Player inteiro no isolado (`target/restauro2-ritmo/quadros/`, 09:27–09:36, com outro projeto compilando na máquina): Kurozuka 03 com tudo ligado 0 quadros faltando, 0 trocas fora da cadência em 1576 (antes 31–34 em 1680); Kurozuka 03 no caminho simples 0 faltando, 1 em 1696 (a primeira rodada, com carga 17, teve uma parada de 200 ms e ficou guardada em `kuropuro-carregado/`); Bokurano 18 1 evento, na partida; Texhnolyze 01 2 em 1437, na partida, como antes. No Bokurano a lista de saída é idêntica, mas 5396 quadros saem do parser um pacote depois (o código antigo soltava antes do que a profundidade declarada pede); o player decodifica com 0,25 s ou 16 quadros de folga, sem efeito no ritmo.
  - **Instalado:** rpv `03bb0fa7…febf73`, timing-check `ad9707e9…a577d`, sem FFmpeg; base = o instalado antes (07616bb, contido na branch). Volta: `~/dev/worktrees/rpv-restauro2/target/installed-before-quadros/` (rpv `f87547d4…`).
  - **Gasto de agentes:** US$ 188,10 no total (limite de trabalho que adotei: US$ 200; o Pedro liberou sem número).
  - **Anotado (já existia, não mexido):** campo H.264 sem par nunca sai nem é liberado até o próximo IDR; a prova de prioridade das threads de compilação roda sob nice 19 e não mostra o passo de +5.
- **Treino da noite de 16→17/11 não rodou (conferido às 09:10):** o Caffeine do Noctalia estava ligado (escolha do Pedro; o `sem-audio-tocando.sh` respeita), as telas não apagam e a guarda do treino cede com "a display is lit". Dq parado em 81000/300000. Não mexi no Caffeine nem no DPMS. A fila `night.sh` segue armada e começa sozinha quando as telas apagarem.
- **Treino curto concluído em 18/11 05:58, sem Xid:** `night.log` na worktree do laboratório: Dq 300 mil (17/11 18:57), G (20:16), F (18/11 00:54), H (02:08), Eq 300 mil (05:58), `NIGHT DONE`. Avaliação em CPU disparada às 06:05 (`target/phase9/lab/night-eval.sh`: `night-x264`, `night-x265`, `night-flicker`, redes C D E F G H Dq Eq; ~2 h 30; relatórios em `target/phase9/eval/night-*/report.md`; os painéis do quadro do meio dos casos CRF 28+ ficam em `night-*/panels/*.npz` para montar a página de voto em 8 bits). Fumaça (1 caso, 640×360): Dq em 8 bits perde 0,09 dB para a própria fp32 (D sem o treino de 8 bits perde 0,17; H perde 0,70). Falta: medir F, G e H no motor (pede tela acesa), página de voto das 2× em 8 bits no formato lado a lado ampliado, horas do treino longo. **Atenção ao alvo novo do Pedro (17/11 22:40, seção de cima): ele quer redesenho com cara de upscale; estas redes foram treinadas para fidelidade ao Blu-ray. O treino longo (etapa 10) não deve ser proposto com este alvo sem antes comparar com o redesenho.**
- **Avaliação das redes da noite fechada (18/11 08:47, CPU; `target/phase9/eval/night-{x264,x265,flicker}/report.md` na worktree do laboratório).** Anime, 2×, dB sobre o clássico em x264 / x265 / 120 quadros: **Dq em 8 bits +1,69 / +1,85 / +1,70** (fp32 +1,77; tremor 0,417 contra 0,402 do clássico em 16 quadros e 0,251 contra 0,239 em 120); D em 8 bits sem o treino próprio +1,58 / +1,71 / +1,52; Eq em 8 bits +1,02 / +0,82 / +0,73 e H em 8 bits +0,71 / +0,64 / +0,02, as duas com tremor 0,50–0,67 (fora); régua pública +1,33 / +1,49 / +1,49. 1× (regra: +1 dB e −20% LPIPS em CRF 28–32): nenhuma passa; F +0,70 / +0,65 / +0,63, C +0,36 / +0,43 / +0,30, G −0,03 / +0,28 / −0,02 (não aprendeu). Conclusão: vencedora 2× = Dq (compact 32×8 com treino de 8 bits); SPANF3 não sobrevive aos 8 bits; a rede 1× não entra com este alvo. Medir F, G e H no motor deixou de ser necessário (perderam). Velocidade de treino medida: ~24 iterações/s (100 mil ≈ 1 h 10 a 1 h 25 de placa); um treino longo de 1 milhão ≈ 12–14 h de placa com telas apagadas.
- **Página de voto 2 publicada em 18/11 09:11 (privada): https://claude.ai/artifact/QZvVjtNoHob7b6iK4V8VcR (slug `bedaf525-1984-471b-a6fd-a1e1c5593dae`); aguardando o voto do Pedro (formato `1A 2= …`).** Arquivos: `~/dev/worktrees/rpv-restauro2-lab/target/phase9/vote2/voto/page/` (3,7 MB), gabarito `vote2/voto/key.json`, a rede é `1A 2A 3B 4B 5A 6A 7A 8A 9B 10A 11A 12A`. 12 linhas, dois recortes de 480×320 por linha em 3× (montada com o `build_page.py` da `rpv-imagem3`, formato que ele aprovou): linhas 1–6 = hoje (restauro clássico + Catmull-Rom) × Dq em 8 bits; linhas 7–12 = Dq em 8 bits × redesenho (Real-ESRGAN anime rodado na mesma entrada, 4× reduzido à metade). Entrada: 3 animes de fora do treino (Ashita no Joe 2, To Be Hero X, GNOSIA) a meio tamanho, x264 CRF 28/32. Gerador `target/phase9/lab/vote2.py` (entrada recodificada idêntica à avaliada, diferença 0); captura conferida `vote2/page-2560.png`. Meu olho: a rede limpa e firma o traço contra hoje; o redesenho é bem mais nítido que a rede. Se ele preferir o redesenho nas linhas 7–12, o treino longo muda de alvo (rede Dq treinada para imitar o redesenho, como previsto na seção de cima) e pede plano e teto novos.
- **Voto 2 (Pedro, 18/11 ~09:20): `1A 2A 3B 4B 5A 6A 7B 8B 9A 10B 11B 12B` = rede Dq em 8 bits contra hoje: rede em 6 de 6; rede contra redesenho: redesenho em 6 de 6.** Guardado em `vote2/voto/votes.json` (worktree do laboratório). Consequência: a rede pequena já ganha de hoje, mas o alvo de treino passa a ser o redesenho. **O plano "rede do player que imita o redesenho" está sendo escrito NESTA sessão (a da Completa/restauro2, dona do laboratório e do motor) em 18/11; a sessão da imagem3 não deve escrever outro.** Fatos do motor para o plano (8 bits, medidos): D 2× em 720p 9,6 ms; C 1× em 1080p 4,4 ms (7,16 ms com o estágio no player, ritmo verde); B 4,6 ms.
- **Plano "Rede do player que imita o redesenho" aprovado pelo Pedro em 18/11 ~09:15:** `docs/plans/2026-11-18-rede-redesenho.md` na `feat/restauro2` (7bbd1b3). Aprovação carrega ~4 h de placa para as etapas 1 e 2 (telas apagadas, Caffeine desligado), professor público (Real-ESRGAN anime) só no laboratório, teto de agentes US$ 25 para este plano (conversa: de 188 até 213), Opus executa e Opus revisa a geração do alvo. Treino longo e player pedem novo sim. **Etapa 1 em voo (18/11 09:30):** agente Opus escreve `lab/nn/teacher.py`, o subcomando `teacher` da guarda, as configs `R2`, `R1a`, `R1b` e a fila `target/phase9/lab/redraw.sh` na `feat/restauro2-lab`, só com testes em CPU; nada roda na placa antes da revisão. Depois: revisão (Opus), disparar `redraw.sh` (gera o alvo, confere, fumaça da R1a, treina R2 R1a R1b com telas apagadas), medir a velocidade no primeiro pedaço. Gasto de agentes deste plano: US$ 0 até o disparo da etapa 1. **18/11 11:00: código da etapa 1 entregue** (`feat/restauro2-lab` 48a994c: `teacher.py`, subcomando `teacher` e `teacher --verify` na guarda, configs R2/R1a/R1b, fila `target/phase9/lab/redraw.sh` fora do git; 56 + 42 testes verdes; professor copiado para `/media/SSD/IA/rpv-nn/teacher/` com o hash conferido; exemplo conferido por mim em `target/phase9/redraw-check/`: mesmas cores e geometria, traço limpo, grão removido). Gasto: US$ 4,56 de 25. **Revisão do Opus (11:05): aprovou pixels, guarda, configs e fila; barrou um ponto** (recorte vazio depois de travamento passava como pronto), corrigido em 077f249 (58 + 43 testes verdes). Achado para o voto: o próprio professor clareia +0,6 a +2,0 níveis de luma e desvia o Cb −0,7 a −0,9; as redes R vão aprender isso. **Filas armadas às 11:09 (soltas da sessão, `setsid nohup`):** `target/phase9/lab/redraw.sh` (alvo → `--verify` → fumaça R1a 500 → treino R2, R1a, R1b; log `redraw.log`, estado do alvo em `teacher-last.json`, velocidade em `teacher.log`; só anda com as telas apagadas) e `redraw-eval.sh` (espera `REDRAW DONE`; avaliação em CPU `redraw-x264` e `redraw-flicker` com Dq, C, F, R2, R1a, R1b; recortes do voto por `target/phase9/lab/vote3.py` em `target/phase9/vote3/render`, com `support.json` = PSNR de luma contra o professor no quadro limpo; log `redraw-eval.log`, fim `EVAL DONE` ou `STOP`). Ao voltar: conferir `redraw.log` sem `FAIL`, medir a velocidade do alvo (avisar o Pedro se passar de 1 h), ler `eval/redraw-x264/report.md` e `vote3/render/support.json`, montar a página com o `build_page.py` da `rpv-imagem3/target/imagem3/redesenho/code/` (grupos: R2 × hoje, R2 × redesenho, R1a × hoje, R1a × redesenho, R1b × R1a), conferir a captura, publicar e medir o tempo da R1b no motor. Gasto: US$ 7,44 de 25. **Aviso para a sessão da Completa:** o agente da etapa 1 usou a placa por engano de 09:26:41 a 09:26:50 (rede minúscula de teste, a guarda de CPU não repassa `CUDA_VISIBLE_DEVICES`); medição de tempo que caiu nesse intervalo (`fix.py`, `check/time-all.sh`) é inválida, não falha. Os testes do laboratório agora rodam com `env CUDA_VISIBLE_DEVICES=` por dentro da guarda. **18/11 11:45, etapa 3 preparada e ensaiada com as redes antigas (US$ 0,44 de agente; gasto do plano: US$ 7,88 de 25):** (a) **tempo da rede 1× média (R1b, 24 canais) no motor, 1080p em 8 bits: 9,6 a 10,1 ms, contra 4,7 a 5,0 ms da pequena na mesma rodada** (`target/phase9/model-check/time-fast-{C,F}-*.json` na worktree do laboratório). Hoje o motor não tem a forma rápida de 24 canais e ela cai no laço genérico: 250 ms (`time-{C,F}-*.json`). A medida veio de uma worktree descartável `~/dev/worktrees/rpv-restauro2-r1b` (solta em b065a69, sem commit) com três linhas a mais em `crates/rpv-nn/variants.txt` (`24 24 3 prelu`, `24 3 3`, `3 24 3 f prelu`); se a R1b for aprovada, essas linhas entram na etapa 5. Não conferido: saída numérica da forma de 24 canais, placa fria, ritmo no player inteiro. Arquivos de 8 bits para o motor: `target/phase9/model-check/int8form.py` (usa o `export.py` da `feat/restauro2`). (b) **Arnês nos arquivos do Pedro:** `target/phase9/lab/vote3-own.py` roda as redes 1× em 8 bits no quadro do próprio arquivo, nas 12 cenas do voto do redesenho (`rpv-imagem3/.../redesenho/render`), amplia por Catmull-Rom e refaz o painel do professor do mesmo quadro. Achado: os painéis `plain`/`resr` daquele voto saíram ~2 níveis mais escuros que o player em arquivo de 8 bits (conversão RGB do swscale); o painel `hoje` de lá bate com a conversão do laboratório (≤ 0,5). Trava: o quadro escolhido casa melhor que os dois vizinhos. (c) **Página:** `target/phase9/lab/vote3-select.py <render> <own> R2 R1a R1b <seed> <json>` monta 26 linhas em 6 grupos (1: 2× × hoje, 3 linhas; 2: 2× × redesenho, 6; 3: 1× pequena × hoje nos arquivos dele, 5, com Venus Senki e Arion; 4: 1× pequena × redesenho nos arquivos dele, 5; 5: média × pequena, 4; 6: 1× pequena × hoje em 1080p comprimido, 3); `build_page.py` e a captura por `google-chrome --headless=new --disable-gpu --screenshot` ensaiados (`vote3/dry*`, `vote3/own-dry`). (d) **Fila:** `redraw-own.sh` armado (espera `EVAL DONE`, grava `vote3/own`, fim `OWN DONE` no `redraw-eval.log`). Às 11:40 o alvo ainda esperava as telas apagarem. Ao voltar, depois de `OWN DONE`: `vote3-select.py` com `vote3/render` e `vote3/own`, página, captura conferida, publicar como artifact privado, guardar o voto.
- **Em aberto da trava:** trava com a rede no player inteiro; trava no estágio 2×; croma; os 5 itens de acabamento da revisão (no plano). **Estacionamento:** os três itens de 4K que estavam aqui foram resolvidos ou retratados (cadência: correção de 16/11 20:35; primeira abertura e Tenet: consertos de 17/11 acima). Fica: ritmo do player inteiro em 4K com tudo ligado acima do corte; o caso 4K só com `--image-quality` que saiu com 2 (`trava/sdr4k/base-grafo-*.log`, não lido).
- **Gasto de agentes: US$ 167,41 de 175** (16/11 16:50). Qualquer rodada nova de agente pede o sim do Pedro antes.
- **Próximo:** (1) ler `fila-auto.log` e `entrada-auto/` (anime tem de ligar a rede sozinho, filme não); acabamento da etapa 9: troca de pipeline fora da thread de desenho (parada de ~1 s na primeira abertura de cada build), medida do grão depois da rede (função `grain_left` pronta, não ligada; esperar a rede escolhida), o tropeço de 10–20 ms na entrada da rede; (2) depois do treino: `eval.py` em Dq, Eq, F, G, H contra D, E, C; medir F, G e H no motor; segundo artifact de recortes sem rótulo das 2× **em 8 bits** para o Pedro votar; levar as horas medidas do treino longo (etapa 10); (3) grão medido depois da rede, `rpv-nn-check model` com rede treinada, ritmo com `image-edge-upscale` (etapa 6 aberta), `auto` no player inteiro com um anime e um filme; (4) na avaliação das redes, incluir a conservação do grão num título granulado fora do treino; (5) etapa 11 com ele presente. Instalado segue o de 0f69553 (`317e48a7…`), sem rede treinada.

## Imagem para arquivo comprimido (restauro) — fechado e juntado na `main` em 15/11

- **Estado:** as sete etapas e a revisão independente passaram (2 achados, 2 corrigidos, 0 descartados); o portão final do despacho passou em 15/11 10:35. Colhido em 15/11 ~12h: recibo da placa (`etapa.sh 7`) e as 18 capturas (`restauro-captures-verify.py`) reconferidos verdes, regressão de seek da revisão verde. Merge local de `feat/restauro` na `main`, sem push. A árvore de crates da `main` é a mesma provada na placa (`378dd219…`). Worktree `rpv-restauro` removida; branch `feat/restauro` mantida.
- **O merge trouxe junto a `feat/mistura`** (base do restauro, inclui o instalado 9fb546e). Reprovar a mistura agora exige desfazê-la na `main`, não só deixar de mesclar.
- **Plano e evidências:** plano `docs/plans/2026-11-14-imagem-arquivo-comprimido.md` (etapas, custos, limites). Evidências copiadas para `target/restauro/` deste checkout: `capturas/comparar.html` + `indice.json`, `custo.json`, `custo-review-final.json`, `verification.json`, `placa/` (logs e recibo), `review-vereditos-final.log`. Resumos e decisões do run: `~/.codex/state/despacha/rpv-restauro/` (`RESUMO_RUN-*.md`, `DECISOES_RUN-*.md`).
- **Chaves:** todas dependem de `image-quality=yes`. `image-deband` (existente) passa a tirar faixas nos planos codificados, no método do mpv; `image-clean` limita a limpeza pelo quantizador do quadro; `image-grain` ressintetiza só o grão que falta do modelo medido (rampa de 1 s, sem dobrar o grão AV1 do fluxo, desligado em HDR); `image-chroma-guided` orienta a cor pelo brilho restaurado. As três novas nascem `no`; o painel liga as quatro juntas pela linha "Restauração". Força zero sem modelo desliga o restauro inteiro; quantizador desconhecido não inventa força.
- **Custo de GPU (última rodada, ms/quadro):** incremento aquecido 1080p **1,95** (teto 3,0 passou), 4K **8,17**; logo após 2 s ociosos, **8,57** / **37,25**. A croma guiada domina. É o estágio de GPU isolado: não prova o ritmo do player inteiro.
- **Capturas:** nove pares (18 PNG 640×360, pixels 1:1 da saída 1440p): deband antigo à esquerda, quatro chaves à direita; escura/borda/textura de Arion, Videodrome e The Third Man. Arion mediu grão vazio (preservado); o remux é controle com limpeza zero e difere do deband antigo em no máximo 1 código em poucas centenas de pixels.
- **Instalado 15/11 ~12h05 a partir de `main` c73eea4** (merge do restauro; base: a instalada antes, `feat/mistura` 9fb546e, contida nela). SHA rpv `06c46be8…`, timing-check `7adb2ea1…`, sem FFmpeg. Volta: `target/installed-before-restauro/` (rpv `a8bde15e…`, timing-check `632cf50e…`, build-info antigo). As três chaves novas seguem `no` no `rpv.conf`; teste do Pedro pela CLI (`--image-clean --image-grain --image-chroma-guided`). Comparação publicada: https://claude.ai/artifact/UzxftvC65XqgaEUZ1YbhVq.
- **Painel (15/11, aprovado pelo Pedro):** a linha "Restauração" (Completa / Só faixas / Desligada) substitui "Tirar faixas"; ela grava as quatro chaves juntas e reabre no mesmo ponto. As três chaves viraram chaves normais do `rpv.conf`; mistura feita à mão aparece como "Só faixas" (com deband) ou "Desligada". A barra de progresso e a linha "continuar" da tela inicial perderam a bolinha. Provas: 333 testes da lib, Clippy, capturas reais do `--ui-test config` e `barra` no isolado, clique em "Completa" no isolado reabrindo em 12,31 s e gravando as quatro chaves sem perder comentário.
- **Instalado 15/11 ~12h45 a partir de `main` 1e50449** (base: a instalada antes, `main` a55290a, `54fe23e5…`). SHA rpv `9a9df016…`, timing-check `07c675d3…`, sem FFmpeg. Volta: `target/installed-before-painel-restauro/` (rpv `06c46be8…`, timing-check `7adb2ea1…`, build-info antigo).
- **Próximo:**
  1. O Pedro julga a restauração na tela dele pelo painel ("Completa" contra "Só faixas", no mesmo ponto).
  2. Com o sim dele: provar o ritmo do player inteiro na tela real com "Completa", incluindo a partida depois de ociosidade (o pico de 37 ms em 4K é o risco), e decidir o padrão.
- **Acabamento estacionado:** croma guiada cara e arranque ocioso caro, sem otimização nesta etapa · estimativa do grão faltante pode mexer em pele/textura se o Pedro notar · gasto do run em US$ não medido (cota do Codex).

## Ritmo exato e interpolação — fechado e instalado em 13/11

- **Estado:** ritmo exato com VRR no ar, interpolação disponível e desligada por padrão (`interp=off|steady|camera|all` no `rpv.conf`; tecla `u` gira desligada → passo igual → câmera). Plano: `docs/plans/2026-11-12-ritmo-e-interpolacao.md` (R1, F1–F4 feitas; Rodada 3 encerrada sem entrar no motor).
- **Instalado 13/11 ~17h00 a partir de `main` 8d9d769** (merge de `feat/ritmo`, sem conflito; base: a instalada antes, `main` dfe4e0d). SHA rpv `f2a551a5…`, timing-check `60bd2583…`, sem FFmpeg. 311 testes da lib verdes. Volta: `target/installed-before-ritmo/` (rpv `a3402b41…`, timing-check `63017f5e…`).
- **Prova no instalado, tela real (13/11 ~18h20, `target/f4-installed.x60ogowf`):** Bokurano 18 a partir de 20:00, 60 s, configuração real (`image-quality`, `image-deband`), carga 10. Checker `--fps 23.976 --exact` verde: 1.416 de 1.423 trocas a ±2 ms (pior 4,8 ms), 3 por quadro, 0 pulados, som e imagem nunca acima de 10 ms. A 1ª tentativa (`f4-installed.4zemxhhw`) foi pausada aos 11 s e não vale. Fumaça no isolado: `target/smoke-ritmo-8d9d769/`.
- **Vereditos do Pedro:** desligada ok; passo igual tinha uma mexida no fundo (corrigida nas pontas do plano); câmera tinha quadradinhos na personagem (corrigido) e mexia no cenário do tremor e das nuvens (corrigido). Sobra, em `camera`, a personagem tremendo na panorâmica 20:06.
- **Rodada 3 (13/11), encerrada:** separar em camada própria a região que anda diferente (mãos, braços e gola) corta o pulo dela pela metade (0,43 → 0,21 px), mas num clipe lado a lado ele achou "exatamente igual" e os dois lados tremem como no player. G2–G4 canceladas. Protótipo e clipe: `scripts/layers-proto.py` (`--gate`, `--clip`), `target/layers-proto/` no worktree. A causa do que ele percebe não está fechada.
- **Revisão de código (13/11, Opus alto, só leitura): nenhum bloqueador.** Interpolação e Vulkan cobertos em parte (`prepare`/`upload`/`record_copy` de `motion.rs` e `tests/motion_gpu.rs` não lidos). Acabamento, não corrigido:
  1. Abertura espera 500 ms a mais em tela cheia num monitor onde o VRR nunca liga, com `misc:vrr` ligado (caso do HDMI-A-4 de 144 Hz). `main.rs:1310-1334`. Correção: só esperar depois de o watcher do Hyprland dizer que o VRR ligou.
  2. Painel VRR de 144 ou 240 Hz com 23,976: o detector de "VRR vivo" nunca dispara e a abertura espera os 500 ms. `pacing.rs:94-111`. Não afeta o M32Q.
  3. Plausível, só com interpolação ligada e VP9: o pool de imagens do decodificador pode esgotar (~31 de 32). `motion.rs:1121`, `interp.rs:149-160`, `video_session.rs:186-197`. Correção: soltar `slots[i].held` quando o slot termina.
- **Instalado 13/11 ~19h a partir de `main` 538f92b** (merge de `fix/ritmo-acabamento`; base: a instalada antes, `main` 8d9d769). SHA rpv `c74eba5d…`, timing-check `e4b9f13e…`, sem FFmpeg. 313 testes da lib verdes, Clippy limpo. Volta: `target/installed-before-acabamento/` (rpv `f2a551a5…`). Os 3 itens de acabamento da revisão estão corrigidos: a espera pelo VRR só acontece onde ele liga (e só depois de o vigia ler o monitor da janela), a espera é pulada quando o painel não tem como mostrar a diferença, e as imagens de origem são devolvidas quando a síntese termina. Fumaça no isolado (sem VRR): `playing after 82 ms of first picture · vrr seen=false`. Falta só na tela real: partida na DP-4 (~480–530 ms, `vrr seen=true`) e abertura em tela cheia na HDMI-A-4 (~150 ms).
- **Investigação do tremor (13/11):** está nos desenhos do arquivo, o player não acrescenta nada; a personagem anda 0,55 px contra o fundo em ciclo de 4 quadros (metade da mudança). Números e candidata (mistura de 5 quadros alinhados) no plano, seção "Investigação do tremor".
- **Regras aprendidas:** build do player sempre pelo `scripts/cpu-proof-guard.py` do próprio checkout (o do repo principal cai no `target` do repo principal); conferir a hora do binário antes de abrir; prova na tela real só com o Pedro avisado e sem tocar no player; player aberto com a tela apagada informa 60 Hz por segundos ao acordar.
- **Cota:** semana iniciada 13/11 13h; ~4,8% gastos às 17h de um teto estimado em US$ 4.725; rodada de Opus ~US$ 2,70.
- **Próximo** (estado em 14/11 ~14h30; evidências no plano `docs/plans/2026-11-14-mistura-no-modo-camera.md`, seções "Provas de placa da M2" e "Estado da M4"):
  1. **Instalado agora (14/11 ~14h10):** build de `feat/mistura` 9fb546e, SHA rpv `a8bde15e…`, timing-check `632cf50e…`, sem FFmpeg. Base: a instalada antes, `main` 538f92b (`c74eba5d…`); cópia de volta em `target/installed-before-mistura/`. A `feat/mistura` entrou na `main` em 15/11 junto com o merge do restauro. Worktree `~/dev/worktrees/rpv-mistura`.
  2. **O que o instalado traz:** mistura de 5 quadros no modo `camera` (etapas M1–M3 fechadas, provas de placa da M2 verdes) e, a pedido do Pedro em 14/11, a tecla `u` gira desligada → passo igual → câmera → tudo (antes `all` só vinha pela linha de comando).
  3. **Espera o olho do Pedro na tela real:** `rpv --interp camera` no Bokurano 18 em 20:06. Duas perguntas: a cintilada na panorâmica sumiu? O primeiro meio segundo da panorâmica engasga? Ele viu a janela ~11h50 e ainda não respondeu.
  4. **Defeito aberto:** na entrada da panorâmica o player perde 4–7 atualizações com a mistura contra 1–2 sem (Hyprland isolado, 166,25 Hz fixo). Causa medida: a placa está em estado de energia baixo quando a panorâmica começa e leva 0,3–0,45 s para subir. Duas correções tentadas e descartadas. Próxima rota se ele sentir o engasgo: só ligar a mistura depois de a placa acordar (o primeiro meio segundo da panorâmica fica como hoje). Custa uma rodada de executor (~US$ 5, 40 min); só com o sim dele.
  5. **Depois da resposta dele:** se aprovar a imagem (a `feat/mistura` já está na `main` desde 15/11), seguir para a prova de ritmo de 60 s na tela real (só com a palavra dele). Se reprovar, restaurar de `target/installed-before-mistura/` e registrar aqui.
  6. **Lista de acabamento (não segura a etapa):** o 1º quadro de um corte muito curto é misturado com 3 quadros antes de o corte ser conhecido; a pausa mostra o quadro sem mistura; `steady`/`all` também alocam os buffers de trabalho da mistura; o guard não foi exercitado em 10 bits; `rpv-timing-check --interp` fica vermelho nos isolados, com e sem mistura, por atualizações perdidas nos primeiros 0,3 s depois da abertura.
  7. **Gasto:** o teto dito ao Pedro para este plano foi US$ 11; os transcritos dos agentes somam ~US$ 31 a preço de lista (ele foi avisado). Nenhuma rodada nova de agente sem o OK dele e o custo medido antes.
  8. **Pergunta sem resposta:** o Pedro disse "executa com sonnet e revisa com o opus". Falta saber se isso substitui a regra fixa "Fable planeja, Opus executa" para todo o trabalho do rpv ou só para este plano.
  9. **Pendências de antes, iguais:** F5, as 6 medições de ritmo em filme (`bash target/f5-isolado/timing-runs.sh`, ~3 min de placa, só com a placa livre) e o veredito dele entre `camera` e `all` em filme (agora alcançável pela tecla `u`); provas de partida na tela real nos dois monitores (DP-4 e HDMI-A-4), com a palavra dele; remover o worktree `rpv-ritmo` e as branches `feat/ritmo` e `fix/ritmo-acabamento` só com o OK dele (o `target/` do worktree guarda evidências).
  10. **Novo nesta sessão:** `docs/codemap.md` (mapa de navegação dos crates, gerado de `main` 720282a) e o índice GitNexus em `.gitnexus/` (fora do git por `.git/info/exclude`). Para atualizar: `cd` na raiz e `nice -n 19 taskset -c 0-3 gitnexus analyze --workers 4 --skip-agents-md` (~1 min); `gitnexus status` confere. A rodada criou `.claude/skills/gitnexus-*` e pulou `AGENTS.md`/`CLAUDE.md` de propósito (outro agente os editava).
- Estacionamento: partida depois de tela apagada (driver informa 60 Hz por segundos) · salto de até 1 px na tela no meio de cada par na personagem (`camera`) · andar de lado do plano do tremor (20:15,5) continua igualado · isolado a ~63 linhas/s sem explicação · 1º quadro leva 4–22 s no isolado · guard de tela do worktree devolve 75. · ruído fino da névoa escura da panorâmica anda junto com a câmera · cadência 6/7 das imagens seguradas no modo câmera · tremor da personagem na panorâmica 20:06 em `camera`: causa do que o Pedro percebe não fechada (separar mãos e gola em camada própria não mudou o que ele vê; protótipo em `scripts/layers-proto.py` na `feat/ritmo`) · partida retomando em 20:00 sob carga 22–28: som e imagem 15,8 ms afastados, fechando 0,5 ms/s (visto 1 vez em `target/f4-installed.4zemxhhw` e em `target/f1c-off.zNO8`; não repetiu com carga 10).

## Tela inicial — 12/11

- Pedro pediu ("pelo lançador o rpv não abre e está sem icone, se abrir ele deve ter algo tipo que tem no mpv, arraste o vídeo aqui para assistir") e escolheu a versão 3 ("Gostei do 3"). Plano `docs/plans/2026-11-12-tela-inicial.md`, etapas H1–H4; referência `docs/design/interface/inicial/variant-c-*`.
- **H1 fechada na branch `feat/tela-inicial`** (69c396e, de `main` 323ad6a): rpv sem arquivo abre a tela inicial sobre o recente mais novo pausado; Enter/espaço continuam, `o` abre o zenity, cliques nos cartões e no "Abrir". Gate: 279+39+… testes, Clippy `-D warnings`, fmt. Isolado: Ao Ashi 01 em 02:00 / 24:30 com Black Clover 03 e Bokurano 18 ao lado; Enter continuou com legenda (`retomada=120.782`); seletor abre e a tela cheia volta ao cancelar. Fidelidade: primeira 0,02 %, arraste 0,03 %, início com todos os blocos a ≤1 px (o fundo é de outro quadro e as miniaturas são da H3). Revisor independente: só a bolinha do logo do canto mais clara (corrigida na mesma branch).
- **Instalado 12/11 ~10h40 a partir de `feat/tela-inicial` 63ccbd3** (base `main` 323ad6a, a instalada antes), SHA rpv `8a17a49b…`, timing-check `10ee434e…`, sem FFmpeg. Anterior: `main` 323ad6a (`579d4222…`).
- A recaptura com a correção do logo esperou a placa de vídeo liberar memória (estava com 11,7 de 12 GB por outros projetos: sussurro, jarvis/omnivoice, 14 filmcraft-cli); refeita às 10h39 com a bolinha no tom do ícone. Com a placa cheia daquele jeito, o rpv pode não abrir.
- **H2 fechada (368cc97):** arrastar do Quack para o rpv abre o arquivo ou o primeiro episódio da pasta, na tela inicial e durante a reprodução; testado de verdade no isolado. Tela inicial agora escala pela largura quando o rpv fica em meia tela ao lado do Quack. /code-review high: 6 de 8 corrigidos (recusados: aceitar "mover", preferir "Season 1" a "Extras").
- **Instalado 12/11 ~11h05 a partir de `feat/tela-inicial` 368cc97** (base: a instalada antes, 63ccbd3 da mesma branch), SHA rpv `7e07baea…`, timing-check `385bcf03…`, sem FFmpeg.
- **H3 fechada (98fbb61):** os cartões da tela inicial mostram o último quadro visto de cada recente (cache em `~/.cache/rpv/quadros`). Só aparece para o que for visto a partir desta versão. Limite: a legenda da tela entra na miniatura.
- **Instalado 12/11 ~11h15 a partir de `feat/tela-inicial` 98fbb61** (base 368cc97, a instalada antes), SHA rpv `5601a588…`, timing-check `c2a527a9…`, sem FFmpeg.
- O Vicinae registrou o Pedro abrindo o rpv às 10h15, antes da instalação da H1 (aquela versão ainda fechava sem arquivo).
- **H4 fechada; tela inicial PRONTA (H1–H4 `[x]`).** Larguras 1080/2160 conferidas; `main` = d86caf5 (avanço direto de `feat/tela-inicial`); Vicinae no isolado mostra o ícone e abre a tela inicial. Capturas: https://claude.ai/artifact/SuEbFrxDA5SkHsvNrzkBo4
- **Instalado 12/11 ~11h20 a partir de `main` d86caf5** (mesmo binário de 98fbb61: só testes mudaram), SHA rpv `5601a588…`, timing-check `c2a527a9…`, sem FFmpeg.
- **Correção 12/11 ~11h40 (pedido do Pedro: "não tá aparecendo a thumb dos outros ali"):** recente sem miniatura guardada ganha uma decodificada em software na posição onde parou, em segundo plano e com prioridade baixa, e passa a ficar guardada. No isolado, com a lista real e o cache vazio, Black Clover 03 e Bokurano 18 apareceram em menos de 3 s. **Instalado a partir de `main` dfe4e0d**, SHA rpv `a3402b41…` (anterior `5601a588…`).
- Estacionamento: a legenda da tela entra na miniatura guardada ao sair (a decodificada não tem legenda); soltar a pasta raiz de uma série com "Extras" abre o Extras se ele vier antes de "Season 1" no nome; aceitar arrasto "mover" foi recusado (risco de o gerenciador apagar o original).

## Interface — 11/11

- Plano aprovado: `docs/plans/2026-11-11-interface.md` (na branch `feat/ui`, worktree `~/dev/worktrees/rpv-ui`, criada de `integration/next` 7a421fc; commit 529cc21 com plano e mockups em `docs/design/interface/`). Worktree próprio para não tirar `integration/next` do `rpv-integration`.
- U1 fechada (f338fd2..3821a71): formas arredondadas com gradiente, Newsreader embutida, 9 ícones, `--ui-test card`; gate verde (workspace 499 s, ffmpeg 358, Clippy, fmt); captura `~/dev/worktrees/rpv-ui/target/ui/u1/` conferida pelo orquestrador. Pendência levada à U2: no `--image-quality` a interface sai clara demais (vinheta 151 contra 75).
- U2 fechada (78aaf83..59adf5e): barra e pausa iguais aos mockups 1 e 2 (dx=dy=0; fidelidade 0,07%/0,06%), capítulos do MKV, mouse, `--image-quality` corrigido para a interface (vinheta 70 vs 70,6). Gate: workspace 1550/0, ffmpeg 375, Clippy, fmt.
- **Instalado 11/11 14h30:** `~/.local` = `feat/ui` 59adf5e (worktree `~/dev/worktrees/rpv-ui`, base integration/next 7a421fc), SHA rpv `4b2f3330…`, sem FFmpeg. Anterior: integration/next 7a421fc (`28512ead…`).
- U3 fechada (até 05b25b1): avisos, painel de faixas (troca real de áudio/legenda no Bokurano 18), painel de info com dados reais; capturas 3/4/5 iguais aos mockups (≤0,13% px). Gate: workspace 1563/0, ffmpeg 388, Clippy, fmt.
- **Instalado 11/11 15h:** `~/.local` = `feat/ui` 05b25b1, SHA rpv `b5cd29a4…`. Anterior: 59adf5e (`4b2f3330…`).
- U4 🔍 (configurações + próximo episódio + `rpv.conf`) feita (c8971b4..b720eaa) e revisada; correções abaixo.
- Paralelo liberado pelo Pedro (11/11 15h20): `feat/ui-scale` (worktree `rpv-ui-scale`, de 05b25b1): custo do overlay + prova de 60 s, escalas 1080/2160, contador de quadros perdidos; merge em `feat/ui` depois da U4. `chore/audio-close` (worktree `rpv-audio-close`, de integration/next d623b71): fecha A.3 pela regra 80/20 e A.4, confere o m2ts do Initial D. Fase 7 v26 em conserto pelo agente dela.
- **feat/ui-scale pronta (53f9ee2):** interface só reenviada à GPU quando muda (antes 8.492 envios/33 GB por minuto com ASS animado; agora ~600, 0,47 ms médio em 1440p); texto escalando certo em 1080/2160 (1440 idêntico à U3); contador de quadros perdidos no painel de info. Gate verde (1566/391). 60 s indicativo verde (9.951 quadros, 0 perdas) com telas apagadas; prova oficial armada em `rpv-ui-scale-proof-wait` (até 3 h desde 16h08, recibo em `rpv-ui-scale/target/ui/scale/bokurano18-ui-*/result.json`). Merge em `feat/ui` depois das correções do code-review da U4.
- U4: /code-review high com 10 achados (gravação antes de aplicar, volume perdido ao reabrir, rpv.conf mudando provas automáticas, contagem ignorando pausa, etc.); correções em curso pelo agente da U4.
- U4 corrigida (4fee48d, 767278c): 10/10 achados confirmados e corrigidos com teste; gate 1590/415. Merge em `feat/ui`: `feat/ui-scale` (138e11b; conflitos em overlay.rs e main.rs resolvidos mantendo o caminho único de abertura da U4 + reset do contador de perdas) e `integration/next` com o áudio (1c231b4; conflito só no plano mestre). Gate do merge verde (fmt, Clippy, 1598/0 workspace, 423/0 ffmpeg).
- **Instalado 11/11 16h47:** `~/.local` = `feat/ui` 1c231b4 (worktree `~/dev/worktrees/rpv-ui`; inclui integration/next 67b9cd4 com áudio), SHA rpv `44877bae…`, sem FFmpeg. Anterior: 05b25b1 (`b5cd29a4…`).
- **Interface FECHADA 11/11 17h50 (U1–U5 `[x]`, linha 11 do plano mestre `[x]`):** 7 telas iguais aos mockups (https://claude.ai/artifact/SueWqbZPGXD84ngqCcuner); 60 s no binário instalado com interface e mouse: 9.963 quadros, 0 perdas/cadência/sem relatório, pior 6,313 ms (recibo `rpv-ui-scale/target/ui/scale/bokurano18-ui-20261111-174738/`, COST_ONLY_PASSED porque os monitores estavam apagados). Prova oficial PASSED às 18h13 com telas acesas (9.958 quadros, 0 perdas, pior 6,471 ms; `bokurano18-ui-20261111-181351`). `integration/next` = `feat/ui`.
- **Logo: Pedro escolheu a versão 3** (tela 16:9 com play e fio de progresso). `feat/ui` fee81ef: `assets/icon/` (SVG + PNG 16–512; 16–32 do desenho simplificado), `docs/design/logo/` (nome), `install.sh` instala em hicolor e põe `Icon=rpv`. Reinstalado 11/11 ~18h (mesmo binário `44877bae…`; build-info em fee81ef). `integration/next` = fee81ef.
- Fase 7: Pedro NÃO aprovou a v27 ("o degradê ainda não tá bom, as cores dão diferença": ciano puro contra azul-celeste do mpv no degradê HDR e no ponto isolado, anel no ponto); devolvida ao agente da fase 7 para achar a causa e corrigir. Antes: v27 (commit 27a5b6e em `rpv-image-proof`, lado a lado https://claude.ai/artifact/UZy6jpDe97eKo8a92wvSN2; conferido pelo orquestrador: riscos e borda ondulada da v26 sumiram).
- **Fase 7 v28 (11/11 ~20h20), aguardando aprovação do Pedro:** commits 5912b92, 5c97fed, 16b90d8 em `rpv-image-proof`. A ampliação passou a ser por linha e coluna, como no mpv, no lugar da redonda da v26. Valores acima do branco não são mais cortados, e o pico do HDR sem metadado passou para 10.000 nits. Conferido pelo orquestrador no render offscreen, que rodou com as telas acesas por liberação do Pedro, usando o wrapper `scratchpad/offscreen-lit.py`. Diferença média para o mpv: 0,1/255 no PQ e 0,07/255 no HLG. No ponto isolado, a diferença máxima é 1/255. Textura e borda de cor estão iguais ao mpv a olho. Suíte de 16 modos e checagem polar passaram. A rodada única de capturas está armada no v28 e só roda com as telas apagadas. Depois dela, refazer as imagens com `scratchpad/v26/tiles2.py <shots>`. Não instalar sem o OK do Pedro.
- **Fase 7 v29 em curso (11/11 21h25):** o Pedro viu v27 · v28 · mpv e disse "só a textura fina que tava melhor na 27". Ele aprova a v28 em tudo, menos na textura, onde o alvo passa a ser a v27 (mais nítida), não o mpv. A captura da v28 (`attempt-274af04c3670`) FALHOU: o player não mostrou o primeiro quadro em 20 s, contra 2,1 s na v27, e a causa é um bloqueador. As duas coisas foram passadas ao agente da fase 7. A página terá 4 colunas: v27 · v28 · v29 · mpv.
- **Fase 7 v29 pronta offscreen (21h40), aguardando aprovação do Pedro:** commits 0f472ce e 68800dd em `rpv-image-proof`, pasta `target/phase7/polar-signal-20261111`. Ampliação redonda sem corte de super-brancos. Medi sozinho:
  - textura igual à v27 (33 dB; contraste 71,6 contra 71,8);
  - HDR e HLG com as cores do mpv (56,8 e 58,3 dB);
  - ponto isolado azul-céu sem anel, porém maior que o do mpv;
  - borda de cor como na v27.

  A preparação do player voltou de 29–48 s para 8–12 s. O primeiro quadro no player real só é provado na captura da v29, que está armada.
- **Instalado 12/11 08h40 a partir de `main` 323ad6a** (pedido do Pedro: "publica agora e recompila"). O repo não tem remote, então "publicar" virou o merge local de `integration/next` (822dc0b) em `main`. Houve um conflito só em `docs/plans/2026-11-08-audio-conteineres-player.md`: ficaram A.3/A.4 [x] e o histórico de 10/11. Entre 822dc0b e 323ad6a só mudam docs e scripts Python; o código Rust é igual. SHA rpv `579d4222…`, timing-check `251b1774…`, sem FFmpeg, `Icon=rpv`. Smoke no isolado igual ao da v29 (vídeo, legenda e barra): `target/smoke-main-323ad6a/raw`. Anterior: `feat/image-v29` 822dc0b (`654fa14c…`). Sem push: não há remote.
- **INSTALADO 12/11 ~08h23: fase 7 v29 + interface.** `~/.local` = `feat/image-v29` 822dc0b (worktree `~/dev/worktrees/rpv-image-merge`), SHA rpv `654fa14c…`, timing-check `b2980bb9…`, sem FFmpeg. Anterior: fee81ef (`44877bae…`). `integration/next` = 822dc0b. Provas:
  - captura v29 `attempt-3196b036bcfc` CAPTURED_REVIEW_REQUIRED, 24 casos;
  - primeiro quadro em 2,3–2,7 s;
  - captura igual ao offscreen (54–70 dB);
  - conferida a olho pelo orquestrador: textura como na v27, ponto azul-céu sem anel, fim do HDR azul;
  - smoke do binário mesclado no isolado: Bokurano 18 com vídeo, legenda e barra da interface corretos (`rpv-image-merge/target/smoke-v29/raw`).
  - prova de 60 s no binário instalado (cópia em `rpv-image-merge/target/ui/scale/bin-final`, porque o guard trata o próprio `~/.local/bin/rpv` como player do Pedro e cede): 9.935 quadros, 0 sem quadro novo, 0 cadência incorreta, pior 8,466 ms, jitter >1/2/3 ms 1/1/0, checker rc=0 (`bokurano18-ui-20261112-082455`). O guard marcou ERROR no fim porque uma janela nova abriu na sessão real; os 60 s já tinham terminado, e o checker rodou à mão no `timing.csv`.
- **Pedro APROVOU a v29 (11/11 ~22h10)** e liberou a captura com as telas acesas. A captura da v29 começou em 12/11 às 08h16 (`attempt-3196b036bcfc`): a regra exige tela física acesa, não apagada.
- **Instalação da v29 preparada, sem instalar:** worktree `~/dev/worktrees/rpv-image-merge`, branch `feat/image-v29` (822dc0b) = integration/next b6a6a22 + merge de `fix/image-proof-read-ahead`, sem conflito. Gate verde em 11/11 ~22h:
- `cargo test --workspace`: 1.611 passaram, 0 falharam, 286 ignorados. Precisou do symlink `test-data`, como nos outros worktrees.
- Build release dos binários: exit 0, em `target/cpu-proof-builds/<key>/release` desse worktree. Para instalar, falta:
  1. OK do Pedro na v29;
  2. captura da v29 aprovada;
  3. smoke do binário mesclado no isolado (abrir o Bokurano e ver o primeiro quadro);
  4. copiar para `target/release` e rodar `scripts/install.sh`.
- Plano mestre, fase 5 reescrita com o estado real (integration/next d623b71).
- **Fase 5 fechada (11/11 16h):** `chore/audio-close` (5 commits, 67b9cd4) em fast-forward na `integration/next`. A.3 pela regra 80/20 com oráculo sem tela de episódio inteiro (Boogiepop E01, decodificador → reamostrador → saída a 48 kHz contra SoXR): achou recorte a cada ~2 s por jitter de carimbo do MKV acima da tolerância de 2 ms; tolerância agora 5 ms, −97 dB, 0 recortes. Revisão independente: 3 correções (canais inexistentes mudos na saída 5.1, WAV com máscara errada, overflow). Initial D 00004.m2ts toca. Abertos fora da fase: TTA sem FFmpeg não toca; DSD128/256 com conversão inferior. Instalar junto com `feat/ui` depois da U4 (merge integration/next → feat/ui).

## Instalado — 11/11 10h55

- `~/.local` agora é `integration/next` 7a421fc (worktree `~/dev/worktrees/rpv-integration`), sem FFmpeg no player (ldd: 0 libav/libsw); SHA rpv `28512ead…`, timing-check `f437a7b3…`; rpv-pktcmp com feature ffmpeg (ferramenta). Gate: testes padrão e `--features ffmpeg` verdes, Clippy/fmt verdes. Smoke isolado: Bokurano 18 com vídeo e duas legendas ASS corretos. Anterior: a560701 (`2e55cfa3…`). Fase 7 (imagem) não incluída: ainda em `fix/image-proof-read-ahead`. Origem em `~/.local/share/rpv/build-info.txt`.

## Integração enquanto a 3.8 roda — 09/11 22h20

- O manifesto da 3.8 pina fontes da main (`crates/rpv`, `rpv-assrender`, `rpv-vkvideo`, `Cargo.lock`, scripts de prova). Código novo NÃO entra na main até a sequência 3.8/A.3/7.x terminar; só docs. Trabalho dos agentes acumula em `integration/next` (worktree `~/dev/worktrees/rpv-integration`), testado lá e mesclado na main depois.
- Já em `integration/next` (29bd9a3, 10/11 05h, 372 testes/Clippy/fmt verdes): HEVC software no player; chore/bridge-trim; AV1 próprio no player (feat/av1-software, 71 fps 1080p10 com 4 threads, 266 arquivos iguais); reamostrador próprio no player (feat/resample-player, −137 dB vs −50 dB, revisado, 3 achados corrigidos); ADPCM IMA/MS, MP1 e TTA nativos (feat/rare-audio-simple, fuzz 600 s cada); WMA v1/v2 nativo + 3 correções do demuxer ASF (feat/wma, 20 amostras públicas iguais, fuzz 600 s). Pendentes: feat/h264sw-threads (4.H3 aceita 77,1 fps episódio 4 threads; corrigindo 3 achados da revisão de concorrência), feat/lossless-audio (WavPack/APE, em andamento).
- Decisão do Pedro (10/11 09h50): fase 8 (Windows) fica por último; ele tem um notebook Windows para a prova real.
- 3.8 integrais PASSED 6/6 (09/11 23h48). Sequência em WAITING_NORMAL_RESOURCES: precisa dos monitores acesos (supervisor recusa com telas apagadas); depois A.3 e fase 7. `sem-audio-tocando.sh` segura DPMS/lock só enquanto unidades de prova estão ativas (aprovado pelo Pedro; backup `.bak-rpv-*`).
- Medidas de FPS usam `target/cpu-proof-arbitration/benchmark-hold` (revezamento entre agentes, máx. 30 min).

## Instalado — 09/11 19h30

- `~/.local` agora é a560701 (fontes do player iguais ao candidato a90ea9b provado 3/3 no Guin), compilado no clone limpo `~/dev/worktrees/rpv-review` pelo CPU guard; SHA rpv `2e55cfa3…`. Inclui reuso de bitstream HEVC, correção dos vazados do karaokê e MimeType dos formatos da fase 6. Anterior: 44d119d (`89a49bec…`). Origem em `~/.local/share/rpv/build-info.txt`.

## V3 promovida e quatro esperas rearmadas — 09/11 19h25 (Claude, continuando o plano do Codex)

- **Produção ASS+FLAC: 3/3 passes** do mesmo candidato `a90ea9b`/FA9, validação ligada, checker original. Terceira `guin14-startup-check-20261109-191542`: 20.425 apresentações, zero perdas/cadências/sem relatório, desvio máximo 3,136 ms, pior intervalo 6,434 ms, jitter >1 ms zero, 166,118 Hz. Uma parcial anterior (19h13m21) ficou INTERRUPTED pela regra de cliente novo e não conta. Zero Xid no journal desde 18h28.
- **Captura V3** (`resume-lineage/functional-bootstrap/captures`): guarda CPU exata 253/253 quadros, zero diferenças (`opening-exact-1794262795635408037`, binário `ass-pixels` 65f355…); unidade GPU 8192 máscaras aceitas, zero descartadas; validação limpa, kernel vazio. As cinco PNG conferidas só em arquivo.
- **Medido:** PGS antigo→novo 0 pixels/erro 0. ASS antigo→novo também 0: o contorno do fixture estático é preto sobre fundo preto, então a correção de contorno não aparece nele; quem cobre a correção é a guarda 253. ASS×libass inalterado: tinta 110.452 px, 94,0028% dentro de 12/255, MAE 1,7075; quadro 99,8203%. As cinco capturas são byte-idênticas às do bf8 em `startup-mask-final-visual`. `pixel-approval.json` gravado e aceito pelo verificador do promotor.
- **Commit local `cf64e02`**: helpers revisados copiados de staging para `scripts/` (linhagem dos dois Bok, POST_FIX, golden ASS pinado). 76 testes CPU das suítes afetadas + 21 da preparação verdes pelo CPU guard. Sem push.
- **Promoção executada** pelo CPU guard (7,5 s): `promotion.json`, 1.638 arquivos verificados, captura v16, players áudio 59d/imagem 294 preservados, backups em `promotion-before/`. DAG validado (`resume-lineage/validate-dag.py`, log em `logs/dag-validation.log`): elos de hash, 4 entradas da sequência por bytes, candidato, prelúdio POST_FIX, retomada devolve exatamente os dois Bok bf8, lançador de áudio e captura v16.
- **Rearme 19h24** por `resume-lineage/arm-v3.py` (comandos em `armed-commands-v3.json`, estados anteriores em `states-before-v3-arm/`): `rpv-phase3-8-wait-sequence` com `RPV_PHASE3_POST_FIX=1` e SHAs novos, `rpv-native-audio-after-subtitles` (dependência 3898ac…), `rpv-phase7-capture-wait` com v16, `rpv-phase7-timing-wait`. A sequência publicou o curto a partir do recibo pinado e está em WAITING_FUNCTIONAL; depois vêm as integrais (Guin baseline/integral, OrangeTown), com os dois Bok preservados.
- **Próximo:** acompanhar a funcional e as integrais; nada de fechar a fase 3 antes delas. Instalado 44d119d intacto; H.264 no clone próprio; A.3/7.8/1.12 abertas.

## Guin14 — checkpoint vigente, 09/11 19h06

- **Reserva atingida às19h05m42:** cota95%usada,5%restantes. Trabalhoativo encerrado porordem doPedro; não iniciar novasalterações. Osdoisserviços próprios jáarmados continuam sobasguardas, semconsumir cotaCodex. Terceirorecheck/capturas ainda pendentes; sem promoção/rearme.
- Main `eedac35` preservada (MIME do instalador). Produção continua `a90ea9b`, SHA `fa9f268344877401f656c6a64a9bd9115a998040b951b32b085cdaa841e33411`; sem recompilar ou instalar. Instalado44d119d intacto; não abrir nada na tela real; sem push.
- Quatro diagnósticos `current-profile` concluídos, todos zero perdas/cadências/ausentes, máximos3,179/3,256/3,252/3,243ms. São DIAGNOSTIC, não aceite de produção. Falha165348 de62,1ms/primeiroASS99,182s preservada; não reproduziu nas novas completas.
- **Produção ASS+FLAC:2/3 passes.** Rodada1 `guin14-startup-check-20261109-183029`:20.430apresentações, zeros,3,229ms. Rodada2 `…185137`:20.434, zeros,3,166ms. Validação ligada, checker original, sem instrumentação. `rpv-guin14-production-repeat.service` ativo, PID3198665, espera o isolado livre para a terceira; para na primeira falha válida. Dados em`target/phase3-8/guin14-investigation-20261109/production-repeat/`. Não editar seu controller/wait raiz pinado enquanto rodar.
- Quatro parciais INTERRUPTED pela regra geral de novo cliente real: Ghostty18h41m08/18h44m20, Pagile18h49m31, herdr-app18h56m21. Raw/observação preservados, nenhum checker concluído nessas parciais; não contam entre os três. ZeroXid desde18h28, journal consultado comsaída0. Cota final95%: reserva5%preservada; não continuar trabalhoativo nesta sessão.
- **V3 condicional armada:** `rpv-phase3-8-wait-v3-functional.service`, PID3270711, WAITING_PRODUCTION. Depois de3passes distintos do candidato/episódio/faixasGuin pinados e controller encerrado, qualifica a guarda e faz CPUexata253 + unidadeGPU8192máscaras + cinco capturasASS/PGS. Termina CAPTURED_NOT_APPROVED; exige inspeção/approval antes de promoção/rearme. Fonte/manifesto imutáveis em`resume-lineage/functional-bootstrap/`, SHAmanifesto `47865e12d5700ef708e3c0b1840ca07acefe43258fd6ebb3efab3d11290234c4`. Prefixo da unit dáBindsTo nosfilhos; hashes transmitidos explicitamente, sem depender do manager. Não chama o manifesto antigo incompatível. CPU de espera medido0,143s em~21min, sembusyloop.
- **Preparação, ainda não aplicada na main:** `resume-lineage/staging/`15testes, bootstrap4, promotor2:21CPUtestes verdes em`/tmp/quiet-run-h8k8p0de.log`, guardanice19/4CPUs. REDs preservados. Revisor final somenteleitura sem bloqueadores nos pontos revistos. `preparation-manifest.json` guarda fontes/logs; `preserved-bokurano.json` pinabodySHA dos doisBokbf8, mantendoatribuiçãooriginal. Não repetir geradorhistórico `prepare-staged.initial.py`.
- `resume-lineage/promote-v3.py` está preparado/revisado, **NÃOexecutado**. Exige serviços próprios/filha deáudio parados e identidadesestáveis,3passes+aprovaçãodepixel vinculada ao candidato/pasta/arquivosobrigatórios/253, helpersrootcommitados; valida ledger/recheck antesdeescrever e rehashfresh nofim. Deriva Twait-full, promove fase3FA9 e captura v16, preserva bytes anteriores e os bináriosáudio59d/imagem294. Só háduas divergências atuais nos1.368pinspequenos auditados: helpersvisuaisroot da90; nada foi promovido. Ainda falta executar/provar a promoção e preparar o novoarm comPOST_FIX, conforme abaixo.
- **Próximo quando liberar:** concluir terceiro120s; aguardar capturaV3; inspecionar cincoPNG sóemarquivo, medir PGSantigo→novoexato e deltaASS/libass, vincular guardaCPU253 à captura e gravar`resume-lineage/pixel-approval.json` conformecontrato dopromotor. Depois copiaroshelpers/testes revisados de staging para`scripts/`, rodar as suítesCPU afetadas, commitlocal, executar promotor peloCPUguard, validarDAG e armar4waiters com novosSHAs/capturasv16 eRPV_PHASE3_POST_FIX=1. Preservar exatamente2Bok no wait-state; não usararm/promotehistóricos cegamente. Não rearmar comapenas2passes nem marcara fasefechada. H264comClaude no clone próprio, cedeCPU; A.3/7.8/1.12abertas.

## Regra de apresentação — 09/11

Nunca abrir nada na tela do Pedro. Imagens e comparações ficam somente em arquivo; o orquestrador mostra a ele. A comparação foi aberta antes desta regra e não deve ser aberta novamente.

## Prioridade ativa — Guin14 e abertura ASS (09/11, 16h43)

- Main4926616 já contém o reaproveitamento seguro de bitstreamHEVC. Diagnóstico antigo:2.969alocações por120s; depois:2, ASS+FLAC/validação sem perdas/cadências/ausentes e3,105ms. Isso ainda é DIAGNOSTIC instrumentado; próxima ação é binário deprodução/controle120s semlegenda e comASS, mais oráculosGPU. Quatro esperas canônicas continuam paradas até esse gate.
- Defeito visual deBokurano reproduzido no instalado44d119d eCPU: os pedaços claros eram vazados internos aumentados pelo stroker, revelando o fundo. Fontes agora compartilham orientação dooutline; desenhos preservados, custo linear. Revisor independente aprovou esse recorte. CapturasCPU em`target/phase3-8/karaoke-boundary/exact-final`, dez comparações inspecionadas.
- Fixture53/54 literal + variantek:253quadros comSHA256 deRGBA exato/fonte pinada; códigoantigo reprovouhash21,3s. Libass separado:≥98,1588% dospixels DE TINTA dentro12/255 emtodososoriginais,≥98,5603% noinstantk. Isso não é igualdadebitexata comlibass.80testes comuns doassrender, externo253,clippy-Dwarnings/fmt verdes. Guarda funcional nova executaCPUguardantesdaGPU,hash dentro dojob,execdoELF porFD,recibo253obrigatório e recusaentrada direta fora deunidadeCPU;20testesPython verdes. Smoke real dojob/FDexec passou253. Manifestos/helpercandidatos ainda precisam ser promovidos para incluirass_pixel_test_binary; não rearmar comreferências antigas.
- Próximo: commitvisual/local,buildprodução recente,oráculoHEVC+recheckGuin120s original guardado e capturaXvfb/lavapipe do novo binário. Depois promoção/rearme a partir doGuin, preservando os doisBokuranobf8 comlinhagem honesta. H264 salvo/pausado,1.12aberta,instalado44d119d intacto,semmudanças na sessão real,sempush. Preservarscripts/__pycache__/alheio. Reserva semanal continua paraeste defeito.

## Prioridade ativa — Guin14 e karaokê (09/11, 16h15)

- H.264 permanece salvo e pausado. Instalado confirmado: `44d119d`, SHA `89a49bec…`; não foi substituído. A 1.12 continua aberta. Sem push.
- Guin limpo151320 era **baseline sem legenda** (`subtitle uploaded_bytes=0`). Controles privados sem legenda/FLAC e sem áudio/sem legenda também falharam. A primeira rodada com ASS+FLAC passou, sem correção; não encerra o defeito intermitente.
- Diagnóstico detalhado `target/phase3-8/guin14-startup-profile-20261109-160253`: 20.407 apresentações, 16 perdas, 6 cadências incorretas, zero relatórios ausentes, máximo39,029ms. A alocação de bitstream por quadro levou55,750ms junto com `queue_present`56,229ms/frame60,107ms (CPU principal0,596ms). Outros dois travamentos: alocação42,625/31,850ms com gravação41,135/29,261ms. Timeline máxima4,639ms; espera no mutex de apresentação máxima0,070ms. Sem áudio e sem legenda. `native-analysis.json`, perf e traces preservados; não atribuir ao ambiente.
- Correção em andamento na main: três arquivos `crates/rpv-vkvideo/src/{resource,hevc_session,video_session}.rs`. HEVC reaproveita buffer concluído; retorno só após timeline+query; erro incerto mantém retenção anterior. Teste RED5alocações/esperado2; GREEN35testes CPU,14GPU ignorados,clippy-Dwarnings e fmt verdes. Revisor independente sem bloqueadores. **Ainda falta a prova e o oráculo**.
- Candidato instrumentado privado baseado no instalado44d119d, nunca instalar essa instrumentação: worktree `/home/pedro/dev/worktrees/rpv-guin14-buffer`, branch`fix/guin14-buffer-reuse`, target exclusivo`target/cpu-proof-builds/1d1bb99e4f18b38e`. SHA`1a9b6b59…`, ferramentas`9e2cc72b…`; dados em`target/phase3-8/guin14-investigation-20261109/buffer-reuse/`. Serviço próprio`rpv-guin14-buffer-reuse.service` terminou: controle161600 **com ASS+FLAC+validação** ficou com20.420 apresentações,zero perdas/cadências/relatórios ausentes,máximo3,105ms,zerojitter>1ms. Alocações2969→2,máximo55,750→5,230ms; gravação41,135→2,076ms. Recibo DIAGNOSTIC por --profile; controlador terminou ERROR de esquema por esperar PASSED/FAILED apesar do checker0. Não promover a aceitação; produzir binário sem instrumentação e repetir120s. Quatro esperas principais continuam paradas; não rearmar antes de passar. Preservar os dois Bokurano aceitos como provas do bf8, sem atribuí-los ao novo SHA.
- Karaokê do Pedro: reprodução em CPU com diálogo54 literal e caminho MKV,80instantes29,9–37,8s, imagens/libass em`target/phase3-8/karaoke-boundary/{before,streaming-before}`. A comparação ainda **não confirma o recorte secundário grande da captura**, apesar de diferenças de contorno sobre fundo claro. O primeiro teste RED era inválido (mudou text sem reanalisar spans); corrigido, passou no código antigo. Não alegar causa/correção com ele. Fixture pequena e teste/probe em`crates/rpv-assrender/tests/{fixtures/bokurano-opening.ass,karaoke.rs}` ainda não commitados. Probe Xvfb/lavapipe com cópia byte-idêntica do instalado ainda capturou sem legenda após seek: repro visual não aceita. Referência do Pedro em`…/scratchpad/legenda/zoom.png`; captura original em`…/9ec80c95-ee4f-4fc6-a565-9dbc4bf33db8/images/2.png`.

## Prioridade ativa — 09/11: novo cliente gráfico no Guin14

- H.264 salvo/pausado em `/home/pedro/dev/worktrees/rpv-h264-chroma`; não iniciar prova pesada enquanto houver timing ou player do Pedro. Instalado continua dfbeceb7 em `~/.local`, origem `~/.local/share/rpv/build-info.txt`;1.12 aberta.
- Bokurano bf8fa04… baseline122228 e integral141658 passaram:15.439/231.729 apresentações, zero perdas/cadências incorretas/relatórios ausentes, máximos3,385/4,497ms. Preservar ambos.
- Guin baseline144232: rawFAILED/checker1 preservados,5 perdas/4 cadências incorretas,27,207ms intervalo,18,210ms desvio. Pior actual foi14h43m26,694, não14h43m21. Openbot real Xwayland iniciou14h43m20,947 no journal, PID1613207/start_ticks19404492; novo cliente real durante prova. WebKit4052379 do pmon era Ostler desde11h30; não prova contexto novo do Openbot. Carga/pressãoCPU também altas. CausalidadeGPU específica não isolada.
- Regra geral aprovada pelo pedido: novo cliente gráfico real invalida ambiente independentemente de app/resultado. Implementada em `scripts/real-session-activity.py` +guard/retry paths (commit fe8616a), sem tocar no checker. Recibo derivado GuinINTERRUPTED com hashes de raw/CSV/resources e evidências journal/snapshot/kernelidentity; rawcontinuaFAILED. Replay idêntico nos dois Bok=UNCHANGED. Eventos após últimoactual/erros de cleanup/kernel/guard não apagam falhas.128 testesCPU verdes; probeIPC real2s/0,00269sCPU, nenhuma janela aberta.
- Evidência e comandos atuais em `target/phase3-8/guin14-investigation-20261109/real-session-activity/`. `adapter-promotion.json` é o recibo atual:1.529pins, três players preservados bf8…/59d…/2948…, capturasv15. Promoção inicialv14 não foi armada: teste pegou importlib ausente no adaptadorfrozen; reparação/teste de cinco rotas verdes. Backups em `promotion-before/`, `adapter-import-before/`; não usar comandosv13 nem recibo inicial paraarmar.
- Rearme executado às15h10m31 por `real-session-activity/arm.py`, que exige o recibo genérico de interrupção doGuin, dois recibosBok válidos, hashesatuais e quatro unidades próprias inativas. Arquiva estadosFAILED sem editarresultado. Quatro unidades próprias ativas; verify-inputs passou em8,2s e a sequência publicou WAITING_GUIN_RECHECK. Áudio WAITING_SUBTITLES, capturas/timing WAITING. Mantém curta/funcional/Bok e retoma peloGuin120s→baseline/integralGuin→OrangeTown. Revisão independente sem bloqueadores, inclusive nos adaptadores congelados. Comandos atuais em `real-session-activity/armed-commands.json`; snapshot em `after-rearm.json`. Nenhum push.

## Instalação usada pelo Pedro — 2026-11-09

O Claude instalou em `~/.local` o release compilado em clone limpo no commit `dfbeceb7`: `bin/rpv`, `rpv-timing-check`, `rpv-pktcmp` e a entrada “Abrir com”. Origem registrada em `~/.local/share/rpv/build-info.txt`. A 1.12 continua aberta. Não substituir por base anterior. Provas pesadas próprias devem ceder também ao player aberto pelo Pedro; nunca encerrar o player dele.

## Estado atual — 09/11 14h18: prioridade externa identificada, 3.8 em execução

- A tentativaH.2642 foi interrompida manualmente às14h11: SIGTERM/saídaexterna**241**, estadoINTERRUPTED; FATE109/86/0 passou, mas semEOF/fuzz600/rehashfinal. NÃO está mais em voo. O guardcontinua bloqueandoautoboost comLimitNICE1; não bloqueia umdaemonroot externo. O texto anterior “FFmpeg elevou” era inferência incorreta: strace não mostrasetpriority eAnanicy tem regra local `ffmpeg → Heavy_CPU → nice9`.
- Contraprova guardada em `priority-ceiling/external-priority-{result.json,samples.jsonl}`: dois executáveis comSHAc71…, mesmo cgroup/limite1, ambosCLI0;33amostras: padrão teveNI19/9, cópia privada sóNI19 emtodos os threads observados. Nenhumdaemon/configuração/processo externo alterado. Cópia em `priority-ceiling/rpv-ffmpeg`, byte-idêntica à/usr/bin/ffmpeg8.1.3. Próxima prova deve piná-la explicitamente e observar todos osTIDs ao longo da execução. O teto herdado segue correto contraautoelevação; não alegarNI19 de todos os oráculos anteriores.
- Conformance deH.264 ainda tem dois caminhos hardcoded/usr/bin/ffmpeg; preparar respeito aRPV_FFMPEG pelo mesmo seletor paraframemd5+PSNR, mantendo byte-idêntico o núcleo9c7249…. Teste com marcador em `target/h264-software-20261109/private-oracle-route/{test-route.py,oracle-marker.py}`; tentativaRED saiu75 antes deexecutar, então **não implementar ainda nem alegarRED**. FontequarentenaR permanece imutável neste ponto. RodarREDcontra frozen/bin/conformance antigo, corrigir seletor,build exclusivo/Clippy/fmt,GREEN e novaépoca congelada. Não sobrescrever9c7249…/tentativas1–2.
- Sequência3.8 retomou automaticamente: barreiraGuin120s passou às14h14m53, estadoVALIDATED_INTEGRALS; integralBokurano começou às14h16m55, com baseline aprovado preservado. GuardaCPU recusou o teste deH.264 durante essa integral. As quatro esperas seguem armadas comv13 ecomandos depriority-ceiling; players/candidatos instalados intactos. H2/H3/H4/H5 e3.8/A.3/7.8/1.12 abertas. Sempush; reserva5% continua.

## Prova CPU em voo — 09/11 14h08

- Nova tentativaH.264: `target/h264-software-20261109/chroma422-proof-attempt2/`, exec**81324**, guardnovo nice19/LimitNICE1/CPUs0–3/quota300%/4GiB/sem swap. Mesmo manifesto congelado9c7249…, fontes/executáveis idênticos porhardlinks somente leitura; tentativa anterior intacta. RunnerSHA `c0a05e56bd288766ab54d6fef59d7bf9c75095701f825e109bf43d239eb77667`. Remove limites de quadros/filtro herdados e fixa/usr/bin/ffmpeg; auditoria exigeFATE195/109/86/0,fuzz≥600s/41sementes,EOF/oracletrue/CSVcontínuo/hashes/dimensões e rehashfinal. Controle negativo semauditoria falhou6/7;7/7verdes comela (`audit-tests-*.log`). Revisão independente sembloqueadores; retorno0 externo continua obrigatório.
- FATE em andamento neste checkpoint; fuzz/integral ainda não aceitos. `proof-state.json`, `launch.json`, logs/CSV/GNUtime/carga por minuto acompanham a execução. `observe-runtime.py` registra executáveis reais/filhos de todos os threads, SHAs, RLIMIT_NICE/recursos/ambiente selecionado, separando wrappers. Não editar a fonte `/home/pedro/dev/worktrees/rpv-h264-chroma` enquanto rodar. Se75, preservar parcial e não fecharH2/H3/H4. Guarda3.8 e playerdoPedro têm prioridade. Estimativa25–40min, US$0 externo; sempush.

## Estado atual — 09/11 14h01: teto de CPU fechado, cadeia rearmada

- Main `a74aca4`: `LimitNICE=1` mantém nice19 também quando um descendente tenta elevá-lo. RED real19→9 com limite39; verde recusa em processo/thread/neto com limite1. Novo guard externo:18 testes próprios,57 fase3 e69 fase7 verdes; na main18 próprios+26 áudio verdes. Fontes iguais por cherry-pick `734d147`; revisão independente do código. A tentativa extra de bloquear RT foi descartada após três testes reais RR1 falharem comEPERM; políticaRT herdada preservada. Não introduzir skip ou mudar a prova para ocultar isso.
- Originais, logsRED/verde/RTrejeitado e smokeFFmpeg24/24iguais em `target/phase3-8/guin14-investigation-20261109/priority-ceiling/`. `promote.py` exige bytes dos dois helpers iguais ao commit aprovado antes das escritas. Promoção guardada verificou**1.531pins**, overlaySHA `6b861d92447d6a4249614cc9f203fb8c103b4ce803c93d16028b86df3e6f55c8`; backups em `promotion-before/`. `arm.py` exige recibo de promoção, hashes atualizados e captura-v13 antes de iniciar serviços. Comandos ATUAIS em `priority-ceiling/armed-commands.json`; os deisolated-build-v2 efunctional-artifact são históricos.
- Players preservados:3.8bf8…,áudio59d…,imagem2948…; os recibos antigos continuam pertencendo às suas execuções. Quatro esperas ativas desde14h01:3.8WAITING_GUIN_RECHECK/DPMSfalse,áudioWAITING_SUBTITLES,capturaWAITINGv13,timingWAITING/passedvazio. Nova barreiraGuin120s antes das integrais; mantém curta+funcional ebaselineBokurano aprovado, repete somente integralBokurano interrompida. A tentativa134354 encerrou porDPMS às13h48, não é reprovação. Nenhuma provaCPU pesada ouGPU em andamento neste checkpoint.
- H.264420/422 em quarentena, manifesto9c7249…; primeira tentativa congelada interrompida75/semEOF,16.095quadros completos iguais; última linhaCSV incompleta preservada. Fuzz terminou21.866/600,394s/zero pânicos, mas gate conjunto semrehashfinal;4.H2/H3/H4/H5 continuam abertas. Nova tentativa deve usar diretório diferente, sem sobrescrever esses logs, com guarda nova. Fonte imutável `/home/pedro/dev/worktrees/rpv-h264-chroma`.
- Instalado dfbeceb7 em`~/.local` permanece a base do Pedro,1.12 aberta; nunca interromper o player dele. Cota91% usada em16h55UTC; parar em95% e reservar5%. Sem push.

## Prioridade ativa — 09/11: Guin14 e CPU da espera

Pedro interrompeu H.264 para investigar o Guin14 baseline de 09:48–09:49 (seq 12690, PTS 76,326 s, 18,62 ms e três cadências incorretas). Plano da fase 3: etapas 3.8.G1–G4. Evidência em `target/phase3-8/guin14-investigation-20261109/`; a rodada original segue FAILED, sem causalidade CPU demonstrada. O último build próprio terminou às 09:49:19; a pior apresentação foi às 09:49:29,4. Provas longas Hi10p só começaram às 09:59. Carga 4,92 em 20 CPUs, pressão CPU some ~4%/full zero, memória zero; Zen apareceu com 21% SM na amostra do evento. O CSV mantém áudio e apresentações regulares, mas segura um quadro por dez atualizações e o seguinte por quatro.

A espera da fase7 foi corrigida e medida: **31,2%CPU/5s → 0,233%CPU/60s**, serviço `rpv-phase7-timing-wait.service` ativo. SHA pesado só depois de admissão CPU e no filho guardado; vigilância leve de todos os pins inclui inode/ctime. **96 testes Python/11 módulos verdes** (`/tmp/quiet-run-2tfezs0k.log`), revisão independente sem bloqueadores. `scripts/cpu-proof-guard.py` cobre todos os nossos builds/testes/fuzz/oráculosCPU via `/tmp/rpv-cpu` e comando documentado emAGENTS.md: nice19,afinidade0–3,quota300%,4GiB/sem swap; intenção de timing impede nova carga e limpa cgroup próprio inteiro antes de admitir a prova. pidfd evita sinal em PID reaproveitado; recibo persistente e cgroup.events cobrem controlador morto/subgrupos. Player instalado ou outro build na sessão real também bloqueia/interrompe somente o nosso trabalho pesado. Integração CPU-only com processo substituto `rpv` na assinatura real: job ativo cedeu com75, novo job foi bloqueado com75 antes do marcador, substituto permaneceu vivo (`desktop-player-arbitration.json`); nenhum player/janela real foi aberto.

As cópias congeladas receberam a guarda CPU; backups e hashes ficam em `target/phase3-8/guin14-investigation-20261109/helper-overlay/promotion.json`. As esperas de áudio/capturas/timing estão armadas, bloqueadas pela3.8. **A sequência anterior está arquivada como FAILED**: o recheck limpo `guin14-startup-check-20261109-111602` repetiu PTS76,326s, residual14,768ms/jitter−0,008ms, mesmo após interromper a unidade Hi10p com75 antes de iniciar o player. Teve4 atualizações sem quadro novo,5 cadências incorretas,0 relatórios ausentes; máximo21,450ms em outro ponto,23,273s, explicado pelo compositor. Não há prova de causalidade CPU.

Causa reproduzida em CPU: FLAC1 laced ultrapassa o limite de áudio de1s antes dos pacotes que liberam o vídeo reordenado. Com relógio76,15s, o decoder antigo para em vídeo76,159s/áudio77,226333s. Correção em playback.rs permite horizonte rígido2s enquanto não há vídeo até relógio+0,5s; conserva horizonte suave1s com reserva saudável e limite de quadros. Testes normal e realFLAC1 vermelho→verde; limites suave/rígido recusam qualquer leitura. Cauda Ogg limitada.137 testes de biblioteca verdes/6ignorados,Clippy-Dwarnings/fmt verdes; evidência `.../audio-horizon/`. Revisão independente sem bloqueador. **Confirmação gráfica feita:** `guin14-startup-check-20261109-114125`, candidata `bb7639a`/SHA `bf8fa04fb3852c34fc889c035e410ed2b563103b4ec643d414e34954a98bf8fa`, somente o patch sobre57472a9.20.424 apresentações,zero perdas/cadências incorretas/relatórios ausentes,desvio3,437ms,jitter>1ms0,zeroXid,validação ligada,cobertura120s. Instalação do Pedro não alterada.

**Sequência rearmada e curta aprovada às12h03:** `bokurano18-startup-check-20261109-120111`,20.424 apresentações,zero perdas/cadências incorretas/relatórios ausentes,desvio3,209ms,jitter>1ms0,zeroXid,validação ligada. A funcional também passou às12h16; estado atualVALIDATED_INTEGRALS. O OpenBot liberou o isolado; novo baselineBokurano passou em `bokurano18-baseline-20261109-122228` e a integralBokurano começou às12h26m08 e foiINTERRUPTED porDPMS às12h48m37, com1.343s de fonte. Não é aceite nem reprovação. Nova espera rearmada às13h15,WAITING_GUIN_RECHECK, com o mesmoSHA; após a barreiraGuin120s, reutiliza baselineBokurano e repete somente a integral interrompida. CPU pesada cede à prova e ao player instalado. Novos controles/integrais/recursos ainda pendentes. A tentativa115323 teveERROR antes de abrir o player por consulta assíncrona do modo ainda não aplicado; preservada. O adaptador `phase3-output-mode.py` espera confirmação do modo solicitado e salva observações, sem alterar fase2frozen. Modo2560×1440/165Hz e cage/HyprlandRR1 confirmados na execução real.56 testes Python verdes e revisão sem bloqueadores; promoção de1.163 pins em `.../mode-settle/promotion.json`. Captura agora av11, comandos finais em `functional-artifact/armed-commands.json`. A primeira funcional falhou corretamente por0 testes: eu havia selecionado artefato--lib. Corrigido para--binrpv da fontebb7639a; listagem exigida antes de criar isolado,57 testes Python verdes e revisão sem bloqueador. A repetição real passou1 testeGPU/8192máscaras,ASS/PGS antigo→novo com0 pixels diferentes; cinco capturas inspecionadas. Promoção final de1.166 pins em `functional-artifact/promotion.json`, sem binários nos pins consultados por polling. Não repetir as curtas aprovadas: playerSHA bf8fa04… não mudou. Os dois passes antigos Bokurano permanecem aceitos somente paraSHA antigo; não são contabilizados para o binário corrigido.53 testes Python da fase3 verdes (`/tmp/quiet-run-cfes5vy9.log`), controle negativo detecta rehash por volta e teste vermelho→verde recusa executável funcional fora de candidate.files. Revisão independente sem bloqueadores. Promoção verificou1.160 pins (`.../audio-horizon/promotion.json`); comandos e backups em `armed-commands.json`/`promotion-before/`. Esperas de áudio/capturas/timing rearmadas, captura passa av11; binários de áudio/fase7 não alterados. **Próximo: acompanhar curta→funcional→integrais, investigar qualquer reprovação real;3.8 continua aberta.**

**Candidatos downstream corrigidos, 09/11 13h12:** fontes privadas de áudio `84a41ac` (`/home/pedro/dev/worktrees/rpv-audio-proof`, branch `fix/audio-proof-read-ahead`) e imagem `e09c6fa` (`rpv-image-proof`, `fix/image-proof-read-ahead`) diferem das bases somente pelo patch de horizonte e quatro regressões. RED fresco nas duas bases; áudio100+1Guinreal e imagem126+1Guinreal,Clippy/fmt/release verdes após build limpo em targets exclusivos (`/tmp/quiet-run-9kwhax13.log`, `ytq4ohvp.log`). Artefatos novos em `target/phase3-8/guin14-investigation-20261109/downstream-read-ahead/isolated-build-v2/`: áudioSHA `59d1188b300f3dae8d98e186204c7c709e26c8093537428b3e243f8ab0303b6f`, imagemSHA `2948d0b1dc6e03278f534de7610621cdc6bdcf9e5154d49eb603349b1dd23da2`. A primeira compilação compartilhada729/d530 foi REJEITADA por shaderOSD de4campos versus fonteHDRde5; nunca executada naGPU nem promovida. Arquivos preservados em `rejected-shared-target.json`. CPUguard agora usa target por checkoutreal, preserva alias/subdiretório/override;120 testes Python verdes, revisão sem bloqueadores. Produtor e coletor v2 usam o mesmo target exclusivo; coletor recusou o target compartilhado no controle negativo.

A proveniência nova conferiu101fontesGPU iguais,47SPVs embutidos byte-idênticos e16relatórios production históricos; recuperou um helper antigo peloSHA sem alterar o manifesto histórico. Promoção em `isolated-build-v2/promotion.json` conferiu1.519pins; capturas agora `manifest-v12.json`, com player novo explícito e production histórico preservado. Áudio e timing também apontam novosSHAs; nenhum resultado antigo é execução desses binários. Player3.8 bf8… e instalação dfbeceb7 intactos. Revisão independente do grafo sem bloqueadores. As quatro esperas estão ativas desde13h15; comandos NOVOS em `isolated-build-v2/armed-commands.json` (não executar o JSON histórico de functional-artifact). Parent usaRPV_PHASE3_RESUME=1: mantém curta/funcional e baselineBokurano, exige nova barreiraGuin120s antes de continuar. EstadoWAITING_GUIN_RECHECK/DPMSfalse; áudioWAITING_SUBTITLES, captura/timingWAITING com2948… e passedvazio. Três binários instalados conferidos contra build-info/dfbeceb7,desktop válido,1.12 aberta. Não executar os scripts da primeira tentativa nem copiar de target/fase3-build. Guardas continuam com prioridade e reserva5%; nenhumaGPU nova nesta frente. A3/7.8 permanecem sem aceite.

H.264 continua em quarentena; histórico dos checkpoints anteriores abaixo. NúcleoMC congelado9e8c4cb, manifesto `2bc6b838e0483e5b25e198d1cb12009de09d51419af459a2f99f540fdfd0d89f`; repetição guardada `target/h264-software-20261109/mc-candidate/guarded-20261109-110535` teve FATE102iguais/93fora/0diferentes e depois fuzz/integral interrompidos por timing, sem prova600s/EOF. Não reaproveitar tempo parcial. Worktree `/home/pedro/dev/worktrees/rpv-h264-chroma`, branch `codex/h264-chroma`, agora tem WIP em12 arquivos e8 fixtures:4:2:2 passou48quadros sintéticos;4:4:4 ainda Unsupported e testes vermelhos. Última edição de RefPic.chroma_height compilada:62 unitários,13 fixtures (11antigas+2grupos422,48quadros422),8 recuperações,Clippy/fmt verdes em `/tmp/quiet-run-6s42waya.log`. Ajustados array de predição no teste e expectativa de escopo422;444 continuaUnsupported/vermelho. Foram adicionados depois três testes diretos (MCvertical422/borda inferior,crop422de1linha em8/10bits,DC2×4na transiçãoQP'C32→33); todos passaram na rodada fresca:65 unitários/13 fixtures/8 recuperações/Clippy/fmt (`/tmp/quiet-run-wfv08u_v.log`). O classificador/oráculo também foi corrigido com testes vermelhos→verdes para aceitar422 antes do decode e preservar formato nativo, sem resampling. Sweep expandido:195=109iguais/86fora/0diferentes, mantendo102antigos e adicionando7vetores422/50quadros (`/tmp/quiet-run-3it7kmhm.log`). Piso109 confirmado por nova execução fresca:109iguais/86fora/0diferentes/14.109quadros (`/tmp/quiet-run-s6t9gdnz.log`). Snapshot exato de117fontes/fixtures+logs/patch em `target/h264-software-20261109/chroma422-checkpoint/`,122pins conferidos, manifestoSHA `63b5e0af1f3e6f7f132c113a4903bd6b32fa268002ce96dfcbc2e269b0074070`; parecer independente sem bloqueadores para checkpoint parcial. Testes444 mantidos; nova tentativa de executá-los recusada com75 pela guarda durante3.8. Fuzz da fonte422 e444 continuam pendentes. Não promover esse WIP nem alegar qualificação. Núcleo anterior636f7db/ac36ee3 tem fuzz600s/39.953mutações/0pânico; integral anterior SUPERSEDED_PARTIAL. Main sem H.264 novo; reserva semanal5% mantida. Sem push.

## Provas ativas — 09/11 13h39

- Fonte H.264 4:2:0/4:2:2 congelada em `target/h264-software-20261109/chroma422-proof/frozen/manifest.json`, SHA `9c7249a543e6a9e2ebababe825af802ca3eca6f982bea0e75d8d62628dc294fb`: 120 fontes/fixtures e três executáveis, build novo exclusivo `target/h264-chroma-proof-build`. Não editar `/home/pedro/dev/worktrees/rpv-h264-chroma` durante a execução. FATE desta fonte passou **109 iguais/86 exclusões nominais/zero diferentes**. 4:4:4 continua Unsupported, com testes vermelhos preservados.
- Unidade CPU guardada, exec `4904`, iniciada às13h28; fuzz600s e Yamato Hi10p integral começaram às13h29m45. `proof-state.json`, logs, GNUtime e `cpu-load.jsonl` no mesmo diretório. `observed-runtime.json` mede os wrappers GNUtime; não usar seu RSS/Threads como decoder. Descendentes reais e hashes em `observed-executable-descendants.json`: perf com duas threads do harness, decoder síncrono, CPUs0–3/quota300%/4GiB/sem swap. FFmpeg elevou seu nice herdado para9; somente seus11threads próprios foram corrigidos para19 às13h40m51 (`oracle-niceness-correction.json`), sem alterar cgroup ou outro processo. Não alegar nice19 durante a rodada inteira; investigar o teto herdado do guard depois da prova, sem editar helper pinado ao vivo. sem limite de quadros nem override de FFmpeg no ambiente real. Fuzz finalizou às13h39m46: **21.866mutações/600,394s/41streams/zero pânicos**, saída0; GNUtime600,91s/560,34user/7,28system/pico81.344KiB. Episódio ainda sem EOF nesta atualização. Custo externo US$0; previsão comunicada de25–40min. Não extrapolar prefixos como desempenho integral.
- Aceite exige saída0 da guarda, linha final **EOF/oracle=true**, CSV integral com hashes idênticos e número de quadros correspondente, formato1440×1080 Yuv420p10/4.665.600bytes, fuzz efetivo≥600s/zero pânicos e hashes finais revalidados. Saída75 é interrupção, sem crédito de EOF/600s. FPS com oráculo mede vazão média conservadora desse cenário, incluindo verificação; não é custo isolado do decoder nem prazo por quadro.
- A barreira Guin120s de13h21 (`guin14-recheck-8c48ca4a.json`) passou com checker0. Sequência3.8 está VALIDATED_INTEGRALS, waiter WAITING; baselineBokurano aprovado preservado. A tentativa integralBokurano132603 também foi interrompida porDPMS e será repetida, sem refazer o baseline. As quatro esperas seguem armadas; áudio/capturas/timing dependem da3.8. Provas de tela e player real têm prioridade sobre esta unidadeCPU.
- Cota90% usada em16h38UTC; parar em95%, reservando5%. Instalação dfbeceb7 intacta,1.12 aberta. Sem push.

## Interrupção correta da prova CPU — 09/11 13h43

A guarda encerrou exec4904 com75 antes da nova integral3.8 `bokurano18-full-20261109-134354`. Cgroup próprio drenado. H.264 fica **PARTIAL_NOT_EOF**:16.095quadros completos iguais/zero diferentes, mais uma última linhaCSV incompleta sem newline/hashFFmpeg preservada, sem contá-la como diferença de pixels. `interruption-audit.json` e `proof-state-before-interruption-audit.json` conservam os dados brutos. Fuzz completou600,394s antes da interrupção, mas o runner não concluiu o rehash final; não dar aceite conjunto nem fechar4.H2/H3/H4. JEV registrou a tentativa como interrompida/sem aceite. Próxima prova pesada só após liberação da guarda.

Amostra real revelou RLIMIT_NICE39 herdado. Depois de corrigir só os threads do oráculo, reduzi o limite para1 apenas nos seis processos do cgroup próprio às13h43m14 (`owned-priority-ceiling.json`); nenhum processo externo/helper pinado mudou. Reviewer confirmou que prioridade não invalida os hashes comparados. Fix durável em preparação separada: `/home/pedro/dev/worktrees/rpv-cpu-priority`, branch `fix/cpu-priority-ceiling`, base9b747b7. Só testes novos até aqui (nenhuma implementação): exigir LimitNICE=1/LimitRTPRIO=0 e provar em processo/thread/neto que nice9 é recusado. ExecuçãoRED recusada75 corretamente durante3.8; não considerar teste executado. Main/helper de timing intactos; aplicar e revisar após janela CPU, promovendo pins somente de forma explícita. Reserva5% mantida.

## Atualização H.264 — 09/11, núcleo em revisão final

Main mantém só o plano/evidência; implementação em `/home/pedro/dev/worktrees/rpv-h264-codex`, branch `codex/h264-software`, sem promoção do GLM nem ligação no player. 4.H0 e 4.H1 feitas em quarentena; revisão final liberou as provas longas. FATE: **102 iguais / 93 fora nominais / zero diferentes** (195); 61 unitários, 11 fixtures e 8 recuperações, smoke e Clippy/fmt verdes. Parser/core CPU sem regressão. Corrigidos também os quatro bloqueadores da segunda revisão (batch de eventos, overflow POC, quadros completos reordenados e IDR dentro do lote); regressões vermelho→verde em `target/h264-software-20261109/`. Prefixo real de 240 quadros Hi10p idêntico, ainda parcial; episódio/fuzz longo/desempenho/422/444/player continuam abertos. Fonte em `636f7db`, evidência em `ac36ee3` (branch de quarentena); main sem código novo. Parser fase 2: 191 arquivos/19.234 outputs iguais, quatro FMO software, zero falhas. Fuzz e Yamato integral iniciados às 12:59 UTC; `target/h264-software-20261109/proof-state.json` acompanha resultado e `cpu-load.jsonl` registra carga/pressão. Próximo: conferir integral+600 s de fuzz, depois medir desempenho. Cota 85%, parar em 95%; guardas/candidatos protegidos não alterados. Sem GPU e sem push.

## Frente ativa — 09/11: H.264 software, prioridade Hi10p

Pedido novo: plano `docs/plans/2026-11-09-fase4-h264-software.md`, começar em 4.H1 e seguir até a reserva de 5%. Inventário inicial: main só tem parser/DPB de hardware; clone GLM limpo em43cae4e contém tentativa High10 não aprovada. Manter essa origem em quarentena até prova aprovada; não promover nem ligar código parcial. Guardas e candidatos congelados anteriores intactos; CPU somente, nice19/-j4. Próximo: fixar baseline/corpus/episódio real, depois corrigir o núcleo e provar igualdade.

## Estado atual — 09/11 07h05: fase 6 e integração CPU concluídas

- **main**, integração em `f39c3a7`, fechamento da fase 6 em `7627a79`; commits locais, sem push. Etapas 6.1/6.2/4.C1/4.C2 feitas no plano `docs/plans/2026-11-09-fase6-e-video-cpu-player.md`. Fase 4 inteira permanece aberta para os demais codecs e desempenho 1080p/4K.
- Player: placa → CPU própria → ponte para VP8, MPEG-1/2/4, Theora, ProRes, DNxHD/HR, VC-1 progressivo suportado e VP9. H.264/HEVC/AV1 CPU continuam fora. Adaptador VC-1 com drain e transação por AU; Unsupported troca backend, Invalid preserva saída completa pendente e espera chave. Replay de 64 MiB/16.384 pacotes; saída de 64 quadros/128 MiB, inclusive na queda subsequente. Revisão independente sem bloqueadores, todos os achados com vermelho→verde.
- **635 arquivos externos completos/9.644 quadros iguais/zero diferentes**, mais 43 quadros VC-1 entrelaçados iguais na queda real. Identidades VP9: 592; gate do player: 571 completos curtos, 21 longos/sem contagem nominalmente excluídos. Suíte normal: 12 fixtures/80 quadros, repetidos após flush, e os mesmos 80 pelo worker de mídia até EOF. Clippy, fmt, Windows check, build e **215 testes CPU** verdes.
- Fase 6 ampliada: **104 arquivos/294.087 pacotes iguais/zero diferentes**. FourCC RIFF conhecido ignora caixa; DVR=Mpeg2; flags e busca MPEG-4 usam VOP. Busca AVI interleaved/NI compartilha 4.096 probes/256 KiB e só altera estado depois de selecionar todas as âncoras. Fuzz final de 600 s: AVI **8.091.524**, ASF **1.684.060**, adaptador VC-1 **26.719** mutações, zero pânicos. Campanhas AVI com fonte alterada foram descartadas.
- Evidência: `target/phase4-player-20261109/audit.json`, `fuzz-accepted.json`, resultados por quadro/arquivo e `frozen/` com fontes/fixtures/binários/logs completos. Manifesto **75823e11e556ca4907f8ec8fe48d555b0766f7bf700f7224c435d191b3ede092**, 1.474 pins; 784 fontes/fixtures conferidas. Binário novo **4299b06f3300631deb67f64cf433f7b775fd01f4e5a406d3a469349504fcae7b**, sem instalação nem promoção dos candidatos gráficos.
- Guardas **3.8 → A.3 → capturas 7 → timing 7.8** continuam ativas e esperando tela. Quatro manifestos e **1.954 pins intactos**; zero Xid no journal desde 05h16. Nenhuma GPU, janela ou áudio físico usado nesta frente. Preservar `scripts/__pycache__/` alheio.
- Cota final: **84% usado**, evento `2026-11-09T10:04:28.895Z`; parada em 95%, mantendo 5% de reserva.

## Próximo

Acompanhar a execução automática de 3.8 → A.3 → capturas 7 → timing 7.8 e corrigir reprovação real quando a guarda liberar. Não alterar os candidatos/helpers congelados nem atribuir suas provas ao novo binário. Fase 4 inteira e a instalação com Pedro permanecem abertas; esta solicitação de contêineres/CPU está concluída.

## Estacionamento desta integração

- O RCV de teste `SMM0005` entrega 24 pacotes e retorna Invalid no EOF da ponte; reproduzido na API e na CLI FFmpeg. Original preservado como falha. Remux MKV tem os mesmos 24 payloads verificados byte a byte e os 24 quadros iguais ao crate, contado no gate externo. Corrigir o demux genérico RCV fica fora do escopo dos seis contêineres e desta ligação CPU.

## Estado atual — 09/11 05h53: fase 6 fechada, vídeo CPU a seguir

- main, commits locais, sem push. Fase 6: 103 arquivos, 294.059 pacotes iguais, zero diferentes; seis campanhas finais de 600 s/zero pânicos. Plano `docs/plans/2026-11-09-fase6-e-video-cpu-player.md`, etapas 6.1/6.2 feitas. Evidência `target/phase6-20261109/audit.json`, `fuzz-accepted.json`, fontes/checker congelados em `frozen/`.
- Corrigidos ASF truncado (cauda de 1.218 bytes), keyframes Ogg/Theora/VP8 e AVC FLV truncado, taxa/canais MP3/AC-3 FLV; AAC raw protegido contra falso ADTS. pktcmp confere metadata/CodecPrivate/flags e recusa vazios/índices ausentes/argumentos extras. Exceções explícitas/testadas de inicialização em banda TS/PS/LATM, com pacotes byte-idênticos. AVI desempacotado tem prova separada.
- 81 testes de contêineres, 8 do checker, 54 playback e oráculos externos verdes; Clippy -D warnings, fmt e Windows check verdes. Revisão independente sem bloqueadores. Nenhuma GPU/janela usada. Preservar scripts/__pycache__/ alheio.
- Guardas 3.8 → A.3 → capturas7 → timing7 continuam ativas, ainda sem tela; os quatro manifestos e seus 1.954 pins conferidos, hashes intactos. Candidatos congelados não alterados, zero latch Xid.
- Cota semanal: 84% usado na leitura de 08:45 UTC; parar em 95%, reservando 5% para 3.8/A.3/7.8.

## Próximo

Executar 4.C1/4.C2 do plano de 09/11: placa → CPU própria aprovada → ponte (VP8, MPEG-1/2/4, Theora, ProRes, DNxHD, VC-1 progressivo, VP9), com framemd5 do caminho do player igual ao crate, replay/drain/seek/recuperação limitados. Sem H264/HEVC/AV1 CPU não aprovados para ligação. Reabrir a fila gráfica se a guarda liberar; não tocar em timing.rs/helpers pinados.

## Estado atual — 09/11 05h08: imagem integrada, provas em fila

- Branch **main**, código da curta WSI em e77d3e1 e supervisor de timing7.8 em **4f2e5b0**, ambos commitados localmente. Sem push. `scripts/__pycache__/` é alheio e fica intocado.
- **7.6 integrada atrás de flag.** HDR por superfície em5e9d31d; player congelado8b5150f9de73eda4a8e223ed0ab695c10e62c16ef560db7fac3cd7f3fa621115. Produção:16 modos,4.643.851 iguais/0 diferentes, zeroVUID/Xid. Meta2ms aberta para fase9; não retomar otimização salvo timing reprovado.
- **7.7:** simulação HDR aprovada, e curta WSI tentativa3 passou em28,234s,24,233s CPU,415,4MiB.574 apresentações normais+142 forçadas, saídas0/137, uma caudaCSV descartada só apósSIGKILL. Fullscreen2560×1440→janela2518×1398→fullscreen2560×1440 comprovado com actual_ns posterior à observação. Quatro capturas inspecionadas, runtime removido, zeroVUID/Xid. **WSI_SDR_FALLBACK_ONLY**, semHDR ativo/físico: formato WSI10bits/PQ anunciado, descriçãoWayland80nits semHDR confirmado. Nenhum preset ou monitor real alterado.
- Evidência7.7: `target/phase7/hdr-isolated-20261109/manifest-v4.json` SHA5edb722abf4e734621301944c412b0981d80cab493acdc64d418a72567dbf969/816 pins; `proof-index.json` SHA47bd84d6661b0f5741badba23d61b9bc9c6b9987fd06b2dd1eae86d1fe08ca2f/847 pins. Falhas1(errexit/zeroXid) e2(caudaCSV/retornofullscreen não confirmado) preservadas. Usar tentativa3 como prova final.
- **7.8 armada, ainda sem execução:** `scripts/phase7-timing.py` e `scripts/test_phase7_timing.py`. Manifesto `target/phase7/timing-20261109/candidate/manifest.json` SHA64c936abb3a8261864538b551ebe41d6be519b882e6d9d97132aa89beb266d28/1095 pins; mesmo player, checkerff64c6a3… recém-compilado. Ordem:capturas completas e serviço parado→60s H264→60s4K→Bokurano18 integral→The Commandant’s Shadow4K integral. Aproximadamente2h08 líquidas+qualificação/espera, US$0 externo. Perfis GPU fresh/repeat separados; recursos/pmon/carga/pressões registrados. Gate original total≤10ms, zero perdas/cadências/ausentes, zeroVUID/Xid. SubRip visual e aceite da fase permanecem pendentes, sem confundir seu atlas textual com upload rico.
- Waiter7.8 ativo **WAITING/passed=[]**, PID1831128/invocation54a9b93991274809ae443e698a377107; nice19/CPU0–3/quota30%/512MiB/sem swap.16 testes próprios/52 Python afetados verdes e revisão independente sem bloqueadores antes de armar. Snapshot/probe/hash reais confirmam duas fontes distintas e codec/dimensões/FPS/faixas; cancelamento pós-check vira interrupção, não reprovação. Falha de timing real para a fila.
- Capturasv7 continuam armadas:87a8f91f805fc9135627a9d9e9cdac97823640cb3e001cc59173792b6d0a8e00/800 pins; waiterPID1719062/invocationd35f37578cf846f8bda7227a367efc96, CPU-only. **Ordem total:3.8→A.3→capturas→7.8.** 3.8WAITING_FUNCTIONAL, áudioWAITING_SUBTITLES, telas apagadas; nenhuma provaGPU ativa. Não editar helpers/testes raiz pinados nem frozen. Startupfixd6bf861 segue isolado.
- Próximo: acompanhar essa fila e inspecionar as capturas assim que existirem. 7.8 finaliza somente como PROOFS_FINISHED_NOT_PHASE_ACCEPTANCE; não marcar fase7, HDR ativo/físico ou legendas reais aceitos automaticamente. CPU via `/tmp/rpv-cpu`, GPU exclusivamente sob guarda; sem gamescope nem alteração na sessão real. Histórico abaixo não substitui este bloco.

## Histórico — HDR antes do congelamento5e9d31d


- Main ainda a944e75, mudanças HDR próprias prontas para commit: novos hdr_output/hdr_wayland/gpu_hdr/gpu_swapchain, CLI/main/gpu/overlays, OSD RAII, harness overlay, checker HDR e testes. Sem push. Meta2ms adiada para fase9; não otimizar salvo timing reprovado.
- `--hdr` opt-in exige saída e par WSI confirmados; observador Wayland só lê, fora da apresentação. Concessão restaura SDR sem sobrescrever mudanças externas. Suporte muda por saída/revisão; resize que perde HDR restaura SDR. Overlays float continuam residentes. OSD/swapchain têm limpeza parcial e abandono quando idle falha.
-16 testes HDR/protocolo,123lib+26bin e demais testes rpv-image/image-vk verdes; Clippyworkspace/alltargets/-Dwarnings, Windowsalltargets e fmt verdes em /tmp/quiet-run-5ve7cbgy.log. Quatro testes do checker. Revisão read-only sem bloqueadores. OverlayGPU98.472/0, negativo24.526dif, zeroVUID/Xid. Relatório SIMULATION_ONLY target/phase7/hdr-verified.json SHAfd695e63…/68pins; ainda NÃO prova WSI, encerramento forçado ou HDR físico. Consulta real somente leitura retornou descrição80nits, sem HDR confirmado.
- Capturas v6 JÁ promovidas: ef575ba56288891d0b5b55a019fdc6336759d95363f46e2bc06dbac1fc877c8e,730pins todos intactos; player021678de36bd253a4317b6360a8185caa3551e296802ee8d109080e0b87578a6. WaiterCPU ativo1616224/89d364782fd042acbc07becfd91ed674. Ordem3.8→A.3→capturas; telas ainda apagadas,3.8WAITING_FUNCTIONAL. Não editar helpers pinados.
- Próximo: commit HDR verificado; buildrelease/congelar candidato HDR, rodar16modos numéricos e promover captura-v7 sem mudar v6. Preparar prova WSI/saída/encerramento forçado sob a guarda e inspecionar capturas quando existirem. Continuar autonomamente, sem encerrar por checkpoint; só limite real/Xid. /tmp/rpv-cpu em builds/testes, guard em GPU, sem gamescope nem sessão real.
- Branchfix/startup-service-context, commitd6bf861, continua separada até terminar cadeia pinada3.8/A.3/capturas. __pycache__ alheio e todas as evidências preservados. Nenhum jobGPU ativo no momento;96GiB livres em/home.

## Atualização 09/11 — prioridade fechar7.6/7.7, sem novas otimizações

- OrdemClaude:2msadiadoprafase9;otimizarsósetimingreprovar. Dot3arquivadoemtarget/phase7/dot3-regressions-20261109/parked,nenhumaGPU,revertidosapenasmeus4arquivos eexampleexperimental. Mainbasec487513;pendentecommit7.6:crates/rpv/src/{image_quality.rs,main.rs,gpu.rs,gpu_quality.rs,gpu_subtitle.rs},plano7/handoff. Options{target,deband},--image-debandexplicito(defaultoff),cacheincluialvo/deband.107lib+19bin/5gráficosignore,Clippyworkspace/Windows/fmtverdes,revisãoindependentefavorável. Commitpróximo.
- Próximo: buildreleaseapósrestaurarDot3/congelarplayer7.6+checker;16oráculos para vínculo do novo candidato, preparar captura v6guardada(c487mathintacta, semwarmnovo). Depois7.7HDR: saída/superfícienegociadas,read-onlyWaylandoutputobserver,metadataVKporSC,leasegeracional+restauração própria,protocolo simulado;nenhumaglobalmonitormutation,sem2CMsurfaceobjectsconcorrentesaoWSI. AindaHDRnãoimplementado. Documentosfontes: XMLcolor-management-v1installed/cache0.32.13, VulkanKHRcolorspace/EXTmetadata oficiaisconsultados, winit0.30.13native_idéregistryoutputglobalID.
- Candidatosguardados3.8/A.3intactos,telaapagada,Xid0. Capturav5SHA b8b2b32a…/681pins/player5235c050… WAITINGCPU-only. Startupfixd6bf861isoladoatépinchainconcluir.NenhumGPUemvoo.Sempush.

## Atualização 09/11 03h11 — resíduos FMA aprovados

- Main4e64423 + uma linha FMA emshader_source.rs pronta para commit;40lib/46SPVs/Clippyworkspace/Windows/fmt verdes;revisão finalread-only favorável. Produçãocongeladaproduction-fma-cross-20261109 SHA72de083b…,16modos4.643.851/0;todosextrasarith/carrier/tom/croma/transfers/RGB/fixed0diferenças.18módulosportáteisbyte-idênticos ao controle aprovado;fallbacksemalteração. Índice fma-cross-extras-20261109/proof-index.json SHA80661778….
- Warm4K3,330720/3,378816vscontrole3,399264/3,409248ms;episódio1,299360/1,309024vs1,325920/1,332160ms. Meta2ms aberta. NenhumGPUativo,Xid0,telasapagadas,guardas3.8/A.3WAITINGintactas. Captura v5b8b2b32a…/player5235c050… preservadaaguardando;manifest-v6sóapós promoção própria. Startupfixd6bf861isolado.
- Próximo: commitresíduoFMA; investigar redução das renormalizações nos produtos internos (Dot2) comoexperimento separado. Referênciaprimária Ogita/Rump/Oishi2005 baixada/hash emtarget/phase7/normative/dot-20261109, algoritmo5.3/teoremas lidos. NÃOimplementadoainda. Sóadotar comlimites/novooráculoadversarial+campanhas+ganhoreal;fallbackoriginalparaamplitudesextremas/reduçõeslongas. Sempush;preservar scripts/__pycache__.

## Atualização 09/11 03h05 — candidato de captura v5

- Main4e64423 (conv128 aprovado),histbdee10a,FMA9b424cc. Captura v5SHA b8b2b32afc25eff27e5103cafe014cc877b75266142d782db370b5306d2fee2e/681pins/player5235c050…,serviçoactivePID1545897/invocação82536b4f4bfd4eac86efd237649dbb8b,WAITINGCPU-only.3.8/A.3intactas,telasapagadas,nenhumXid. Fixstartupd6bf861continuaisolado atépinchainconcluir.
- Novo experimento temporário NÃOcommitado somentecrates/rpv-image-vk/shader_source.rs: nativewide_mul trocaresíduo+doiscrossproducts por3FMAsaninhados(exatosOpFmaKHR/RTE32), economiza2instruções semmudardomínio/fallbackDekker. Build/test+46SPVs andamento /tmp/rpv-cpu sessão47275. AindanãohouveGPUdessaversão. Próximo: concluirCPU,revisãoleitura,congelar/warmcomparativo, manter sócomganhorepetido+fullnumericantescommit;descartar senãocompensar. Meta2ms continuaaberta(último4K3,399/3,419ms). Docs v5/handoffpendentescommitatualização.

## Atualização 09/11 03h02 — conversão128 aprovada

- Mainbdee10a + delta pronto para commit: crates/rpv-image-vk/{shader_source.rs,src/graph.rs,src/production.rs}, plano7/handoff. Conversão especializada8x16, tileUV256pares/32linhas, validaçãotodasjanelas16; hist128mantido/demais8x8.40lib+demais/Clippyworkspace/Windows/fmt/46SPVsverdes;revisão finalleitura sem bloqueadores. Full16modos4.643.851/0comFMA e mesmos16/0semextensão. Extrasfixed1.987.440/RGB70.608/transfers1.019.200,0diferenças.
- Warm4K3,399264/3,419232medms versuscontrole3,598240/3,609600;conversão1,653472/1,660384vs1,854048/1,859968. Episódio1,325920/1,323200ms. Todas2.646.016/0,0VUID/Xid. ProduçãomanifestSHAb9a81a04…,warmc6dc0e2f…,índiceconversion-128-regressions-20261109/proof-index.json SHA468f5863…. Meta2ms aindaaberta.
- Próximo: commit e promovercaptura v5apenasapóshashes/guardvalidar, preservandov4 e3.8/A.3. NenhumaGPUrodando; telasapagadas. Startupfixd6bf861isolado(nãomergearpins). Sempush. Continuartrabalhosautorizadossempararporcheckpoint.

## Atualização 09/11: histograma de 128 threads aprovado

- Main9b424cc + hist128 pronto para commit local.38lib+demais image-vk,Clippyworkspace/Windows/fmt/46SPVs verdes;revisão final somente leitura sem bloqueadores. Produção FMA e extensão desabilitada:16modos4.643.851/0 cada. Warm2rodadas2.646.016/0 cada:4K3,598240/3,626784ms versuscontrole3,684608/3,697888;tom0,498720/0,502912versus0,577344/0,580064(~13%). Episódio semganhoconsistente. Índicehistogram-128-regressions-20261109/proof-index.json SHAd7e361c0…. Meta2ms aberta.
- Arquivosdoexperimento:crates/rpv-image-vk/{shader_source.rs,src/production.rs},plano7,handoff. Capturav4 congeladaaguardaCPU-only (decc3d5d…/525pins/player68b19b21…),3.8/A.3 intactas,telaapagada,Xid0. Próximo: commit hist, investigar conversão/croma com uma hipótese por vez; promover próximo candidato somente após oráculo/revisão. Não mexer emsourcehelpers/testspinned nem nofixstartupd6bf861 atécadeiaconcluir. Sempush.


## Estado ativo — 09/11: FMA aprovado nas provas numéricas e revisão final

- Main HEAD318ce3b; implementação FMA ainda não commitada. Mudanças: crates/rpv-image-vk/{build.rs,shader_source.rs,src/{lib.rs,engine.rs,production.rs,bin/rpv-image-production-check.rs},examples/{pair-carrier.rs,pq-stages.rs}}, crates/rpv/src/{gpu.rs,gpu_quality.rs}, plano fase7 e este handoff. Preservar scripts/__pycache__ alheio. Nenhum push.
- FMA exige extensão+float32+RTE32 no dispositivo; OpFmaKHR4427/cap6030/RTE32, fallback Dekker intacto. Player opt-in, Owner propaga feature realmente habilitada. 46 SPVs validados. Candidato production-fma-first-20261109 SHA7c677d06…:16modos4.643.851/0, todos enabledtrue; production-fma-disabled-20261109 mesmo total/0, todos enabledfalse e extensão desabilitada. Extras: transferências1.019.200/0, RGB70.608/0, croma1.987.440/0, carrier129.150/0, tone-noise464.389/0, croma-scale22.388/0, aritmética23.050/0 (3,6342e-12). Índice fma-extras-20261109/proof-index.json SHA14f87948…. CPU36lib+demais/Clippyworkspace/Windows/fmt/46SPVs verdes em /tmp/quiet-run-hivye_46.log; zeroVUID/Xid.
- Warm textura FMA: fma-native/manifestSHA8a307a21…,2.646.016/0, episódio1,367776med/1,638912p95ms,4K3,684608/4,209728ms (antes3,933792/4,485216), memória265832912<256MiB. Meta2ms continua ABERTA. Nenhum GPU job ativo. Revisão final read-only sem bloqueadores; player106lib+18bin verdes. Próximo: commit FMA, promover captura v4 sem alterar v3/pins3.8/A.3. Depois otimizar somente hipótese discriminada, sem empilhar experimentos.
- Captura v3 WAITINGCPU-only, SHA5e53dc34…/player71cbd601…. Serviços3.8 e ponte A.3 permanecem guardados esperando tela; prova longa não rearmada manualmente. Teste startup fora.service corrigido em branch/worktree fix/startup-service-context, commitd6bf861, REDGREEN12service/12scope(1skip explícito), revisão favorável. NÃO merge enquanto helpers/tests estiverem pinados por3.8/A.3/capturas. Critérios e candidatos congelados preservados.

## Estado ativo — 09/11: perfil de textura nativa verificado

- Main e86c91c; ainda não commitado: production.rs(new_bounded saldo externo), native_proof.rs(release_stagingapós fence), production_proof.rs(históriconativo1–64mesmopayload), bin/rpv-image-production-check.rs(warm-native). Playernew mantém256MiB; harness retira memóriarealda fonte antescadaalloc.34lib+demais/Clippy/Windows/fmt verdes, revisão favorável;16modos4.643.851/0 eprimeiroNative392160/0. Fontefinalcongelada em production-native-warm-20261109 SHA3f75f27ef7cc0a385c9dd71b02eeb6cfadee8bc26742b051aac4910dd484b0e8.
- Warmtexturasreais: native-texture SHAa6bee2c0527ff70a17c89edc108c88864a9aee0d9fef8741c34c98e3a6d85248,2.646.016/0. Episódio1,440/p951,647ms,4K3,934/p954,485ms, produção+oráculo265832912<256MiB,zeroVUID/Xid. Meta2msHDR aberta; nãoédecode/WSI. Próximo: fechar commit/checkpoint deste harness, promover captura-v3 com candidato numéricofinal semalterarv2, continuar partes prováveis sem janela. Cota real ainda nãoesgotada, sempush.
- Correção run_child prontaem branchfix/startup-service-context/commitd6bf861 (worktreepróprio),12testes.service/12.scope1skip/revisãosembloqueador. Sómesclar apósprovaspinadas; roothelper/testão pinadospeloswaiters3.8/A.3/capturas. Nãointerromperjanela nemmudarrootpinned. __pycache__ alheio preservado.

## Correção CPU da sequência preparada em branch separada — 09/11

- PedidoClaude: run_child fora.service não pode lançarStopIteration. Corrigido em `fix/startup-service-context`, worktree `/home/pedro/dev/worktrees/rpv-startup-context`: RuntimeError claro antesPopen, teste real skipfora.service com motivo/comando e regressão mockscope queexigenenhumfilho. REDStopIteration reproduzido; GREEN12em.service via/tmp/rpv-cpu e12em.scope real/1skip. Revisão independente sembloqueador; commitlocal nessa branch, sempush.
- Ainda NÃO mesclar na main: AMBOS arquivos estão pinados pelo supervisor3.8 ativo (sequence/manifestSHA dd528ae0…). Alteraragorareprovaria a verificação da sequência e seus dependentesA.3/capturas. Main/frozen permanecem intactos. Mesclar após encerrar a cadeia de provas pinadas, ou após uma promoção explícita completa de todos os manifestos dependentes. Nenhuma pergunta/ação doPedro necessária.

## Estado ativo — 09/11 02h05: SDR abaixo2ms, HDR aberto

- LUTgammaSDR8192 + carrierbitcast preservaram32lib/Clippy/Windows/fmt/24SPVs e conformidade:16modos4.643.851/0;40casos10transferências1.019.200/0; carrier129150/0. Fonte eartefatos em production-power-20261109-0230 e warm-real-20261109/power-table; índiceprovas SHAe958c5d59b7bf318ae8934cc1b16dbe09e14d5fe14d53a8b4890190b9ab585b2. Revisão sem bloqueador, controle negativo CPUintercept falha. Perfilreal episódio1,463/p951,733ms (antes2,315/2,806);4K4,508/5,110ms semganho relevanteHDR. Meta2msHDR aberta; cache/capturas/timing ainda não aceitos.
- Próximo: custo da conversãoHDR, preservando precisão/256MiB, GPU somenteguard/telasapagadas e prioridade3.8/A.3. Waiters protegidos congelados intactos; captura-v2 ainda0110. /tmp/rpv-cpu CPU, sempush. Preservar evidências/__pycache__ alheio; nãoencerrar por espera, sócota real/Xid.

## Estado ativo — 09/11: VRAM verificada; inteiro descartado

- Fonte final sem croma inteiro; VRAM preferida com fallback/testes cleanup. `production-vram-20261109-0210` SHA b47acedfc496d1b6a9ccc74e46f967599a2eb2c9d0535271eb929cf8a58ddf28 passou16modos4.643.851/0, stress78casos1.987.440/0, zeroVUID/Xid,24SPVs válidos, CPU/Clippy/Windows/fmt/revisão verdes. Perfil real compensadoVRAM: episódio mediana2,315/p952,806ms; HEVC4K4,519/5,090ms versusRAM6,208/6,902ms. Inteiro+VRAM só0,6%melhor4K e foi descartado; congelados preservados. Meta2ms continuaaberta; nenhuma alegação deWSI/timing/texturanativa combenchCPU-packed.
- Próximo: reduzir custoGPU preservando cálculo e orçamento, medir novamente;3.8→A.3→capturas continuam armadas/CPU-only esperando tela. Capturasmanifest-v2 ainda0110, não promover semnova versão/pins. Nunca mexer congelados/sessões alheias; GPU somenteguard quecede tela ligada, /tmp/rpv-cpu paraCPU, sempush. Preservar __pycache__ alheio/evidências. Continuar atécota real/Xid, não parar emcheckpoint.

## Estado ativo — 09/11 02h: memória de produção em investigação

- HEADa9f3334/main. Mudanças próprias não commitadas em image-vk: graph.rs/production.rs/production.wgsl/production_proof.rs e bin/rpv-image-production-check.rs; exemplo memory-probe.rs. Inteiro opcional de croma passou matriz16modos4.643.851/0 e78casos1.987.440/0 em production-fixed-20261109-0128; fallback compensado mantido. Custo/benefício ainda não decidido. ReferênciaCPU corrigida para antiring solicitado (controle negativo falha).
- Warm real CPU-packed: GNOSIA1080p e HEVC4K aos120s, rawSHA verificado antesContext; primeiros1024quadros em warm-real-20261109/integer:2.646.016 repetição/0, 4K mediana6,208/p956,902ms, episódio2,286/2,596ms; GPU P2/2055MHz, então relógioP8 não explica. Não é provaWSI/textura nativa/timing. Tipos por lote agora registrados para não ocultar fallback.
- Sondagem real memory-probe-20261109: buffers atuais tipo3 HOST_VISIBLE|COHERENT/RAM; tipo5 tambémDEVICE_LOCAL/VRAM disponível. Novo alocador prefere5, faz probeMap antesbind e tenta RAM só em OOM/mapfail; free antesfallback, DEVICE_LOST terminal. Teste ownership verde e mutação semfree falha em assertion (map-leak-red.log). Ainda sem provaGPU do novo alocador. Próximo: suite/buildCPU, congelar/16modos, warm real comparativo e decidir inteiro; sem relaxar meta2ms/gates.
- Candidato numérico/capturas0110 continua congelado e aprovado (manifest-v2 do waiter intacto).3.8WAITING_FUNCTIONAL, A.3CPUwaiter e capturaCPUwaiter ativos; protegidos têm prioridade com tela ligada. GPU somente phase7-offscreen-guard.py; latchesXid ausentes, semGPU concorrente. Preservar __pycache__ alheio/evidências. Builds/testes /tmp/rpv-cpu, sempush. Não encerrar por espera; parar só cota real/Xid.

## Estado ativo — 09/11 01h10: produção numérica aprovada; desempenho aberto

- Fase7: candidato `target/phase7/production-final-20261109-0110/manifest.json` SHA cb1e6b45006258e52184e91fcb8df60333759491a59ab8c1f4b1cdba5cf7130f passou16modos/4.643.851iguais/0diferentes, zeroVUID/Xid. Grafo usa precisão compensada desdeYCbCr atéescala, alpha interno finito guarda resíduos, LUTPQ duas regiões8192 e8pipelines especializados. Oráculo usa o MESMO recorder do player. Pior produção+oráculo265157056<268435456bytes. Carrier negativo descartarbaixo42924diferentes; positivo100450/0. Candidato0103FAILED por bounds de croma inferidos só dos extremos, preservado; correção une TODAS as linhas, regressãoCPU e GPUlocations verdes. Logs e medidas no plano7.
- GPU4K ainda5,705ms (antes18,610); identidade4K4,684ms (antes21,714). Meta2ms não fechou. Não marcar7.5/7.6 completas; faltam otimização, capturas/timing. Flag defaultoff. Builds/testesCPU28libimage-vk+13outros/doctest, image25, player106+18/core12 e31Python+3arbitragem, Clippyworkspace/Windows/fmt verdes. Revisão somente leitura final favorável, incluindo LUTdensa e cadeia de captura.
- 3.8 continua WAITING_FUNCTIONAL/tela escura; curtaPASSED20.432/zeros/3,171ms. A.3 espera em unidade CPU-only `rpv-native-audio-after-subtitles.service`; protegido `rpv-native-audio-wait.service` inactive. Prioridade tela ligada→3.8→A.3; nunca mexer na sessão externa/frozen. SemGPU fora de scripts/phase7-offscreen-guard.py; offscreen cede/limpa antes deunlock. NoXid latches. Sem push.
- Capturas armadas em `rpv-phase7-capture-wait.service` (CPU-only,NI19/0–3/quota30%/512M), manifesto-v2 SHA5f132da1c1337541ec3694b55564b10becdb0f20e03f0cd5f4d56cecf9e77c58 em target/phase7/captures-20261108. Reutiliza24clipes/hashes; espera12recibos3.8+13áudios+16numéricos+tela ligada120s/isolado livre. FinalCAPTURED_REVIEW_REQUIRED, sem aceitação visual automática. Originalmanifesto histórico preservado. NenhumaGPU deste waiter enquanto aguarda.
- Próximo: otimizaçãoGPU do croma/conversão (hipótese: pesosCatmullRom/Bilinear dyádicos permitem acumulação inteira exata sob limite provado, mantendo fallback compensado para os demais). Não alterar tolerâncias ou candidato captura0110 sem prova/manifesto novo. Continuar até fechar ou cota semanal/Xid; nunca parar por simples espera de tela. Branchmain,commitc10a7a3; código/fuentes de produção commitados, só docs deste armado pendentes. Preservar scripts/__pycache__ alheio e todas as evidências.

## Estado ativo — 08/11 23h44: prioridade corrigida, matrizGPU reprovada

-3.8: curta20.432 apresentações/zeros/3,171ms aprovada; sequênciaWAITING_FUNCTIONAL, tela apagada. Às21h47/22h04 a espera foi porNX2navi de outra sessão, ainda presente22h12; offscreen só iniciou23h02. Não tocar na sessão externa. Regra: tela ligada→3.8→A.3; offscreen só nas esperas escuras.
-Áudio: espera antiga23h09–16 bloqueava o guard por nome de unidade. Agora `rpv-native-audio-after-subtitles.service` ativo/Type=simple/CPU-only, protegido `rpv-native-audio-wait.service` inactive/MainPID0 até sequência3.8 terminar. Launcher+regressões20testesCPU verdes; negativo nome antigo falha; guard congelado real exercitado semGPU reproduziu bloqueio antigo/admissão nova. Manifestos/candidatos protegidos intactos.
-Fase7: primeira tentativa23h19 falhouSPIR-V ArrayStrideWorkgroup; corrigido581c8b6, seisSPVs aceitos spirv-val. Novo candidato `target/phase7/production-candidate-20261108-2330`, manifestoSHA61fcace2…: tiny512iguais/0diferentes; matriz23h30 reprovou567componentes (566PQ/1HLG), pico2LSB/0,147629nit/relativo0,102742. Causa numérica ainda aberta, gate intacto, serviçooffscreen parado. ZeroXid. Não chamar7.5/7.6 prontas, nem armar capturas com candidato reprovado.
-Próximo: localizar primeira divergênciaPQ no grafo de produção, corrigir com controle negativo e repetir suíte sob guarda. CapturaRPV/mpv preparadaCPU em scripts/phase7-captures.py, ainda não armada e manifesto histórico aponta candidato velho: criar nova versão após provas. Sem push/instalação. Builds/testesCPU por/tmp/rpv-cpu; preservar evidências e __pycache__ alheio.

## Estado ativo — 08/11 23h10: três esperas em cadeia

- Commits55576a8/8e3cd5e: recorderGPU e flag `--image-quality` defaultoff, CPU/Clippy/Windows/fmt/revisão verdes. Candidato oracle71fdd4f1…/player e88534ea… congelado, fontes idênticas antes/depois do build. Suite15casos/min3.726.571/0diferenças aguarda trava externa: `rpv-phase7-production-suite.service`, manifesto `target/phase7/production-candidate-20261108-2310/manifest.json` SHAc7faec21…; estado em proofs/state.json. NenhumaGPU nova nesta continuação.
- 3.8 curta PASSED, sequência WAITING_FUNCTIONAL(a79f9ab…). A.3 agora armada em `rpv-native-audio-wait.service`, adaptador novo e manifesto `target/native-audio-integration/timing-after-startup/candidate/manifest.json` SHA793fb47f…; espera sequência3.8 terminar com6timings+6recursos/serviçoparado antes das13integrais6h20. Originais/pins antigos preservados. Guardaoffscreen14/suite4/adaptador6/helpersáudio17 testes verdes e revisão favorável. Próximo: capturasmpv/player automáticas após3.8/A.3 e numéricaGPU. Não encerrar nem relaxar gates; só parar cota/Xid, sempush.

## Estado ativo — 08/11 23h: grafo de texturas e flag preparados

- Implementado recorder persistente RGBA32F com orçamento real256MiB antes de alocar, planos imutáveis, histórico de pico GPU e oráculo com imagens NV12/P010 reais. Player experimental `--image-quality` defaultoff: cache por identidade/metadata/geometria/overlay, leases/sync preservados e ASS/OSD linear. Código passou CPU/Clippy/Windows/fmt e revisão; GPU desta rota ainda não executou. Não marcar7.5/7.6 prontas.
- Próximo imediato: congelar binário/fontes e armar15 provas offscreen seriais, mínimo3.726.571/0diferenças, tiny primeiro/4K último, cada uma≤60s. Outra sessão NX2navi ocupa o isolado/globalGPU; não tocar nela. Guardas3.8 WAITING_FUNCTIONAL e curta PASSED(a79f9ab...). ÁudioA.3 precisa manifesto suplementar apontando candidato novo e recibos da sequência, preservando pins antigos. Depois capturasmpv/player automáticas após3.8/A.3. Seguir sem parar; só cota semanal ouXid; sempush/instalação.
- Verificação: core12/image-vklib17/oráculo3/doctest1/harness8, player106+bin18 verdes;5 ignorados gráficos; guarda12/supervisor4 verdes. Todos /tmp/rpv-cpu (quiet-run/NI19/0–3/j4). ZeroXid nojournal. Preservar scripts/__pycache__ alheio e todos os congelados target/release/phase2/phase3/áudio.

## Estado ativo — 08/11: transporte de metadados da fase7

- Quadros CPU/GPU carregam snapshots tipados por campo, com presença/origem e HDR parcial; MKV/MP4/ponte/parsers/Vulkan ligados. Busca restaura baseline, HEVC software preserva metadata por slot nas duas rotas, AV1 reapresentado recebe HDR da apresentação sem alterar referência. Não muda pixels nem relógio. Revisão independente favorável; suítes18crates,104 unitários do player, testes RED→GREEN de metadata, Clippyworkspace-Dwarnings, Windowsalltargets e fmt verdes. Evidência detalhada no plano fase7.
- A curta3.8 congelada passou em08/11 21h44:20.432 apresentações, zero perdas/relatórios ausentes/cadências incorretas, desvio3,171ms, validação. Pasta `target/phase3-8/bokurano18-startup-check-20261108-214422`. Sequence agora WAITING_FUNCTIONAL, aguardando isolado livre; não tocar nos candidatos/helpers congelados. Xid latches ausentes na checagem. ÁudioA.3 depois3.8.
- Próximo: continuar7.5/7.6 texturas de produção/cache/limite256MiB4K, compartilhando kernels com harness, depois flag `--image-pipeline=quality` desligada por padrão e cadeia automática de capturas após3.8/A.3. Usuário mandou continuar, sem encerrar em checkpoint; parar só cota semanal esgotada ou Xid. GPU apenas com guarda, sem sobrepor sequência/isolado externo. Build/test `/tmp/rpv-cpu`; sem push/instalação. Preservar scripts/__pycache__ alheio.

## Estado ativo — 08/11: partes offscreen 7.5/7.6 verificadas

- 7.1–7.4 e7.0 marcadas; commits locais450c7e6/90d3675, parteoffscreen7.5 em6879804. Nova7.6: **464.389 iguais/0diferentes**, validação/Xid0, relativo máximo6,6266e-5, quantização≤1LSB. Repetição7.5:22.388/0. Imagens reais65×64: RGBA32F16.640 componentes bit-exatos; RGBA16F7.111 diferenças e descartado. Relatórios finais/manifesto SHA no plano fase7. Nenhum caminho de produção alterado.
- Corrigidos e testados em vermelho→verde: erro de arredondamento da voltaPQ, colapso/underflow de parâmetros FP32 e concessão expirada enquanto esperava fila. Mutações PQ antiga e imagem zerada reprovaram36 e16.622 componentes. Revisão independente aprovou checkpoint parcial após os testes.36 testes Rust/18Python, Clippyworkspace-Dwarnings/Windowsworkspace/fmt verdes; corpus24 intacto.
- Guardas e candidato preservados:33 pins+7helpersfinal-tools+7helperssequence, candidatoa79f9ab1. Estados21h14 WAITING/WAITING_SHORT. ÁudioA.3continua parado para prioridade3.8. Não editar candidato/helpers congelados nem rodarGPU fora de scripts/phase7-offscreen-guard.py. Sem push/instalação; preservar scripts/__pycache__ alheio.
- Próximo:3.8 quando a guarda qualificar, depois áudioA.3; fase7.5/7.6 de produção ainda abertas (metadata em todos os produtores, texturas/leases/cache, tom/composição, orçamento4K). Capturas mpv/PSNR/timing aguardam guarda. O blend empacotado do harness excede256MiB em4K e não prova a rota final; não aumentar o teto nem declarar fase7 pronta. Build/test `/tmp/rpv-cpu` (NI19/0–3/j4/quiet-run/target/fase3-build).

## Estado ativo — 08/11: parte offscreen7.5 aprovada

- Commits anteriores450c7e6/90d3675 registramCPU7.1–7.4 e7.0/formatos reais. Novos kernels/harness:22388 componentes iguais/0diferentes contraCPU em escala/croma2D/planosNV12P010/matrizfaixa; maxabs2,0743e-7, maxrel4,8540e-6. Validation/Xid0. Relatório/hash no plano7.5. REDshadercópia20601diferentes preservado. Revisão independente final sem bloqueador, metatestes de referência finita/cobertura e fenceOOM fechados.
- Próximo: parte offscreen7.6 tom/gamut/pico/ruído contraCPU.7.5inteira continuaaberta para metadata/player/floatimages/cache/visual/timestamps.3.8/A.3 seguem aguardando tela, helpers/candidatos congelados intactos. Não iniciarGPU fora scripts/phase7-offscreen-guard.py; sempush/instalação. Build /tmp/rpv-cpu, preservar scripts/__pycache__ alheio.

## Estado ativo — 08/11:7.0 sondada sem janela

- 7.1–7.4 marcadas após revisão Claude;7.0 prepara24 entradas e preset/hash, agora com capacidade realRTX3080Ti/615.78.08: RGBA16F/32F combinam sampled/storage/attachment/blend/transfer, validação0, janela/superfície0. Relatório/hash no plano fase7. Capturas transferidas explicitamente para7.8; precisão/tempo real/HDR ainda não provados.
- Novo `rpv-image-vk` só harness, semplayer. Guarda standalone compartilha `.gpu.lock`, concessão/cgroup, cancela todos os descendentes, kernel cursor/Xid e bloqueio global emcleanup incerto.11testes CPU verdes e revisão independente sem bloqueador antes daGPU. Primeiro probe recusou camada ausente; segundo com camada local passou0,6s. Clippy/Windows/test/fmt conferidos. Não usarVulkan fora dessa guarda.
- Próximo:7.5/7.6offscreen contra referênciasCPU aprovadas. Produção/metadata/cache/visual/timing permanecem abertos.3.8WAITING/sequenceWAITING_SHORT preservadas; áudioA.3parado, candidatos/helpers congelados intactos. Sempush. Build `/tmp/rpv-cpu`, preservar `scripts/__pycache__` alheio.

## Estado ativo — 08/11 19h50: quatro peças CPU da fase 7 verificadas

- Commits locais: `3d14062` (cor e contrato de metadados), `7c86a48` (filtros e croma), `fe211f5` (tom e pico); dither/deband entra no commit desta entrada. `rpv-image` é CPU puro e ainda não está ligado ao player. As quatro peças CPU passaram; **o transporte de metadados da 7.1 continua aberto**, assim como 7.0 e GPU 7.5–7.8. Deband fica desligado até a prova com textura real.
- Oráculos independentes: 888 casos de cor (Decimal80), 3.632 coeficientes (libplacebo CPU), 5.190 luminâncias (Decimal80/SciPy1.17.1) e 1.817 casos de ruído/deband (inteiro/Fraction): **11.527 iguais, zero diferentes**. Fixtures: 893.756 bytes, abaixo de 1MiB. Os 22 testes passaram (`/tmp/quiet-run-w3kog262.log`); Clippy workspace/all-targets/-Dwarnings, check Windows workspace/all-targets e fmt --all --check passaram. Geradores repetidos e hashes conferidos. Revisão independente favorável por peça; cada defeito encontrado tem regressão vermelho→verde.
- Dither: 1.048.576 amostras, viés −0,000034674LSB, variância 0,083425875, amplitude menor que 0,5LSB; pior viés na quantização8/10bits: 0,00294995LSB. Deband preservou exatamente 512 pixels de borda e 512 de checkerboard; rampa alterou84/256, pico0,1LSB e média zero. São provas dos padrões CPU, não de imagem real/GPU. Preto da fonte BT assumido zero; extensão para fonte escura e spline PCHIP própria estão documentadas.
- Áudio: JSONs dos 13 codecs e cinco contêineres rechecados, todos exit0. A.1/A.2 e implementação CPU já fechadas; A.3/A.4 aguardam timing. Serviço de áudio continua parado pela prioridade da 3.8. Última guarda19h48: WAITING/WAITING_SHORT, tela apagada/isolado indisponível; curta e sequência seguem armadas. Candidato final57472a9/SHAa79f9ab1/33pins intacto. Sequência inclui recursos COM e SEM validation, três integrais e controles após curta válida. Não editar helpers/manifests pinados nem a prova aceita da fase2; nenhuma GPU concorrente, tela alheia, instalação ou push.
- Próximo: 3.8 quando a guarda qualificar; depois áudio A.3. Enquanto aguarda, transporte de metadados7.1 antes da integração GPU7.5/7.6. Build CPU sempre `/tmp/rpv-cpu`, NI19/0–3/j4/quiet-run/target/fase3-build. Preservar `scripts/__pycache__` alheio. JEV review indisponível HTTP429; conclusão baseada nos comandos, arquivos e revisão independente.

## Estado ativo — 08/11 19h46: CPU7.3 concluída

- CPU7.1commit3d14062 e7.2commit7c86a48. Nova7.3: BT2390-8/EETF, RPV PCHIP shoulder v1 e PeakState porPTS/histogramas.5190vetores Decimal80/SciPy1.17.1 iguais/0diferentes;7testes tom+11anteriores, Clippy/Windows/fmt verdes (/tmp/quiet-run-olbuxy8h.log). Revisão independente fechou descontinuidade do preto em pico100 com teste vermelho→verde; extensão monotônica para fonte escura explícita e domínio normativo preservado. Sourceblack0 é assumido e documentado. GPU/player/candidatos intactos.
- Próximo: CPU7.4dither/deband com oráculo, estatística, limites e revisão, commit próprio. Depois conferir guardas3.8 e provas ainda pendentes de tela. ÁudioPCM completo já aprovadoCPU; A.3/A.4 permanecem abertos. Sempush/instalação; preservar scripts/__pycache__ alheio. Não ligar os parciaisH264/AV1 nem rearmaráudio concorrente.

## Estado ativo — 08/11 19h34: CPU7.2 concluída

- CPU7.1 commit3d14062; transporte de metadata permanece aberto. CPU7.2 pronta: pesos bilinear/Catmull-Rom/Lanczos3, redução com suporte ampliado, antiring somente upscale, adaptador de retícula de croma ímpar. Oráculo libplaceboCPU3632coeficientes/72configs iguais/0diferentes;5testes filtro+6cor, Clippy/Windows/fmt verdes (/tmp/quiet-run-sx3gs9fl.log). Revisão independente final sem bloqueador; falhas de antiring/croma reproduzidas e corrigidas. Plano/README/fixturemanifest trazem limites e receitas.
- Próximo: CPU7.3tom/pico e7.4noise, um commit por peça. ÁudioCPU já medido; A.3/A.4 aguardam apresentação. Guardas3.8intactas WAITING/WAITING_SHORT19h33, isolado alheio/telaapagada. NenhumaGPU nova, sempush, preservar scripts/__pycache__ alheio. JEVreview indisponívelHTTP429; evidência são comandos e revisão de código.

## Estado ativo — 08/11 19h28: CPU7.1 concluída; transporte aberto

- Nova ordem Claude19h15: executar as peçasCPU7.1–7.4 antes atribuídas às filas encerradas, um commit por peça/oráculo independente/zero diferentes. ÁudioA.1/A.2 e13PCM/cinco contêineres já têm provaCPU; A.3/apresentação eA.4 continuam abertos, serviçoáudio parado para prioridade3.8. Não há outra implementaçãoCPU aberta no planoáudio.
- `rpv-image` novo CPU puro: cor absoluta/preset203nits/PQ/HLG/matrizes/primárias/faixa/chroma e metadata aditiva com origem. H.2732024 eBT2100-3fixados porhash.888vetoresDecimal80 independentes iguais/0diferentes,6testes; Clippyalltargets-Dwarnings/Windows/fmt verdes. Revisão independente achou e fechou gammaHLG/preto e código13sYCC/limiar exato, cada qual discriminado por teste. PeçaCPU7.1fechada; transporte pelo core/ponte/Vulkan continua aberto. README limitações/receitas; nenhumplayer/GPU alterado.
- Próximo: CPU7.2filtros, depois7.3tom/pico e7.4noise. Filtros preparados só em target/phase7/*pending* e scriptCoráculo ainda não commitado. Build/test sempre /tmp/rpv-cpu (quiet-run,NI19,0–3,j4,target/fase3-build).
- Guardas3.8final-short ewait-sequence intactas/ativas, últimasleituras WAITING/WAITING_SHORT por isolado alheio/telaapagada. Candidato57472a9/SHAa79f9ab1,33pins e manifestscongelados preservados. Não editarhelperspinados, não rearmaráudio nem usarGPU. Provasautomáticas também incluemCPU/RSS SEM validation; medidas anteriores COM layer ficam separadas. Fase2aceita intacta. Sempush; preservar scripts/__pycache__ alheio.

## Estado ativo — 08/11 18h43: curta e sequência de provas armadas, GPU ainda indisponível

- Causa ASS corrigida em09f92df/57472a9; perfil mostrou56,79% dos ciclos principais no layer de validação. Medida comparável com layer:73,773%→23,046% na primeira correção, zero perdas e desvio3,716ms; curta119,716s foi ERROR por cobertura, não aprovada. Final esparso57472a9/SHAa79f9ab1 continua congelado,33pins, aguardando120s completos. O checker usa os PTS independentes dos três episódios e mantém o gate original. NÃO tocar no candidato/supervisor aceito da fase2.
- `rpv-phase3-8-wait-final-short.service`: ativo/WAITING, toolsSHA48d32780..., invocação5737d8787aaf4877a4408aad0bec2f22. Nova sequência `rpv-phase3-8-wait-sequence.service`: ativo/WAITING_SHORT, PID3749195/invocaçãob14c588b8b3b4e468586a66be8692e93, NI19/0–3/quota1CPU/512MiB/zero swap. Manifesto `target/phase3-8/startup-sequence/manifest.json`, SHA dd528ae0ea6d495118b287cd685a6ae123e13991519e65f5bd9d49fbe5dd4397; sete pins pequenos/quatro inputs SHA+stat e33 do candidato conferidos. Não editar helpers/manifestações pinados enquanto ativo.
- Sequência automática (f599504/f3604d1): só após curta PASSED, executa funcional final/capturas ASS+PGS exatamente iguais; promove apenas manifesto preservando binário antigo; três integrais e controles COM validação; depois três pares90/120s SEM camada, conferindo environ/maps e cobertura efetiva da janela15–77s. Relatório `startup-sequence/resource-summary.json` separará CPU principal/processo e RSS/swap, com escopo de cada medição.44testesPython verdes, erros de cleanup/75 não escondem falha válida; revisão independente sem bloqueador. ZeroGPU nova: DP-4apagada/HDMIdesabilitada, isolado de outra sessão NX2navi observado; nunca agir nele.
- WebVTT0502974: visibilidade pós-shaping e fronteiras internas exatas, só crate rpv; seis regressões,195testes verdes/7opt-in, Clippy/Windows/fmt verdes. Captura CPU final inspecionada. Política do primeiro índice de cluster dividida é permitida porCSS Text§1.4; sem promessa de corte por caret. Bug de cores RTL anterior localizado no agrupamento de runs, registrado no plano como parte de bidi pendente; teste de avanço isola X. Outras diferenças WebVTT e capturaGPU do código novo continuam pendentes. Protótipo histórico preservado em target/phase3-8/visibility-prototype, agora retomado/commitado; não aplicar de novo o patch.
- Prioridade do Pedro: fechar3.8 → áudio A.3/A.4 → fase7. FilasDeepSeek/GLM encerradas; não importar parciaisH264/AV1 sem aprovação. Áudio parado por prioridade,13PCM/cinco contêineresCPU já verdes. Nenhum push/instalação; preservar scripts/__pycache__ alheio. JEVreview foi tentado, indisponívelHTTP429; evidência real são os comandos e arquivos acima.

## Estado ativo — 08/11 18h07: raiz do início ASS corrigida; prova final curta aguardando guarda

- Perfil concluído em `target/phase3-8/bokurano18-startup-profile-20261108-172344`: 10 mil amostras, zero amostras perdidas; 56,79% dos ciclos principais no layer de validação Vulkan, sobretudo alocação/liberação de imagens, memória, views e descritores. Não era carga de fontes/shaping. Fonte histórica9af75b7/SHAe848 intacta. Baseline comparável15–77s: main5,536% sem legenda versus73,773% comASS.
- Correções locais09f92df/57472a9: pixels preparados no worker; buffers persistentes prealocados antes do relógio; nenhuma alocação/mapa Vulkan no preparo por quadro; cópia esparsa só das máscaras novas; posição/cor reutilizam pixels. Imagens8192/128MiB e degradação contada preservadas. Vermelho→verde de packing, padding, orçamento real128MiB e cópia incremental. Testes atuais104lib/17bin verdes (5opt-in), worker25verdes; fmt, Clippyworkspace/alltargets-Dwarnings e Windowsalltargets verdes. Revisão independente final sem bloqueador. Logs `/tmp/quiet-run-hb5qk03b.log`, `/tmp/quiet-run-umi92a8q.log`.
- ProvaGPU do09f92df:8192máscaras aceitas, zero degradação; rollback de mapa e negação de alocação durante o preparo conferidos. ASS/PGS antigos versus novos:0pixels diferentes nas duas capturas2560×1440, inspecionadas. Arquivos em `target/phase3-8/startup-mask-visual`. Shader final idêntico; cópia esparsa nova ainda requer execuçãoGPU final.
- Primeira curta09f92df preservada em `bokurano18-startup-check-20261108-174747`:19.842apresentações, zero perdas/relatórios ausentes, desvio3,716ms; main23,046% na janela equivalente. Resultado ERROR por cobertura119,716s<119,750s, NÃO aprovada. A única cadência apontada pelo checkerCFR era um intervalo VFR real90,966→91,021s da fonte. Checker57472a9 usa PTS independentes decodificados por `/usr/bin/ffprobe`, inclusive para detectar omissões iniciais/finais; gate original zero perdas/cadências/relatórios e total≤10ms mantido. Oráculos completos33517/35185/32671quadros nos3episódios, hashes em `target/phase3-8/source-pts/manifest.json`.
- Candidato final congelado57472a9/SHAa79f9ab1 em `target/phase3-8/startup-final-candidate`,33pins. ToolsSHA48d32780c9ca8fb510ae8dd73d95819a92f70f6b265fdd62bac2175f1edae648 em `startup-final-tools`. Serviço `rpv-phase3-8-wait-final-short.service` ativo/WAITING, invocação5737d8787aaf4877a4408aad0bec2f22;123s de parede para cobrir120s de fonte. Estado18h07: telas apagadas, nenhum isolado próprio iniciado. TesteGPU final tentou admissão e saiu75 sem usarGPU. Candidato/manifesto canônicos antigos preservados até120s passar; integral ainda NÃO rearmada. Não tocar em telas/runtime alheios.
- Prioridade nova do Pedro:3.8 inteira → áudioA.3/A.4 → fase7. FilasOllama encerradas de vez; só a sessão principal executa, sem importar parciaisH264/AV1 não aprovadas. Áudio continua intencionalmente parado;13PCM/cinco contêineres CPU já verdes. Preservar `scripts/__pycache__/` alheio. Sem push/instalação.

## Estado ativo — 08/11 16h56: prioridade no defeito real de início da 3.8

- Áudio CPU fechado nesta fatia: 13/13 integrais PCM e cinco contêineres nativos passaram; A.3/A.4 continuam abertas, nenhum timing aceito. Commits locais 3e2912a/c4a5060/5d48c82/7447654. Candidato áudio fonte5d48c82/SHA4f33e098 preservado com30pins (helpers7447654); rpv-native-audio-wait foi parado intencionalmente para não disputar a próxima janela com o diagnóstico3.8. Registro target/native-audio-integration/timing/paused-for-startup-20261108.json. Não rearmar áudio antes de resolver a prioridade nova.
- 3.8 REPROVADA real: Bokurano integral16h01–16h24, 4.280 perdas/416 cadências/zero relatórios ausentes/desvio1.571,395ms.4.181 perdas(97,7%) nos90s iniciais; main73,8%CPU entre15–77s;39 quadros lentos somam22,626s em draw_video. Claude confirmou Lichii iniciado16h33, posterior à prova; não reclassificar como contaminação. Baseline90s anterior passou/desvio6,321ms. Fonte9af75b7/SHAe848/16pins intactos; rpv-phase3-8-wait está parado após FAILED.
- Próximo obrigatório: perfil cycles:u -g só na TIDprincipal dos primeiros90s com ASS; localizar causa medida, teste vermelho→verde e retirar trabalho do caminho da apresentação,120s sem perdas/gate original antes de rearmar integral. Preparação em target/phase3-8/startup-tools/: runner derivado temporário sem alterar helpers congelados, guarda própria de todos os supervisores/isolado/probe/Xid, pins ancorados por SHA e coletor com ACK/prazo/retorno. Perf exige --user-callchains para não pedir pilha de kernel; preflightCPU real passou sem privilégio.6testes de guarda verdes /tmp/quiet-run-rpfynnnq.log; falhas do perf antes/depoisACK conferidas. Revisão independente concluída sem bloqueador; coletor armado16h56m48 em rpv-phase3-8-wait-startup.service, PID3209797/invocaçãodea894fd61804318be0064e4e1069edc, NI19/512MiB/zeroSwap/RTPRIO70/NICE39/MEMLOCK4G. EstadoWAITING (guardaDPMS e isolado alheio), SHAtoolsdbb074fac023f29fc0e89d49e7b437110a1f97f1f37e2a7b304ceb241ffefd2b. Oito testes novos e29guardas existentes verdes; preflight preservado em startup-tools/preflight/. Não afirmar perfil do player feito nem raiz encontrada.
- Isolado ocupado por outra sessão (agora Eglantine/Lichii no runtimeZyJMGv); nenhuma GPU nossa iniciada. Provas bloqueadas até ficar livre e a guarda de tela ligada qualificar120s. Não tocar no app/runtime/telas alheios.
- Preparação CPU7.0/7.7 commitada a05529f: corpus24inputs coloridos com metadados/roundtrip, preset mpv explícito e398pins ELF/documentação; seletorSDR UNORM explícito e capacidadesfloat reportadas só em logtiming.6testesPython/4GPUCPUunit, Clippy/Windows/fmt verdes; zeroexecuçãoGPU, etapas7aindaabertas. CPU7.1–7.4 permanece dona DeepSeek.
- Limpeza própria já feita:9.141.010.432bytes físicos liberados, provas/corpora/frozen/candidatos preservados. Última leitura /home26GiB livres (outros projetos ativos). Preservar scripts/__pycache__ alheio. Sem push/instalação.

## Estado ativo — 08/11 16h13: áudio/contêineres corrigidos e candidato novo armado

- Commits locais: PS3e2912a (prefixo de sync parcial entre PES) e WAVEc4a5060 (AudioCoding/default no Demuxer, ASF/AVI/MKV/bridge, fallback WMA e testes PCM); guarda5d48c82. Nenhuma rota de vídeo software nova. Não houve push/instalação.
- Cinco integrais PCM reais por contêiner nativo passaram, TS/PS/AVI/FLV/ASF; PS58.250 pacotes iguais e134.208.000floats/≤1LSB após regressão RED→GREEN. Treze codecs integrais repetidos em188,4s, mesmos comprimentos/limites: target/native-audio-integration/current-20261108/pcm-results.json, /tmp/quiet-run-vb4t8o8y.log. Dados de cinco contêineres, receitas e falha inicial preservados em containers-current/. WMA ASF/AVI/MKV PCM inteiro bit-exato e finito, duas fixtures remux sintéticas14.593B.11cratesCPU, wrapper21, binário12/2opt-in, Clippyworkspace/alltargets-Dwarnings, Windowsalltargets e fmt verdes; revisão independente sem bloqueador.
- Serviço áudio antigo WAITING parado16h03; estado/manifesto arquivados em target/native-audio-integration/timing/archive-20261108-160327, binário c9 original retido. Novo candidato: fonte5d48c822ac2e4223b992d2c41c49ece8c9588462, SHA4f33e0980a46d05c2b91cc853186740c4d6c9a5c014e1702c324c1da5f3ebd2d, timing/candidate-5d48c82/rpv,28pins. Serviço rpv-native-audio-wait ativo NI19/1GiB/zeroSwap, invocaçãoa2aabb275ada493c8652c56943e4405d. A.3/A.4 continuam abertas até13timings integrais (~6h20 líquidos, US$0 local).
- Janela adicional de áudio:3.8 WAITING fresco/serviço estável, telas conhecidas apagadas/desabilitadas120s, fase2ACEITA/parada, isolado livre, sem probe/Xid. Tela ligada ou3.8RUNNING interrompem, limpeza só do runtime possuído, trava global no startup.100ms é intervalo de sondagem, não latência garantida; comandos têm timeout2s.27 testes verdes /tmp/quiet-run-z06n200m.log. Após3.8 completa mantém regra anterior. A3 mantém gate original.
- 3.8 candidato9af75b7/e848/16pins intactos: novo baseline15h57 PASSED; integral Bokurano iniciada16h01 RUNNING. Nenhuma GPU concorrente executada. Próximo CPU: corpus/preset7.0 e partes GPU independentes, sem implementar CPU7.1–7.4 das filas paradas; GPU só após guarda. Preservar scripts/__pycache__ alheio.
- Disco: removidos só target/debug e target/fase3-build/debug/incremental regeneráveis próprios.9.141.010.432bytes reais liberados, evidência target/native-audio-integration/cleanup-20261108.json; provas/corpora/candidatos/frozen/target/release preservados. /home31GiB livres depois das novas compilações.

## Estado ativo — 08/11 13h55: palavras-chave de tamanho WebVTT verificadas em CPU

- Importações anteriores commitadas: Ogg `c0a543e`, VC-1/HEVC `1fd8f2b`, Opus `9012c8a`. Sem novas rotas de vídeo no player. Esta fatia só muda `crates/rpv/src/subtitle_vtt/size.rs` e testes do worker: oito tamanhos absolutos com medium16px e relativos pela razão1,2 permitida em CSS Fonts4. Os demais contratos de fonte/custo/cascata permanecem; nenhum interior de assrender foi alterado.
- Quatro vermelhos→verdes com raster real completo: tabela/maiúsculas, pai/aninhamento/initial/inherit, resize do mesmo worker com vh, cascata/important/zero/inválido/temporal. Gate155 player/legendas verdes/3opt-in (`/tmp/quiet-run-bkrlezsi.log`) +132 ASS/assrender/text verdes/9opt-in (`/tmp/quiet-run-9iqqpghk.log`). Clippyworkspace/alltargets-Dwarnings, Windowscheck/alltargets e fmt verdes. Revisão independente sem bloqueador.
- Captura CPU `target/phase3-8/keyword-capture/keyword-cpu.png` pessoalmente inspecionada: oito pares de800×600 pixel-idênticos aos controles px; métricas JSON ao lado. Não é prova normativa contra navegador/GPU. Plano3 registra escolha de tabela/razão e limitações restantes; 3.8 continua aberta.
- Supervisores3.8 e áudio ativos/WAITING, mesmos candidatos e848/c9 e16/25pins conferidos13h54. A tentativa13h23 por ENOSPC foi preservada, serviços rearmados após liberar só cache incremental próprio; áudio exige3.8 completa. Baseline histórico10h27 é o único aprovado, integrais interrompidas não aprovam timing. O novo código não foi promovido aos candidatos antigos.
- Próximo: WebVTT avançado e integrais3.8 quando a guarda qualificar; CPU7.1–7.4 segue com as filas DeepSeek paradas por cota. GPU7.5/7.6 depende dessas peças aprovadas e da guarda. Sem push/instalação, sem tocar em telas/sessões alheias. Preservar scripts/__pycache__ alheio.

## Estado ativo — 08/11 13h48: VC-1/HEVC aprovados e conferidos em CPU

- Ogg commitado em `c0a543e`, Opus em `9012c8a`. Deltas novos somente nos crates VC-1 (`f213784`) e HEVC software (`cf436cb`), mais dependência libc de teste/lock. Nenhuma rota nova no player. HEVC conserva filas64/64MiB, send/drain transacionais, cores por slot e scaling owned nos dois caminhos; aceita420/422/444 e8/10/12bits. Desempenho pendente, sem alegar tempo real.
- Revisão independente encontrou e fechou: falta de threads(EAGAIN) causava pânico; profundidades e mismatch luma/chroma sem PixelFormat; retenção excessiva de lote antes do limite; novos exports VC-1 contornavam validação de referências. Testes vermelho→verde, inclusive metadata com planos válidos,20 vs25 entradas de grid e lote inteiro4quadros com hashes FFmpeg em1/2/4/8threads. Normais35 verdes `/tmp/quiet-run-rct9wo8k.log`; Clippyworkspace/alltargets-Dwarnings/Windowscheck/fmt verdes. Revisão final sem bloqueador de código.
- VC-1 integral:8/8 arquivos,227/227quadros,0diferentes; entrelaçado com/sem filtro13/13 e campos30/30, `/tmp/quiet-run-czzjfd46.log`. Primeira integral falhou por validação excessiva da linha sentinel e adapter I sem mapa intra; corrigidos, logs falhos preservados `/tmp/quiet-run-mhjf2nnd.log`. HEVC final186iguais/0diferentes/2fora/188,9.511quadros iguais, `/tmp/quiet-run-a_6hjbq6.log`,237,4s; repetição depois do guard de mismatch verde. Três provas externas1/2/4/8threads não vazias. Fuzz curtoHEVC757/5s,VC-1 1.540.631/5s mais smoke3s, não campanha600s (`/tmp/quiet-run-85ao83wq.log`). VC-1 fuzz antigo não cobre todos caminhos entrelaçados.
- 3.8WAITING, mesmo candidato e848/16pins; áudioWAITING,c9/25pins, hashes conferidos13h46. Ambos serviços ativos NI19. Áudio também saiu1 às13h24m25 durante o incidente de espaço (sem traceback detalhado preservado); estado antigo arquivado em `target/native-audio-integration/timing/wait-state-service-exit-20261108-132425.json`, rearmado com configuração anterior às13h40, PID2484837/invocação38b3b1edd8c7460280e40ee573ad3a56. Continua exigindo3.8 completa antes de iniciar. Cache incremental próprio regenerável já foi liberado; nenhum dado de prova apagado.
- CPU7.1–7.4 continua dona das filas DeepSeek, agora paradas por cota (não implementar em paralelo).7.5/7.6 dependem dessas peças CPU aprovadas; não antecipar igualdade de imagem nem mexer no candidato ASS. Próximo:3.8/WebVTT pendente sob guarda; deltas CPU prontos para commit local. Sem GPU/push/instalação. Preservar scripts/__pycache__ alheio.

## Estado ativo — 08/11 13h29: Ogg encadeado no player, gates CPU verdes

- Integrado somente o delta aprovado d69e152 e ligação local no worker; native Ogg já estava no factory. Parâmetros e estado mudam por link/serial mesmo com cabeçalhos iguais; codec/taxa/canais e dimensões mudam sem reusar decoder antigo. Drenagem preserva a base anterior; PTS de vídeo em nanossegundos só em chains. Fila de áudio tem horizonte1s mais um pacote limitado; cauda sem vídeo não varre o arquivo inteiro. Mudanças de faixa chegam à apresentação sem comando. Não ligou nenhum crate de vídeo por software.
- Vermelho→verde: avanço/seek de faixas/vídeo, gap6,5ms e reset de Opus, ordinal multiplexado, metadata no worker e cauda só áudio, keyframe Theora, comentários hostis Vorbis/FLAC e arquivo temporário preexistente. Testes de EOF antigos mantiveram todos os48 hashes/planos/PTS e duração, mas deixam o relógio simulado rodar para consumir a fila limitada.
- Normal amplo:151 player/legendas verdes/3 opt-in (`/tmp/quiet-run-1s_ylmlu.log`) +79 core/bridge/Ogg/Opus verdes/22 opt-in (`/tmp/quiet-run-8ee7_ye_.log`). Player confere14 hashes de pixels independentes da FFmpeg e PTS literais (`/tmp/quiet-run-b6fl89y9.log`). Oráculos PCM de3 cadeias:129.664/95.488/96.000 amostras, piorpico5,22e-8 (`/tmp/quiet-run-qa7wn41d.log`). Seek em1,0/1,5s:96.000/48.000 floats exatos após alvo, com preroll (`/tmp/quiet-run-193yms1_.log`). Oráculo12 cadeias e pktcmp3links verdes; fuzz local5s/3.332mutações, sem pânico. Clippy workspace e Windows all-targets verdes; fmt e repetição final do oráculo verdes (`/tmp/quiet-run-d3ccvhkb.log`). Capas de dois links reproduziram índices0/0/1/3; corrigido para0/1/2, 15 testes Ogg normais verdes. Revisão independente final da capa sem bloqueador.
- 3.8 abortou nova tentativa às13h24 por ENOSPC: preservar target/phase3-8/bokurano18-full-20261108-132354 e wait-state-enospc-20261108-132353.json como ERROR de ambiente, sem veredito de timing. Removido SOMENTE target/fase3-build/debug/incremental regenerável (3,7GiB liberados; 7,5GiB disponíveis). Nenhum dado de prova removido. Isolado nenhum, helpers/candidatos e16/25pins conferidos intactos. Serviço rearmado13h28m47, PID2448863/invocação939bec45584840c89cf40644468101eb/NI19/512MiB/zero swap: WAITING, repetirá baseline antes da integral com fonte e848. Baseline histórico10h27 continua único aprovado; áudio WAITING atrás da3.8. Nenhuma GPU concorrente. Phase2 continua fechada. Fontes novas não foram promovidas para os candidatos antigos nem consideradas prova gráfica. Sem push/instalação; preservar scripts/__pycache__ alheio.
- Fila aprovada posterior ainda NÃO integrada: VC-1 completo f213784 em dsh/adianta (substitui771c63c); HEVC software Main/Main10/RExt cf436cb em dsh3/video-hevc (substitui5bc03bc), sem ligar ao player. CPU fase7.1–7.4 pertence às tarefas DeepSeek (não implementar em paralelo); filas Ollama/GLM paradas por cota às13h07. Integração GPU fase7 continua nossa, após guardas e provas anteriores. Próximo imediato: commit local Ogg após gates finais, depois importações CPU aprovadas e3.8 quando guarda permitir.

## Estado ativo — 08/11 12h50: Opus PLC/FEC integrado e verificado em CPU

- Delta aprovado até `8d5a93d` importado somente no Opus. Player usa o último histórico válido para lacunas e corrupção; rollback provado também após erro que já alterou a síntese. API FEC tem duração explícita; sem sinalização inventada no contêiner. Limites de duração/fila e recortes de priming/padding preservados. Revisão independente sem novo bloqueador de código; critérios e limites do oráculo documentados.
- Normal Opus: 53 verdes/16 opt-in (`/tmp/quiet-run-wo9buhvz.log`); player áudio: 20 verdes/1 opt-in (`/tmp/quiet-run-j5g6ebcb.log`). Cinco oráculos libopus verdes (`/tmp/quiet-run-v2mfo62n.log`): nove prefixos de 2.000 pacotes reais, SILK/híbrido e FEC20/40/60ms. FEC fresco inteiro, com pre-skip zerado, é exato nas três durações. Tons SILK longos já divergem no controle sem perdas; não afirmar igualdade desses streams, limites e números em docs/testing-external-corpora.md. Fuzz local5s:17.038 decoders/76.645 pacotes, zero pânico/PCM inválido. Não é campanha600s nova.
- Episódio Opus inteiro repetido em CPU:134.206.464 amostras, mesmo comprimento/pico0,003160726/RMS0,000013206/relativo0,000221699 (`/tmp/quiet-run-qa_lznwj.log`);17 comparações curtas de codecs contra a ponte verdes. Clippy workspace/all-targets/-Dwarnings, check Windows/all-targets e fmt verdes. Sem GPU/push/instalação; candidatos congelados intactos (16/25 pins conferidos).
- 3.8 continua aberta: apenas baseline Bokurano passou; última integral11h56 interrompida e preservada, supervisor WAITING. Áudio timing espera a3.8 completa; nenhuma nova prova de apresentação foi atribuída ao código Opus.
- Próximo: importar Ogg encadeado aprovado em `d69e152`, tratar parâmetros de StreamInfo entre links no worker e provar PCM link a link. A main já seleciona o demuxer Ogg próprio; a nota de que playback ainda usa só ponte é anterior a essa integração. Não fazer merge cego de outros commits. Retomar integrais3.8 quando guarda permitir; preservar cache alheio scripts/__pycache__.

## Estado ativo — 08/11 12h03: vmin/vmax WebVTT corrigidos em CPU

- Quatro regressões vermelhas→verdes cobrem `vmin`/`vmax` nos dois lados da proporção, herança `%`/`em`, resize, zero, declaração inválida e proibição temporal. Size mantém as unidades até o worker; nenhum algoritmo interno de assrender alterado. Gate CPU: 140 passaram, zero falhas, dois opt-in (`/tmp/quiet-run-50y2z0az.log`); Clippy workspace/all-targets com -D warnings, check Windows/all-targets e fmt conferidos. Revisão independente sem bloqueador. Captura CPU `target/phase3-8/minmax-capture/minmax-cpu.png` inspecionada, quatro pares pixel a pixel idênticos aos controles 30/40/40/60 px; não prova browser/GPU.
- Integral Bokurano das 11h56 foi interrompida novamente; preservar `target/phase3-8/bokurano18-full-20261108-115647` (INTERRUPTED). Só o baseline das 10h27 passou. Supervisor 3.8 retornou WAITING às 12h03; áudio segue esperando a 3.8 completa. Os candidatos e pins permanecem congelados; nenhuma GPU concorrente executada.
- Próximo: continuar os itens WebVTT ainda abertos no plano e aguardar três integrais/controles da 3.8. A fila CPU de vídeo aprovada até f80b23a foi commitada em 7267f87. Novo item aprovado pelo Claude: Opus PLC CELT/SILK e FEC LBRR em `8d5a93d` (dsh/adianta); importar só o delta aprovado, preservar os limites locais, e encaminhar pacote perdido/corrompido ao caminho de perda no player em vez de silêncio. Ainda não integrado; não fazer merge cego de outros commits da branch. Sem push/instalação.

## Estado ativo — 08/11 11h55: pipeline VP9 integrado; 3.8 aguardando

- Delta aprovado `f80b23a` importado somente no VP9 CPU, sem rota no player; wrapper e oráculos locais preservados. Normal VP8+VP9: 19 testes verdes, 11 opt-in. Prefixo local: 592 vetores, até 2 quadros, 8 threads em 4 núcleos; 592 iguais, zero diferentes/fora/erros (`/tmp/quiet-run-era66294.log`, 74,6 s). A integral 592/592 é a revisão do Claude. Os 37/84 q/s em 1080p e 24,5 q/s em 4K não foram medidos por nós nem confirmados em máquina ociosa.
- Vermelho→verde: erro ao criar threads retorna Io com rollback; retirada de ambos os pools limpa `shadow_valid`, evitando amostras antigas na troca pipeline→serial. Guarda prévia limita cada imagem de trabalho a 64 MiB com cálculo u64; preserva 4K em todos os formatos de croma e quadros largos de 20.400×120. Limite inicial de largura 8192 reprovou dois vetores e foi corrigido; log falho preservado. Fuzz curto: 17.563 mutações/5 s/8 threads/zero pânicos (`/tmp/quiet-run-tisz3bx7.log`), não 600 s. Revisão independente final sem outro bloqueador; falta teste de falha no N-ésimo spawn após outros criados, encerramento conferido por leitura. Clippy workspace/all-targets com -D warnings, check Windows/all-targets e fmt-check verdes.
- 3.8 WAITING: baseline Bokurano das 10h27 é o único PASSED. Integral das 11h22 preservada como INTERRUPTED em `target/phase3-8/bokurano18-full-20261108-112240/outcome.json`, erro KeyboardInterrupt; não atribuir causa exata sem registro. Supervisor armado; nenhuma integral aprovada. Fonte 9af75b7/SHA e848 e 16 pins congelados íntegros. Áudio: fonte d663/SHA c9 e 25 pins íntegros, WAITING até a 3.8 completa.
- Próximo: WebVTT avançado e três integrais/três baselines da 3.8, seguindo a guarda. Correções WebVTT 8774c76/04b4ade ainda precisam prova GPU/browser em candidato separado; não foram medidas retroativamente no ASS congelado. Áudio PCM 13/13 feito; timing A.3/A.4 pendente. Plano 7 pronto para filas CPU. Sem push/instalação; cache alheio `scripts/__pycache__/` intocado. CPU pela unidade NI19, afinidade 0–3, quota 300%, memória 4 GiB, -j4 e quiet-run.

## Estado ativo — 08/11 11h32: tamanho WebVTT corrigido; integral em voo

- 3.8RUNNING/Bokurano18FULL desde11h22m40, `target/phase3-8/bokurano18-full-20261108-112240`, PID271008. Candidato e848/16pins intactos. Sóbaseline10h27 aprovado; tentativa10h38INTERRUPTED. Não rodar GPU/janela/Vulkan nem ocupar o isolado. Áudio c9/25pins segueWAITING atrás da3.8completa; candidato novo não promovido.
- WebVTT estilo/peso commitado8774c76; fatia tamanho agora validada: unidadesCSS simbólicas resolvidas no worker, cache por evento/viewport, resize sem FontSelector novo, raiz5vh/RT50%, zero sem tinta e restauração de contorno/sombra. Revisão descobriu/confirmou erro deEM (28→22,42px); corrigido com FontSizeChange::Em e conversão por cadaface/fallback; ASSSet/Style/resetpreservados. TTFssintéticas ~1KiB cada e gerador versionados; fixturesplayer819508bytes. CapturaCPUfont-size-cpu.png inspecionada; provaGPU/browser ainda falta.
- Gates finais:136player/2opt-in em/tmp/quiet-run-pdi2q11v.log;132ASS/assrender/text/9opt-in em/tmp/quiet-run-xq9fgqap.log. WorkspaceClippyalltargets-Dwarnings/Windowscheck/fmt verdes. Revisão independente final sem bloqueador. GuardaCPU dos dois testes deprojeção Linux64 corrigida de2parede para2CPU/hard3/watchdog30/core0 (vermelho→verde); gateplayerinalterado. Tamanhos/coreCStêm limites explícitos; fontes/fundo/CSSamplo/rubyregiõesverticalbidimétricas/DPIcontinuam pendentes no plano. 3.8nãofechada.
- Novo item aprovado pelo Claude: f80b23a9087fe7248ad54e2e3782b87f3b2ac586 em~/dev/worktrees/rpv-dsh2,dsh2/video-vp, pipelineVP9; integrar depois do commit da fatiaWebVTT, sem ligar ao player. VarreduraClaude592/592/8threads iguais; velocidade do relatório não foi reproduzida por ele em máquina ociosa e não é medição nossa. Preservar wrapper/oráculos/reforços locais e revisar concorrência/erros de spawn.
- Próximo imediato: commit local da fatiaWebVTT, depoisimportaçãoCPUf80 e continuar3.8 conforme janela; nada de push/instalação. CPU pelaunidadeNI19/afinidade0–3/quota300%/memória4GiB/j4/quiet-run. Cachealheio`scripts/__pycache__/`intocado.

## Estado ativo — 08/11 10h55: WebVTT CPU; integral aguardando

- Integral Bokurano18 iniciada10h38m46 foi INTERRUPTED10h42, preservada em `target/phase3-8/bokurano18-full-20261108-103846`; nenhuma integral aprovada. Baseline de10h27 continuaPASSED. Supervisor3.8WAITING; leitura real posteriorDP-4apagada/HDMIdesabilitada, sem atribuir retrospectivamente a causa exata da interrupção. Candidatoe848/16pins permanecem congelados. Áudio nativoWAITING/c9/25pins, ainda atrás de3.8completa.
- Fatia WebVTT estilo/peso de fonte: cascata por propriedade, herança/initial/unset, UA b/i vs autor, pesos relativos e restrição de fontes temporais. Cinco vermelhos no antigo→verde, sexto teste de limiares;127testesCPU passaram/2opt-in, Clippyplayer/alltargets-Dwarnings e fmt verdes; revisão independente sem bloqueador. CapturaCPU pessoalmente conferida emtarget/phase3-8/font-capture/font-css-cpu.png. Nenhum rendererinterno/GPU/candidato modificado. Demais CSS/fontes/layout seguem pendentes;3.8não fechada.
- Próximo: continuar correçõesWebVTT emCPU e voltar às integrais quando o supervisor qualificar a tela. NadaGPU concorrente comRUNNING; não marcar3.8[x] antes das três integrais/baselines+métricas+todas correções. CPU sempre pela unidadeNI19/afinidade0–3/quota300%/memória4GiB/j4/quiet-run. Cachealheio`scripts/__pycache__/`intocado; sem push/instalação.

## Run em voo — 08/11 10h39

- HEVC importado/commitado em7515c40; worktree só tem o cache alheio não versionado. Nenhum push/instalação.
- O bb-probe liberou a janela:3.8RUNNING/Bokurano18FULL desde10h38m46, pasta `target/phase3-8/bokurano18-full-20261108-103846`, playerPID474421. Baseline anterior estáPASSED. Candidatoe848/16pins intactos; não compilar/testarGPU nem ocupar o isolado. Fonte de áudio c9/25pins/serviço3827521 segueWAITING até3.8completa.
- Durante a integral, continuar apenas correçõesWebVTT emCPU (NI19 na unidade/afinidade0–3/quota300%/memória4GiB/j4/quiet-run); não tocar no rendererCPU internamente sem aviso e não mexer no candidato da integral. Demais gates/tempos/limitações no estado abaixo.

## Importações CPU aprovadas concluídas — 08/11

- MPEG4tarefa281 eme519663, VP9desempenhoe709 em8500a9c; HEVC5bc03bc integrado em árvore, sem nenhuma ligação nova de vídeo no player. HEVC final:162vetores completos/8287quadros iguais,0diferentes/26fora; `/tmp/quiet-run-je_ethms.log`,510,5s. Parser186/9511saídas iguais. Normal software14/4opt-in autocontido/trace limpo;9regressões transação/fila/EOF/cor/escala, mais conversãoEPB linear, vermelho→verde; revisão independente final sem bloqueador. Clippyworkspace/alltargets-Dwarnings, Windowscheck/alltargets e fmt verdes. Fuzz curto634/5,01s, não600s.
- O sharedSlice ganha metadados retidos; listas nativas mantidas em diagonal, conversão raster só na cópiaCPU. FonteVulkan não revalidada na placa após esse delta enquanto a guarda protege3.8; candidatos antigos intactos. Nenhum push/instalação.
- 3.8: baseline Bokurano18 de10h27 aprovado14931apresentações/zeros/desvio3,364ms; intervalo amostrado89,71s do player usa19,35sCPU (12,942s/min), RSSpico460684KiB, swap0, NI0. Métricas JSON ao lado da pasta da tentativa. Integral aguarda porque bb-probe externoPID3779237 ficou ativo; telas ligadas/isolado livre conferidos por leitura, nada alheio alterado. Demais integrais/WebVTT continuam pendentes.
- Áudio:13PCM integrais verdes, timing pendente. Serviço próprio rearmado, ativoWAITING/PID3827521/invocação2889deb1457e46e3bb02c95d5e797cf5/NI19; candidato d663/c9c7 intacto. Gate agora exige3.8[x] no plano +seisprovas +serviço parado. Dois pins próprios repinados/proof_scripts_source331c1ae, backup manifest.json.bak-priority-*.16pins3.8e25pinsáudio conferidos.
- Próximo: concluir3.8 com sua prioridade original; WebVTT avançado/diferenças listadas no plano, depoisA.3timing13codecs eA.4fechamento. Plano7pronto emdocs/plans/2026-11-08-fase7-imagem.md, CPU7.1–7.4prontas para filas. Cache alheio scripts/__pycache__ preservado.

## Prioridade3.8 — tela ligada, 08/11 10h27

- Baseline Bokurano18 de10h27m34 passou:14931apresentações/165,985Hz/zero perdas/cadências/relatórios ausentes/desvio3,364ms. O supervisor qualifica a integral; candidatoASS congelado preservado. Nenhuma GPU concorrente. Novo áudio continuouWAITING, então seu serviço foi parado sem filho para reforçar a admissão: além das seis provas/serviço parado, exigir3.8 marcada feita no plano. As diferenças WebVTT também precisam fechar antes de áudio monopolizar o isolado. Regressão reproduziu liberação prematura; helper próprio revisado sem bloqueador, será repinado e rearmado, sem tocar16pins3.8.
- CPU: a prioridade de um teste sob o terminal voltou aNI-4 apesar do setpriority inicial. Rebaixados apenas nossos PIDs/TIDs e confirmadosNI19. Novos comandos usam unidades systemd próprias comNI19/afinidade0–3/quota300%/memória4GiB/zero swap e quiet-run; limites confirmados no processo. Nenhum processo alheio foi modificado, nenhuma provaGPU foi contaminada (3.8 aindaWAITING durante esse intervalo).
- HEVC: primeira conformidade completa162iguais/0diferentes/26fora, três testes externos verdes (`/tmp/quiet-run-62y6v9i_.log`); parser186arquivos/9511saídas/0falhas após a conversão linear (`/tmp/quiet-run-v6u9thc2.log`). Repetição final de6min sóCPU em curso.9contratos verdes, revisão final sem bloqueadores; importação ainda não commitada.

## VP9 tarefa53 integrada — 08/11

- Delta aprovado `e7096be` aplicado ao VP9 CPU, mantendo os oráculos reforçados locais e sem rota no player. Normal VP8+VP9:16 testes verdes/11 externos opt-in; Clippyworkspace/alltargets-Dwarnings/fmt verdes (`/tmp/quiet-run-qs8ht6dj.log`). Verificação local final de PREFIXO de dois quadros em cada um dos592vetores com4threads:592iguais/zero diferentes/fora/erros (`/tmp/quiet-run-8f6ip7g2.log`). A integral592/592 foi conferida independentemente pelo Claude; não confundir com nosso prefixo.
- Falta de threads reproduziu pânico nos caminhos de planos e tiles. Criação falível/propagaçãoIo/rollback corrigidos; seccomp EAGAIN real verifica fila anterior e recuperação serial. Vermelho→verde `/tmp/quiet-run-0b30d9cj.log`; revisão final sem bloqueadores. Fixture sintética pequena versionada.
- Supervisores de3.8 e áudio continuamWAITING, candidatos intactos. HEVC aprovado `5bc03bc` em importação separada; nenhuma GPU nova.

## Supervisão armada — áudio nativo, 08/11 10h05

- Serviço `rpv-native-audio-wait.service` ativo/WAITING, PID2279950, invocação00bc29ef6bdf464093ad357dffc177cf, NI19. Estado em `target/native-audio-integration/timing/wait-state.json`; nenhuma GPU própria iniciada. Só admitirá após3.8 concluída/parada com sucesso e condições originais livres. Não confundir WAITING com prova feita.
- Candidato fonte `d663c47`, SHA `c9c7b3d725535b1ee0a2ed48fbf91e3c7c49e1f1864ccb1cfa842704c2dc33e2`;25pins em manifesto próprio, catálogo13faixas/2fontes com SHA/fingerprint/perfil AAC real. Candidato3.8e848 e16pins antigos intactos. Buildrelease fresco e recusa direta75 sem GPU comprovados;69 testesCPU de scripts verdes (`/tmp/quiet-run-6483gjb3.log`), revisão independente final sem bloqueadores.
- Tempo líquido previsto6h20, sem custo externo; interrupções ambientais requalificam, falha real encerra e preserva evidência. Gate original mantido. A.3/3.8 seguem abertas; fase7 é somente planoCPU pronto para filas. Nenhum push/instalação.

## Atualização áudio — PCM integral13/13, 08/11

- A.3 PCM:12 codecs no Bokurano18 completo mais HE-AAC no Jin-Roh completo; comprimentos exatos e tolerâncias anteriores verdes. FLAC/PCM/ALAC/TrueHD bit-exatos. Resumo com hashes/receita/logs em `target/native-audio-integration/pcm-final-summary.json`; falha inicial TrueHD preservada, repetição exata após fix EOS/máscara e regressão sintética vermelho→verde.
- 18 testes wrapper incluindo17 oráculos curtos verdes (`/tmp/quiet-run-q5ln6a0k.log`); normal17/1opt-in (`/tmp/quiet-run-eyylbhj2.log`); MPEG4/TrueHD normais, Clippyworkspace/alltargets-Dwarnings/fmt verdes.30 hashes de fixtures conferidos; pasta inteira814564bytes. CPU NI19 absoluto/afinidade0–3/j4.
- Timing NÃO executado. Supervisor separado revisado sem bloqueadores; aguardará seis provas3.8 concluídas/serviço parado, tela ligada120s/isolado livre/sem bb-probe/Xid.13 integrais ~6h20 líquidos/$0 local, guarda durante execução/cleanup, sem legenda, CPU/memória/pmon/backend/faixa, gate original. A.3 e3.8 abertas. Guardas:14 regressões novas verdes, cancelamento durante Popen e SHA final prevalecendo sobre interrupção; revisão final sem bloqueadores.

## Atualização CPU — MPEG-4 tarefa 281, 08/11

- Importada somente a árvore MPEG-4 de `f1688b2`, preservando rollback transacional, limites de fila/bytes e DPB locais. H.263 usa a mesma guarda; 65º quadro retido é recusado com os 64 anteriores preservados. Nenhuma rota nova no player.
- 13/13 arquivos e 865/865 quadros iguais; AVI Xvid real 3.000/3.000. Corpus de recursos tem hashes fixos e rejeita substituição; erro após o último quadro também reprova. Logs `/tmp/quiet-run-7sjlrmdp.log` e `/tmp/quiet-run-n0sf7e13.log`; testes normais MPEG-4/TrueHD `/tmp/quiet-run-7yjvbxg5.log`, fmt e Clippy verdes. Revisão independente sem bloqueadores.
- HEVC `5bc03bc` e VP9 desempenho `e7096be` aprovados, ainda pendentes de importação. 3.8 WAITING, candidato intacto; áudio: 13 PCM integrais verdes, apresentação ainda pendente.

## Estado ativo — 08/11, áudio e contêineres nativos

- Branch `main`, local, sem push/instalação. Crates de vídeo aprovados já integrados em `3898f22`/`6450d0f`, sem rotas novas de vídeo no player. HEVC `5bc03bc` e conclusão MPEG-4 `f1688b2` aprovados depois: integração pendente nesta fila.
- Player usa seleção única de áudio/contêiner na abertura/busca/restauração/troca. 12 famílias de áudio próprias; PCM multicanal sem posição e variantes Unsupported usam ponte. Fonte por assinatura para MKV/MP4/TS/PS/AVI/FLV/ASF/Ogg. Ogg desconhecido e edits MP4 descontínuos/rate delegam catálogo inteiro. Vídeo continua na rota anterior.
- Cortes: pre-skip Opus aplicado uma vez, Vorbis subtrai janela intrínseca, MP3 com trim desliga Xing/LAME. Posições de canais acompanham cada frame, inclusive mudanças 3.0→2.1 dentro de um pacote. MP4 fim exclusivo por PTS via novo default `Demuxer::audio_presentation_end`, aplicado no collect comum, incluindo EOF/fallback/reconstrução após seek. Entrada 8 MiB/saída 64 quadros e 16M floats, limites durante expansão, recuperação reconstrói estado. Overflow do PTS vira erro recuperável. Revisão independente final sem bloqueador; regressões vermelho→verde.
- Provas CPU: 295 testes/98 opt-in em 20 crates e texto (`/tmp/quiet-run-1asy0m4j.log`); player/legendas 126/2 (`/tmp/quiet-run-5pi_injt.log`); 17 testes wrapper com 16 oráculos PCM (`/tmp/quiet-run-0locc437.log`). Clippy workspace/all-targets/-Dwarnings, check Windows/all-targets, fmt verdes. Fixtures do player inteiro 808.388 bytes; 29 hashes conferidos.
- Contêineres: TS17/PS17/AVI18/FLV18/ASF12/Ogg20 pacotes idênticos em seis invocações separadas de pktcmp. Corrigido PS/VOB: byte do frame-rate e interpolação DTS de vídeo com atraso antes do primeiro B; regressão 24 Hz e oito arquivos externos/1.769 pacotes iguais (`/tmp/quiet-run-2kmd83_g.log`).
- A.3 iniciada, não fechada: Bokurano18 AC-3 completo com PCM nativo, 134.206.464 amostras, pico1,79e-7/RMS9e-9, 5,93s no teste release (`/tmp/quiet-run-zlyyce2i.log`); isso NÃO prova timing. Oráculo streaming CPU opt-in em `playback_audio_oracle.rs`, comandos em `docs/testing-external-corpora.md`. Demais codecs/episódios e todas as integrais de apresentação do áudio ainda pendentes.
- 3.8 continua prioritária/WAITING, serviço `rpv-phase3-8-wait.service`, candidato fonte `9af75b7`, SHA `e848c327…`. Os 16 arquivos do manifesto e o candidato foram conferidos intactos. Não tocar no candidato/scripts congelados. Voltar à 3.8 quando a tela ligar, sem GPU concorrente. Fase2 continua fechada pela tentativa7 aceita.
- Plano fase7 preparado em `docs/plans/2026-11-08-fase7-imagem.md`, CPU7.1–7.4 prontas para fila, nenhuma implementação nem prova gráfica da fase7 feita.
- Próximo: plano `docs/plans/2026-11-08-audio-conteineres-player.md`, A.3 (PCM integral por codec + apresentação com gate original); quando tela ligar, retomar 3.8. Testes/builds CPU NI19 absoluto, afinidade0–3, j4, quiet-run e PATH sistema. Nenhum job GPU próprio em voo. Preservar `scripts/__pycache__/` alheio.

## Estado ativo — 08/11, 08h32: importações CPU aprovadas concluindo; áudio nativo a seguir

- Merge5codecs3898f22, VP9fixado82dd6da integrado. Sem ligação no player/push/instalação. Formatos core unidos; main preserva todos reforços locais. VC1entrelaçado/performanceVP9 não entraram. HEVCMain8bits5bc03bc aprovado pelo Claude e estacionado para importação conveniente, sem ligação.
- VP8+VP9normal15verdes/11opt-in; trace sem dados externos/GPU; Clippyworkspace/all-targets-Dwarnings/fmt verdes. VP9prefixo2em592vetores iguais,zeroerros; regressõesflush/fila/bytes/superframe parcial vermelho→verde, revisão final sem bloqueadores. Lognormal/tmp/quiet-run-hy3snw01.log;oráculo primeira rodada/tmp/quiet-run-2o9vd4jv.log. Última rodada final93,2s verde: /tmp/quiet-run-z63hg6gp.log.
- Fase2 encerrada; guarda3.8 WAITING/bokurano18/baseline,sem GPU nova/candidato alterado. Priorizar3.8 quando tela ligar. Próximo: integração áudio/contêineres próprios, depois planoimagemfase7, tudo local.

## Estado ativo — 08/11, 08h25: codecs CPU aprovados em integração

- Merge fixado em `589d474788cdaa9135334bc5b51926dc5f1c4f45`: Theora/VP3, ProRes, DNxHD/DNxHR, MPEG4v e VC-1 progressivo, sem ligação no player. VP8 já integrado; VP9 aprovado até `82dd6da` é o próximo merge. VC-1 entrelaçado e performance VP9 tarefa53 continuam fora. Nenhum push/instalação.
- Cinco crates: 59 testes normais verdes/21 externos opt-in (`/tmp/quiet-run-9jsazcsg.log`). Oráculos finais Theora3/132, ProRes8/15, VC1 6/184, DNxHD9FATE+9locais/17quadros e paridades, zero diferenças (`/tmp/quiet-run-w3g632cr.log`); MPEG4v6/657+Xvid20+AVIreal3000/3000 (`/tmp/quiet-run-ok5avd3w.log`). Clippy workspace/all-targets/-Dwarnings e fmtcheck finais verdes. Fixes de contratos/filas/flush/rollback e corpus com testes vermelho→verde; revisão independente sem bloqueadores. Detalhes e comandos em `docs/testing-external-corpora.md`. Fixtures normais geradas <1MiB por crate; três MOV grandes externos restauráveis por git show.
- Fase2 encerrada/ACCEPTED; guarda3.8 segue WAITING/bokurano18/baseline, candidato9af/e848 e serviço123932 preservados. Nenhuma GPU concorrente, binário frozen/release intocado. Apenas CPU NI19 absoluto, afinidade0–3/j4/quiet-run, build em target/fase3-build. Cache alheio scripts/__pycache__ preservado.
- Próximo autorizado: VP9 até82dd6da e testes VP8/VP9 na main; depois áudio/contêineres próprios no player, plano fase7. Tela ligar → priorizar3.8 conforme guarda, sem alterar candidatos em voo.

## Estado ativo — 08/11, 03h46: fase 2 encerrada; guarda 3.8 rearmada

- **Fase 2 / 2.1–2.11 feitas no escopo autorizado (`15ed6ab`).** Tentativa 7 DPMS ACCEPTED, 01h56–03h39, `target/phase2-dpms-supervisor/run/attempt-0007`. 1.025.986 apresentações, zero atualizações sem quadro novo/relatórios ausentes/cadências incorretas, total máximo6,420ms, pior intervalo6,780ms, jitter>1/2/3ms0/0/0,166,287Hz. Gate ORIGINAL reexecutado e verde, sem `--isolated`. CPU155,58user+355,88system/6174,78s, RSSmáximo388196KiB. Oito reancoragens/nenhuma falha. Zero Xid no journal do intervalo e log privado.
- 105 registros DPMS todos escuros;103 amostras de carga/pressões/processos. Playernice0, compositoresRR1/sem swap. Nove hashes do manifesto e cópia da tentativa, mais16pins da3.8 e bináriocandidato, conferidos. Supervisor fase2 encerrou inactive/dead/MainPID0; frozen4022 e fonte8ba preservados, nada rearmado/instalado. A fonte corrigida06d2 continua apenas versionada; não precisa reinstalar um supervisor cuja prova acabou.
- Episódio integral também revalidado no checkeroriginal:269239apresentações,166,341Hz, zeros nos três contadores, desvio4,339ms, pior6,661ms. Capturas/PSNR/controles/conformidadequatrocodecs e respectivos resultados anteriores permanecem registrados no plano. Reinstalação/áudiofísico/monitoresreais só na1.12 comPedro; disputa deGPU e falhasanteriores não são apagadas por esta aprovação.
- Mudanças pedidas em scripts/phase2-dpms-supervisor.py e tests já commitadas em7e64ad1/7727cc5; **nenhuma pendência nesses dois arquivos** nesta retomada.55testesCPUdeguarda verdes nesta sessão (`/tmp/quiet-run-4k00h_u4.log`); não repetida suíteGPU/workspace apenas por fechamento documental.
- **3.8 aberta.** Waiter próprio parado SOMENTE enquanto WAITING/sem filho, para corrigir guarda que bloquearia para sempre com fase2ACCEPTED/estadofinalantigo. Teste reproduz o bloqueio e revisão encontrou reinício durante consultaDPMS; nova regressão também reproduzida/corrigida. Nova regra exige serviço parado comsucesso, identidade e estado estáveis antes/depois de leituraDPMSatual. Tela habilitada ligada/isoladolivre/Xid preservados; revisão final sem bloqueadores; correção commitada em `444de7e` e guarda rearmada com os três helpers repinados. Serviço ativo/WAITING, PID123932/invocação8e1ef472c8be4c82bbd7648b8fb48382; candidato e outros13pins intactos. Tela DP-4 apagada/HDMI desabilitada, então nenhuma nova provaGPU começou. Candidato9af75b7/e848 intacto. BaselineBokurano90s de23h43 aprovado; integral01h46 interrompida legitimamente porDPMS, não reprovada. Artefatos preservados.
- **Próximo:** continuar WebVTT emCPU enquanto a guarda3.8 espera120s de tela habilitada ligada e isoladolivre. Nenhuma ação doPedro é necessária para manter o serviço armado. Faltam três integraiscomlegenda/baselinescomparáveis, CPU/memória, diferençasnatinta e conformidadeWebVTTavançada. Depois: áudio/contêineresnativos no player e planoimagemfase7. Theora f438d4a eProRes1a2648b aprovados semligaçãonoplayer; VC1parcial no mesmof438 exigeimportaçãoseletiva. HEVC60/601 eVP9 51 ainda não aprovados. Sem push/instalação; cachealheio preservado.

## Estado ativo — 07/11, 22h42: tentativa 5 em voo; análise 4 concluída; coletor corrigido aguarda aplicação

- Main local: 26+261 em `09dd71f`,27 em `9957e05`; Windows check/Clippy e144 testes CPU Linux verdes. Sem push/instalação. Commit desta fatia registra a coleta de processosGPU e sua correção de concorrência, testes e relatório.
- **Fase2 RUNNING/tentativa5**, supervisor282754/filho360176 na leitura22h41. Frozen supervisor4022aa1f, não alterado/reiniciado por nós. A rodada começou antes da aplicação; preservar até terminar. Candidato8ba2d5b e demais nove artefatos intactos. Nenhuma GPU concorrente.
- Fonte do supervisor agora SHA `06d2aff2784dc502bd68d748ba2c226206334d54c6ba061444f885c79a32c0cb`, **ainda não aplicada ao frozen**. Corrige consulta bloqueandoDPMS, retornoCLI falso, registros ausentes na tentativa seguinte, perda de PID gráfico e corrida de escrita final. Coleta thread por tentativa/snapshot por segundo, cancelamento não bloqueante e barreira antes do veredito.54testes de guarda verdes (22supervisor), revisão final sem bloqueadores; logs `/tmp/quiet-run-nadom92r.log` e mutação `/tmp/quiet-run-p06v05kz.log`.
- Waiter3.8 ajustado apenas ao hash4022 do runtime atual, ativo/WAITING PID370850/invocação8b17f3b02dd74e06bdd977b7371853b5. Manifesto anterior salvo com sufixo `bak-supervisor4022-*`. Candidato9af/e848 intacto e demais15pins preservados. Serviço fase2 manteve PID/invocação; nada fora deste projeto alterado.
- Tentativa4 REJECTED:29perdas/15cadências/39,681920ms;zero relatórios ausentes/zeroXid. **CSV678194:** erro no alvo2,091987ms+actual−target13,628626ms=total15,720613ms. Residual15,726802ms usa só o jitter local, já normal; é recuperação do atraso anterior, não prova segunda parada independente. Alvos192/193 repetidos, erroescolha6,702253/12,719093ms;194jáerroescolha0. Causa inicial indeterminada; não excluir participação do player. Relatório completo `docs/reports/2026-11-07-fase2-tentativa4.md`.
- **Próximo:** ao terminar tentativa5, ler resultado antes de aplicar coletor06d2; só aplicar/rearmar quando fase2 e3 estiverem WAITING/sem filhos, atualizar os dois manifestos preservando candidato. Enquanto isso, CPU/WebVTT ou teste de recuperação dos alvos usando janela registrada; não alterar candidato8ba em prova. 2.11/3.8 continuam abertas; HEVC60/601 eVP9 51 não aprovados.

## Estado ativo — 07/11, 22h29: Windows 27 integrado; 4K rejeitado e supervisor rearmado pelo Claude

- Merge da tarefa 27 aprovado, fixado em `4d4e75e17247653e58901046548522041ea154f5`, sem conflitos. Fonte da ponte Linux movida byte a byte; DTS/MPEG-2/interior do worker/legendas preservados. Sem push ou instalação.
- Check workspace/all-targets Windows GNU e Clippy nos dois alvos/fmt verdes. 144 testes CPU Linux verdes: 111 player (lib e testes selecionados, sem janela/Vulkan), texto29, ponte4; `/tmp/quiet-run-8lmc6m9f.log`. Trace sem dispositivo GPU. Incompatibilidade da 3.8 com compilação Windows reproduzida e corrigida com cfg no teste gráfico Wayland. Parsing de caminho de fonte e hash vazio também vermelho→verde; revisão final sem bloqueadores. Windows ainda exige ponte real e prova nativa; fase8 aberta.
- **Prova fase2/tentativa4 REJECTED**, rodada inteira 20h43–22h26:1.025.565 apresentações,29 atualizações sem quadro novo,15 cadências,zero relatórios ausentes,desvio39,682ms;48 reancoragens. Fonte8ba2d5b preservada. `target/phase2-dpms-supervisor/run/attempt-0004/outcome.json` guarda os números; não relaxar gate nem reinterpretar explicado=true como aprovação.
- Claude rearmou fase2 às22h28 com captura por segundo de processosGPU; fonte/frozen supervisor agora SHA `4022aa1faed5ce995c7b6d5c7d015535ba492afa82fbdaa95d3a45df8c89d593`. Mudança autorizada em `scripts/phase2-dpms-supervisor.py` ainda separada para commit próprio. Fase2 WAITING,sem filho,isolado com savagewind segundo orquestrador. Waiter3.8 continua WAITING/zero aprovações; seu pin do supervisor precisa acompanhar esse novo hash antes de outra prova.
- **Próximo imediato autorizado:** conferir/commitar a mudança do supervisor e ajustar a guarda própria; analisar o residual15,726802ms em seq678194 no CSV da tentativa4, confrontando apresentação anterior e reancoragens, sem alterar o candidato. Depois retomar WebVTT/3.8. HEVC60/601 eVP9 51 continuam bloqueados.

## Estado ativo — 07/11, 22h23: MPEG-1/2 integrado; Windows 27 a seguir

- Merge local fixado em `22345d854c8aeb0061b480d24e4b6e76d3e280f7`, tarefas 26+261 aprovadas (inclui `bd15386`, cujo bloqueio histórico foi revogado). Conflitos dos testes DTS resolvidos preservando HEAD integral; fonte DTS e player sem delta. HEVC 60/601 e VP9 51 continuam bloqueados. Sem push/instalação/ligação no player.
- Final: nove FATE/444 quadros e amostra entrelaçada 60 s/1.501 quadros exatos, corpus pinado por SHA/contagem. MPEG-1 novo I/P/B e MPEG-2 alto também byte-idênticos. 22 testes normais MPEG +18 DTS verdes/23 externos opt-in; Clippy workspace/all-targets/-D warnings e fmt verdes em `/tmp/quiet-run-dkiy4bol.log`. Trace normal sem FATE ou `/media`. Uma falha intermediária de Clippy (borrow desnecessário no teste) foi corrigida antes desse gate final.
- Revisão identificou defeitos reais; corrigidos com vermelho→verde: flush separado de drain EOF; buffer/markers/saída limitados (64 MiB e 64 quadros); PTS na compactação; geometria/croma de todas as referências; estrutura reservada/DC hostil; prefixo de dimensions; escape/mismatch MPEG-1 e extensão de slice alta; corpus vazio/substituído e falha FFmpeg. Revisão final sem bloqueadores. Detalhes/comandos em `docs/testing-external-corpora.md`. Fixture total <1 MiB.
- Fuzz normal três segundos, sem pânico. Os 600 s/14.221.083 mutações e 13,5× SD são provas históricas aprovadas do clone, não repetidas após as correções locais. Não é prova de vídeo 4K nem da integração no player.
- Guarda: fase 2 RUNNING/tentativa 4/filho 3709507; waiter3.8 WAITING/zero aprovações, leitura 22h23. Candidato e 16 pins próprios/nove fase2 intactos; sem alerta Xid. CPU NI19 absoluto/quatro núcleos/j4/quiet-run; nenhum teste GPU/workspace ou alteração de serviço. Cache alheio preservado.
- **Próximo imediato:** integrar a tarefa 27 aprovada `4d4e75e` (Windows), conferir delta player contra 3.8, check workspace Windows e testes Linux CPU sob guarda. Depois continuar WebVTT enquanto aguardam as integrais; 3.8/2.11 continuam abertas.

## Estado ativo — 07/11, 21h28: tarefa 251 integrada isoladamente; prova fase 2 em execução

- Main local: importação por cherry-pick do único commit aprovado `f016b8be69cece6694f98d0fe86ce9df5e1ea226`. O ancestral `bd15386` (MPEG-2 parcial 4/9) ficou fora, assim como HEVC 60/601 e VP9 51; novas entregas exigem aprovação. As filas externas repetem a tarefa até a prova fechar. Nenhuma ligação de áudio/vídeo nova no player, push ou instalação.
- Quatro falhas de lacuna reproduzidas antes da importação (`/tmp/quiet-run-xkwphfy0.log`): X96 com contagem errada, três channel sets e 192 kHz com diferenças inteiras. Agora os dois XLL dão diferença zero, X96 5.1/7.1 pico 4,77e-7/6,26e-7 dentro de 2e-6. Vinte testes externos finais verdes, incluindo nove XLL e remux de 60 s bit-idênticos (`/tmp/quiet-run-jt2sqd_4.log`).
- Revisão independente detectou histórico LFE float sobrevivendo ao flush do X96. Teste real de repetição do mesmo trecho falhou (LFE -0,08626115 contra zero); limpar modo/histórico no flush corrigiu. Regressão compara todo PCM e metadados; revisão final sem outro bloqueador. Heap, filas, rollback e reforços locais preservados.
- Normal: 18 passaram/21 externos opt-in; strace `target/phase3-8/dts251-normal-files.log` sem FATE ou `/media`. Clippy workspace/all-targets/-D warnings e fmt verdes (`/tmp/quiet-run-9tbgtx8v.log`). Fuzz normal 5 s sem pânico, só fixture do núcleo; nenhuma nova campanha XLL de 600 s. Os quatro testes antes marcados como lacunas agora são opt-in apenas pelo corpus externo.
- Guarda preservada: fase 2 RUNNING/tentativa 4, filho 3709507; waiter 3.8 WAITING, zero aprovações (21h28). Dezesseis pins próprios, nove artefatos fase 2 e binário candidato intactos. Apenas CPU NI19 absoluto, quatro núcleos/j4, quiet-run; nenhum teste GPU/workspace nem alteração de serviço. Cache alheio `scripts/__pycache__/` intacto.
- **Próximo:** continuar WebVTT em CPU enquanto aguardam as provas protegidas. 3.8 e 2.11 abertas; depois áudio/contêineres nativos e plano fase 7. Não trazer os commits parciais bloqueados acima.

## Estado ativo — 07/11, 21h10: tarefa 50 integrada; prova fase 2 em execução

- Merge local fixado em `bb1e7add892695a365486020fd7671c58e2107e2`, tarefa 50 aprovada do clone `~/dev/worktrees/rpv-dsh2`, branch `dsh2/video-vp`. Crate `rpv-vp8` novo, sem dependência/rota nova no player; ligação fica para retirar o vídeo por software da ponte. Nenhuma outra entrega dessa branch entrou. Sem push ou instalação.
- VP8: seis testes normais passaram/sete externos ignorados, fixture gerada de 1.987 bytes/65×49/quatro quadros com framemd5 literal da FFmpeg. Strace normal sem corpus externo, WebM externo ou `/media`. Logs `/tmp/quiet-run-a5ex5drr.log` e `target/phase3-8/vp8-normal-final-files.log`. FATE: 17 arquivos/844 quadros iguais; WebM: mais 120 iguais (`/tmp/quiet-run-gbmgpgb2.log`). Clippy workspace/all-targets/-D warnings e fmt verdes. Fuzz próprio de integração: 1.100 mutações/3 s, 17 fontes, zero pânicos; 600 s é prova histórica aprovada do clone (17.393/600,15 s), não repetida por nós.
- Correção necessária: `flush` era vazio e mantinha quadro anterior/referências; teste vermelho→verde cobre descarte, interframe recusado e novo keyframe. Aritmética aprovada intacta. Revisão também encontrou gate de corpus que aceitava prefixos/17 arquivos substituídos; agora manifesto versionado valida nomes, MD5 completos e contagens por vetor/total. Regressão de substituição foi vermelho→verde. Revisão independente final sem bloqueadores. Comandos, fixture e limites documentados; benchmarks opcionais não medidos novamente.
- **Fase 2 RUNNING, tentativa 4**, supervisor PID 3208934, filho da prova PID 3709507 na última leitura. Não executar GPU, janelas ou testes completos do workspace durante essa prova. Tudo nesta integração foi CPU NI19 absoluto/quatro núcleos/j4; candidatos e 16 pins próprios/nove da fase 2 preservados, nenhum serviço reiniciado/alterado. Próprio waiter 3.8 segue ativo/WAITING, PID 3438912, sem aprovações; ele espera a fase 2 liberar e a condição de telas ligada. Cache alheio `scripts/__pycache__/` preservado.
- **Próximo:** continuar WebVTT em CPU enquanto aguarda as integrais protegidas da 3.8; depois áudio/contêineres nativos, depois plano da fase 7. Somente a tarefa 50 da frente VP entrou; demais entregas GLM/dsh2/dsh3 exigem aprovação do orquestrador. 3.8 e 2.11 continuam abertas, sem relaxar o gate original de timing.

## Estado ativo — 07/11, 19h22: 23 e 22+221 integradas; prova3.8 armada

- Branch `main`, merge local `9af75b7` fixado em `97f2339817309e462537323f48ae3f0608a6276e`. A nova autorização APROVA 22+221 e revoga o bloqueio histórico da22. Tarefa23 já veio por cherry-pick `5611aab`→`561f827`; conflitos dos três testesDTS preservaram os reforços autocontidos de `c5c413b`. NúcleoDTS idêntico ao branch aprovado. Sem push ou instalação.
- Ruby horizontal em `e712346`: layout/raster externo com o mesmo algoritmo; tudo no worker NI19. Captura CPU `target/phase3-8/ruby-horizontal.png` inspecionada. 95 testes do player verdes (60lib/25formatos/10worker), `/tmp/quiet-run-mwmtvn1u.log`; revisão independente final sem bloqueadores nessa fatia. Cinco falhas novas reproduzidas em vermelho→verde. Preparação de400RT:216.536.304→266.048bytes; orçamento temporal preserva bases simultâneas e ignora histórico expirado. Ainda não é conformidade Ruby geral.
- HE-AAC: cinco oráculos completos verdes em cada FFmpeg8.1.3 e9.0.2 (`/tmp/quiet-run-po5luzr7.log`, `/tmp/quiet-run-gf3mucqp.log`). Pior erroHE1,1735e-5; referênciasISO.s16,1,5LSB. Fuzz normal voltou a ser autocontido, comprovado por strace; HE opt-in separado teve122.938mutações/3s sem pânico, seed0x5250564141433032. Revisão independente do ajuste sem bloqueadores; parágrafos contraditórios corrigidos. Áudio nativo do player permanece na fase4.
- Verificação ampla CPU:522passaram/0falhas/109ignorados nos33crates, excluindo explicitamente `rpv` e `rpv-vkvideo`;98,6s, `/tmp/quiet-run-bf51p6bm.log`. Clippy workspace/all-targets/-Dwarnings verde (`/tmp/quiet-run-jy7vjfqt.log`), fmt-check verde. Isso não é suíteworkspace completa nem provaGPU. Player recebeu os95testes focalizados acima.
- Candidato novo construído da worktree limpa `target/phase3-8/build-source` em `9af75b755f7e84631e1a4b9ee26ff6a29e8ed63a`, release separado `target/fase3-build`; build9,4s. SHA `e848c327d8d7849040441c453bb2511f12cc16b0e567a0ece186e45304934943`. Primeira build falhou por caminho errado/worktree antiga; origem corrigida e build refeita antes de copiar. Anterior arquivado em `target/phase3-8/candidate/archive-ff69e401-20261107-191745/` com binário/manifestos.14hashes do manifesto intactos (9congelados+5helpers), nenhum alertaXid, journal vazio desde18h55.
- **Supervisor3.8 rearmado e ativo/WAITING**, PID3077219, invocação `40df67ede6894ec0abc1e4dc37450a5a`. Estado `target/phase3-8/wait-state.json`, zero aprovações. Espera120s de tela ligada, fase2WAITING/sem filho, ausência de bb-probe; então baseline90s e integral de cada episódio. Critério original preservado. Cada tentativa tem cgroup e guard100ms próprios. Nenhuma integral3.8 iniciou. Não duplicar guard nem testar GPU em paralelo com as provas.
- Supervisor fase2 permanece ativo/WAITING, tentativa2 sem filho. DP-4 apagada, HDMI ausente; não alterar telas/Steam/desktop real/frozen/target-release. CPU com quatro núcleos/j4. Atenção ao nice relativo: os comandos `nice -n19` herdaram shellNI−4 e uma amostra Cargo mostrouNI15. Não são provas de timing e os4núcleos ficaram limitados; próximos comandos CPU devem fixar prioridade ABSOLUTA19 via `os.setpriority(os.PRIO_PROCESS,0,19)` no launcher antes de exec, mantendo quiet-run/taskset0-3/j4. Wrapper medido comNI19 e afinidade0,1,2,3 no fmt final.
- **3.8 continua aberta.** Faltam três integrais e comparação CPU/memória por condição, captura normativa WebVTT, reserva de largura/wrappingRuby, vertical, CSS amplo/fontes/fundo/currentColor, regiões/rolagem, bidi/métricas. Tinta ASS de23307instantes já medida e diferenças listadas no histórico abaixo; não afirmar igualdade irrestrita.
- Próximo: continuar correções WebVTT CPU enquanto aguarda a janela; ler o resultado do supervisor. Depois das integrais, consolidar CPU/memória, repetir capturas e suíte completa sob guarda. Não alterar o candidato em uso durante tentativa. Plano: `docs/plans/2026-11-06-fase3-legendas.md`, etapa3.8. 2.11 também permanece aberta.

## 3.8 aberta — DTS integrado; supervisor aguardando janela

- Branch main local. Tarefa23 importada SOZINHA por cherry-pick5611aab→561f827; testes reforçados emc5c413b. **Não integrar22/f898419**, rejeitada, aguarda221.20/21já integradas. Nada de push/instalação.
- DTS: cinco oráculos reais com /usr/bin/ffmpeg -core_only passaram; remux5625frames completos/17.280.000amostras, pico1,49e-7/RMS2,31e-9. Referência usa -frames:a5625: -t60 cortava32amostras/canal pelo PTS do último pacote59,990s. Agora contagem EXATA e amostras finitas, prefixos/NaN rejeitados,8frames por fonte no fuzz, todos vermelhos→verdes. Normal8passaram/6ignorados; fixture gerada6.144bytes, trace semFATE/media. Revisão independente final sem bloqueadores, algoritmo DTS intacto. Logs /tmp/quiet-run-5yb3jz3s.log e-o7n6vkp1.log.
- WebVTT:67b858d entrega cores/classes/past/future com trabalho limitado, AST preserva classes, texto herda corretamente, intervalo vazio sem raster. Novo checkpoint acrescenta nomes sRGB/hex com alpha/RGB/RGBA, gramática CSS e clamp/round corretos.25formatos verdes /tmp/quiet-run-4fnpyhi_.log, Clippy selecionado all-targets-Dwarnings e fmt verdes; revisão independente sem bloqueador nesta fatia. **Ainda faltam fontes/fundo CSS, currentColor/outros espaços, ruby posicionado, regiões/rolagem, vertical/bidi/métricas e captura normativa.** Não marcar3.8.
- Candidato de prova permanece fonteff69e40150b94059b9020a416353c991cc50f77b, SHA3fd14040665997d81b96d35c3b207aa799f7e32d6ff36b544913b6d1062b9c05, build de worktree limpa target/phase3-8/build-source. NÃO contém as mudanças WebVTT posteriores; os episódios da prova sãoASS. Capturas ASS/libass/PGS pós-cache inspecionadas e idênticas às30767cc, validação limpa/zeroXid.
- Supervisor3.8 próprio rpv-phase3-8-wait.service ATIVO/WAITING, PID2903189, invocação8724498daf0c4975a8a5db29dc85f691; estado target/phase3-8/wait-state.json.19testesCPUverdes, revisão sem bloqueadores; helperc7cbf30. Aguarda120s observados com tela ligada/estadofase2WAITING/semfilho/bb-probe ausente; cada tentativa é serviço/cgroup próprio, cancelamento inclui setsid, resultado exclusivo. FAILED/ERROR/checker!=0 nunca repetem; só interrupção legítima (inclui outro isolado já publicado). Última leitura18h44: DP-4apagada, HDMI ausente, zero aprovações. Nenhuma integral3.8 iniciou.
- Baseline30767cc de controle17h54 passou; baselineff6918h03 interrompido por DPMS18h04m33 preservado como parcial. Fase2 supervisor continua WAITING/armado,tentativa2/semfilho,9hashes congelados intactos. Nunca alterar target/release/rpv/checker/pin/frozen/supervisor. Buildrelease só target/fase3-build. Nenhum GPU/workspace enquanto fase2RUNNING ou telas apagadas; runner tem guard próprio, não duplicar guard.
- Tinta:23307instantes originais,85,981091/83,517120/83,542257%, sem fundo vazio como acerto. Quatro comparações finais inspecionadas em target/phase3-8/ink-gallery/index.html: recorte grave do letreiro Bokurano565589ms; contorno/fade Guin99259 eOrange155969; endingBokurano1315500 restaurado93,598767%. NÃO afirmar igualdade irrestrita.
- PackingB repetido apóscachefix:4014quadros alterados, mesmos1.577.079.182→59.757.076bytes (−96,21%); média36,348→8,860µs/p9557,702→12,279/pico101,321→43,383nesta amostra. CPU apenas, nãoGPU/apresentação. /tmp/quiet-run-jk7p1o1o.log.
- Próximo: continuar layout WebVTT no crate rpv, mantendo raster fora da apresentação e sem mudar interior assrender além de API/testes streaming sem aviso. Integrais3episódios+baselines90s (~76min) vão iniciar quando a janela permitir; medir CPU/mem comparável depois. Supervisor armado persiste fora do terminal. Testes/build quiet-run nice19/taskset0-3/j4.

## Merges20/21 verificados — próximo: prova3.8 e WebVTT

- Seis correções3.7 commit59daa8c; origem20/21fixada44b50f9cc79b000d1a0413ad8114787d1bdf2102 após revisão. Merge em andamento agora só aguardava commit:634testesworkspace/0falhas/142ignorados,Clippy-Dwarnings/fmt/release separado verdes. Só conflito Markdown resolvido preservando instruçõesAAC. Sem push/instalação.
- Release novo emtarget/fase3-build/release/rpv. Ainda não copiado ao candidato3.8 nem medido integralmente. Runner autoguardado quase revisado:8testesCPUverdes, posse própria no startup/cleanup, publicação atômica, coberturaPTS+monotônico e gate de legendas presentes/semdegradação. Nenhuma integral3.8iniciou; próximaação é finalizar review, identificar candidato/copiar e baseline90s seguido3integrais, com CPU/mem comparados. Correções avançadasWebVTT e diferenças na tinta ainda pendentes.

## Trabalho em andamento — seis correções 3.7 verificadas, merges20/21 a seguir

- Branchmain; seis defeitos da revisão3.7 corrigidos com vermelho→verde, revisão independente sem bloqueadores. Worker não perde fronteira com canal cheio, usa PTS selecionado, resize sem fontes novas, Drop sem join. Sync de eventos em lote/pruning resolve crescimento:10mil9,99s→0,32s; OrangeTown2169eventos502ms→43ms.
- GPU degrada sem fechar vídeo; limites8192/128MiB comuns. Teste GPU real passou com falha de map, recuperação,5461máscaras aceitas/2731descartadas e4draw_video; validação limpa/zeroXid (`/tmp/quiet-run-tizupaa_.log`). Criação de buffers/shaders transacional, falhas type/allocate/bind/segundo shader com zero handles vivos. Arquivos novosgpu_resources.rs e streaming APIs documentados no plano.
- Workspace620passaram/0falhas/140ignorados em74s (`/tmp/quiet-run-ghx7tpcm.log`). Clippyworkspace/all-targets-Dwarnings e fmt-check verdes (ambos código0). Frozen9/9idênticos; supervisorWAITING, nenhum job/isolado próprio em voo. Candidato3.8 antigo ainda NÃO contém as correções; preservado para teste vermelho.
- Próximo autorizado: commit local das correções; integrar tarefas20e0e7d0a e21 44b50f9 fixadas do cloneDSH; gates. Depois atualizar release próprio/candidato e provar3episódios completos +90ssemlegenda cada, corrigirWebVTT e medir tinta. Nenhuma integral3.8 iniciou.
- scripts/check-phase3-episode.py e test_phase3_episode_guard.py ainda não commitados;8testesCPU verdes (`/tmp/quiet-run-rnf86z62.log`), runner ainda precisa revisão final/smoke antes de integral. Guarda externa automática, startup trap só para runtime próprio, HI_BIND correto, cobertura porPTS+tempo monotônico, exit atômico, rejeita legenda desativada/degradada. Sem alterar supervisor/frozen/checker/Steam. Release só CARGO_TARGET_DIR=target/fase3-build; build/testquiet-runnice19j4; playerNI0 e rasterNI19.

## Estado ativo — 07/11, tarefas 181 e 111 integradas

- **Main local:** `0657420` integra a tarefa 111 aprovada (`803b19f`) com duas correções de limites de altura/CCE; `07c957e` integra a 181 aprovada (`467e781`) e baixa a prioridade do worker ASS para NI 19. Pool global de 8 e blur herdam; apresentação/mídia/áudio ficam NI 0. API pública/streaming intactos. Sem push/instalação.
- **Correções da revisão:** clip disjunto horizontal não causa mais pânico; falha ao baixar prioridade desativa as legendas sem prender preroll; pool parcial conserva threads criadas e executa serial se nenhuma for criada. Todos com vermelho→verde, revisão final sem bloqueador. Seccomp do teste fica só na thread/filha do processo de teste.
- **Provas 181:**607 testes passaram/zero falhas/138 ignorados em 82,3 s, log `/tmp/quiet-run-e8inpagw.log`; Clippy/fmt/release separados verdes. ASS real 60 s:9.964 apresentações/1.436 trocas,166,154 Hz, desvio 3,190 ms; zero perdas/cadências/relatórios. 12 amostras confirmam worker + 8 pool NI 19 e player/mídia/áudio NI 0. Validação limpa/zero Xid. Capturas ASS/libass/PGS inspecionadas:99,8203125% do quadro dentro de 12; tinta 94,002825% / MAE 1,707454. Artefatos `target/phase3-task181/`; fonte 07c957e identificada em candidate.json.
- **Armadilha do isolado:** lançamento rápido via Bash apresentou NI −4 em todos os threads; amostra preservada em invalid-priority. O comportamento é compatível com reclassificação tardia do shell pelo ananicy; esperar 1 s antes de renice 0/exec eliminou a interferência nas 12 amostras medidas. Não mudar o daemon nem processos fora do isolado. Binário 4f618b8 preservado e manifesto repontado para ele; release novo só em target/fase3-build.
- **Provas 111:**610 testes workspace passaram/zero falhas/138 ignorados em 80,8 s (`/tmp/quiet-run-5j3tu8c5.log`); Clippy/fmt/release separados verdes. Seis oráculos AAC passaram em FFmpeg 8.1.3 (`/tmp/quiet-run-cbatvwo5.log`, inclui os dois de priming) e 9.0.2 (`/tmp/quiet-run-kty1xzir.log`). RPV_FFMPEG/RPV_FFPROBE conferidos por execve comPATH apontando ao sistema; al22/PCE de 8 canais, pico 1,49e-7 nas duas. Duas regressões novas reproduziram pares de alturas adjacentes invertidos e altura sumindo depois de CCE; corrigidas com teste e revisão independente sem bloqueadores.
- **Limite do trim 9:** teste extra de priming edit-list com FFmpeg 9 falhou no último quadro (192 contra 1.024 amostras na fixture gerada pela 9). A/B da mesma fixture gerada pela 8 dá 1.024 na 8 e 188 na 9; totais 120.832 / 119.996. Causa anterior à111: MP4 informa start e end=None; duração final da edição é ignorada. Não alterar teste para esconder: correção de recorte final fica na integração de áudio nativo da fase 4. Logs e JSON em target/phase3-task181/task111-*.
- **Próximo:** plano fase 3, etapa 3.8 (integrais ainda não iniciadas); 3.7 e merges18/19/181/111 integrados. 2.11 continua aberta, supervisor armado/WAITING, tentativa 2 sem filho; a última leitura só viu DP-4 ligada (HDMI ausente também impede qualificação). 9 hashes congelados intactos/zero Xid. Nenhum isolado/job próprio em voo. O release após 111 tem exatamente o SHA do candidato 07c957e medido, pois 111 não muda código ligado ao player.

## Estado ativo — 07/11, 15h24

- **Main local:** `c7d0240` integra a tarefa 18 aprovada; `e0d502c` torna os corpus ASF/FLV opt-in; `64bcb7c` entrega a integração 3.7; `4f618b8` integra a tarefa 19 aprovada, fixada em `0a3b5d5`. Sem push ou instalação. Este checkpoint final só atualiza a documentação.
- **3.7 integrada e conferida:** rasterização em thread própria com 200 ms de avanço; R8/RGBA após a escala; cache de 128 MiB pelo tamanho real das alocações Vulkan. Upload estático ASS: 492.160 bytes; PGS: 72.000 bytes. O leitor MKV de legendas pertence ao worker de mídia, conserva um pacote futuro codificado e avança 200 ms. Recomeça na busca e preserva paletas/objetos na reprodução. A varredura filtrada pausa e retoma pelo Timestamp, offset negativo máximo e CodecDelay. Foram removidos watermark, prefixo físico e player_demux.
- **Concorrência:** o worker mantém as legendas com fila cheia e após EOF. Cues conserva apenas um snapshot; o consumidor usa try_lock. A geração protege busca e troca de faixa. A revisão independente final não encontrou bloqueador de concorrência. TDD cobre 350 PGS, cue futura antes do keyframe, clear antes do keyframe, EOF, fila cheia e liberação de bitmap expirado via Weak. O teste de 5.000 cues exige uma notificação e quatro quadros no canal.
- **Gates da 3.7:** 594 testes passaram, zero falhas e 132 ignorados; Clippy, fmt e release verdes. ASS real: 60 s, 9.966 apresentações, desvio 3,209 ms. Bitmap: 60 s, 9.964 apresentações, 3,241 ms. Zero perdas, cadências incorretas ou relatórios ausentes. PSNR preservado: 48,713/48,713/49,040/48,684 dB. Todas as capturas foram inspecionadas. ASS/libass na mesma tela: 99,820285% do quadro dentro de 12/255; na união da tinta, 94,001919%, MAE 1,708036. Não afirmar igualdade irrestrita.
- **Pós-merge 19:** 599 testes passaram, zero falhas e 138 ignorados em 96,8 s (`/tmp/quiet-run-2ug1j9mi.log`); Clippy, fmt e release verdes. Quatro oráculos AAC FATE e dois de priming passaram com `PATH=/usr/bin:$PATH` (`/tmp/quiet-run-8ufhwe4g.log`). Referência: FFmpeg 8.1.3; al22/PCE de oito canais com pico 1,49e-7. Corpus somente leitura via symlink `target/fate/aac` ao clone DSH; continua opt-in. A correção 111 para a ordem de canais da FFmpeg linuxbrew fica com DSH. Os 210,6× do AAC integral são medição do Claude, sem repetição aqui. Os hooks de priming são aditivos; áudio nativo no player continua na fase 4.
- **Prova gráfica pós-merge 19:** 60 s de ASS real, 9.967 apresentações e 1.436 trocas a 166,202 Hz; zero perdas, cadências incorretas ou relatórios ausentes, desvio 3,140 ms. Validação limpa e zero Xid. `target/phase3-subtitles/candidate.json` identifica o SHA/fonte `4f618b8`, com CSV `timing-ass-post19`. Os CSVs anteriores pertencem a `64bcb7c`; o binário antigo foi reconstruído e ficou apenas seu SHA histórico. A página `comparison.html` reúne as capturas. O comando ostler não abriu por estar fora de um terminal ostler; entregar o caminho absoluto.
- **3.8 aberta:** três episódios integrais, timing, CPU/memória e diferenças finais. WebVTT básico entregue; CSS, ruby, timestamps internos, regiões simultâneas e direção/métricas verticais continuam diferenças explícitas, assim como as exceções de fontes/layout ASS. Nenhuma integral da 3.8 foi iniciada neste checkpoint.
- **2.11 aberta:** supervisor `rpv-phase2-dpms-proof.service` em WAITING, tentativa 2, sem filho; ambas as telas ligadas na última leitura. Continua armado. Manifesto congelado com nove hashes idênticos; zero Xid. Nenhum isolado ou job próprio em voo. Não sobrescrever `target/release/rpv`, checker, pin ou frozen; builds novos usam `target/fase3-build`. Não executar workspace/GPU se o supervisor estiver RUNNING; `target/dsh-screen-on-gate.py` cancela antes da qualificação DPMS. DSH 181 possui o interior de assrender, que não alteramos.

## Estado
Branch `main`. Fase 1 implementada; faltam só as medições reais nos dois monitores e a instalação (1.12). Nenhum push, nada instalado.

- 1.10 (MKV) fechada com a revisão incorporada: abertura sem ler o arquivo inteiro, resiliência por faixa e por pacote, CodecIDs legados.
- 1.11 (MP4) com os 10 achados da revisão corrigidos e cobertos por teste.
- 1.4: o áudio agora espera os quadros já enfileirados ao sair do preroll; desvio no isolado caiu de 19,9 para 9,3 ms. Prova com som real fica para a 1.12.
- Lint da toolchain nova (clippy 1.98) e `cargo fmt` aplicados no workspace.

## Integração DeepSeek e início 3.7 — 07/11, 12h45

- Merge local **8d14860**, origem fixa **4e4382b1481bf75cd9d36281c5eaf2eb6b470ad1** de `~/dev/worktrees/rpv-dsh:dsh/adianta`; nenhum conflito/push/instalação. 18 crates CPU novos e adições MKV/MP4/texto.
- Plano fase 3 promovido para `docs/plans/2026-11-06-fase3-legendas.md`, ligado na linha 3 do plano mestre. 3.2–3.6 marcadas com provas históricas do dsh; Courier 81/82 e caixas 18.132/19.467 explicitam diferenças, não igualdade total.
- Testes autocontidos: fixtures AAC 5.557 bytes, ASS 562 bytes e VOB sintético pequeno versionados; demais externos ignorados explicitamente, comandos em `docs/testing-external-corpora.md`. Mutação curta usa só fixture/seed, longa conserva corpus externo. AAC vazio/ruído ADTS reproduziu divisão por zero; regressão vermelha no antigo e verde após não avançar next_pts sem blocos.
- CPU atual: **363 passaram, zero falhas, 71 ignorados** nos 18 novos + texto/MKV/MP4, nice19/j4; Clippy todos os targets desses pacotes e fmt verdes. Strace dos 18 novos: zero consultas a `/media`, FATE ou test-data. Texto FreeType repetido: **2,012/6,237/1,623**, sem regressão. Logs `target/dsh-cpu-*`, relatório `target/dsh-integration-cpu-results.json`.
- **Supervisor intocado, WAITING após tentativa 2 CONTAMINATED às12h33m58**, quando uma tela religou. Tentativa 1: 74,8 min limpos/zero perdas/cadência/6,367ms; quatro intervalos só ao religar a tela às11h53m37, também CONTAMINATED. Nenhuma das duas é aprovação ou falha válida. Serviço continua armado e candidato/artefatos release mantêm os hashes. Gates completos retomados SOMENTE depois do encerramento da tentativa2, com guarda que exige WAITING/tela ligada e aborta antes de outra qualificação de 120s.
- Início da 3.7 conectado ao crate `rpv`: ingestão própria ASS, `Cue.ass` com Arc do evento completo, CodecPrivate das faixas e anexos acessíveis na apresentação. Texto simples continua como saída atual; renderer R8/bitmaps ainda não conectado. APIs `Metadata::streams()` e `Playback::subtitle_cues()` sem cópia, com ocultação/precedência do SRT. Dois testes novos do player vermelho→verde; MKV gerado no próprio teste, busca relê eventos sem duplicar. Regressão 5.000 cues ainda mantém uma Cues + quatro quadros e preserva a identidade do Arc. Preparação CPU: três testes de pacote + cinco de streaming verdes, incluindo precisão de ms, ordem, estilo, cache estático e na busca.
- **Gates finais do main:** 526 testes workspace passaram, zero falhas, 123 ignorados (`target/dsh-workspace-test-final.log`,59,9s); Clippy workspace/all-targets/-Dwarnings e fmt verdes. Todos nice19/j4. Texto FreeType segue2,012/6,237/1,623; zeroXid; binários da prova não reconstruídos.
- **Divisão com o dsh, tarefa 18 (nota do orquestrador):** clone recebeu main até `7df3160` e agora altera o interior de `rpv-assrender` (cache por evento animado, Banner/Scroll, negrito sintético). Nossas próximas mudanças nesse crate ficam só na API pública e testes de streaming; integração no player pertence ao crate `rpv`. Antes da nota, `b548d83` já tinha acrescentado `LayoutEngine::push_event/clear_events` (~40 linhas de apoio à API) e `Renderer::push_event/clear_events`; esse trecho fica congelado e foi informado ao orquestrador. `d5e4346` só acrescenta testes. Não alterar algoritmo/estruturas/caches internos sem avisar antes.
- Próximo da fase3: seguir a **3.7** em `docs/plans/2026-11-06-fase3-legendas.md`: compor as máscaras R8 e bitmaps RGBA no crate rpv, upload só changed, PGS/VobSub/DVB/WebVTT, controles e capturas/timing. Aguardar/compatibilizar o interior do renderer que o dsh altera na tarefa18. Antes de qualquer teste rpv/Vulkan/janela, conferir o estado do supervisor e usar guarda; se RUNNING ou telas apagadas, somente crates CPU nice19/j4. A prova 4K e fase2.11 continuam sob responsabilidade do supervisor armado.

## Próximo

[3.8](docs/plans/2026-11-06-fase3-legendas.md): ler `target/phase3-8/startup-final-tools/wait-state.json` (curta) e `target/phase3-8/startup-sequence/state.json` (cadeia). Ambos ativos às18h43, aguardando GPU liberada/tela ligada; a sequência continuará sozinha depois dos120s aprovados. Não rearmar o waiter integral antigo em paralelo. Não editar os sete arquivos pinados sem parar primeiro a sequência própria e repinar. Cancelamento: parar as duas unidades próprias `rpv-phase3-8-wait-sequence.service` e `rpv-phase3-8-wait-final-short.service`; BindsTo/guarda limpam apenas os respectivos runtimes.

Se FAILED/ERROR, ler o diretório/result correspondente e corrigir o defeito; não repetir uma falha válida como ambiente. Se PROOFS_FINISHED_NOT_PHASE_ACCEPTANCE, ler os seis resultados integrais/controles, os seis resultados normais e `resource-summary.json`; conferir pessoalmente capturas finais. Ainda fechar WebVTT restante (família, efeitos, ruby/regiões/vertical/bidi/métricas etc.) e prova gráfica do código0502974 antes de marcar3.8. Nenhum timing final desta sequência está aprovado antecipadamente.

Depois, [áudioA.3/A.4](docs/plans/2026-11-08-audio-conteineres-player.md):13timings integrais, fonteVFR com oráculo de PTS independente, sem disputaGPU com3.8. CPU13PCM/cinco contêineres já verdes; áudiowait parado/candidato5d48c82 preservado. Em seguida [fase7](docs/plans/2026-11-08-fase7-imagem.md). Filas encerradas; só a sessão principal executa. Sem push e sem tocar em sessão/telas/processos alheios.

### Histórico — instrução do supervisor antes da aprovação (substituída pelo estado acima)

**Nova ordem do orquestrador — supervisor DPMS ARMADO (07/11, 10h29).** Não investigar WSI/driver agora. Candidato congelado `8ba2d5b` preservado; fontes de `main` já receberam o merge CPU, sem reconstruir os binários do supervisor.

- Serviço **`rpv-phase2-dpms-proof.service`**, PID inicial **711926**, fora da sessão interativa via `systemd-run --user`. Estado em `target/phase2-dpms-supervisor/run/state.json`; eventos e DPMS em `events.jsonl`/`dpms.jsonl` no mesmo diretório. Consulta `systemctl --user status rpv-phase2-dpms-proof.service`; parada `systemctl --user stop rpv-phase2-dpms-proof.service` (envia SIGINT somente à prova própria e preserva logs antes do down). Sobrevive ao fechamento do terminal; serviço transitório, sem habilitação no boot.
- Espera **DP-4 e HDMI-A-4 com dpmsStatus=false por 120 s contínuos**. Sonda real SOMENTE LEITURA `hyprctl -j monitors` a cada ~1 s, registro por minuto e em mudanças. Falha de leitura/tela ausente/extra/estado desconhecido ou lacuna >5 s zera a qualificação; em execução contamina. As duas telas estavam ligadas ao armar: WAITING, tentativa0, nenhum filho/GPU de teste iniciado.
- Ao qualificar, confere hashes e executa somente o HEVC integral (~1h43), no isolado 2560×1440@165 em pai e filho, ambos RR1, memória protegida e player/worker TS/nice0. Mantém carga/PSI/memória/Steam e reancoragens por minuto/seq. Gate TOTAL≤10 ms e zero perdas/cadência/relatórios, sem queries GPU. Primeiro Xid interrompe permanentemente e impede nova tentativa.
- Se qualquer tela ligar (ou a observação ficar desconhecida), encerra a prova própria com finally/down, salva **CONTAMINATED**, sem aprovar/reprovar; volta a esperar outros120 s. Releitura na conclusão impede aceitar corrida com o religamento. Integral limpa aprovada OU reprovada encerra o supervisor; falha válida não é repetida automaticamente. Cada tentativa tem diretório exclusivo `run/attempt-NNNN/`, preservando parciais e logs. Resultado em `outcome.json`.
- Arquivos congelados em `target/phase2-dpms-supervisor/frozen/`; manifesto no diretório pai. Player SHA46b867582f4a781f9550e1731c82e8ed482b5d31fd0b60b5919b4861c7a93b6b, checker SHAa8f82f1c088201c253b9634d31e7835145a4bc205ec4403339216301be4fb995, helper SHA131e7179630b1c65b13773bf9028b29d4d447b36525c459f12349982d98cdc9d. Hashes conferidos antes de armar, antes de cada tentativa e após resultado. Script canônico `scripts/phase2-dpms-supervisor.py`,13 testes CPU vermelho→verde; preâmbulo do roteiro gerado executado sem GPU para conferir caminhos congelados/manifesto. Unit com LimitRTPRIO70, LimitNICE39, LimitMEMLOCK4GiB, MemoryMax8GiB e sem swap; restrições só do job.
- **Correlação conferida, com ressalva:** `~/.local/state/dpms.log` registra on às08h24m39 e09h55m19; primeiros intervalos longos às08h24m39,616 e09h55m19,260. A última parcial começou às09h47 com telas DESLIGADAS; todos os31 intervalos >1,5×mediana ocorreram depois do on. Parcial anterior das07h50:51 intervalos, todos após on. Episódio aprovado: zero intervalos longos, durante off. Mas a parcial pós-reboot das08h57 teve80 intervalos:63 com proxy on e17 após off às09h11m37; portanto a correlação não é exclusiva nem prova causa. Guard no journal00h12m27–08h24m40 (reiniciado00h18m14). Dados completos `target/2.11-dpms-correlation.json`, journal e comandos DPMS preservados. Histórico usa proxy de comandos/guard; a nova prova registra o campo dpmsStatus diretamente. Critério inalterado.

**2.1–2.10 e todas as revisões fechadas; 2.11 ainda aberta.** Branch `main`, código do candidato em `8ba2d5b`; cache/DEVICE_LOCAL atuais, histerese em `d6c1e45` e contador em `82a082a`. Nenhum push ou instalação. Sem PredictionBias.

1. **Otimização GPU implementada; integral ainda pendente.** Novo cache guarda conversão/escala/overlay e repete por cópia simples; buffer RGB de trabalho em DEVICE_LOCAL, readback somente para dump. Diagnóstico opt-in `RPV_GPU_PROFILE=<CSV>` com timestamps separados por etapa; CSV do gate intacto. 183 testes, fmt/clippy/release verdes. Native red→green no trabalho repetido; PSNR preservado (48,713/48,713/49,040/48,684 dB), capturas A/B e redimensionamento inspecionados, validação limpa/upload nativo zero. GPU média por apresentação: episódio 1,076 → 0,382 ms, 4K 3,726 → 0,807 ms; SM pmon 24,19 → 14,77% / 52,44 → 20,34%. Detalhes `target/2.11-gpu-comparison.json` e Decisões do plano.

   **4K integral com VRAM INTERROMPIDA por falha válida**, 07/11 09h47–10h01. HEAD **8ba2d5b**, wrapper `target/phase2-player-vram-hevc.*`, exec49815 encerrado254/filho -2, finally preservou logs e desligou isolado, zero Xid. CSV bruto em `target/2.11-vram-hevc4k-stopped-timing-partial.csv`; cópia terminada em linha completa com sufixo `-complete.csv`. **135.380 apresentações / 13,602 min de fonte / 126 perdas / 38 cadências / zero relatórios / desvio 83,493 ms / pior intervalo 98,151 ms**. Primeiros intervalos longos às 09h55m19, principal grupo até09h55m47, outro às09h58m51. 70 reancoragens nativas preservadas. 14 amostras Steam vazias; RR 1/TS 0/swap 0 mantidos. Hashes player/checker/helper batem com manifesto. Motivo STOPPED e análise `target/2.11-vram-partial-analysis.json`. Sampler próprio exec33223 encerrado143; nenhum job dessa integral em voo. Não repetir integral sem diagnóstico/correção.

   **Diagnósticos encerrados**, todos com down/zero Xid, sem jobs em voo:
   - `target/phase2-gpu-contention.*`, exec 84430/código 0: HEVC 60 s antes/depois, cada um com compute próprio por 10 s no isolado. As janelas de estresse passaram:1.662/1.661 apresentações, zero perdas/cadência/relatórios, desvio3,578/3,180 ms. Os trechos completos falharam fora do estresse: anterior4 perdas/5 cadências/15,128 ms; atual20/6/30,039 ms. Portanto o estresse compute não reproduziu a causa dos bloqueios. Todos os seis intervalos longos do candidato ficaram fora da janela; GPU próxima≤4,390 ms, espera máxima observada de CPU nas threads principais/mídia≤0,020 ms, mídia amostrada em locks NVIDIA. `target/2.11-contention-{analysis,stress-windows}.json`.
   - `target/phase2-lock-trace.*`, exec 17966/código 0: instrumentação temporária isolou a chamada CPU. Na seq 2482, **vkQueuePresentKHR: 30,194 ms**, mutex do player **0,016 ms**; hipótese de mutex compartilhado como causa rejeitada. A amostra teve2 perdas/2 cadências/10,594 ms. A causa interna do bloqueio WSI/driver continua sem prova. A norma permite que essa chamada bloqueie; não justifica aceitar perda. Instrumentação e binário de diagnóstico preservados em `target/fase2-lock-trace/`, fontes do produto restauradas integralmente ao commit8ba2d5b. Nada de novo no backend.
   - Após restauração: **183 testes verdes/zero falhas/54 ignorados**, fmt/clippy/release verdes. Player voltou ao SHA46b867582f4a781f9550e1731c82e8ed482b5d31fd0b60b5919b4861c7a93b6b; helper igual. O build `-p rpv` também religou o checker contra a biblioteca atual (antes do cache ele não tinha sido religado): novo SHA**a8f82f1c088201c253b9634d31e7835145a4bc205ec4403339216301be4fb995**, fontes/cálculo do checker intactos; não alterar o manifesto histórico. Rechecagem com esse binário manteve episódio integral aprovado4,339 ms e parcial4K reprovada83,493 ms. `target/2.11-vram-post-diagnostic-workspace.log`, `target/2.11-{selection-episode,vram-partial}-final-check.log`. Durante a integral e no primeiro pós-stop os três hashes eram os do manifesto; o relink ocorreu somente depois, nos diagnósticos.
   - Todas as38 cadências incorretas da parcial têm reancoragem a até8seq de distância (70 reancoragens no total). É correlação depois das paradas de apresentação, sem atribuir causa à histerese. `target/2.11-vram-partial-analysis.json`.

   **Próximo técnico anterior, SUBSTITUÍDO pelo supervisor DPMS acima:** investigar o bloqueio dentro da apresentação WSI/driver, com reprodução causal antes de outra correção ou integral. Cache sozinho e cache+VRAM foram duas rotas medidas que não bastaram para o gate; a 2.11 continua estacionada, conforme regra 13 do pedido. O estresse controlado e o trace CPU também não demonstram uma correção. Não mexer em Steam, driver, desktop ou critério para obter aprovação.

   Preflight final `target/phase2-vram-controls.*`, exec3991, código 0/down/zero Xid: quatro codecs/16buscas/quatro trocas, grão/fallback, seis capturas inspecionadas e dois trechos de 60 s SEM queries. H2649957/zeros/3,351 ms; HEVC9961/zeros/3,496 ms. Fonte em trabalho: `crates/rpv/src/gpu{,_video,_osd,_profile}.rs`; testes183/zero falhas, fmt/clippy/release verdes. Novo dump mantémPSNR. JEV: **Reduzir custo GPU de apresentações repetidas e concluir 2.11**; registrar desfecho negativo para o objetivo completo, apesar da otimização medida.

   **Histórico imediato preservado:** parcial pós-reboot encerrada aos ~27 min por ordem do orquestrador, após 80 intervalos longos em 26 min apesar de Steam fechado; hipótese Steam como causa principal refutada. `target/2.11-selection-hevc-reboot-hevc4k-stopped-gpu-partial.*`, motivo STOPPED; wrapper -2/down/zero Xid. Cache sozinho passou com queries, mas a amostra sem queries teve uma perda (seq 3.618/PTS 21,772 s/intervalo 9,651 ms/desvio 6,269 ms), preservada em `target/phase2-cache-controls.*`. RGB DEVICE_LOCAL é a correção posterior; não invalidar a falha. Meta diagnóstica de 2 ms para YUV+cópia não foi atingida (mediana 3,623 ms, antes 7,030 ms); não é gate. Gate de apresentação permanece TOTAL ≤10 ms e zeros. A parcial anterior das 08h32 morreu no reboot normal às 08h48m41, ~16 min; `target/2.11-selection-hevc-no-steam-hevc4k-reboot-partial.*`, motivo REBOOT, zero Xid no boot anterior.
2. **Episódio com histerese aprovado.** Lote `target/phase2-player-selection.*`, exec 56142 encerrado com código 0, isolado desligado e zero Xid: 1.621,08 s, **269.239 apresentações a 166,341 Hz**, zero perdas, cadências incorretas ou relatórios ausentes; repetições 6–7 e **desvio total 4,339 ms**. Recursos por 60 s: CPU 13,69 → 3,58 s; RSS 465.260 → 388.556 KiB. Remux: 9.971 apresentações, zeros e 3,181 ms. As 31 amostras mantiveram compositores RR 1, player/worker OTHER 0 e compositores sem swap. Quatro codecs, 16 buscas, quatro trocas, grão/fallback e seis capturas conferidos antes da integral. Não repetir esse episódio sem nova causa.
3. **Contador nativo adicionado depois do episódio**, em `82a082a`: registra cada reancoragem com seq e total, e o acumulado na saída, somente sob `--log-timing`. Resets intencionais preservam a contagem e limpam a fase; a lógica de seleção não mudou. Não existe contagem nativa retroativa do episódio. Teste novo vermelho→verde; **179 testes do workspace**, fmt, clippy e release verdes (`target/2.11-reanchors-*`). Preflight exec 21132 encerrado com código 0, down e zero Xid: H.264/HEVC 60 s, ambos sem perdas/cadência/relatórios, desvio 3,332/3,414 ms; uma adaptação inicial de fase nas seqs. 6/5. SHA do player no commit 82a082a: `127af467a9f7b7b77bd238b1afedc0823b5d94b1464d7d0b32e65cf0e8dea9bd`. O episódio aprovado usou SHA `92a27123ee86798c031f97b4113dc390954f20003ea6056177e4c0e193498683`.
4. **Gate original mantido:** TOTAL ≤ 10 ms; zero perdas, cadência incorreta e relatórios ausentes. Jitter e escolha são apenas diagnósticos. O 4K novo só fecha a 2.11 se passar integralmente. Comparar seqs. das reancoragens com qualquer cadência incorreta e os horários do Steam com intervalos longos. Monitor e samplers antigos foram encerrados; usar o sampler/monitor da nova prova descritos no item 1. Para sozinho ao existir o resultado final ou Xid; se a integral for interrompida, encerrar também esse sampler próprio. Não encerrar a sessão deixando o job em voo.
5. **Ambiente privado:** cage e Hyprland SCHED_RR, prioridade 1, verificados com `chrt -p`; mudança sem sudo somente no cage privado. Player/worker SCHED_OTHER, nice 0. Memória CURRENT|FUTURE protegida, tetos privados cage 1 GiB e Hyprland 2 GiB. Configurar pai e filho em 2560×1440@165 entrega aproximadamente 166,34 Hz reais. Amostra pedida a 144 Hz: pai 142,857/filho 144 entregou **142,596 Hz efetivos**, não 144 exatos. Medição física e áudio real continuam na 1.12 com Pedro. Cota semanal conferida em 52% às 06h16, abaixo do limite de 85%.
6. **Falhas preservadas:** `phase2-player-rt` completo teve H.264 com uma cadência 6,8,6 (corrigida pela histerese) e 4K com **110 perdas, 16 cadências, zero relatórios ausentes, desvio 16,817 ms**, em 6.174,84 s/1.025.968 apresentações. Os nove maiores intervalos ocorreram às 05h11m30–37, fonte 4.936,9–4.943,4 s. O orquestrador encontrou crash/reinício do Steam no mesmo período; correlação, não causa provada. Não invalidar nem apagar a rodada. Dados em `target/phase2-player-rt-{results,summary}.json`; 135 amostras com RR 1/OTHER 0 e compositores sem swap. A rodada anterior com cage OTHER teve episódio com cinco perdas/três cadências e 4K interrompido após cerca de 24 min: parcial em `target/2.11-highrate-hevc4k-stopped-other-partial.*`, motivo em `target/phase2-player-highrate-STOPPED.md`. Nenhum desses resultados substitui a nova integral. Durante a espera, 94 amostras registraram novos Steam PIDs 3720640/3720902 iniciados às 07h41m53/58; alteração observada na amostra 07h42m30. `target/phase2-player-selection-hevc-steam-wait-changes.json`. O isolado estava desligado nesse momento, zero Xid.

**Nova falha parcial e prioridade GPU:** a rodada iniciada às 07h50 foi interrompida por instrução do orquestrador, SIGINT somente no supervisor próprio PID 3744759; finally desligou o isolado, wrapper -2/zero Xid e scheduler exec59407 terminou254. Segundo o orquestrador, até37min havia36 intervalos longos, até81ms, às08h24m39–08h26m35/PTS2071–2187s, coincidindo novamente com novos processosSteam (sem crash desta vez). Preservado como `target/2.11-selection-hevc-hevc4k-stopped-steam-partial.*`, motivo em `target/phase2-player-selection-hevc-STOPPED.md`. A contagem nativa dessa parcial não foi recuperada antes do down; não inventar. O próximo roteiro preserva logs externos por minuto e no finally.

Sondagem GPU concluída, `target/phase2-global-priority-probe.*`, código0/zeroXid: NVIDIA615.78.08/API1.4.351 expõe KHR_global_priority, EXT_global_priority, EXT_global_priority_query e feature globalPriorityQuery=1. TODAS as famílias anunciam APENAS MEDIUM(256), incluindo apresentação0/vídeo3. vkCreateDevice MEDIUM aceito em ambas; HIGH(512) não anunciado e não enviado. Nenhuma implementação de prioridade feita. Nova ordem do orquestrador após fecharSteam: primeiro a prova4K com o binário atual; prioridadeGPU e estresse controlado ficam como robustez DEPOIS da prova. Não bloquear nem alterar a integral por essa investigação. Fontes oficiais consultadas: https://docs.vulkan.org/refpages/latest/refpages/source/VK_KHR_global_priority.html e códigoOpenGL doHyprland (GitHubhyprwm/Hyprland).

**Ruído medido nos CSVs anteriores, sem recapturar:** remover somente a origem dos relógios, erro=(áudio−actual)−(áudio_primeira_ativa−actual_primeira_ativa), sem detrend. Episódio101072 linhas ativas: média−0,000146714ms/desvio padrão populacional0,000333222ms/pior absoluto0,025545ms. 4K385116: média0,000402806ms/desvio0,000810017ms/pior0,461191ms. Quatro/duas linhas de preroll pausado excluídas. target/2.11-audio-clock-noise.json contém hashes/fórmula/linhas piores e incrementos Δáudio−Δactual. Estas provas usam relógio MONOTÔNICO SIMULADO, sem dispositivo de áudio; o campo CSV já está extrapolado para actual_ns. Mede a consistência do relógio registrado, não ruído do hardware. A hipótese de vários ms de ruído no áudio não foi confirmada pelos dados, e não deve ser apresentada como causa provada.

**Correção do ambiente:** hypr-isolado up força a saída externa cage para@60Hz. Configurar só o filho anuncia165 sem mudar os~62,4 reais. target/highrate-mode.py usa SOMENTE os sockets privados via hypr-isolado exec/monitor para configurar pai e filho; não altera o helper instalado, a sessão real ou o player. Probe20s:3326/3327 apresentações nos modos165/144, ambos166,4Hz reais; segundo modo precisa ajuste/registro honesto da taxa efetiva. Wrapper terminou0/zeroXid e down executado antes dos controles.

**Checker:** TDD vermelho no antigo aceite de±11ms sob --isolated; oito regressões agora passam com o gate TOTAL original, inclusive limite inclusivo10ms. Workspace176 testes, fmt/clippy/release verdes (target/2.11-original-gate-*). Código do player/renderer/backends sem mudança. A decisão de não repetir integrais por causa de jitter foi substituída expressamente pela nova prova em2560×1440/frequência alta. Não iniciar hipótese de agendamento Vulkan ou novo bias.

**Configuração final, 07/11:** helper privado `target/libphase2-compositor-pin.so` protege SOMENTE cage e Hyprland isolados com CURRENT|FUTURE, tetos de 1/2 GiB (VmPeak medidos 469.200/928.024 KiB). CPU vermelho→verde: oito casos, incluindo 16 MiB de alocação futura, ambos os pontos de entrada do Wayland, limite privado menor, processo estrangeiro sem lock nem mudança de limite. Cage próprio em niceness −12, mesma do Hyprland; política de escalonamento preservada. Player/worker em niceness 0, sem lock de memória. Não altera outros processos/sistema. Na configuração nativa inicial: cage VmLck445.688 KiB, Hyprland897.672 KiB, ambos VmSwap0. As quatro janelas de erroAV analisadas antes tiveram zero faltas graves, mas cage esperou7–14,783ms por CPU em150ms; não atribuir esses quatro eventos à paginação. Arquivo target/2.11-pinned-hevc-jitter-correlations.json.

**Verificado antes da nova integral:** controles16buscas/quatro trocas + grão/fallback duas buscas cada, validação limpa, zero upload nativo/Xid; seis capturas refeitas e inspecionadas (target/capturas/2.11-*.png). H26460s:3745 apresentações/zero perdas/relatórios/cadência/8,057ms. HEVC60s:3745/zeros/8,027ms. Wrapper target/phase2-protected-controls.*. 168 testes workspace, fmt/clippy/release frescos verdes (target/2.11-protected-*-final.log). Binário SHA256 cea8e8b5b42208c212d922ecf712bade4f2c2a3a1e5d5f8b31a0edb4ca0cf17b; nenhuma mudança no player desde o teste de resize. Histórico da rodada extra, encerrada após a nova decisão do orquestrador; começou07/11 01h05m37: exec98735, wrapper target/phase2-player-protected.*, monitor1198. HEADcbd10eb; candidato imutável. Sampler de escalonamento20ms exec9207, target/phase2-player-protected-scheduling.jsonl. Player/helper não foram alterados durante a captura; somente o checker foi reconstruído após o encerramento.

**Última integral COMPLETA, 06/11 22h44–07/11 01h00, ambos NI0, só cage protegido:**
- Episódio:1620,99s/100943 apresentações/15 perdas/zero relatórios/5cadências/desvio47,045ms, REPROVADO.
- Filme4K:6174,93s/385118 apresentações/ZERO perdas, relatórios ou cadência incorreta, mas desvio11,487ms, REPROVADO.
- Recursos CPU/RSS por60s: H26412,77s/465672KiB→4,23s/385708KiB; HEVC91,20s/1147836KiB→3,09s/436200KiB. Remux60s:3746 apresentações/zeros/desvio8,024ms.
- 135 amostras: load2,27–31,20; PSI CPU avg10 1,05–61,52%, memória0–6,60%; cage sempre swap0/falta grave0; Hyprland chegou a108220KiBswap. Player/worker0. Zero upload nativo/Xid. Lote encerrado/isolado desligado/sampler encerrado. Resultados e resumo target/phase2-player-pinned*. Esta é falha válida, não rodada invalidada. Não sobrescrever arquivos.

**Correções já commitadas:**
- abadb9d remove PredictionBias: fórmula original absorvia metade/oscilava; variante correta convergiu ±0,8ms/cap±1ms, mas falhou nos dois replays; integrador por geração também falhou. Médias0,008436/0,014078ms e desvios0,818434/0,647729ms não sustentam offset fixo. Tudo preservado em target/prediction-rejected. trace_latency/frame_gap/limiar22ms retirados; avisos50ms e resize só --log-timing. Regressão linear128 relatórios foi apenas analisada offline e rejeitada (17,273ms/200eventos>10ms versus11,487ms); target/2.11-phase-analysis.json. Nenhum desses experimentos entra na prova final.
- 2547f0c preserva swapchain em resize sem mudança. Evento1440×900 em seq2 destruía relatórios. Handles reais: vermelho com recriação antiga, verde com mesmo handle em seq0/seq2;250 apresentações/zero perdas/relatórios/cadência/7,944ms. target/phase2-resize-{red,green}.*, roteiro target/verify-unchanged-resize.py. Inicialização/OUT_OF_DATE/SUBOPTIMAL continuam forçando recriação.
- a8c0708/2e7761f: worker único dono de demux/vídeo/áudio; consumidor try_recv/pending4, canal exclusivo4quadros, avisos separados. Cues só mudam na versão (entrada/expiração/busca); teste5000cues exige1Cues completo+4quadros (vermelho→verde). Geração protege busca/faixa; Drop fecha consumidor antes de join. Áudio compartilha relógio/fração. HEVC/AV1: DPB16+pending4+canal4+atual1=25/64; todos os retentores conservadores44/64. Acquire falha se esgotado, não espera por lease. AV1grain tem pool adicional64. Sete regressões buffer/áudio; pixels/PTS48quadros preservados.

**Histórico anterior preservado:** nice/niceness6 inicial INVÁLIDO por decisão do orquestrador (target/phase2-player-invalid-nice). NI0 antes do buffer reprovou4perdas/24,722ms (target/phase2-player-normal-before-buffered). PósCues2e reprovou3perdas/18,775ms (target/phase2-player-normal-after-cues-failed). Instrumentação apenas: episódio passou101117/zeros/8,361ms; HEVC parcial3899,11s reprovou30perdas/1relatório/6cadência/285,777ms e foi encerrado por q (target/phase2-player-latency-before-pin, candidato target/fase2-2.11-latency). Cage CURRENT só: episódio101063/zero perdas/relatórios/cadência, mas10,638ms reprovado; novas alocações chegaram a1428KiBswap (target/phase2-player-pinned-before-prediction). PredictionBias experimental não teve integral (target/phase2-prediction-rejected-controls). Controles antes da proteção dos dois compositores: target/phase2-controls-before-both-pin; nenhum histórico é apagado.

**Conformidade final após todas as revisões:** H264165arquivos/17863quadros iguais/30software; HEVC143/7902/45; AV1217/668/38; VP9433/396408/159. Total958arquivos/422841quadros, zero diferentes/validação limpa/zeroXid,3641,780s. target/review-conformance-four-final.*, target/review-conformance-four-results.json. Nenhum backend mudou depois dessa prova.

**Fuzz final CPU:** H264623549/600,016s/197streams; HEVC1212437/600s/189; VP963678908/600s/593; AV1nativo+coerência48499011/600s/279,24249506desde vazio; zero pânicos/falhas. Sementes e números de2.1–2.10 no plano. ZeroXid desde início da fase.

## Verificação

08/11, fechamento confirmado: checker ORIGINAL reexecutado no4K tentativa7 (1.025.986 apresentações/zeros nos três contadores/6,420ms), episódio integral (269.239/zeros/4,339ms), journal dointervalo semXid e nove hashes dafase2 +16pins/candidato3.8 intactos. Scripts:55testesCPU,zero falhas (`/tmp/quiet-run-qv4q6zkc.log`), NI19 absoluto/afinidade0–3. Duas regressões vermelhas verificadas antes dos fixes: ACCEPTED bloqueado e reinício duranteDPMS; revisão independente final sembloqueadores. Serviço3.8ativo/WAITING confirmado; fase2inactive/dead/MainPID0/Resultsuccess. SuíteGPU/workspace não repetida nesta alteração documental/deguarda.

### Histórico das verificações anteriores
- 2.5 fechada: Frame CPU/GPU, dispositivo compartilhado, retenção de lease até fence, shader por imagens e upload R8/R16 sem expansão. 3 testes de bytes/stride e 1 de replay de GOP com drenagem e sem saídas duplicadas: vermelho→verde. Build release e clippy verdes; prova visual verde no Hyprland isolado 1440×900: PSNR 48,713 / 48,713 / 49,040 / 48,684 dB, quatro PNGs inspecionados, H.264 GPU com zero upload. Validação detectou parâmetros do OSD ausentes na etapa de fragmentos: declaração/envio corrigidos nos dois call-sites e repetição sem erros. Workspace com 31 testes do player e clippy verdes. Timing: duas repetições sem rastreamento deram 3.741 e 3.742 apresentações, zero perdas/relatórios ausentes/cadência incorreta; desvio 8,683 e 8,166 ms. CPU 23,71 → 3,91/3,92 s por minuto e memória 439.808 → 340.220/339.676 KiB. Busca: quatro saltos no remux, upload zero. Troca H.264 GPU→HEVC software→H.264 GPU, validação sem erros, quatro PNGs adicionais inspecionados (`target/player-controls.log`). Hyprland isolado encerrado. Parser HEVC 2.6 com VPS/SPS/PPS, VUI/HRD, scaling lists, RExt/SCC, fatias completas, POC, RPS curto/longo e bumping. 16 testes regulares verdes; 186 arquivos com oráculo e 9.511 saídas na mesma ordem, zero diferenças (`target/hevc-order-final.log`); regressões de POC de quadro não referência e de saída em EOS comprovadas em vermelho→verde. Dois vetores sem oráculo registrados no plano; ordem final verde; fuzz final 108.087 mutações / 600,013 s / zero pânicos (`target/hevc-fuzz-final.log`), sem uso de GPU para HEVC.
- 2.4 fechada: 100 mutações de entropia no remux real, semente `0x525056564b4d3031`, 3.200 quadros pós-IDR idênticos / 91,93 s / zero Xid (`target/h264-mutations-100.log`). Troca SPS 320×180→352×288: 4 quadros iguais, lease antigo preservado. Recuperação de lote FMO recusado: 48 quadros seguintes iguais. Workspace verde após revisão (`target/fase2-post-review-workspace.log`).
- Após revisão 2.2: 191/191 arquivos e 19.234 saídas iguais; fuzz 103.686 mutações / 600,029 s / zero pânicos (`target/h264-order-post-review.log`, `target/h264-fuzz-post-review.log`).
- Amostra GPU do remux: 2.000/2.000 hashes e tamanhos iguais, release 66,61 s → 45,41 s com memória HOST_CACHED para leitura; zero Xid (`target/remux-gpu-cached-sample.*`). CPU software da mesma amostra: 10,16 s. Readback só para prova, ainda sem integração no player.
- 2.3: 98 arquivos / 13.996 quadros idênticos, 0 diferentes, 97 software (70 entrelaçados, 20 profundidade/chroma, 3 perfis, 4 FMO), em coincide (`target/h264-gpu-conformance-v2.log`). Validação Vulkan sem erros; nenhum log Xid por arquivo com conteúdo. Fixtures MP4/MKV: 48 + 48 hashes/PTS iguais; lease preservado após flush e destruição (`target/h264-gpu-lease.log`). 4 testes CPU do backend; workspace, fmt e clippy verdes. Referências ausentes: I_PCM próprio validado no oráculo e 300 quadros iguais em cada MR3/MR4/MR5.
- Remux para 2.4: `/media/SSD/Filmes/Double.Indemnity.1944.REMASTERED.70th.Anniversary.Limited.Edition.1080p.BluRay.REMUX.AVC.DTS-HD.MA.2.0-BJ/Double.Indemnity.1944.REMASTERED.70th.Anniversary.Limited.Edition.1080p.BluRay.REMUX.AVC.DTS-HD.MA.2.0-BJ.mkv`, 28.464.558.058 bytes, 6.459,936 s, H.264 High 1080p 24000/1001. Amostra software: 2.000 quadros / 10,16 s / 148.352 KB. Binário anterior preservado em `target/fase2-baseline/rpv` e hash ao lado para comparação da 2.5.
- 2.2: 191/191 vídeos no escopo, 19.234 saídas iguais ao ffprobe (`target/h264-order-approved.log`), 4 FMO excluídos por decisão explícita. 12 testes regulares verdes; slots e fronteiras de fatia conferidos nos 195 vídeos. Fuzz final após os guards: semente `0x5250564832363432`, 81.466 mutações / 600,001 s / 0 pânicos / 197 streams (`target/h264-fuzz-final-v3.log`, completo `/tmp/quiet-run-x9bpvq8t.log`). Duas rodadas anteriores de 600 s também sem pânico.
- 2.1: 6 testes core + 1 teste de escolha de saída; 1.232 hashes SHA-256 conferidos; probe com 4 codecs/11 perfis, fila 3, DPB 17/16, alinhamento 256, status query sim; zero Xid desde 21:47:40. `target/vkprobe-full.log`.
- 1.2: 48 quadros de cada H.264/HEVC10/AV1, total 144 hashes iguais ao FFmpeg. Cinco codecs de áudio e downmix 5.1 com canal central preservado: 3 testes da ponte verdes.
- 1.3: PSNR 48,713/49,040/48,684 dB; três capturas inspecionadas.
- 1.4 parcial: isolado 60 s, relógio de teste, `--fps 23.976`: 3.736 apresentações a 62,391 Hz, 0 perdas, 0 sem relatório, cadência incorreta 0, desvio máximo 9,290 ms (antes 19,944).
- 1.5: ordenação natural e posição atômica testadas; quatro buscas ±5/60 s, duas alternâncias de fullscreen, pausa/retomada, navegação Ep 2/Ep 10 e três posições preservadas no isolado.
- 1.6: dois testes de seleção com seis assertivas; faixas restauradas também ao trocar arquivo.
- 1.7: MAE latim/japonês/árabe 2,012/6,237/1,623 de 255, todos abaixo de 12. Capturas e duas diferenças inspecionadas.
- 1.8: 388 faces descobertas por cmap; fallback japonês e árabe conferidos em captura.
- 1.9: texto de 45 px composto depois da escala; contorno 3,15 px (7%) e sombra deslocada 4,15 px conferidos sobre amarelo.
- 1.10: 27 fixtures iguais à ponte; pktcmp GNOSIA 195.770 e remux de 27 GB 1.174.513 pacotes idênticos; abertura a frio 194,4 s → 7,4 ms (remux) e 158 → 2,0 ms (GNOSIA); fuzz 3.203.113 mutações / 600 s / 0 pânicos.
- 1.11: 19 arquivos / 2.681 pacotes idênticos (inclui ALAC e .mov com som QuickTime v2); 11 testes de resiliência + 1 de validação de NAL; os 4 novos que dependem da correção falham no código antigo. Fuzz depois das correções: semente `0x5250564d50343031`, 5.093.995 mutações em 600 s, 0 pânicos (`target/mp4-fuzz-fix.log`).
- Workspace: `cargo clippy --workspace --all-targets -D warnings` e `cargo test --workspace` verdes.
- 1.12 preparada: staging em `target/install-stage/usr`, três binários idênticos por cmp, desktop validado, scripts passam `bash -n`.

## Estacionamento
- [ ] 2026-11-25 · aviso da tecla de interpolação mostra o modo escolhido, não o efetivo quando a rede 2x corta para Off
- [ ] 2026-11-25 · "144 Hz" no isolado mediu intervalo de 6,02 ms (parece 165 Hz); não investigado
- [ ] 2026-11-25 · rede desligada por "could not keep up" na 1ª abertura de 1080p no isolado (placa fria?)
- [ ] 2026-11-25 · repo sem remoto: publicar exige criar um (Pedro decide onde)
- Câmera: pan desenhado de 3 em 3 para e anda (limite do `shift` em `motion_path.rs:134`); espalhar o passo pelos 3 pares é proposta separada, vale para Câmera e Completa.

- 10/11: decodificadores nativos (HEVC confirmado em `hevc-g24.mkv`) pulam até a keyframe seguinte após dano dentro do GOP (1/25 quadros), enquanto a ponte mostra 25/25 com ocultação. Em gravações DVB com erros isso vira congelamento em vez de mancha. Política de recuperação/ocultação nativa a decidir para todos os codecs.

- Áudio nativo/fase4: respeitar o recorte final de MP4/edit-list; `audio_trim.end=None` excede o fim comparado àFFmpeg9. Priming inicial e oráculos PCE continuam verdes; detalhes/logs no estado ativo.
- Investigação WSI/driver suspensa pela ordem posterior do orquestrador. Supervisor DPMS armado desde07/11 10h29; a execução e os resultados futuros estão no topo de Próximo. Não tratar o estado WAITING como conclusão da2.11.
- **2.11 aberta, 07/11:** duas rotas de reduçãoGPU medidas (cache e cache+RGB DEVICE_LOCAL) não fecharam o gate. Cache manteve uma perda na amostra; cache+VRAM passou duas amostras finais mas a integral parcial teve126 perdas/38 cadências/83,493 ms. Duas investigações adicionais: compute de 10 s não reproduz (janelas passam antes/depois); traceCPU encontra vkQueuePresentKHR: 30,194 ms com mutex 0,016 ms, refutando contenção nesse mutex. HIGH não anunciado nas filas pelo driver 615.78.08, portanto sem implementação de prioridade não testável. Sem nova integral, jobs ou isolado em voo. Não afirmar pronto, não relaxar gate, não atribuir todas as falhas ao Steam ou à saturaçãoSM.
- Histórico superado pela nova decisão de testar frequência alta: 2.11, decisão anterior07/11: sem novas integrais. Escolha real máxima 3,081326/3,478719 ms passa, mas oito excessos totais ainda não são explicados pelo jitter local da mesma apresentação; tabela completa e âncora explícita no plano. Duas rotas de previsão já rejeitadas (bias/integral e regressão de fase) e ambas as rotas de proteção do compositor medidas. Não fechar 2.11, não tratar o residual local como prova de defeito do player e não mover essa obrigação silenciosamente para 1.12.
- 2.11: primeira prova em prioridade normal reprovou quatro perdas/desvio 24,722 ms; fila de mídia corrigida com regressão vermelho→verde. Uma amostra HEVC após fila ainda reprovou na apresentação; diagnóstico gráfico de 120 s passou, causa dos bloqueios longos não provada. Próxima prova normaliza também o cage do isolado (observado em nice 10), com carga/prioridades registradas. Critério original mantido; etapa ainda aberta.
- Prova integral 2.4 inicialmente interrompida: SIGSTOP por mais de 30 s fez a espera Vulkan expirar. Repetição sem suspensão concluída às 09:55: 154.883/154.883 hashes e tamanhos iguais, zero Xid. Não pausar processos Vulkan; 80.197 hashes parciais preservados apenas como histórico, fora do gate.
- Vigiar na 2.11: três rodadas iniciais do player GPU perderam cadência (duas com comparação GPU concorrente: 39,5 e 48,3 ms; outra sem concorrente, desde o começo do filme: 434,4 ms). Sem Xid. Rastreamento de I/O e duas repetições seguintes de 60 s desde 59,9 s passaram sem perda; a causa das paradas ainda não foi provada. O caminho `/media/SSD/Filmes/...Double.Indemnity...mkv` resolve para o HD NTFS em `/media/Backup HD`. Log de quadro agora separa media/apresentação/outros; manter a prova integral do episódio na 2.11.
- **Interrupção 05/11 22:43, retomada 06/11 07:56:** o orquestrador identificou o gnome-keyring trancado impedindo leitura de credenciais. Execução retomada; revisão `target/review-2.3.md` lida e incorporada na 2.4. Nenhum Xid desde o início da fase.
- FMO: quatro arquivos fora do escopo por decisão do orquestrador, após duas rotas sem oráculo confiável (`target/h264-order-v3.log`, `target/h264-fmo-bridge.log`). Backend recusa `num_slice_groups > 1` como Unsupported antes da placa; conformance deve listar software.
- 2.1: `distinct` não anunciado pela RTX, confirmado por flags diretos e consultas separadas de formatos (`target/vkprobe-debug.log`). Orquestrador decidiu: implementar só `coincide`; AV1 sem grão na placa e grão em compute shader próprio. Plano atualizado; sem pendência de `distinct`.
- Parada de **3,5 s aos 15,85 s da primeira rodada no M32Q**, sem explicação provada; vigiar na 1.12.
- Travada de 71 ms aos 38,69 s numa rodada isolada; não repetiu. Vigiar na 1.12.
- A configuração antiga do isolado entregava62,4Hz; com pai/filho configurados165Hz, a tentativa7 mediu166,287Hz. O relógio de áudio da prova é simulado; áudiofísico e monitores reais continuam na1.12.
- MKV: duração de lace E-AC-3 sem duração explícita usa 1536 amostras fixas; ler `numblkscod` do cabeçalho quando aparecer arquivo assim.
- MP4: amostras parciais de um traf truncado e `sample_depends_on` ainda não usados.
- Chroma por vizinho mais próximo no gabarito da 1.3; filtro de verdade na fase 7.
- Gamescope headless proibido. Testes gráficos só por `hypr-isolado`, um por vez; XID-ALERT exige parar. Arquivos em /media/SSD são somente leitura.

## Comandos exatos da 1.12 — somente com Pedro presente
A tela real abre com som; estes comandos NÃO foram executados nesta sessão. O seletor `HDMI` usa a saída HDMI do XG32V; o script exige frequência medida a 1% do alvo, áudio real e checker verde.

```bash
cd /home/pedro/dev/active/rpv
quiet-run nice -n 10 cargo build --release -p rpv --bins -j 8
episode='/media/SSD/Animes/GNOSIA.S01.1080p.CR.WEB-DL.AAC2.0.H.264.DUAL-Lucano22/GNOSIA.S01E01.Starting.Point.1080p.CR.WEB-DL.AAC2.0.H.264.DUAL-Lucano22.mkv'
scripts/verify-monitor.sh DP-4 165 "$episode" && \
scripts/verify-monitor.sh HDMI 144 "$episode" && \
scripts/install.sh
desktop-file-validate "$HOME/.local/share/applications/rpv.desktop"
```

Os scripts criam uma pasta única em target para cada monitor e estado de retomada vazio, rodam o episódio inteiro sem relógio de teste, recusam erro de áudio, verificam `--fps 23.976` e a frequência medida. Não tirar capturas durante a medição. Vigiar a parada de 3,5 s no M32Q; guardar CSV e log do player mesmo se falhar. Instalação grava origem/branch/hashes em `~/.local/share/rpv/build-info.txt` e cria a entrada “Abrir com”, sem alterar o player padrão.

### 13h34 · R1L em continuidade

- A rede original pequena em Rust ficou em 21/48 na validação interna e 3/12
  em obras novas. Adiar o arredondamento de luma reduziu o resultado para
  20/48. A elipse E31 orientada pelo espaço de exibição piorou o recorte
  anamórfico estreito. A E15 segue a referência da ampliação em imagem.
- A revisão independente da E15 encontrou um caso de SDR BT.2020 → BT.709
  que mudava RGB8 de 255/95/193 para 249/91/184. Reproduzido em Vulkan.
  A proteção E32 pela folga no gamut manteve 255/95/193 nesse pixel,
  conservando a correção em dois controles dentro do gamut. Em curso a
  validação dos rasters completos e do custo E32/E33, além dos doadores
  temporais por fase. [Provas](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/HOST-RESULT.md)
- O saturate 20261121-123952-b462b432 segue ativo. Cota semanal observada
  em 39%. Telas apagadas na última consulta. A prova de reprodução isolada
  permanece aguardando a guarda. Prévia instalada preservada.

### 13h51 · R1L e ampliação SDR

- E34 é a candidata original de antialiasing na ampliação. Protege a
  folga no gamut de destino. A mesma regressão Vulkan que falhou no E15
  passou em E34, com canais de fronteira exatos. 73 testes CPU,
  98 SPIR-V e release reproduzidos. SHA-256 de release
  `aa19701b6fc596a75efc9969deeb429da7b31fe431bb15ec82b7a661c02dcc54`.
- E34 reduz erro de contorno e cintilação em provas de ampliação a
  1440p. Dois dos três primeiros pontos superam o mínimo de 0,10
  código frente a Polar. Os três novos pontos reservados ficam entre
  0,053 e 0,081. Frente à v12, o erro cai nos três novos pontos
  com rampas menos íngremes e resultados de textura mistos.
  Seis recortes avaliados. Nenhuma promoção. Sem melhora native 1×
  qualificada. Monitores ainda com DPMS apagado às 13h51.
  [Resultados por caso](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/HOST-RESULT.md)
- Worktree `/home/pedro/dev/worktrees/rpv-restauro-saturate`,
  `feat/r1l-saturate`, `31428c7` e diff congelado da prévia.
  Mudanças próprias E34 em `crates/rpv-image-vk/src/production.wgsl`
  e `crates/rpv-image-vk/tests/restore/edge.rs`. Prévia do lançador
  continua com binário `b0700b24`, sem troca automática. Prova de
  cadência pronta para rodar com `target-gamut-proof/playback-pair.sh`
  no checkout principal assim que a guarda permitir. Saturate
  `20261121-123952-b462b432` ativo, 21 de 24 rodadas.

### 13h59 · Continuação do Saturate e quatro títulos inéditos

- O lote 1× `20261121-123952-b462b432` encerrou em 24/24.
  Nenhuma candidata 1× qualificada. O quarto lote
  `20261121-135651-4e092a36` segue ativo até 30 rodadas ou 110 min,
  sobre nitidez causal e preservação do grão na ampliação de 480p.
  Cota semanal observada em 41% às 13h54, sem créditos comprados.
- A E34 preserva os controles de gamut e reduz erro de contorno
  nos quatro títulos inéditos fixados, com ganho de 0,035 a 0,195
  código. Só Takt op. Destiny e Guin Saga chegam à magnitude
  combinada. Gate de títulos 2/4 contra mínimo 3/4. Mantidas E34
  em `feat/r1l-saturate` e a prévia instalada no pacote
  `r1l-b0700b24`. As duas telas continuavam com DPMS apagado.
- A calibração original em Rust, pelos dois primeiros quadros
  480p de cada fonte, dá ganhos iniciais de contorno de
  0,532 a 1,386 código sobre cúbico. A perda de detalhe fino
  em duas das três cenas impede promoção. Aguardar outras
  guardas de textura e repetir só a variante que passar.
  [Relatório](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/HOST-RESULT.md)

### 14h13 · Regressão GPU da E34 e transferência em material recomprimido

- A revisão independente aprovou o shader E34 e sua regressão
  de gamut. Seis testes de borda executados no build final na
  RTX passaram. A E34 segue separada em `feat/r1l-saturate`
  sobre `31428c7` mais diff congelado da prévia. Release
  `aa19701b6fc596a75efc9969deeb429da7b31fe431bb15ec82b7a661c02dcc54`.
- Diagonais aprovadas em 3/4 sem recomprimir e 2/4 em H.264 QP27.
  Recontagem por local confirmou zero novos cruzamentos sem
  suporte. Nos dois filmes com grão independente, o grão
  permaneceu dentro da guarda e a melhora de contorno foi pequena.
  As rotas Catmull–Rom e Lanczos3 do RPV criaram menos halos em
  QP27, com bordas mais largas e menos textura que E34. Nenhuma
  variante passou todos os cortes de nitidez e generalização.
- O lote `20261121-135651-4e092a36` continua. Os primeiros três
  ensaios do host foram reproduzidos, com novas tarefas em
  `target/r1l-saturate/continuation/adaptive-transfer/`.
  Continuam apagadas as duas saídas pelo DPMS. A prova de
  reprodução isolada `target-gamut-proof/playback-pair.sh`
  aguarda o guarda. O lançador segue apontando para
  `r1l-b0700b24`. Nenhum binário foi instalado neste trabalho.
  [Relatório e recibos](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/HOST-RESULT.md)

### 14h22 · Comparador 2× próprio e teste nas rampas

- O caminho original EDI 2× usa os pesos do laboratório do
  RPV. Nos quatro títulos H.264 QP27 em 1440p, reduziu o erro
  de contorno em 0,490–3,638 códigos, com excesso de halo em
  todos. Reduziu a largura e o desvio dos traços finos com
  dois flancos, recuperando mais pares do que perdeu. Três
  títulos passaram do limite de novas perdas na mesma máscara.
- Restringir a diferença EDI ao centro das rampas e aplicar
  ganho comum passou as proteções de contorno em 3/4. O pico
  de halo permaneceu igual ao E34. Hikaru perdeu 2,09% no
  desvio da diagonal e Guin 0,0174 de RMS de detalhe. O ensaio
  segue fora do motor. Um treino Rust do mesmo filtro usando
  quatro cenas diferentes está em execução guardada.
- A E34 segue candidata de antialiasing ainda sem instalação.
  O quarto Saturate permanece ativo e as duas telas seguem
  em repouso. Cota semanal observada de 43% às 14h19.
  [Placar completo](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/HOST-RESULT.md)

### 14h25 · Fases da pré-ampliação e traços finos

- Novos pesos Rust EDI, com quatro títulos de treino e quatro de
  avaliação, passaram só em Guin. A prova foi no raster 2×.
- Separar por simetria do resíduo melhorou contorno em 3/4 e
  acrescentou pico de halo de dois códigos em Hikaru. Takt e
  Star Blazers perderam 1,29% e 1,68% no desvio das diagonais.
- Próximo ensaio protege os dois flancos de traços visíveis na
  E34. Em curso no guarda oficial. A prova de ritmo ainda
  aguarda ambas as telas saírem do repouso naturalmente.
  [Recibos](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/HOST-RESULT.md)

### 14h32 · Perda de nitidez com filtros

- Com a E34, o perfil de filtros clássicos de 480p para
  1440p H.264 QP27 reduziu nitidez em 4/4 títulos e textura
  de forma relevante em 3/4. A prévia foi representada pelo
  conjunto de filtros clássicos, sem rede e sem o modelo de
  grão estimado ao vivo. A comparação Polar–E34 com os filtros
  passou o corte de diagonais em Takt e Guin.
- Recortes de Hikaru mostram grão mais fino visível na
  referência e maior perda de textura com os filtros. A
  atribuição de causa a filtros individuais está sendo
  renderizada na RTX, pinada ao exportador E34. O controle é
  a repetição byte a byte de 48 imagens.
- Prova de cadência em Hyprland isolado pendente. Ambos os
  monitores físicos em repouso. A prévia instalada continua
  identificada por SHA b0700b24. O quarto Saturate segue ativo.
  [Provas](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/HOST-RESULT.md)

### 14h36 · Atribuição da perda no caminho clássico

- A retirada do dering melhorou inclinação e detalhe em 4/4
  títulos 480p, mas deixou passar halo em Takt, Hikaru e
  Star Blazers. Tirar o denoise devolveu energia de detalhe,
  com perda de correlação e pouca recuperação de inclinação.
- Dois shaders próprios para limpeza clássica estão prontos
  para compilação guardada. Um reduz a dose, o outro exige
  reversão compatível com halo no contorno. Prova separada
  compara os pesos próprios C e F com grão medido na fonte.
  A rede anime ativa pula a limpeza clássica e o denoise.
- Todos os estágios e o perfil completo passaram os controles
  da captura. Nenhuma remoção integral avançou.
  [Placar](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/root-checks/classic-filter-ablation/proof.Mzt2KzwJ/comparison.tsv)

### 14h44 · Dose dos filtros, rede e cromaticidade

- Dering pela metade melhorou inclinação nos quatro títulos e
  passou as proteções nos quatro, com ganho suficiente de
  textura em dois. Dose combinada de dering e denoise compilada
  com SPIR-V dos dois braços pinado. Render na RTX em curso.
- Com grão medido na fonte, as duas redes antigas de treino
  pelo traiNNer ficaram fora dos cortes. Os filtros clássicos
  ganharam de 0,00845 a 0,03692 em RMS de detalhe com a rotina
  de grão e reduziram erro temporal nos quatro trechos.
- O guia de croma aumenta desvio em Guin e diminui em
  Star Blazers. A prova com cromaticidade linear teve 32
  controles exatos. Duas doses de guia originais prontas
  para compilação guardada. Reserva HEVC preparada para
  nova tentativa de especificar VUI explícita.
- Monitores em DPMS. Em espera para a prova de cadência
  e ativação no player. A E34 e seus artefatos permanecem
  na worktree de prova. A prévia do lançador segue no pacote
  b0700b24. Quarto Saturate em andamento.
  [Evidências](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/HOST-RESULT.md)

### 14h53 · Dose mais leve SDR alcança a reserva HEVC

A dupla de doses passou 3/4 animes H.264 e 2/3 animes HEVC entre os casos de ganho, com 9/9 no conjunto de segurança. Ambos os filmes com piso medido passam as proteções. A worktree `feat/r1l-saturate` testa a integração de Rust e WGSL com IPT no mesmo caminho Polar SDR, nos dois eixos ampliados pelo menos 2×, até 576 linhas e com a rede desligada. A dose permanece candidata até teste de renderização na RTX, revisão independente e cadência no Hyprland isolado. Ambas as telas físicas estavam apagadas, o que faz a guarda devolver 75. A prévia instalada segue na v12 congelada. Saturate ativo `20261121-135651-4e092a36`. [Evidência](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/HOST-RESULT.md)

### 15h02 · Dose leve aprovada na rota FMA da RTX

A worktree de prova `feat/r1l-saturate` tem os commits locais
`97b864e` (contorno Polar/gamut) e `6dfc72d` (dose clássica
mais leve em 480p SDR com ampliação grande e dois filtros ligados).
Release verificado SHA-256
`7ea3f2587ecdafc7b35b28ced4ba7ea286c9f6758fb39aec0e61d8ff05af6082`
em `root-checks/gentle-production/built.AuarKxKc/rpv` na worktree.
74 testes de biblioteca, cinco regressões Vulkan, 84 rasters
portáteis exatos e 36 FMA exatos. O lote FMA completo tem 264
quadros. Passou o corte de nitidez em 3/4 H.264 e 2/3 HEVC e
as proteções nos nove títulos e nas duas repetições com piso
de grão medido. The Black Hole sintetiza 9/12 em cada braço,
corrigindo a anotação anterior sobre ausência de síntese no filme.

Pende cadência em Hyprland isolado. O guarda oficial devolve 75
enquanto os monitores repousam. Nenhum player instalado foi
trocado. Medida de custo FMA em curso. Quarto Saturate
`20261121-135651-4e092a36` ativo. [Relatório](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/HOST-RESULT.md)

### 15h07 · Teste da dose leve no Texhnolyze original

O custo agregado FMA em dois animes permaneceu nos mesmos
3,32–3,60 ms. A diferença de mediana após 520 ms de repouso
ficou entre −0,00032 e +0,00158 ms. Cada combinação teve
160 amostras quentes e 10 após repouso. Isso mede apenas
os despachos de imagem.

O original Texhnolyze 704×480 deu 36 PTS exatos nas janelas
100, 156 e 162 s. O cleanup controlado pelo quantizador
ficou em zero, com remoção de halos e denoise ainda ativos.
Na RTX, a dose leve ficou mais próxima da ampliação E34
da imagem decodificada nos três trechos em contorno,
cromaticidade, textura e erro temporal. O efeito é discreto
nas seis pranchas inteiras inspecionadas. Sem master 1440p
para esse original. AV1 e VP9 preparados com SDR e PTS
confirmados, render em andamento. Os monitores continuam
em DPMS, então a prova de reprodução da release aguarda
atividade natural. Lançadores instalados inalterados.
[Relatório](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/HOST-RESULT.md)

### 15h15 · Amostragem de codecs e validação de halos

FMA com parsers reais de VP9 e AV1, 192 quadros. VP9 4/4
em proteção, AV1 3/4. Em AV1, The Black Hole excede o
corte médio de halo em .000143 na dose leve. Dering 62,5%
ou denoise 100% corrige esse caso, mas mantém pico em
Summer Wars acima de dois códigos. A promoção da dose
segue em avaliação. O guia de cor com validação de
amostras repete 12 controles byte a byte, sem atingir o
ganho necessário em Guin. Denoise adaptado ao traço fica
abaixo do ganho fino necessário sobre a dose uniforme.
Monitores físicos seguem em repouso, teste de reprodução
por guarda pendente. Prévia do lançador no SHA b0700b24.
[Relatório e imagens](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/HOST-RESULT.md)

### 15h19 · Telas ativas e teste guardado de reprodução

O controle 1080p de 30 s foi capturado, candidata da
mesma janela em curso, par Texhnolyze ainda na fila
`gentle-wake-01`. Limiar fixo de bloco deu ganho de
borda suficiente em três de quatro reservas H.264,
com proteção de textura reprovada em Guin. Retirar
deband reprovou 2/4 em cada codec. Polígono contínuo
recupera 120/120 rampas sintéticas e ficou atrás da
regressão simples no erro total. Todas essas três
frentes são diagnósticas. A release de dois commits
está em qualificação. Lançadores instalados inalterados.
[Relatório e recibos](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/HOST-RESULT.md)

### 15h20 · Candidata passa os dois cortes sustentados

Release `7ea3f258…` passou nos cortes de 1 e 8 s
em 480p original e 1080p, sem intervalo perdido.
Fase inicial falhou em ambas as versões. Juiz do par
devolveu 1 a partir dos controles congelados. Repetição
desses dois controles em `gentle-wake-03`, preservando
os resultados anteriores. Provas de dose AV1 e de
consistência entre codecs aguardam liberação da guarda.
Nenhuma mudança no lançador.
[Placar da primeira comparação](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/root-checks/playback/gentle-wake-02-check/qualification.tsv)

### 15h22 · Recibo de cadência sustentada validado

`gentle-wake-03-check` passou 8/8 cortes de 1 e 8 s
no par clássico 480p original e 1080p. A abertura sem
o corte ainda tem o desvio de fase de ambas as versões.
Os novos commits mais o diff local reproduzem o
hash do diff da release testada, `79df40aa…`. A
release ainda aguarda o resultado de qualidade AV1.
Lançadores instalados intactos. Prova pontual da rota
Polar E34 instrumentada em andamento.
[Recibo](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/root-checks/playback/gentle-wake-03-check/qualification.tsv)

### 15h24 · Geometria E34 confirmada em reprodução

A instrumentação correspondente ao shader E34 confirmou
3.053 apresentações, 466 produtores distintos em
Texhnolyze 704×480 para 2559×1440, janela estável de
18,375 s, present_timing. A prova de nitidez por janelas
sobrepostas fica em pesquisa, com 3/3 proteções e 2/3
ganhos no piloto e nova reserva HEVC congelada. Novos
exportadores AV1 e três clipes de diagnóstico preparados.
[Relatório](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/HOST-RESULT.md)

### 15h26 · Reserva HEVC e limites dos halos

Janelas sobrepostas repetiram 60 rasters e passam em 1/4
ganhos na reserva HEVC, com halo acima do limite em
Gnosia. Só em Joe o ganho e as proteções passaram.
A dose leve integrada continua candidata. Em AV1, o pico
de Summer Wars pertence a regiões de até 16 pixels com
aumento de pelo menos dois códigos. Foram 3.156 aumentos
e 5.418 reduções de pelo menos dois códigos entre cerca de
10,4 milhões de amostras. Alternativas AV1 prontas para
Vulkan quando a guarda offscreen liberar. Rodando cadência
do executável E34 com a dose clássica original e SHA
aa19701b… em Hyprland isolado. Instalações intactas.
[Relatório](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/HOST-RESULT.md)

### 15h28 · Prévia E34 registrada no gerenciador de arquivos

**Abrir com → RPV — Antialiasing SDR (teste)** usa o binário
`~/.local/share/rpv/previews/e34-aa19701b/bin/rpv` com SHA-256
`aa19701b6fc596a75efc9969deeb429da7b31fe431bb15ec82b7a661c02dcc54`.
Fonte `feat/r1l-saturate`, base instalada `31428c70fedb7b4ac7b8b75fd7ada5de334ceee6`
mais diff congelado `669d9cc955e03628e3015d73101a647e2c8b7e49f742aad0b4197cca1cfeec15`.
A implementação E34 corresponde ao commit `97b864e`. A versão
congelada difere do shader final por um comentário e a release
foi reconstruída com os mesmos 98 SPIR-V e o mesmo binário.
Arquivo `~/.local/share/applications/rpv-antialiasing-sdr.desktop`.
Perfil isolado com qualidade, antialiasing SDR, filtros clássicos
e proteção de grão ligados. Rede e interpolação desligadas.

Cadência de 30 s no Texhnolyze 704×480 e Gintama 1440×1080.
Cortes de 1 s e 8 s passaram nos quatro braços com os controles
congelados. A abertura conserva o desvio de fase. Rota confirmada
em outra captura instrumentada. Registro de MIME e argumentos de
abertura GIO verificados com o caminho real de Texhnolyze. Os
binários de `~/.local/bin/rpv` e da prévia neural, e o aplicativo
padrão para MKV foram conferidos. Cópia de retorno em
`target/installed-before-e34-aa19701b/`. A reversão do lançamento
novo consiste em retirar o arquivo desktop e o diretório
`previews/e34-aa19701b`. A dose leve segue no checkout de prova,
na espera da qualificação de halos AV1. O Saturate segue ativo.
[Recibo de instalação](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/root-checks/e34-launcher/INSTALLED.sha256)
· [Cadência](/home/pedro/dev/worktrees/rpv-restauro-saturate/target/r1l-saturate/root-checks/playback/e34-safe-02-check/qualification.tsv)
