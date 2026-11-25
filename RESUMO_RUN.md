# Resumo do run espreme rpv rodada 2 (2026-11-25), frente 1

Queixa: as redes de restauração pesam na placa do testador do Pedro. Branch `espreme2/2026-11-25` (worktree
`~/dev/worktrees/rpv-espreme2-20261125`), base `1b53650` (contém `e3a2f14`, instalado). Estado da skill:
`~/.cache/espreme/rpv/20261125-r2/estado.md`. Rodada 1: `~/.cache/espreme/rpv/20261125/`.

## Feito

- 86ce1b3 `perf(nn)`: a camada principal da rede 2x (32→32) lê o pedaço da imagem de entrada uma vez por grupo de
  trabalho, na memória compartilhada; 2 pixels por invocação. rpv-nn-check 9,44 → 7,89 ms (−16,5%, 10 de 10).
- 0724958 `perf(nn)`: o fim da rede 2x (dois embaralhamentos de pixels e uma soma) virou uma passada só no caminho
  int8. Soma dos passos 7,72 → 7,43 ms (−3,8%, 10 de 10). Teste novo no crate.
- Player, linha "neural plan" total_ms, intercalado na mesma sessão contra o build instalado: rede 2x 720p 9,17 →
  7,46 ms (−18,6%); rede 1x 1080p 6,91 → 6,91 (sem mudança).
- Saída idêntica byte a byte: rede 2x (720p e 1270x714), rede 1x 1080p, par da rede de movimento (que ficou em
  5,27 → 5,27 ms). `cargo test -p rpv-nn`: 41 ok.
- Descartados: ladrilho na 24→24 da rede 1x (T3-T5), 4 pixels com ladrilho (T2, T8), ladrilho nas saídas (EMPATE).

## Próximo pedaço

- Pedaço 2 (sessão 2): conferências da fusão feitas (teste das redes reais ok; fp32 idêntico nas duas redes).
  Teto da 24→24: sem leitura de pesos −22% no passo, sem leitura de entrada −10%. Daí o b4ac951: pesos da camada
  na memória compartilhada do grupo nas formas de vários pixels. rpv-nn-check 10 pares: 2x 720p 7,44 → 4,94 ms
  (−33,6%), 1x 1080p 6,75 → 4,79 ms (−29,1%), 10 de 10. Identidade byte a byte: int8, fp32, 1270x714, rede de
  movimento. Medidas `medidas/w3-r2g`, `w3-r1l`. Binário `bin/W3` (= b4ac951).
- Próximo: (1) medir o player (plan.sh) B contra W3 e atualizar a tabela; (2) pesos no grupo também na forma de
  1 pixel (primeira e últimas convoluções) e na forma dividida da rede de movimento; (3) com os pesos no grupo,
  testar de novo pixels por invocação (p8 na 24→24, p4 na 32→32) e ladrilho na 24→24.
- Ferramentas novas: `harness/c24.sh <tag> <rodada> [modelo] [tamanho] [op]` (passo por camada),
  `ident-odd.sh <bin> <tag>` (1270x714, três redes).
- Achado não feito: o cache de custos do player não muda quando os shaders mudam (chave sem versão do shader);
  depois de atualizar, o player usa os custos antigos (mais altos) até o cache ser refeito.
- Não repetir: ladrilho na 24→24 sem pesos no grupo, p4 com ladrilho, ladrilho nas saídas, leitura larga de pesos.

## Como verificar

`git log --oneline 1b53650..HEAD`; `python3 ~/.cache/espreme/rpv/20261125-r2/despacho/confere.py 1`; números em
`~/.cache/espreme/rpv/20261125-r2/medidas/` e `player/`.
