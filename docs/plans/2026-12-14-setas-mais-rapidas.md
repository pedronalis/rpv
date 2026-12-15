# Setas ainda mais rápidas em vídeo decodificado pelo processador

Objetivo: levar a seta em vídeo decodificado pelo processador de ~0,24 s (4:4:4, máquina quieta) para ≤ 30% do binário de antes da primeira etapa, e deixar o decodificador H.264 por processador mais rápido em tudo, com imagem idêntica ao FFmpeg.

## Contratos

- **Base:** instalado `661fc966…`, ramo `feat/arrow-keyframe-seek` `23a558b7`, worktree `/home/pedro/dev/worktrees/rpv-pulo-chave`.
- **Régua:** mediana de `destino=` contra `target/installed-before-pulo-chave/rpv` (`6813da04…`), roteiro intercalado no Hyprland isolado; máquina inteira e preso a 6 núcleos (`taskset -c 0-5`), com o `rpv.conf` do Pedro.
- **Frente 1:** `Decoder::pump_for(time, present, limit, until, output_stalled, reserve)`; `seek_step` passa a reserva 0 (retoma no primeiro quadro decodificado depois do destino); `advance`/`fill_one`/`seek` mantêm 0,25.
- **Frente 2:** depois de `flush` com `set_seeking(true)`, o H.264 por processador solta a primeira imagem assim que a reconstrução termina, sem esperar o lote nem a fila de reordenação. Quadros seguintes: ordem e `error_delay` de hoje.
- **Trava de imagem:** `RPV_PERF_VERIFY=1` em `crates/rpv-h264sw/tests/perf.rs` + testes de conformidade. Sem `unsafe`, sem dependência nova, sem `target-cpu`.

## Etapas

- [x] 1. Frente 1: reserva do pulo vira parâmetro. Prova: teste novo (pulo no quadro-chave termina com ≤ 2 quadros além do destino) falha antes e passa depois; `cargo test -p rpv` pelo guard. Custo: ~10 min de CPU.
- [x] 2. Frente 2: primeira imagem do pulo sai sem esperar a fila (H.264 por processador). Prova: com 8 threads, primeiro quadro em ≤ 2 envios depois de `flush`; sequência idêntica à de 1 thread; pacote danificado logo depois do quadro-chave ainda vira erro; `cargo test -p rpv-h264sw -p rpv`. Custo: ~15 min de CPU. 🔍 /code-review high.
- [x] 3. Prova real 1+2 no Hyprland isolado: 4:4:4, Log Horizon S01E06 (processador), Ajin (placa); máquina inteira e 6 núcleos. Aceite: mediana `destino=` ≤ 30% da régua, direções certas, Ajin exato, sem aumento de quadros atrasados nos 2 s depois das setas, captura limpa. Custo: ~30 min, tela livre não exigida.
  - Resultado (14/12, 3 rodadas × 2 configurações, mediana `destino=` novo/régua): 4:4:4 0,39 (inteira) e 0,41 (6 núcleos); Log Horizon 0,24 e 0,21; Ajin pela placa 0,57 e 0,52, pulo exato. Direções certas, `pace_late=0` em todas, capturas limpas. O 4:4:4 fica acima dos 30%: o resto é a montagem do quadro-chave, alvo da frente 3.
- [x] 4. Instalação 1 (cópia de volta `target/installed-before-setas-1/`), `warm-shader-cache.sh`, `handoff.md`.
- [ ] 5. Frente 3.1: `perf record` no `perf_decode` (1 e 4 threads, 4:4:4 e Hi10 4:2:0). Sai a tabela por etapa. Custo: ~10 min.
- [ ] 6. Frente 3.2: `codegen-units = 1` + `lto` para `rpv-h264sw`/`rpv-h264`. Prova: A/B intercalado 10 pares, verificação quadro a quadro limpa. Custo: ~20 min.
- [ ] 7. Frente 3.3: 3 núcleos mais quentes do perfil reescritos para vetorizar. Prova igual à 6, uma mudança por vez.
- [ ] 8. Frente 3.4 (entropia) e 3.5 (paralelismo 4→8), se o perfil pedir. Prova igual à 6.
- [ ] 9. Prova real de novo + instalação 2 (`target/installed-before-setas-2/`).

## Riscos

- Reserva 0 deixa a fila de áudio curta logo depois do pulo: conferir no registro de tempo que não há falha de áudio nem quadro atrasado.
- Frente 2 mexe em concorrência do decodificador: revisão obrigatória.

## Decisões

- Retomar mais cedo vale para todo pulo (placa e clique incluídos).
- Fora: `std::arch` (pede `unsafe`); só com OK do Pedro se a frente 3 não chegar a 1,3×.
