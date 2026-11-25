# Resumo do run espreme rpv 2026-11-25

Queixa: as redes de restauração pesam na placa do testador do Pedro. Branch `espreme/2026-11-25` (worktree
`~/dev/worktrees/rpv-espreme-20261125`), base main 87c8e21. Estado da skill: `~/.cache/espreme/rpv/20261125/estado.md`.

## Feito

- e3a2f14 `perf(nn)`: convoluções inteiras 3x3 calculam vários pixels por invocação. Rede 1x 1080p 8,77 → 6,76 ms
  (−23%), rede 2x 720p 9,63 → 8,89 ms (−7,8%), medido por `mede.py rodadas` (10 pares, ordem sorteada) contra
  calibração A/A; saída idêntica byte a byte (r1l, r2g e par da rede de movimento). `cargo test -p rpv-nn`: 40 ok.
- Revertido: leitura larga de pesos (−2,1%, empate pelo piso de 3%).

## Próximo pedaço

- Feito: candidato 1 commitado; decisões 1-5 em DECISOES_RUN.md; estado.md na fase 3 com a tabela das redes.
- Próximo passo exato: medir o tempo de GPU do quadro inteiro no player com a rede ligada, antes (bin/A/rpv) e
  depois (construir `cargo build --release -p rpv --bin rpv` sob o guarda de CPU e copiar para bin/B/rpv), no
  isolado, com a config do Pedro copiada; achar a linha de log de tempo de GPU por quadro no player (grep
  `gpu_ms\|frame gpu\|measure` em crates/rpv/src). Depois: frentes genéricas (abertura, parado, memória, peso)
  com `mede.py processo` ou marcar "não se aplica" com 2 rotas; relatório e estado fase 4.
- Não repetir: leitura larga de pesos (empate), 8 pixels (pior), 4 pixels nas convoluções de saída (pior),
  4 pixels na 32→32 (pior que 2). O guarda fora da tela não funciona (arquivos de estado apagados): medir dentro
  do `hypr-isolado exec -- env nice -n 19 …`, temporários dentro de `~/.cache/espreme/rpv/20261125` (o /tmp do
  isolado é privado).
- Ideias não testadas: primeira convolução (entrada float) com vários pixels; pesos em buffer uniforme.

## Como verificar

`git log --oneline main..HEAD`; números em `~/.cache/espreme/rpv/20261125/medidas/`.
