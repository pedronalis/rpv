# Resumo do run espreme rpv 2026-11-25

Queixa: as redes de restauração pesam na placa do testador do Pedro. Branch `espreme/2026-11-25` (worktree
`~/dev/worktrees/rpv-espreme-20261125`), base main 87c8e21. Estado da skill: `~/.cache/espreme/rpv/20261125/estado.md`.

## Feito

- e3a2f14 `perf(nn)`: convoluções inteiras 3x3 calculam vários pixels por invocação. Rede 1x 1080p 8,77 → 6,76 ms
  (−23%), rede 2x 720p 9,63 → 8,89 ms (−7,8%), medido por `mede.py rodadas` (10 pares, ordem sorteada) contra
  calibração A/A; saída idêntica byte a byte (r1l, r2g e par da rede de movimento). `cargo test -p rpv-nn`: 40 ok.
- Revertido: leitura larga de pesos (−2,1%, empate pelo piso de 3%).

## Frentes genéricas (pedaço 2)

Medidas válidas em `~/.cache/espreme/rpv/20261125/frentes/on2/` (rede ligada, cache de shaders do driver privado e
gravável, ABBA, mediana de 3): primeira imagem 0,427 → 0,431 s; parado 62,33 → 62,33 quadros/s, CPU 2,0 → 1,83%;
pico de memória 638,5 → 642,1 MB; executável 163,4 → 163,9 MB. Com cache de shaders vazio: 4,48 → 4,79 s (1 cada).
As medidas anteriores em `frentes/*.json` e `frentes/on/` não valem (rede desligada por caminho de modelos errado
dentro do isolado; cache de shaders só leitura). A suíte `cargo test -p rpv --lib` passou sob o guarda (497 ok).

## Próximo pedaço

- Feito: tudo. Estado em fase 4-fechamento (`confere-estado.py`: 7 sintomas fechados), relatório em
  `~/.cache/espreme/rpv/20261125/relatorio.md`, isolado desligado, nada instalado.
- Se reabrir: candidato seguinte para a rede 2x seria guardar o ladrilho de entrada na memória compartilhada da
  placa na 32→32 (84% do custo da rede 2x). Não repetir: leitura larga de pesos, 8 pixels, 4 pixels nas saídas e
  na 32→32, divisão de saída (`x`) não combina com vários pixels.

## Como verificar

`git log --oneline main..HEAD`; números em `~/.cache/espreme/rpv/20261125/medidas/` e `frentes/`;
`python3 ~/.cache/espreme/rpv/20261125/despacho/confere-estado.py`.
