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

- Feito: tudo acima, commitado; estado em `20261125-r2/estado.md` com as duas linhas `[frente 1]` (o portão já
  passa). Isolado desligado.
- Primeiro, conferências da fusão: (a) testes `#[ignore]` com redes reais (`vectors_dir()`; se os vetores
  existirem, `cargo test -p rpv-nn -- --ignored` sob o guarda; senão ler o que afirmam sobre `skipped` e passos);
  (b) caminho fp32 (o shader de embaralhar também serve o fp32): dumps `--precision fp32` da rede 2x 720p, B da
  rodada 1 contra `bin/S1`, `cmp`.
- Teto antes de candidato na rede 1x: dois builds descartáveis (não commitar), um trocando a leitura de entrada e
  outro a de pesos da 24→24 por valor dos imediatos; medir o passo. Queda abaixo de 3% elimina forma de grupo e
  layout de pesos: registrar o teto e fechar a linha 1x como `aberto` com esses números.
- Soma final dentro da convolução de saída: teto 0,12 de 6,91 ms (1,7%) na 1x e 0,18 de 7,46 ms (2,4%) na 2x,
  abaixo do piso: registrar, não implementar.
- No fechamento: `git status` por último; `handoff.md` pode estar modificado (linha "Em voo"): commitar.
- Depois (só se o teto deixar espaço): rede 1x (24→24 p4 = 88% do custo, 6 camadas de ~0,9 ms em 1080p). Um candidato por vez,
  medido com `harness/nn-time.sh` (tem `steps_ms`) em 10 pares contra `bin/S1`: (1) forma do grupo de trabalho da
  24→24 p4 (16x4 e 4x16 em vez de 8x8); (2) a 24→3 de saída somando o resíduo (o `Add` final) no próprio passo;
  (3) na rede 2x, ladrilho com grupo 8x16. Se nenhum passar o piso de 3%, fechar a linha 1x como `aberto` com as
  rotas tentadas e encerrar (desligar o isolado).
- Como subir o isolado: `hypr-isolado up 1920x1080 --bind ~/.cache/espreme/rpv/20261125-r2 --bind
  ~/.cache/espreme/rpv/20261125` (sem os binds a gravação falha). Build do medidor: `bash
  ~/.cache/espreme/rpv/20261125-r2/mk.sh <tag>`.
- Não repetir: ladrilho na 24→24, p4 com ladrilho, ladrilho nas saídas, leitura larga de pesos (rodada 1).

## Como verificar

`git log --oneline 1b53650..HEAD`; `python3 ~/.cache/espreme/rpv/20261125-r2/despacho/confere.py 1`; números em
`~/.cache/espreme/rpv/20261125-r2/medidas/` e `player/`.
