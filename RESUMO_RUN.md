# Resumo do run espreme rpv rodada 2 (2026-11-25), frente 1

Queixa: as redes de restauração pesam na placa do testador do Pedro. Branch `espreme2/2026-11-25` (worktree
`~/dev/worktrees/rpv-espreme2-20261125`), base `1b53650` (contém `e3a2f14`, instalado). Estado da skill:
`~/.cache/espreme/rpv/20261125-r2/estado.md`. Rodada 1: `~/.cache/espreme/rpv/20261125/`.

## Feito

- Pedaço 1: 86ce1b3 ladrilho da entrada na 32→32 (rede 2x); 0724958 embaralhar+somar numa passada (int8).
- Pedaço 2: b4ac951 pesos da camada na memória compartilhada do grupo (formas de vários pixels); bcf2568 o mesmo na
  forma de 1 pixel (até 32 KiB); dcd856c 24→24 com 2 pixels por invocação; c08b0f9 pesos do grupo lidos de 4 em 4.
- Pedaço 3: 2244171 conv 1x1 da entrada da rede 2x calculada no passe final (rede 2x 4,25 → 4,02 ms).
- Player, linha "neural plan" total_ms, intercalado na mesma sessão contra o build instalado (e3a2f14): rede 2x 720p
  8,91 → 4,24 ms (−52%); rede 1x 1080p 6,92 → 3,69 ms (−47%). Arquivos `player/f1-*`.
- Saída idêntica byte a byte em todos os commits: int8 e fp32 nas duas redes, 1270x714 (grupos parciais na borda),
  par da rede de movimento. `cargo test -p rpv-nn` 41 ok; teste das redes reais (ignorado por padrão) ok.
- Descartados (medidos): grupo de 16 linhas (EMPATE −2,9%/−0,8%), 4 e 32 linhas, leitura larga na forma de 1 pixel,
  4/3/1 pixels e ladrilho na 24→24, 4/3 pixels e sem ladrilho na 32→32 (todos piores).

## Próximo pedaço

- Feito no pedaço 3: 2244171 conv 1x1 da entrada da rede 2x dentro do passe embaralhar+somar (−5,5%; player 2x
  8,73 → 4,00 ms contra o build instalado; 1x 6,90 → 3,69). Identidade int8 e fp32 conferida; teste das redes reais ok.
  Descartados com número: passe de entrada reescrito (EMPATE −1,9%/−0,6%), saídas com 2/4 pixels.
- Próximo passo exato: soma final do resíduo da rede 1x (0,12 ms, teto 3,3%) dentro da conv 24→3 (nova cauda que soma
  uma fonte float; antes, ver por que as caudas recusam terminar no valor de saída do modelo e exigir forma igual;
  provar identidade em 1270x714). Medir sozinho contra HEAD com `harness/ab.sh <tag> J1 <novo> r1l`. Se der EMPATE,
  a frente fecha: escrever o fim e não criar CONTINUA_RUN.
- Ferramentas novas: `harness/ab.sh <tag> <binA> <binB> r1l|r2g` (10 pares + compara). `mk.sh` agora falha quando o
  build falha (pipefail). bin/J1 = commit 2244171 (rpv-nn-check), bin/J1p = player do mesmo commit.
- Não repetir: os descartados acima, os do pedaço 2 e os da rodada 1.

## Como verificar

`git log --oneline 1b53650..HEAD`; `python3 ~/.cache/espreme/rpv/20261125-r2/despacho/confere.py 1`; números em
`~/.cache/espreme/rpv/20261125-r2/medidas/` e `player/`.
