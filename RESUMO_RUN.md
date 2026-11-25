# Resumo do run espreme rpv rodada 2 (2026-11-25), frente 1

Queixa: as redes de restauração pesam na placa do testador do Pedro. Branch `espreme2/2026-11-25` (worktree
`~/dev/worktrees/rpv-espreme2-20261125`), base `1b53650` (contém `e3a2f14`, instalado). Estado da skill:
`~/.cache/espreme/rpv/20261125-r2/estado.md`. Rodada 1: `~/.cache/espreme/rpv/20261125/`.

## Feito

- Candidato 1 escrito (não commitado): ladrilho de entrada na memória compartilhada do grupo de trabalho para as
  convoluções inteiras de vários pixels (`l` no `variants.txt`), ligado na 32→32 da rede 2x. Binários de teste em
  `20261125-r2/bin/`: T1=K1 (32→32 p2 l: r2g 7,99 ms contra 8,89), T2 (p4 l: 8,47, pior), T3/T4/T5 (24→24 com
  ladrilho p4/p2/p3: r1l 6,98/6,78/7,21 contra 6,76, sem ganho), T6 (+ 32→12 p2 l: r2g 7,81), T7=C1 (+ 24→3 e
  32→12 p2 l: r1l 6,68, r2g 7,80), T8 (saídas p4 l: pior). Identidade byte a byte de T1, K1, C1 em r1l, r2g e RIFE.
- `cargo test -p rpv-nn` sob o guarda: 40 ok com o K1.

## Próximo pedaço

- Feito: tudo acima. Medidas `medidas/ab-k1-r2g` (sem `--campo`, refazer) e `aa-r2g` (parou em 6 pares, não usar).
- Próximo passo exato: (1) identidade em tamanho quebrado (largura não múltipla de 16, altura não múltipla de 8) do
  K1 contra o B da rodada 1; (2) 10 pares K1 contra B da rodada 1 com `--campo frame_ms:frame_ms:ms --campo
  conv_ms:conv_ms:ms` e `compara --ruido` com o `ruido-r2g.json` da rodada 1; (3) custo da rede de movimento antes e
  depois; (4) player antes/depois intercalado; (5) commit; depois saídas com ladrilho (C1 contra K1) e medição por
  camada da rede 1x.
- Não repetir: ladrilho na 24→24 (T3-T5), p4 com ladrilho (T2, T8).

## Como verificar

`git log --oneline 1b53650..HEAD`; `python3 ~/.cache/espreme/rpv/20261125-r2/despacho/confere.py 1`.
