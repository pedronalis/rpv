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

- Regra: `fatias <= floor(refreshes por quadro de vídeo)`. Sem folga, a candidata vai para `slow` antes do primeiro
  quadro, a próxima candidata é tentada e o plano que não cabe não é guardado em disco.
- Cobre todos os pontos que ligam uma rede: primeira abertura, plano lido do disco (guardado a 165 Hz e reusado a
  144 Hz), troca de monitor ou de taxa durante a reprodução, seek e troca de arquivo.
- Arquivos: `crates/rpv/src/gpu_quality.rs`, `neural_slices.rs`, `plan_cost.rs`. Commit próprio, depois das
  medidas da etapa 1 (que são o "antes"). 🔍 `/code-review`.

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
- [ ] 2. Medidas da etapa 1 no Hyprland isolado (720p a 165 e 144 Hz, placa fria, faixa cinza, igualdade com os
  painéis). Custo: cerca de 20 min de tela isolada, PC utilizável.
- [ ] 3. Conferência antes de ligar a rede. Prova: testes unitários da regra + 720p a 144 Hz abre direto na rede
  que cabe, sem quadro atrasado na abertura; 1080p sem regressão. 🔍 /code-review.
- [x] 4. Alvos `t1` e `t2` dentro dos portões. Prova: o medidor. Custo: minutos de processador, 2 GB por variante.
- [ ] 5. Treinos `R2T1` e `R2T2`. Prova: `phase9-lab.py status` em 100000 e o medidor na saída. Custo: 2 horas de
  placa com as telas apagadas, perto de 4 horas no relógio.
- [ ] 6. Voto às cegas: as duas variantes no player de teste, contra o AnimeJaNai e a rede instalada, nos 9 quadros
  mais um título com grão.
- [ ] 7. Entrega: a variante que vencer vira um segundo lançador de teste, com cópia de retorno.

## Riscos

- Perdas de média (Charbonnier, MS-SSIM) não aprendem grão que a entrada degradada não carrega: o alvo pode passar no
  portão e a saída da rede não. Por isso o medidor roda na saída (etapa 5). Se o curto perder no voto, o treino
  longo (7,5 horas de placa) pede um novo sim.
- 720p a 144 Hz pode não ter folga: fica com a rede 1x de hoje; rede de dobro mais leve só depois da medida.
- Calibração int8 posterior (32 tiles) numa rede treinada com simulação int8: se a imagem divergir dos painéis,
  comparar escalas com as do `ev.calibrate`.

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
