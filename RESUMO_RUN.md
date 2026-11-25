# Resumo do run espreme rpv 2026-11-25

Queixa: as redes de restauração pesam na placa do testador do Pedro. Branch `espreme/2026-11-25` (worktree
`~/dev/worktrees/rpv-espreme-20261125`), base main 87c8e21. Estado da skill: `~/.cache/espreme/rpv/20261125/estado.md`.

## Feito

- e3a2f14 `perf(nn)`: convoluções inteiras 3x3 calculam vários pixels por invocação. Rede 1x 1080p 8,77 → 6,76 ms
  (−23%), rede 2x 720p 9,63 → 8,89 ms (−7,8%), medido por `mede.py rodadas` (10 pares, ordem sorteada) contra
  calibração A/A; saída idêntica byte a byte (r1l, r2g e par da rede de movimento). `cargo test -p rpv-nn`: 40 ok.
- Revertido: leitura larga de pesos (−2,1%, empate pelo piso de 3%).

## Próximo pedaço

- Feito: candidato 1 commitado (e3a2f14); medição no player feita (números no estado.md: rede 1x 1080p 8,89 → 6,90 ms
  pelo próprio player; rede 2x 720p 9,64 → 8,91; quadro apresentado sobe 0,3 ms porque a placa baixa o relógio).
- Próximo passo exato: frentes genéricas da skill para "otimiza ele" (abertura, parado, memória, peso, fluidez):
  `mede.py processo` não serve para o player (precisa de tela; o medidor usa só Xvfb) — usar o isolado com
  `--duration` e medir tempo até o primeiro quadro pelo log, CPU parada com /proc, memória com o pico do
  processo. Cada frente: uma medida antes; sem candidato óbvio e barato, registrar e seguir. Depois relatório
  (`~/.cache/espreme/rpv/20261125/relatorio.md`), estado fase 4-fechamento, `hypr-isolado down`, árvore limpa,
  `cargo test -p rpv --lib` sob o guarda.
- Não repetir: leitura larga de pesos (empate), 8 pixels (pior), 4 pixels nas convoluções de saída (pior),
  4 pixels na 32→32 (pior que 2). Guarda fora da tela não funciona: medir dentro do isolado; temporários dentro
  de `~/.cache/espreme/rpv/20261125`. No isolado o player precisa de `RPV_MODELS_DIR=$HOME/.local/share/rpv/models`
  e `--image-neural anime` (o automático não liga a rede no clipe curto); `env VAR=… nice -n 19 bin`, nessa ordem.
- Ideias não testadas: primeira convolução (entrada float) com vários pixels; pesos em buffer uniforme.

## Como verificar

`git log --oneline main..HEAD`; números em `~/.cache/espreme/rpv/20261125/medidas/`.
