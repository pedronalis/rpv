# Resumo do run espreme rpv rodada 2 (2026-11-25), frente 1

Queixa: as redes de restauração pesam na placa do testador do Pedro. Branch `espreme2/2026-11-25` (worktree
`~/dev/worktrees/rpv-espreme2-20261125`), base `1b53650` (contém `e3a2f14`, instalado). Estado da skill:
`~/.cache/espreme/rpv/20261125-r2/estado.md`. Rodada 1: `~/.cache/espreme/rpv/20261125/`.

## Feito

- Pedaço 1: 86ce1b3 ladrilho da entrada na 32→32 (rede 2x); 0724958 embaralhar+somar numa passada (int8).
- Pedaço 2: b4ac951 pesos da camada na memória compartilhada do grupo (formas de vários pixels); bcf2568 o mesmo na
  forma de 1 pixel (até 32 KiB); dcd856c 24→24 com 2 pixels por invocação; c08b0f9 pesos do grupo lidos de 4 em 4.
- Player, linha "neural plan" total_ms, intercalado na mesma sessão contra o build instalado (e3a2f14): rede 2x 720p
  8,91 → 4,24 ms (−52%); rede 1x 1080p 6,92 → 3,69 ms (−47%). Arquivos `player/f1-*`.
- Saída idêntica byte a byte em todos os commits: int8 e fp32 nas duas redes, 1270x714 (grupos parciais na borda),
  par da rede de movimento. `cargo test -p rpv-nn` 41 ok; teste das redes reais (ignorado por padrão) ok.
- Descartados (medidos): grupo de 16 linhas (EMPATE −2,9%/−0,8%), 4 e 32 linhas, leitura larga na forma de 1 pixel,
  4/3/1 pixels e ladrilho na 24→24, 4/3 pixels e sem ladrilho na 32→32 (todos piores).

## Próximo pedaço

- Feito: tudo acima, commitado; tabela em `20261125-r2/estado.md` atualizada (o portão passa). Isolado desligado ao
  fim do pedaço 2; subir de novo com o comando abaixo.
- Próximo candidato 1 (rede 2x, teto ~0,2 ms de 4,24 = ~5%): calcular a convolução 3→12 1x1 da entrada (forma
  float, ordem fma por canal de entrada, mais o viés) dentro da passada embaralhar+somar, eliminando um passe que
  escreve e relê 12 canais float. Mesma ordem de contas = saída idêntica; conferir byte a byte.
- Próximo candidato 2 (rede 1x, teto 0,12 de 3,69 = 3,3%): soma final do resíduo dentro da 24→3 de saída.
- Depois: medir de novo por camada (`harness/c24.sh`) e parar quando nenhum candidato tiver teto acima de 3%.
  Rede de movimento: os pesos no grupo deram −1,3% nela (5,26 → 5,19); fora do escopo desta frente.
- Ferramentas: `harness/c24.sh <tag> <rodada> [modelo] [tamanho] [op]`, `ident.sh`, `ident-odd.sh <bin> <tag>`,
  `mk.sh <tag>` (rpv-nn-check). Isolado: `hypr-isolado up 1920x1080 --bind ~/.cache/espreme/rpv/20261125-r2 --bind ~/.cache/espreme/rpv/20261125`. Player: `cargo build --release -p rpv --bin rpv` sob o guarda, copiar para
  `bin/<tag>/rpv`, `harness/plan.sh <tag> <clipe> <saída>` (B = build instalado). Medida formal: `mede.py rodadas
  --n 10 --aquece 2` com `harness/nn-time.sh` e `compara --pareado --min-pct 3`.
- Não repetir: os descartados acima e os da rodada 1.

## Como verificar

`git log --oneline 1b53650..HEAD`; `python3 ~/.cache/espreme/rpv/20261125-r2/despacho/confere.py 1`; números em
`~/.cache/espreme/rpv/20261125-r2/medidas/` e `player/`.
