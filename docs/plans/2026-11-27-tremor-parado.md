# Tremor em cena parada: restauração primeiro, depois a trava da câmera

Objetivo: cena parada sem tremor e sem pulso de grão, em todos os modos (desligada, Estável, Câmera,
Completa), com movimento de câmera real igual ao de hoje. Ramo `feat/estabiliza` (worktree `rpv-pausa-vrr`).

## Escopo (decisão de 28/11)

Pedro, repassado pelo rpv-e9: "o tremor não é só no modo camera, eu já tinha relatado isso" e, com a
interpolação desligada, "Sim, treme". Portanto:
- a correção da restauração vale para todo modo que interpola (Estável, Câmera, Completa), não só Câmera;
- interpolação desligada é referência só para o grão (sem degraus medidos); para posição, a referência é
  medida: diferença quadro a quadro em região parada e a imagem original com a restauração desligada;
- a trava (etapa 3) vai para os quatro modos, provados cada um, antes do voto cego.

## Premissa revista (28/11, manhã)

Pedro, via rpv-e9: "treme de qualquer forma, até com os modos de imagem desligados". O registro do
player confirma o teste: Mushoku S01E03 por volta de 142–200 s, interpolação e imagem desligadas de fato.
- A etapa 1 corrige só o pulso de grão (medido com interpolação ligada); não promete tirar o tremor.
- O tremor está no arquivo e é da trava (etapa 3). Rastro do arquivo sem player
  (`~/.cache/rpv-camera/stand/src/`, `shots.py`): cenas paradas do Pedro (S01E03 ~2:22 e ~3:20)
  0,61 × 1,15 e 0,68 × 1,31 px com 19 e 28 passos > 0,15; mushoku03-still e mushoku02-120 iguais;
  piso da régua (Arslan parado) 0,00–0,25 px e 0–1 passo. Hyprland, Wayland e VRR não são precisos
  para explicar.
- Desenhar a trava pelo caso mais apertado: interpolação desligada e toda etapa de imagem desligada.
  Conferido: com a imagem desligada o desenho é uma cópia direta escalada (`gpu_video.rs`, blit),
  sem estimativa de movimento nem deslocamento fracionário; a trava ali precisa dos dois.
- Deslocamento fracionário reamostra o grão a cada quadro: régua de grão na trava, nesse modo.
- Teste do Pedro que separa player de sistema: a mesma cena em janela e em tela cheia (o VRR só liga
  em tela cheia). mpv em tela cheia não separa nada.

## Contratos

- `neural_slices::Scheduler::show(&mut self, id: u64, paused: bool, now_ns: u64, refresh_ns: u64, ahead: Option<u64>) -> Shown`:
  um `run` ou `ready` cujo id é `ahead` (e não é `id`) sobrevive à troca do que está na tela; `ahead = None` é o comportamento antigo.
- `Scheduler::follow(&mut self, next: u64)`: chamado antes de `wants` em `start_ahead`; descarta `run`/`ready`
  de um id que não é mais oferecido nem está na tela.
- `Scheduler::take_dropped(&mut self, id: u64) -> bool`: verdadeiro uma vez depois que `recut` ou `reset`
  descartou trabalho de `id`; `set_next_frame` então prepara `id` de novo mesmo com `next_seen == Some(id)`.
- `main.rs`: com interpolação ativa, decisão `Kind::Interp` oferece `next_ahead_frame`; qualquer outra decisão
  oferece `media.upcoming().next()`.
- Registro de prova (`RPV_RIFE2X_TRACE=1`): linha `rpv: ahead <seq> kind=<k> t=… next=… up=… saved=… tracked=… pics=…`;
  commit `diag(interp)` sai antes da instalação.

## Etapas

- [x] 1. A restauração segue o que vai para a tela (Estável, Câmera, Completa): menos pulso de grão.
  Prova: `cargo test -p rpv` pela guarda de CPU; no isolado, `run12.sh` (configuração fixa em
  `stand/conf-ref`, registro ligado). Fechada (28/11, bin12 `4a185488…`, commit da etapa) com:
  imagens sem restauração na cena que flutua 302 → 35 (Câmera), 128 → 43 (com estabilizador),
  Completa 43, Estável 3, desligada 1; panorâmica 223/140 → 58/64 (sem regressão); nenhum
  "network off". Não fechou o portão original (degraus de grão > 0,2: 16/33/39 contra 0 na
  desligada): o resto cai na troca entre mostrar o quadro e inventar, e vai para a etapa 3, item 4. 🔍
- [ ] 2. Medir de novo posição e grão, sem e com estabilizador, nos quatro modos: mushoku03-still e árvore,
  mushoku-pan, Arslan 108,98–114,74 s, mushoku02 27,36–29,36 s e 12,26–13,2 s; refazer a previsão de piso
  (2,69 px, 5 pulos). Custo ~30 min de gravação no isolado.
- [ ] 3. A trava, dimensionada nos dados limpos: medir todos os quadros do arquivo; armar olhando adiante;
  soltar no raio ou após 14 passos na mesma direção; um caminho só de desenho com a restauração dentro
  (item 4: herda o portão de grão da etapa 1, degraus > 0,2 perto de 0 em cada modo; hoje 16/33/39,
  cada um uma imagem de 60–100 ms sem restauração numa troca quadro ↔ inventada; a troca exige duas
  restaurações prontas e o agendador guarda uma).
  Levar a trava aos quatro modos. Prova: régua da etapa 2 por modo; cena parada sem pulo > 0,15 px e
  panorâmica no caminho original. Cena escura (19,27 s) fica anotada como caso aberto.
- [ ] 4. Voto cego (instalado contra novo, quadro inteiro e recorte 2–3x; cena que flutua, árvore,
  panorâmica, cena parada de verdade), instalação só depois do voto, a partir da base instalada
  (`318e88e`, `62736537…`), volta em `target/installed-before-estabiliza/`, avisar rpv-ed e rpv-e9.

## Riscos

- Manter uma restauração viva durante o desenho clássico de outra imagem é caminho novo: conferir que a
  saída da rede não é sobrescrita entre o fim da corrida e a adoção.
- Restauração começada tarde conta como atrasada; 48 seguidas desligam a rede no arquivo.
- Na troca entre "mostrar o quadro" e "inventar", a primeira imagem do outro lado pode sair sem restauração
  (sequências medidas: quase sempre 7 atualizações ou mais).

## Decisões

- Tomada: oferecer pelo tipo da decisão atual (sequências curtas são raras: 4 de 29 em mushoku03-still com
  estabilizador, 5 de 79 na panorâmica).
- Tomada: `follow` descarta trabalho de imagem que deixou de ser oferecida; sem ele, uma saída pronta
  e nunca mostrada bloqueava a próxima corrida até um desenho novo.
- Tomada (revisão de 28/11): numa decisão de mostrar o quadro, se o próximo quadro decodificado já
  está salvo restaurado para a cadeia, a oferta segue a cadeia (não refaz o que já está pronto).
- Revisto (28/11): a troca de tipo não é rara; toda imagem sem restauração que sobrou na etapa 1
  cai numa troca (35 de 35 em Câmera, 36 de 43 com estabilizador).
- Descartada (28/11): oferecer pelo tipo previsto da próxima imagem (`decide` adiante). Piorou:
  35 → 47 na cena que flutua, 58 → 77 na panorâmica; a decisão vira por 0,05 px (`SETTLED`) e a
  previsão erra. Patch guardado em `~/.cache/rpv-camera/stand/rejected-predictive-offer.patch`.
- Descartada: refazer a corrida de uma imagem já na tela que perdeu o prazo (no caminho de imagem inventada
  ninguém a redesenha e a saída pronta travaria o agendador).
