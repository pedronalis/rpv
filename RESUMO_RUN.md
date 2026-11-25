# Resumo do run espreme rpv rodada 2 (2026-11-25), frente 1

Queixa: as redes de restauração pesam na placa do testador do Pedro. Branch `espreme2/2026-11-25` (worktree
`~/dev/worktrees/rpv-espreme2-20261125`), base `1b53650` (contém `e3a2f14`, instalado). Estado da skill:
`~/.cache/espreme/rpv/20261125-r2/estado.md`. Rodada 1: `~/.cache/espreme/rpv/20261125/`.

## Feito

- Pedaço 1: 86ce1b3 ladrilho da entrada na 32→32 (rede 2x); 0724958 embaralhar+somar numa passada (int8).
- Pedaço 2: b4ac951 pesos da camada na memória compartilhada do grupo (formas de vários pixels); bcf2568 o mesmo na
  forma de 1 pixel (até 32 KiB); dcd856c 24→24 com 2 pixels por invocação; c08b0f9 pesos do grupo lidos de 4 em 4.
- Pedaço 3: 2244171 conv 1x1 da entrada da rede 2x calculada no passe final (rede 2x 4,25 → 4,02 ms).
- Player, linha "neural plan" total_ms, intercalado na mesma sessão contra o build instalado (e3a2f14), no fim do
  pedaço 3: rede 2x 720p 8,73 → 4,00 ms (−54%); rede 1x 1080p 6,90 → 3,69 ms (−47%). Arquivos `player/f1-*`, `player/f3-*`.
- Saída idêntica byte a byte em todos os commits: int8 e fp32 nas duas redes, 1270x714 (grupos parciais na borda),
  par da rede de movimento. `cargo test -p rpv-nn --lib` 41 ok; teste das redes reais (ignorado por padrão) ok.
- Descartados (medidos): grupo de 16 linhas (EMPATE −2,9%/−0,8%), 4 e 32 linhas, leitura larga na forma de 1 pixel,
  4/3/1 pixels e ladrilho na 24→24, 4/3 pixels e sem ladrilho na 32→32 (todos piores); passe de entrada reescrito
  (EMPATE −1,9%/−0,6%); saídas com 2/4 pixels; soma final da rede 1x dentro da última camada (EMPATE −2,7%, teto 3,3%).
- Frente 1 encerrada: todos os candidatos que a medição por camada apontou foram medidos; não há outro identificado.
  Não medido de novo: o teto das camadas principais (~80% do quadro) depois dos pesos no grupo. Não medido: placa do
  testador (sem RTX), por isso a linha da tabela fica "parcial".
- Fora do escopo, só registrado: o cache de custos do player não muda quando os shaders mudam (decisão 12).

## Próximo pedaço

- Nada a fazer nesta frente: o pedaço 3 fechou com 2244171 (−5,5% na 2x) e a soma final da 1x medida e revertida
  (EMPATE, decisão 16). Sem CONTINUA_RUN.
- Cortes abaixo do piso, cada um com a sua medida, na rede 1x: passe de entrada reescrito ~0,07 ms (`bin/J9/diff.txt`),
  soma final na última camada ~0,11 ms (`bin/A1/diff.txt`), no estado da skill.
- Se houver nova rodada: medir de novo o teto das 24→24 e 32→32 (sem pesos, sem entrada) antes de escolher candidato.
- Não repetir: os descartados acima, os do pedaço 2 e os da rodada 1.

## Como verificar

`git log --oneline 1b53650..HEAD`; `python3 ~/.cache/espreme/rpv/20261125-r2/despacho/confere.py 1`; números em
`~/.cache/espreme/rpv/20261125-r2/medidas/` e `player/`.
