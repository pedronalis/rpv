# Resumo do run espreme rpv 2026-11-25

Queixa: as redes de restauração pesam na placa do testador do Pedro. Branch `espreme/2026-11-25` (worktree
`~/dev/worktrees/rpv-espreme-20261125`), base main 87c8e21. Estado da skill: `~/.cache/espreme/rpv/20261125/estado.md`.

## Feito

- e3a2f14 `perf(nn)`: convoluções inteiras 3x3 calculam vários pixels por invocação. Rede 1x 1080p 8,77 → 6,76 ms
  (−23%), rede 2x 720p 9,63 → 8,89 ms (−7,8%), medido por `mede.py rodadas` (10 pares, ordem sorteada) contra
  calibração A/A; saída idêntica byte a byte (r1l, r2g e par da rede de movimento). `cargo test -p rpv-nn`: 40 ok.
- Revertido: leitura larga de pesos (−2,1%, empate pelo piso de 3%).

## Frentes genéricas (pedaço 2)

Medidas no isolado, base contra candidato em ordem ABBA, 4 de cada (`~/.cache/espreme/rpv/20261125/frentes/`):
abertura até o primeiro quadro 4,04 → 4,02 s; parado 62,5 → 62,4 quadros/s, CPU 1,8 → 1,9%; pico de memória
1232 → 1235 MB; executável 163,4 → 163,9 MB. Todas EMPATE, nenhuma com candidato barato: ficaram abertas com as
rotas no estado e os próximos passos no relatório.

## Próximo pedaço

- Feito: tudo. Estado em fase 4-fechamento (`confere-estado.py`: 7 sintomas fechados), relatório em
  `~/.cache/espreme/rpv/20261125/relatorio.md`, isolado desligado, nada instalado.
- Se reabrir: candidato seguinte para a rede 2x seria guardar o ladrilho de entrada na memória compartilhada da
  placa na 32→32 (84% do custo da rede 2x). Não repetir: leitura larga de pesos, 8 pixels, 4 pixels nas saídas e
  na 32→32, divisão de saída (`x`) não combina com vários pixels.

## Como verificar

`git log --oneline main..HEAD`; números em `~/.cache/espreme/rpv/20261125/medidas/` e `frentes/`;
`python3 ~/.cache/espreme/rpv/20261125/despacho/confere-estado.py`.
