# Rede de dobro com a cara do R1L

Objetivo: anime de até 800 linhas ampliado pela rede de dobro com traço mais fino que o do lançador R1L, sem
alisar as áreas lisas e sem escurecer o traço. Pedro, 23/11: "gostaria que fosse ampliado para melhorar a
resolução só que mantendo essa linha do r1l"; aprovou a rota com "manda ver".

Sucede `2026-11-22-rede-de-dobro-propria.md` (etapas fechadas, imagem reprovada no uso). Diagnóstico e medidas:
`~/dev/worktrees/rpv-dobro/target/dobro/blur-diag/` (`REPORT.md`, `CANDIDATES.md`, `ROUTE-2X-R1L.md`).

## Contratos

- Árvores: player `~/dev/worktrees/rpv-dobro` (`feat/dobro-proprio`); laboratório
  `~/dev/worktrees/rpv-restauro2-lab` (`feat/restauro2-lab`); `rpv-restauro-saturate` só leitura.
- Grafo, formato e custo da rede não mudam: `compact_qat`, 32 canais, 8 camadas, `scale: 2`, int8, nome
  `rpv-restore2x-anime-v1.rpvnn`. Ajuste a partir dos pesos da R2T2 (SHA `11bb08fd…`). Player e shader não mudam.
- Pares novos em pasta nova sob `/media/SSD/IA/rpv-nn/anime/` (nunca sobrescrever `hr`, `hr-redraw`, `lq2x`):
  parte com compressão leve, para a entrada carregar o grão.
- Alvo novo, duas variantes de área lisa, medidas na etapa 1:
  - T-fonte: área lisa = fonte limpa;
  - T-entrada: área lisa = entrada ampliada (o que o R1L faz no player: deixa a área lisa como o arquivo tem).
  Nas duas: perto do traço, o redesenho do professor com o escuro do miolo limitado ao da fonte e a cor da fonte.
- Medidores: `blur-diag/scripts/measure.py` (textura em área lisa contra sem rede em 1:1, /2, /3; largura de borda
  10-90%), `blur-diag/scripts/stroke.py` (soma de escuro e área escura do traço), cor do miolo do traço contra a
  fonte. Sempre nas 7 cenas (b094, b101, b135, b150, c02, c05, c09), nunca só Bokurano.
- Referências medidas nas capturas reais: textura /3 R1L 0,97, R2T2 0,60-0,67; borda 1:1 em Bokurano R1L
  3,25-3,95 px, R2T2 2,71-3,94 px, sem rede 4,2-5,1 px; c05 escuro em /3: sem rede 211, R1L 218, R2T2 227.
- Portões da rede (simulação int8 nas 7 cenas):
  - textura em /2 e /3 >= 0,90 do sem rede;
  - borda 1:1 com ganho claro sobre o R1L: no máximo a meio caminho entre R2T2 e R1L em cada cena com amostra
    válida (>= 200 amostras);
  - área escura do traço em /3 até 5% acima da do R1L; c05 e c02 conferidas por nome;
  - cor do miolo do traço a até 1 código da fonte.
  Não há portão de limpeza de mancha de compressão (o R1L quase não limpa área lisa: aplica 12% da correção).
- Portão final: voto às cegas do Pedro em duas partes (quadro inteiro e recorte 3x), com linha repetida, contra o
  R1L e a R2T2, em 480p e 720p.
- Tudo que roda vai para agente Opus (código, treino, build, prova) ou Sonnet (execução simples); a sessão Fable só
  planeja e confere. CPU pelo `cpu-proof-guard.py --heavy`; treino pela fila do laboratório (cede com tela acesa).

## Etapas

- [x] 1. Dados piloto e a checagem que decide (só CPU, ~1 h, PC utilizável). 30 clipes; pares em 3 níveis de
  compressão; medir, por nível, quanto da textura do alvo é previsível a partir da entrada (inclinação e
  correlação, T-fonte e T-entrada) e em que nível o Bokurano 18 cai. Prova: tabela em
  `blur-diag/pilot/PREDICT.md`. Decide: alvo do piloto = a variante previsível; se nenhuma for (inclinação < 0,5
  no nível do Bokurano), a rota muda para a alternativa antes de gastar placa.
  Fechada em 23/11 (`blur-diag/pilot/PREDICT.md`): alvo = T-entrada (inclinação 0,90-1,09 nos três níveis;
  T-fonte 0,25 em /2 e 0,46 em /3 no nível do Bokurano). Arquivos reais: Bokurano 18 no nível médio (passo 5,5),
  c02 3,25, c05 4,0, c09 8,5; a receita antiga era ~4x mais dura que qualquer arquivo real. Limite de escuro só
  no miolo do traço (fonte − 2). A simulação lê mais alto que a tela: `pilot/scripts/gates.py` corrige pelo
  desvio da R2T2 por cena (não provado para rede com área lisa diferente). Dados: 1,58 GB em
  `/media/SSD/IA/rpv-nn/anime/pilot-r1lchar/`. Config `lab/nn/configs/R2E.yml` e fila (`scripts/phase9-lab.py`)
  alterados e não commitados no laboratório.
- [ ] 2. Piloto de 30 mil passos (~20 min de placa, telas apagadas). Guardar pesos em 10, 20 e 30 mil; simular
  int8 nas 7 cenas e medir os portões em cada ponto. Prova: `blur-diag/pilot/PILOT.md` com a tendência. Passa:
  portões atendidos em 30 mil, ou textura /3 entre 0,80 e 0,90 ainda subindo (segue para o treino completo).
  Textura < 0,80 sem subir: alternativa.
  Resultado em 23/11 (`blur-diag/pilot/PILOT.md`), NÃO marcado como passado: caso não previsto. Textura /3
  corrigida para a tela 0,86-0,88 no Bokurano e 0,83 em c09, parada desde 10 mil (29 mil = 30 mil); sem a
  correção o Bokurano passa (0,91-0,96) e c09 não (0,807). A correção vem do desvio da R2T2 e não foi provada
  para esta rede. Borda passa; área escura falha em b094, b101, c02, c05 (abaixo da R2T2); cor do miolo 1,3-1,6
  código em b135, b150, c05. No olho do agente: pintura a óleo sumiu, traço fino no peso da fonte. Placa usada:
  35 min (cotado 20; 13,9 passos/s, metade da R2T2, causa não vista). Portões de escuro e cor ficam como
  informe, não bloqueio (no voto 3 o Pedro preferiu a mistura sem piso de escuro).
  2b. Antes da etapa 3: captura real do piloto de 30 mil (build de teste, sem instalar) nas 7 cenas, medida sem
  correção, e voto às cegas em duas partes (piloto, R1L, R2T2), só com capturas reais. Regra escrita antes do
  voto: quadro inteiro, empate com o R1L passa e comentário de defeito reprova; recorte, o piloto bate o R1L.
  Em paralelo: medidor em recortes de treino guardados, saída contra o próprio alvo (separa otimização de dado).
  Etapa 3 a 13,9 passos/s leva ~3 h de placa, não 2 h: fora do que ele aprovou, mostrar antes.
  Voto 4 (23/11, página real `blur-diag/page4/`, chave `page4-key.json`): quadro inteiro, piloto sozinho em 7 de 8
  linhas e empatado com a R2T2 na linha 1 (b135); as duas linhas da b135 deram piloto, então passa a regra. Recortes:
  piloto 1 (c09), R1L 1, R2T2 1, linhas 12-15 sem voto ("as ampliadas são muito difíceis de avaliar"). Pedido dele:
  "o traço redesenho precisa ser mais delicado, ainda está grosseiro, já melhorou bastante".
  2c. Segundo piloto R2F (em curso). Medida nas capturas reais (c02, c05, b135): o R2E escurece o traço além do
  sem rede em mais de 8 códigos em 23-43% dos pixels de traço fraco e 65% do forte (b135); o R1L em 1-5%. O defeito
  é só escurecimento. Traço = redesenho escurecido no máximo 4 códigos além do 2x simples do arquivo (`near_in`; nos
  recortes de treino borda 2,2-2,4 px contra 3,2-3,5 do arquivo, razão ~0,69, o R1L real fica em ~0,77). Descartado
  ±8 simétrico (`near_sym`): borda 0,76 do arquivo, igual ao R1L, e trava o afinamento; parado com 2 650 passos
  (~2 min de placa), pasta `rpv-R2F-sym8-stopped`. Área lisa pesando 4x no erro (`flat_weighted_loss.py`; a máscara
  feita no alvo cobre 95% da área lisa da fonte limpa; rodou na fila a 30 passos/s). Alvos `pilot-r1lchar/tin4-*`.
  Prova: captura real nas 7 cenas e voto 5 só em quadro inteiro contra o R2E e o R1L. Placa: ~17-20 min.
  Resultado (23/11, `blur-diag/pilot/real/table_f.txt`): treino 23 min de placa, captura ~3 min, branch local
  `pilot/r2f-30k` (844384f), binário `bin-r2f` `18c7ddbf…`, rede `71c32c4a…`. Escurecimento além do sem rede (> 8
  códigos): traço fraco 3-29% (R2E 10-47%, R1L 1-4%), forte 24-33% (R2E 28-64%, R1L 1-7%). Borda 1:1 ficou igual ou
  mais larga que a do R1L (b094 4,26 contra 3,95; b135 3,23 contra 3,25): o ganho de resolução sobre o R1L some no
  traço. Textura /3 igual à do R2E (0,88-0,91): o peso 4x na área lisa não mudou nada. T60 /3 entre R1L e R2E.
  Voto 5 publicado: https://claude.ai/artifact/E2kBQoBRn3JWMGjHDXnwVp (chave `blur-diag/page5-key.json`, f/e/b).
  Voto 5 (23/11): R2F em 8 de 8 linhas, as duas da b135 inclusive; o R2E e o R1L em nenhuma. Instalado na hora no
  lançador "RPV — Dobro (teste)": pasta nova `~/.local/share/rpv/previews/dobro-18c7ddbf/` (binário `18c7ddbf…`,
  rede 2x `71c32c4a…`, origem `pilot/r2f-30k` 844384f = `ec9307d` + o hash listado); só o `.desktop` mudou,
  cópia de retorno em `rpv-dobro/target/installed-before-r2f/`, pasta antiga `dobro-66b6a0eb` intacta. Mesmo grafo
  e custo da R2T2: nas capturas, plano de rede e linhas de atraso iguais às do R2E.
- [x] 3. Dados completos e treino de 150 mil passos (~2 h de placa, telas apagadas; ~3-4 h de CPU nos dados).
  Prova: portões da rede nas 7 cenas com os pesos EMA finais.
  Em curso (24/11, sim do Pedro para ~20 min de placa além das 2 h 20): receita R2F em todos os 180 trechos
  (10 803 recortes x 3 níveis) em `anime/full-r1lchar/` (`make_pairs.py`/`write_targets.py` com `RPV_FULL=1`,
  sem nível limpo nem recodificação do atual; laço `run-full-data.sh`, log `pilot/logs/full-data.log`), depois
  `lab/nn/configs/R2G.yml` (150 mil passos a partir da R2T2, marcos 75k/120k) pela fila, laço `arm-r2g.sh`.
  Resultado (24/11): dados em 25 min de CPU (6,1 GB); treino terminou às 17h33 em fatias com tela apagada; rede
  `pilot/models/R2G-150000.rpvnn` `4a2a4620…`, branch local `pilot/r2g-150k` (23499cc), pacote `bin-r2g`
  (binário `2f0848fb…`), capturas `caps-g`, tabela `pilot/real/table_g.txt`. Contra o piloto R2F instalado:
  escurecimento > 8 do traço fraco 1-23% (R2F 3-29%), forte 18-26% (R2F 24-33%; R1L 1-7%); cor do miolo mais perto
  da fonte (0,2-0,8 contra 0,3-1,2); borda 1:1 um pouco mais larga nas HD (b094 4,49 contra 4,26; R1L 3,95);
  textura /3 igual (0,885-0,888). Voto 6 (quadro inteiro, g/f/b, chave `blur-diag/page6-key.json`):
  https://claude.ai/artifact/95GHEWLySaW9iw6LV1aCvr
- [x] 4. Exportação int8 e voto às cegas em duas partes. Prova: voto do Pedro.
  Voto 6 (24/11): 1b (R1L), 2 g ou f, 3 empate, 4 f ou g, 5 quase igual, 6 f ou g. Empate entre R2G e R2F; vai a
  R2G (escurecimento do traço medido mais leve, não perdeu em nenhuma linha). Pedro encerrou o treino ("já acho
  que funciona muito bem") e pediu a versão final no player do dia a dia, com as de teste removidas.
- [x] 5. 🔍 Compilação, capturas reais nas 7 cenas, ritmo nos dois monitores no Hyprland isolado (~0,5 h),
  instalação no lançador "RPV — Dobro (teste)" (cópia de retorno, origem e SHA-256 no handoff).
  Feito (24/11) no player do dia a dia, por pedido do Pedro. Achado na linha completa (interp all, extras,
  auto): a 2x em 720p não aguenta com interpolação nenhuma (camera, all, steady) a 144 e 165 Hz e desligava.
  Corte `1821a17`: com a 2x decidida acima de 640x480, interpolação desligada (qualidade vence); 480p com 2x e
  1080p com 1x mantêm a interpolação. /code-review: 5 importantes, 4 resolvidos no código (saída única,
  extensão da fonte, reinício em arquivo novo e na queda de qualidade, corte por área); ida e volta do ajuste
  conferida nas capturas (sem desistência). Capturas `blur-diag/caps-final2`, `caps-final2-144`: b135 2x 267
  quadros 1 atraso, c09 2x 408/0, guin 1x 254/0, avalon sem rede e ritmo igual ao instalado de antes. 720p com 2x
  perde ~70 de 3600 atualizações (2%), igual ao lançador de teste que o Pedro usou. Imagem igual à votada
  (linha do voto byte a byte; linha completa a 1 nível no máximo). Binário `7e8a80a5…`, instalado.

Custo aprovado: ~2 h 20 de placa com as telas apagadas, ~4-5 h de CPU, agentes ~US$ 30 a 47.

## Alternativa (precisa de novo sim: muda shader e pede mais uma compilação)

A rede corrige só o traço (treino com o alvo de traço novo) e a mistura K2 (`CANDIDATES.md`) traz a textura do
arquivo, com uma passada extra de shader não medida na placa. Soma ~US$ 10 a 18.

## Riscos

- A rede aprender a manter mancha de compressão junto com o grão.
- Limite de escuro estrito demais amolecer a borda.
- Ganho pequeno no quadro inteiro: nos votos de 23/11 a mistura K2 e o R1L dividiram (5 a 4, 2 empates).
- Margem de 144 Hz continua 2,45 de 2,78 ms; nada pode aumentar o custo da rede.

## Decisões

- O caráter do R1L vem de um limitador no caminho 1x do player (12% da correção em área lisa, teto de 4 a 18
  códigos, cor da fonte, afiador de contorno), não da rede; sem ele a rede R1L alisa e escurece mais que a R2T2.
- Descartado: levar o limitador do R1L para cima da R2T2 (textura volta, mas a borda piora para 3,9-4,9 px, pior
  que o R1L).
- Descartado: X2 (piso de escuro sobre a mistura), perdeu no voto em todas as linhas.
- Descartado: repetir o treino com as mesmas entradas (dois alvos de textura deram a mesma rede: a textura do
  alvo não era previsível a partir da entrada).
- Descartado: R1L + rede de dobro no mesmo quadro (não cabe em 144 Hz).
