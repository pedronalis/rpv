# Rede de dobro própria no player, com textura mantida

Objetivo: anime de até 720p passa pela rede de dobro própria num lançador de teste, sem clarear e sem apagar a
textura do arquivo. 1080p continua com a rede de hoje. Aprovado por Pedro em 22/11.

## Contratos

### Árvores e base

- Player: `~/dev/worktrees/rpv-dobro`, branch `feat/dobro-proprio`, criada em `a882062` (`feat/r1l-saturate`).
  Primeiro commit: a sobreposição não commitada de `~/dev/worktrees/rpv-restauro-saturate`, capturada uma vez em
  `target/dobro/base-overlay.diff`. Prova da base: `git diff 6dfc72d | sha256sum` =
  `984537db03a4c81154f047b2298515396e255b6dea4dd96285234f9c2d79d289` (o registrado para o binário instalado
  `6b06eef142be60b282a78dc16a13df1657cfd02493a290a16833e92726ee8fc8`).
- Laboratório: `~/dev/worktrees/rpv-restauro2-lab`, branch `feat/restauro2-lab` (treinador, venv, experimentos).
- A árvore `rpv-restauro-saturate` (Codex) é só leitura.
- Symlinks na árvore nova: `test-data`, `target/judder-analysis`, `target/motion-f3*`.
- Cargo: alvo padrão do guarda (`python3 scripts/cpu-proof-guard.py --heavy -- <cmd>` chamado de dentro da árvore).

### Arquivo da rede

- Nome no player: `rpv-restore2x-anime-v1.rpvnn` (`Net::Restore2xAnime`), linha `<sha256>  <nome>` em
  `crates/rpv-nn/models.sha256`. Limite de uso: `UPSCALE_MAX_LINES = 800` (fonte de até 800 linhas, ampliada).
- Origem dos pesos: `lab/nn/trainer/experiments/rpv-R2L/models/net_g_ema_800000.safetensors` (laboratório),
  config `lab/nn/configs/R2L.yml` (`compact_qat`, `num_feat: 32`, `num_conv: 8`, `scale: 2`).
- Exportador: `lab/nn/export.py` da árvore do player (grava `int8` com `pack_calibrated`, 32 tiles, semente 7),
  mais `arch_of` do laboratório (`type` com sufixo `_qat` é a mesma rede). Rodar com o Python do venv do
  laboratório. O arquivo tem de passar `Model::parse` e o caminho int8 offscreen antes da compilação.
- Toda convolução da rede precisa de linha em `crates/rpv-nn/variants.txt` (passos genéricos = 0); senão a medida de
  720p sai pessimista.
- Referência de imagem: os painéis votados (`target/voto-r1l-2211/render/x2`, roteiro `scripts/r2l.py`, simulação
  int8 com `ev.calibrate`). A imagem do player tem de bater com essa aritmética no miolo do quadro; diferença só na
  borda responde à pergunta da faixa cinza.

### Conferência antes de ligar a rede

- Regra (revista em 23/11 depois da revisão de `d0c1a93`): `fatias <= desenhos por quadro de vídeo`. Desenhos =
  apresentações por quadro no ritmo exato (`pace_screen.per_frame`), senão
  `nearest_draws(passo médio, refresh)` = `pacing::slots(passo − 1 ms, refresh, false)` (a folga de 1 ms cobre o
  timestamp em milissegundos do Matroska; dá 5 a 143,972 Hz, não 6).
- O encaixe é derivado, nunca gravado em `slow`: registro em memória `(rede, tamanho, fatias)` que sobrevive à troca
  de arquivo; a candidata só fica bloqueada enquanto as fatias dela passam dos desenhos atuais (vale nos dois
  sentidos). Desenhos saem só de entradas estáveis, sem leitura por apresentação e sem estado (revisto de novo em
  23/11, depois da segunda revisão): taxa nominal do arquivo, refresh que a tela informa e a decisão de ritmo
  (exato ou nearest, com o refresh mínimo e VRR). Entrada desconhecida: o plano cabe.
- O custo guardado em disco não é apagado nem alterado pela recusa de encaixe (descreve placa, rede e tamanho, não
  a tela). O desligamento por atraso com `fatias >= desenhos` também não apaga o custo; ele continua valendo pelo
  arquivo, como antes. O custo guardado é lido na decisão, com a mesma validação da construção do plano.
- Cobre todos os pontos que ligam uma rede de restauração: primeira abertura, plano lido do disco (guardado a
  165 Hz e reusado a 144 Hz), troca de monitor ou de taxa durante a reprodução, seek e troca de arquivo. O plano
  pareado (rife2x) fica de fora de propósito: tem orçamento próprio para quatro fatias e desligamento por atraso
  próprio; cobri-lo na primeira tentativa (`9c23eb4`) criou regressões na interpolação.
- Fora desta etapa: rodar mais de uma fatia por apresentação e mudar o orçamento de fatia (decisão separada).
- Arquivos: `crates/rpv/src/gpu_quality.rs`, `neural_slices.rs`, `main.rs`. Commit próprio, depois das
  medidas da etapa 1 (que são o "antes"). 🔍 `/code-review`.

### Orçamento de fatia pela tela (etapa 8)

- O que fica como está: medição, divisão em faixas (`BAND_GRAIN_MS`), `worth_storing` e o dado guardado continuam
  na base de 2 ms. A chave do custo não tem orçamento e as faixas não dependem dele (conferido em 23/11). O plano
  pareado (rife2x) e `RPV_NN_SLICE_MS` não mudam; com a variável definida vale o valor dela, como hoje.
- Regra: 2 ms sempre que o plano cabe (`fatias <= desenhos`). Só quando não cabe, o menor orçamento que faz caber,
  até um teto tirado do intervalo entre apresentações. Sem orçamento que caiba abaixo do teto, vale a conferência
  da etapa 3 (candidata seguinte, clássico).
- O teto e a exigência de um desenho de sobra saem de medida, antes do código, com `RPV_NN_SLICE_MS` nos pacotes
  que já existem e segunda abertura (custo guardado): 166 Hz a 2,3 e 2,5 ms; 142,5 Hz a 2,5 e 3 ms; 76,8 Hz a 4,
  5 e 6 ms, mais uma abertura com a placa fria no maior. Anotar refreshes perdidos, não só atrasos. B1 sozinho
  não justifica o teto: as duas rodadas a 142,5 Hz eram primeira abertura (64 e 65 refreshes perdidos) e o painel
  real dá 3 desenhos exatos, onde 720p a 4 ms (3 fatias) fica sem sobra.
- Medido em 23/11 (`target/dobro/measures/S8-PRE.md`, segunda abertura, custo guardado): a maior fatia segurou sem
  refresh perdido em reprodução a 41% do intervalo a 166 Hz, 39% a 142,5 Hz e 46% a 76,8 Hz (placa fria
  incluída); 5 e 6 ms seguram a 76,8 Hz nos três arquivos. Regra fixada: teto = `min(0,4 x intervalo, 6,0 ms)`;
  ordem do corte: (1) 2 ms se cabe; (2) senão o menor orçamento abaixo do teto com um desenho de sobra; (3) senão
  o menor que cabe sem sobra; (4) senão não cabe. O custo inflado medido (7 fatias) passa a caber pelo novo corte,
  então não entra medição nova por processo; fica um comentário `shortcut:` no ramo do desencaixe.
- Uma função só, usada nos três pontos da restauração: a pré-conferência na decisão, o corte depois da construção
  e a regra de "sem desenho de sobra" do desligamento por atraso. Entradas: custos por passo, desenhos e intervalo
  entre apresentações, das mesmas entradas estáveis da etapa 3.
- O registro de encaixe guarda o que permite refazer o corte em qualquer orçamento (os custos), não a contagem de
  fatias a 2 ms.
- Mudança de desenhos (monitor, taxa, tela cheia) refaz o corte do plano em uso, sem reconstruir nem medir de
  novo; só cai para a candidata seguinte quando nenhum orçamento abaixo do teto cabe, e volta quando couber.
- Primeira decisão antes de a tela informar o refresh: usar o refresh do modo do monitor enquanto a troca de
  quadros não informa o dela; "entrada desconhecida cabe" fica só como último recurso.
- Custo inflado guardado: o novo corte cobre o caso medido (7 fatias viram 5 a 2,36 ms a 166 Hz, sem medir de
  novo). Uma inflação maior que o teto ainda deixa a rede fora naquela tela até o cache mudar: atalho anotado no
  código (`shortcut:`), sem medição nova por processo.
- Arquivos: `crates/rpv/src/neural_slices.rs`, `gpu_quality.rs`. Agente Opus novo (o do retrabalho passou de 170
  mil tokens), partindo de `63a6f4a`; referências: `target/dobro/measures/B1.md` e `AFTER-s4.md`.

### Alvos de treino

- Entrada: `/media/SSD/IA/rpv-nn/anime/hr` (fonte limpa) e `anime/hr-redraw` (alvo de hoje). Nada é sobrescrito.
- Saída: `anime/hr-redraw-t1` (pouca textura) e `anime/hr-redraw-t2` (mais textura); chaves novas no
  `manifest.json`: `hr_redraw_t1`, `hr_redraw_t2`. Mesmo formato de PNG (R=Y', G=Cb, B=Cr, 512x512).
- Receita: (1) nível: somar ao alvo a diferença fonte − alvo passada por um passa-baixa largo, nos três canais;
  (2) textura: devolver em luma, fora das bordas de traço, a fração `k` do detalhe fino que o alvo perdeu frente à
  fonte. `k` de cada variante é calibrado pelo medidor.
- Medidor (o da sessão de planejamento, reproduzido primeiro em `hr-redraw`: 0,51 / 0,99 / 2,21 / 3,12 / 2,67 de
  luma por faixa e razão 0,71): 400 tiles, semente 3; área lisa = variância 9x9 da luma da fonte < 2,0 (nível) e
  < 9,0 (textura, 150 tiles); detalhe fino = luma − média 3x3.
- Portões nos alvos: diferença de luma em área lisa por faixa de brilho ≤ 0,3 nível nas duas variantes; razão de
  detalhe fino ≥ 0,90 em `t2`, entre 0,80 e 0,88 em `t1`; borda de traço sem perda (energia de gradiente nas bordas
  ≥ 0,98 da de `hr-redraw`).

### Treino

- Modelos novos na fila do laboratório: `R2T1`, `R2T2` (`scripts/phase9-lab.py` `MODELS` e o teste dele),
  configs `lab/nn/configs/R2T1.yml`, `R2T2.yml`, iguais a `R2L.yml` exceto: `name`, `dataroot_gt`,
  `pretrain_network_g: experiments/rpv-R2L/models/net_g_ema_800000.safetensors`, `total_iter: 100000`,
  `lr: 5e-5`, `milestones: [50000, 80000]`, `gamma: 0.5`. Mesmas perdas.
- Fila: `phase9-lab.py train R2T1`, depois `R2T2`; cede com tela acesa. Cerca de 1 hora de placa cada.
- Depois do treino: o medidor roda também na saída das redes (tiles reservados), não só nos alvos.

### Provas e entrega

- Player inteiro no Hyprland isolado (`target/f5-isolado/README.txt`), `phase3-screen-guard.py` do checkout
  principal, em cópia do binário, nunca em `~/.local/bin/rpv`; estado e cache de plano isolados do player do dia a
  dia e do lançador R1L.
- Arquivos: 480p Texhnolyze, 576p se houver, 720p Bokurano 18, 1080p Guin Saga 14 (regressão); 165 e 144 Hz;
  partida com a placa fria incluída.
- Voto: quadros de dump do motor, lado a lado, 3x, página por `build_page.py` de `rpv-imagem3`.
- Instalação: pasta nova em `~/.local/share/rpv/previews/`, lançador novo, cópia e renomeação, origem, SHA-256 e
  retorno no `handoff.md`. O player do dia a dia e o lançador R1L (teste) não mudam.

## Etapas

- [x] 1. Rede de dobro de hoje dentro do player: árvore, exportação, registro, compilação, igualdade de imagem
  offscreen. Prova: `Model::parse` + caminho int8 offscreen passam; binário abre um 480p com a rede de dobro ligada.
  Custo: uma compilação de 20 a 40 min em 4 núcleos, PC utilizável.
- [x] 2. Medidas da etapa 1 no Hyprland isolado (720p a 165 e 144 Hz, placa fria, faixa cinza, igualdade com os
  painéis). Custo: cerca de 20 min de tela isolada, PC utilizável. Fechada em 23/11
  (`target/dobro/measures/BEFORE.md`): 720p com a rede de dobro a 142,5 Hz atrasa 36 a 39 de 598 quadros e nunca
  desliga; a 166 Hz cabe. Ressalvas: 142,5 Hz no lugar dos 143,972 reais; a igualdade com os painéis (`c02`,
  diferença média 1,29) saiu de captura de tela, não de dump do motor.
- [x] 3. Conferência antes de ligar a rede. Prova: testes unitários da regra + 720p a 144 Hz abre direto na rede
  que cabe, sem quadro atrasado na abertura; 1080p sem regressão. Fechada em 23/11 na terceira versão (`63a6f4a`,
  binário `f79cc68d…`, `package-s4`, `target/dobro/measures/AFTER-s4.md` com o mapa dos 9 achados da segunda
  revisão); `d0c1a93` e `9c23eb4` foram reprovadas em revisão. Medido: troca 166/142,5/166 Hz no meio do arquivo
  passa (a 2x sai, a 1x assume, a 2x volta sem reabrir, 1 atraso); 142,5 Hz abre na 1x com 0 a 1 atraso (etapa 1:
  36 a 38); 76,8 Hz sem atraso (etapa 1: 49 e 468); 166 Hz igual a antes. Ressalvas, que passam para a etapa 8:
  (a) segundo episódio ainda constrói uma vez o plano 2x e o descarta, porque a primeira decisão acontece antes de
  a tela informar o refresh (nenhum quadro clássico, 49 ms); (b) custo inflado guardado desliga a 2x de vez
  (medido: 7 fatias em vez de 6 numa primeira abertura; a 166 Hz a 2x fica fora e nada mede de novo). O
  🔍 /code-review desta etapa roda junto com o da etapa 8, que reescreve as mesmas linhas.
- [x] 4. Alvos `t1` e `t2` dentro dos portões. Prova: o medidor. Custo: minutos de processador, 2 GB por variante.
- [x] 5. Treinos `R2T1` e `R2T2`. Prova: `phase9-lab.py status` em 100000 e o medidor na saída. Custo: 2 horas de
  placa com as telas apagadas, perto de 4 horas no relógio. Fechada em 23/11 (01h38 e 02h36;
  `target/dobro/measures/OUTPUT-METER.md` na árvore `rpv-dobro`). Resultado pela metade: o nível foi corrigido
  (pior faixa +0,07 e +0,06 nas tiles de treino, +0,18 e +0,17 em episódios reservados; R2L +3,0 e +3,5); a
  textura não apareceu na saída (razão de detalhe 0,70 e 0,73, R2L 0,77 e 0,84; textura da fonte no lugar certo
  0,004 nas três redes) e as duas variantes saíram praticamente a mesma rede (0,3 a 0,4 nível de diferença
  média). Ver Riscos.
- [x] 6. Voto às cegas: as duas variantes no player de teste, contra o AnimeJaNai e a rede instalada, nos 9 quadros
  mais um título com grão. Votado em 23/11 (~11h30) com uma variante só (R2T1 e R2T2 saíram iguais: média 0,34)
  e 9 linhas (a linha com grão não entrou: capturas na tela isolada cederam a vez). Resultado: R2T2 7, AnimeJaNai
  2, instalada 0. As duas perdidas são as de textura em área lisa (Texhnolyze 156 s, Kino 192 s): a queixa de
  textura segue aberta, o clareamento não. Gabarito `target/dobro/vote-s6/key.json`, voto `1B 2C 3B 4A 5B 6A 7C
  8A 9A`. Segundo voto no mesmo dia, página em branco em outro perfil do navegador, já com a linha 10 (g01, parede
  manchada): `1B 2B 3A 4A 5B 6A 7A 8B 9A 10C` = R2T2 5, AnimeJaNai 5, instalada 0. Juntando os dois: iguais nas
  linhas 1 (AnimeJaNai) e 4, 5, 6, 9 (R2T2); trocaram as linhas 2, 3, 7, 8 (empate na prática); linha 10
  AnimeJaNai. Instalada: 0 de 19 votos. R2T2 segue para a etapa 7; as duas linhas de parede manchada do
  Texhnolyze (1 e 10) confirmam a textura em aberto.
- [x] 7. Entrega: a variante que vencer vira um segundo lançador de teste, com cópia de retorno. Instalado em
  23/11: `~/.local/share/rpv/previews/dobro-66b6a0eb/` e lançador "RPV — Dobro (teste)"
  (`rpv-dobro-preview.desktop`), de `package-s8` (commit `ec9307d`, binário `66b6a0eb…`, R2T2 `11bb08fd…`).
  Pasta nova, nada substituído: o retorno é apagar a pasta e o lançador.
- [x] 8. Orçamento de fatia pela tela (sim do Pedro em 23/11). Código `bcebf02`, provas isoladas em
  `target/dobro/measures/AFTER-s8.md` (166 / 142,5 / 76,8 Hz, abertura medida e guardada, troca de tela com novo
  corte sem reconstrução, segundo episódio com uma só construção, placa fria, cache inflado): passaram.
  🔍 Revisão de código (etapas 3 e 8 juntas, 23/11): nada bloqueia; um achado para o próximo build e três notas
  (ver Riscos). Telas reais, 23/11 ~12h30, lançador instalado, Bokurano 18 720p
  (`target/dobro/measures/real-2311/`), com o build release de outro projeto rodando na máquina nas duas rodadas.
  Painel principal em tela cheia com taxa variável (rodada 2, com contador): 2x ligada, 2 fatias a 4,87 ms; de 500
  quadros tocados, 498 com 3 desenhos e 2 com 2; 1 quadro de rede atrasado em 518; nenhuma desistência; 16 s
  seguidos sem intervalo longo; troca janela/tela cheia recorta 6 -> 2 -> 6 -> 2 sem reconstrução. Um engasgo
  único (intervalos de 46 e 24 ms) 5 s depois de abrir, junto de 8 intervalos de 6 ms entre 4,4 e 5,4 s: a tela
  saiu da taxa variável naquele instante, então não é custo de fatia; o outro build é a segunda causa candidata.
  Monitor de 143,972 Hz em tela cheia (rodada 4, 23/11 ~13h49, com contador, aberta por agente Sonnet): 2x ligada
  do começo ao fim, 4 fatias a 2,45 ms (teto 2,78); 506 quadros em 21 s, 0 atrasados; 3050 intervalos com mediana
  6,946 ms e p99 7,018 ms, só 2 intervalos duplos nos primeiros 0,06 s; desenhos por quadro 6 em 477, 7 em 14,
  5 em 13, 4 em 1. A rodada 3 não valeu (aberta por `hyprctl dispatch exec`, o áudio falhou e o vídeo congelou).
  Reprovação de uso no mesmo dia, fora do escopo desta etapa: o Pedro achou a imagem da R2T2 borrada, "pintura a
  óleo", pior em resolução baixa e à distância; vira o próximo trabalho (ver handoff).
  Para o próximo build: a janela abre pequena, então a 1x é construída antes da 2x a cada abertura.




## Riscos

- Achados da revisão de 23/11 sobre `b036e37..bcebf02`, para o próximo build: (1) com remoção de cadência ativa os
  desenhos saem do passo guardado de 29,97 e não do quadro mostrado (5/4 mais longo): a 143,972 Hz um 720p pode
  ficar na 1x cabendo a 2x, e a 60 Hz toda rede cai; sem efeito visível em 480p nos dois monitores do Pedro, por
  isso não segurou a instalação (`main.rs:1084-1088`); (2) a leitura do custo guardado antes da construção não
  aplica `costs_fit` (latente, exige mudança de faixas sem trocar a versão do cache); (3) no caminho exato o
  refresh mínimo pode ser a média observada logo depois de recriar a troca de quadros; (4) `no_slack` olha o corte
  e os desenhos do momento da desistência, não os do atraso (uma medição a mais).

- Perdas de média (Charbonnier, MS-SSIM) não aprendem grão que a entrada degradada não carrega: o alvo pode passar no
  portão e a saída da rede não. Por isso o medidor roda na saída (etapa 5). Se o curto perder no voto, o treino
  longo (7,5 horas de placa) pede um novo sim.
- 720p a 144 Hz pode não ter folga: fica com a rede 1x de hoje; rede de dobro mais leve só depois da medida.
- Calibração int8 posterior (32 tiles) numa rede treinada com simulação int8: se a imagem divergir dos painéis,
  comparar escalas com as do `ev.calibrate`.

- Revisão de `d0c1a93` (23/11), cinco defeitos de uma mesma causa (encaixe gravado em `slow` a partir de uma
  leitura instantânea): rede em uso derrubada quando os desenhos ficam desconhecidos (último quadro de todo arquivo,
  alternar tela cheia, primeiro desenho depois de seek); recusa de mão única (janela, tela cheia com taxa variável,
  janela: a rede não volta até o fim do arquivo); uma leitura baixa isolada recusa o arquivo inteiro (VFR); o plano
  recusado é reconstruído a cada arquivo aberto; desenhos nunca conhecidos deixam restauração e rife2x desligados
  sem aviso.
- Taxa variável no monitor principal (medido em 23/11, decide a etapa 7): com VRR o player faz 3 apresentações por
  quadro de 23,976 fps (`pacing::slots(.., true)`), e o agendador roda uma fatia por apresentação. Emulação em
  saída fixa de 76,8 Hz (pedido 74; 80% dos quadros com 3 desenhos, 20% com 4; mais generosa que o painel real, de
  13,9 ms e 3 desenhos), binário da etapa 1, 25 s por arquivo (`target/dobro/measures/B1.md`): com a fatia padrão
  de 2 ms os três arquivos falham (2x em 720p, 6 fatias: 49 atrasos, desiste aos 69 quadros e cai na 1x; 2x em
  576p, 4 fatias: 468 atrasos de 600 e nunca desiste; 1x em 1080p, 5 fatias: 48 atrasos, desiste aos 67 quadros e
  fica sem rede). Com `RPV_NN_SLICE_MS=4` os três fecham (3, 2 e 3 fatias; 1, 0 e 1 atraso), com o mesmo tempo
  total de plano (10,00, 6,23 e 8,84 ms). A 142,5 Hz, 2x em 720p com 2,5 e 3 ms: 1 atraso (2 ms: 36). Saída
  proposta, fora das etapas aprovadas e com novo sim: orçamento de fatia escolhido pelo intervalo entre
  apresentações; a conferência de encaixe vira reserva. Sem ela, em tela cheia com VRR a entrega dobra só 480p,
  576p e 720p ficam na 1x e 1080p fica sem rede. Falta medir no painel real (10 s de tela cheia) e a partida com a
  placa em baixo consumo (fatia de 4 ms pode passar do intervalo nos primeiros 0,3 a 0,45 s).
- Resultado da etapa 5 (23/11): dois alvos diferentes (razão 0,84 e 0,95) deram a mesma rede, então mais iterações
  nos mesmos pares não devolvem textura; o treino longo como escrito não é oferecido. Próxima rodada, se houver, é
  etapa nova com custo e sim, e depende de duas conferências em curso: se a entrada degradada do treino carrega a
  textura, e quanto da textura do próprio arquivo cada rede mantém nos quadros do voto. O limite de 1,10 no período
  8 não vale para saída 2x como definido (a paridade de pares de pixel levanta todo período par: R2L 1,58, R2T1
  1,72, R2T2 1,71); descontada a paridade, o período 8 fica até 0,01 acima do controle 9. Aberto, para olhar nos
  quadros do voto: período 16 nos episódios reservados (grade de bloco da entrada a 540p) 0,13 a 0,18 acima dos
  vizinhos nas variantes, 0,05 a 0,09 na R2L, mas empata com o 18. Não há tiles reservados no treino (10803 de
  10803); arquivos exportados `rpv-restore2x-anime-v1-R2T1.rpvnn` (`2cf37076…`) e `-R2T2.rpvnn` (`11bb08fd…`) em
  `target/dobro/models/`; medidor com periodicidade no commit `86073f1` da árvore do laboratório. Um build aceita
  um só hash por nome; os quadros do voto saem do binário de prova da etapa 1 com `RPV_NN_FRAME_MODEL`.
- Achado da etapa 4: a textura devolvida inclui resíduo de bloco de 8 pixels da fonte, abaixo de um nível (energia
  de degrau no período 8: fonte 1,232, `hr-redraw` 1,064, `t1` 1,158, `t2` 1,198; controles 7 e 9 em 1,03 a 1,06).
  Não segura o treino: fica abaixo do visível e a entrada degradada não carrega a grade. O medidor da saída
  (etapa 5) inclui essa medida; se a saída passar de 1,10, a próxima rodada devolve só detalhe acima do piso de
  resíduo (e o portão de razão passa a ser medido só em tiles com grão).
- Receita como implementada: nível por passa-baixa gaussiano de largura 16 ponderado pelas áreas lisas; máscara pelo
  gradiente da luma da fonte (some entre 2 e 6 níveis por pixel); `k` = 0,6 (`t1`) e 0,85 (`t2`). Medidor: razão
  0,84 e 0,95; pior faixa de luma 0,08 e 0,07; borda 0,9996. Traços ficam 1 a 2 níveis mais escuros que em
  `hr-redraw`, com o mesmo contraste.

## Decisões

- Tomadas: partir do código do player de teste instalado; receita nova em pasta nova; duas variantes curtas antes de
  qualquer treino longo; conferência antes de ligar a rede entra junto, em commit próprio.
- Descartadas: dobrar 1080p (passa da resolução do monitor); retomar o ajuste da rede 1x do Codex (arquivado);
  tratar agora o desligamento da rede depois de 3 quadros atrasados seguidos (não se repetiu em 13 reproduções).
