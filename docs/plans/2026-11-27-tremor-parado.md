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
- [x] 2. Medir de novo posição e grão, sem e com estabilizador, nos quatro modos: mushoku03-still e árvore,
  mushoku-pan, Arslan 108,98–114,74 s, mushoku02-1022 27,36–29,36 s e mushoku02-120 12,26–13,2 s; refazer a previsão de piso
  (2,69 px, 5 pulos). Custo ~30 min de gravação no isolado.
  Fechada (28/11, `rec12*`/`rec14*`, régua `sum16.py`/`ruler7.py`): na cena que flutua (7,2 s), sem
  estabilizador 14,0–15,6 px de caminho e 26–39 pulos > 0,15 em todos os modos (desligada, imagem
  desligada, Estável, Câmera, Completa); com o estabilizador antigo Estável 5,1 px/6, Câmera 9,6/13,
  Completa 8,9/11. Árvore 20,7–24,1 px, Arslan parado 0,4–0,6 px/1 em todos; panorâmicas seguem o
  caminho (mushoku-pan 61–83 px, sem perda). O grão é o da etapa 1. A previsão de piso com a trava
  (2,69 px, 5 pulos) fica como alvo da 3.3, que mede a trava sem síntese nenhuma.
- [x] 3. A trava, dimensionada nos dados limpos, nos quatro modos. Herda o portão de grão da etapa 1
  (degraus > 0,2 perto de 0 em cada modo; hoje 16/33/39, cada um uma imagem de 60–100 ms sem restauração
  numa troca quadro ↔ inventada). Desenho: o deslocamento da trava é um parâmetro do desenho do quadro
  do arquivo (não é imagem nova nem passa pela síntese), aplicado dentro da única ampliação; a
  restauração continua presa ao quadro do arquivo. Fatias:
  - [x] 3.1 Regra pura (substitui `stand()`): posição por quadro do arquivo (pares, repetições incluídas);
    parado, armada (ARM 0,15), devolvendo (BLEED 0,5), livre (RELOCK 24); solta com quadro conhecido além
    de R_OUT 1,8 ou 14 passos num sentido, 4 quadros adiante. Prova: `cargo test -p rpv` pela guarda
    (~3 min, 4 núcleos) com os autotestes de `lock.py` e a mesma resposta de `ahead.py` numa cena.
    Fechada (28/11): `cargo test -p rpv` verde pela guarda (528 testes), com a réplica quadro a quadro
    de `lock.py` sobre os pares reais (`tests/fixtures/camera-lock.tsv`).
  - [x] 3.2 Deslocamento dentro do escalador, um caminho por vez, na ordem do uso do Pedro: polar (rede 1x,
    1080 → 1440, o caso dele), separável (etapa de borda ou rede desligada: tabela de pesos refeita quando o
    deslocamento muda, em pixels da entrada dobrada), imagem desligada (desenho amostrado no lugar da cópia
    direta), tamanho igual (sem etapa de escala). Legenda e OSD não se movem; borda descoberta: repete a
    borda presa. Prova: grão do despejo do motor deslocado 0–0,5 px, degrau < 0,05 (simulado: 0,007).
  - [x] 3.3 Interpolação desligada: a medida roda sem interpolar; todo quadro mostrado (inclusive pausado)
    leva o deslocamento dele. Prova: régua da etapa 2 em desligada (~15 min no isolado): cena parada sem
    pulo > 0,15 px, panorâmica no caminho original, degraus de grão 0, nenhum "could not keep up".
    Fechada (28/11, bin15 `dafd6f69…`, `rec15-off`/`rec15-bare`, `run15.sh`): cena que flutua com a
    imagem ligada 15,5 px/38 pulos → 4,7 px/0 pulos (maior passo 0,12); grão estável (média 4,47 →
    4,48, degraus > 0,2: 0 → 1); árvore, Arslan e panorâmicas sem perda (mushoku-pan 72,9 → 65,5 px);
    nenhum "could not keep up" nem aviso de eixo do mesmo tamanho. Imagem desligada: 15,6 → 8,9 px/15,
    toda a sobra nos primeiros ~1,7 s do plano, que caem nos ~6 s depois de abrir o arquivo (motor de
    análise ainda montando); daí em diante parado. Anotado, não segura (Pedro usa a imagem ligada).
  - [x] 3.4 Estável e Câmera: cena travada segura o quadro com o deslocamento, sem o teste `still`/`settled`
    por par (a troca de tipo some). Prova: régua por modo (~20 min), sem restauração perto da desligada. 🔍
    Fechada (28/11, bin16 `90ee3478…` e, depois da revisão, bin17 `da05faeb…`; `rec16-*`, `rec17-camera`):
    cena que flutua Estável 14,0 px/32 pulos → 4,7/0, Câmera 13,8/24 → 4,7/0 (maior passo 0,12), igual ao
    piso da interpolação desligada; degraus de grão > 0,2 Câmera 16 → 1, Estável 1 → 1; imagens sem
    restauração no plano Câmera 35 → 9–10, Estável 1 → 1; árvore, Arslan e panorâmicas sem perda.
    Revisão: 6 achados importantes; corrigidos o par preso num eixo do tamanho próprio (volta à síntese),
    a régua do segurar contra o deslocamento real do quadro, a tabela de um comando abandonado e a falha
    da trava que desligava a interpolação; ficam anotados a perda do quadro salvo na troca segurar/construir
    e a tabela do escalador separável refeita a cada quadro (nenhum "could not keep up" atribuível: os 3 de
    `rec17` aparecem também sem a trava, telas apagadas).
  - [x] 3.5 Completa: o deslocamento soma ao `shift` da síntese; régua de grão. Se não fechar, vale
    "qualidade vence interpolação". Prova: régua (~10 min). 🔍
    Fechada (28/11, bin17/bin18, `rec17-all`, `rec18-all`): nos animes com restauração a Completa vira
    Câmera (regra antiga) e herda a 3.4: cena que flutua 14,3 px/26 → 4,75/0, grão 16 → 1 degrau. Na
    Completa de verdade (Arslan, não anime) os quadros segurados agora vão para a trava como nos outros
    modos; cena parada 0,4 px/1, igual. Revisão: corrigido o segurar num eixo do tamanho próprio; anotados
    a perda do quadro salvo na troca (como na 3.4) e a diferença de filtro entre o quadro construído e o
    segurado na Completa de verdade (menor que o degrau do deslocamento que ela substitui). O caminho
    rife2x (anime sem restauração) segue sem trava, como desenhado.
  Casos abertos: elemento piscando puxa a medida (mushoku02-1022 27,36 s: a trava tem de cair para
  "como desenhado"), cena escura (19,27 s).
- [x] 4. Voto cego (instalado contra novo, quadro inteiro e recorte 2–3x; cena que flutua, árvore,
  panorâmica, cena parada de verdade), instalação só depois do voto, a partir da base instalada
  (`318e88e`, `62736537…`), volta em `target/installed-before-estabiliza/`, avisar rpv-ed e rpv-e9.
  Fechada (29/11): voto cego com a config do Pedro (`rec19-inst`/`rec19-new`, chave em
  `~/.cache/rpv-camera/stand/voto19-key.txt`): o novo venceu a cena que flutua, a árvore e a panorâmica;
  cena parada igual ("deu certo a correção"). Régua: cena que flutua 14,3 px/26 pulos → 4,7/0; árvore,
  panorâmica e Arslan sem perda. Instalado `fc9a9e9` (`1003af89…`); volta em
  `target/installed-before-estabiliza/rpv` (`62736537…`). Prova de GPU da 3.2 passou em 30/11 (`lock_shift`, validação Vulkan ligada): variação do grão de 0 a 0,5 px até 0,005 no polar e 0,021 no Lanczos3 (limite 0,05).
  A trava virou a opção `still-lock`, desligada por padrão (`7ee65e6`, instalada em 29/11).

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
- Tomada (28/11): deslocar dentro da ampliação. Simulado no quadro restaurado: deslocar a imagem pronta
  custa 6–22% de grão no meio pixel (degrau 0,28–1,0, bilinear a Lanczos3); dentro do escalador, 0,2%
  (degrau 0,007).
- Tomada (28/11): a posição vem dos pares do motor, guardando também os das repetições (cada um medido
  contra a última imagem mantida). Contra a verdade da fonte na cena que flutua: erro de quadro a
  quadro mediana 0,019 px, máximo 0,089, deriva 0,36 px em 6,7 s. Medida nova dispensada.
- Conferido (28/11): a regra de soltura, ajustada no Mushoku, não solta em falso em 12 cenas paradas
  do Arslan (scan-all).
- Conferido (28/11): o motor decide com pouca visão adiante (fila de 6 quadros: 1 imagem distinta depois
  da próxima em 80% das atualizações na cena que flutua, 96% na panorâmica). Na regra, 1 imagem adiante no
  lugar de 4: nenhuma soltura falsa em 23 cenas paradas; espera na panorâmica lenta 0,50 → 0,63 s;
  deslocamento devolvido até 1,63 px (era 1,09), sem passo contra a câmera. Aceito; Estável decide só o
  quadro na tela (2 adiante).
- Conferido (28/11): repetições do arquivo armam e seguram a trava como qualquer quadro. Réplica dos pares
  do motor com as repetições: cenas paradas com maior passo mostrado 0,046 px (como desenhado: 0,81 px,
  52 passos > 0,15), com 1 a 4 imagens adiante.
- Provisório (3.1): o par parado de uma cena travada ainda vai pela síntese com deslocamento (`stands`);
  a 3.4 tira esse caminho. Um dono por imagem: o deslocamento nunca soma duas vezes.
- Descartada: refazer a corrida de uma imagem já na tela que perdeu o prazo (no caminho de imagem inventada
  ninguém a redesenha e a saída pronta travaria o agendador).
