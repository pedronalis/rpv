# Fase 2.11 — tentativa 4, análise do residual

A rodada integral de 07/11, 20h43–22h26, continua **REJECTED** pelo gate original: 1.025.565 apresentações, 29 atualizações perdidas, 15 cadências incorretas, zero relatórios ausentes e desvio máximo 39,681920 ms. O intervalo mediano é 6,015416 ms. Nenhum Xid no journal de kernel do intervalo; artefato `target/phase2-attempt4-analysis/xid-check.txt`. A tentativa 5 foi iniciada pelo supervisor enquanto esta análise rodava e foi preservada.

## Conclusão

O residual de 15,726802 ms em seq 678194 **não demonstra um segundo bloqueio independente do player**. Nessa apresentação, o quadro estava a +2,091987 ms do relógio previsto para seu alvo; a apresentação real ocorreu 13,628626 ms depois desse alvo. A soma é o desvio total de 15,720613 ms. O checker subtrai somente o jitter do intervalo imediatamente anterior (−0,006189 ms), que já voltou ao normal, e por isso deixa quase todo o atraso herdado no residual.

Há, porém, um problema concreto de recuperação a investigar no player: seq 678192 e 678193 repetem o mesmo alvo `46913683052393` e conservam o PTS 4082,620 s depois da parada. Os quadros enfileirados ficam antigos em relação ao instante real: erro de escolha 6,702253 e 12,719093 ms. Em seq 678194 o quadro já é adequado à janela de exposição real (erro de escolha zero), mas a troca começou tarde. Não atribuir esses três quadros apenas ao jitter local nem tomar `explicado=false` como prova de uma nova parada de CPU/decodificação.

A origem da parada inicial permanece indeterminada pelo CSV: pode envolver compositor, disputa de GPU ou o caminho de apresentação do player. O log do player localiza o trecho em apresentação, sem custo de mídia mensurável, mas não discrimina essas causas. A análise não exclui participação interna do player e não identifica qual projeto/processo provocou a disputa. A próxima correção de recuperação deve usar esta janela como teste de CPU antes de trocar o candidato; o candidato `8ba2d5b` não foi alterado.

## Janela decisiva

| seq | PTS (s) | intervalo real (ms) | actual−target (ms) | fase no alvo (ms) | fase real (ms) |
|---:|---:|---:|---:|---:|---:|
| 678190 | 4082.579000 | 6.005168 | -0.011187 | 36.987863 | 36.976676 |
| 678191 | 4082.620000 | 43.704989 | 37.683550 | 1.998370 | 39.681920 |
| 678192 | 4082.620000 | 6.012191 | 7.616842 | 38.077703 | 45.694545 |
| 678193 | 4082.620000 | 6.016891 | 13.633733 | 38.077652 | 51.711385 |
| 678194 | 4082.662000 | 6.009227 | 13.628626 | 2.091987 | 15.720613 |
| 678195 | 4082.662000 | 6.015076 | -0.003951 | 21.739176 | 21.735225 |
| 678196 | 4082.662000 | 6.014415 | -0.000655 | 27.750661 | 27.750006 |
| 678197 | 4082.662000 | 6.031809 | 0.012851 | 33.768183 | 33.781034 |
| 678198 | 4082.704000 | 6.029686 | 0.035906 | -2.224289 | -2.188383 |

O bloqueio antecedente é seq 678191: intervalo real 43,704989 ms, erro actual−target 37,683550 ms. O log registra `quadro 678191 levou 58.1 ms (media 0.0, presentation 58.1, other 0.0)`. Reancoragens aparecem em 678192, 678193 e 678195; a troca tardia 678194 fica entre elas. O próprio alvo repetido mostra que a previsão ainda estava se ajustando.

Nos 16 registros de 678187 a 678202, `audio_clock_ns − actual_ns` tem amplitude 0,000954 ms e desvio padrão 0,000329 ms. É consistência da estimativa registrada, não uma medição física adicional do relógio de áudio; não há salto de 15 ms nessa estimativa local.

## Todos os oito excessos de 10 ms nas trocas

| seq | total (ms) | jitter local (ms) | actual−target (ms) | fase no alvo (ms) |
|---:|---:|---:|---:|---:|
| 599301 | 15.928302 | 13.640382 | 13.618192 | 2.310110 |
| 601119 | 25.340804 | 30.128483 | 30.146657 | -4.805853 |
| 676366 | 24.755812 | 19.532181 | 19.517107 | 5.238705 |
| 678191 | 39.681920 | 37.689573 | 37.683550 | 1.998370 |
| 678194 | 15.720613 | -0.006189 | 13.628626 | 2.091987 |
| 695321 | 16.489105 | 16.590905 | 16.583715 | -0.094610 |
| 739347 | 20.170498 | 22.868759 | 22.883761 | -2.713263 |
| 741154 | 19.999206 | 17.227208 | 17.165832 | 2.833374 |

Nenhuma dessas oito trocas tinha fase no alvo acima de 10 ms. No CSV inteiro, a fase das trocas no alvo varia de −5,994547 a +6,846295 ms; houve oito alvos repetidos e nenhum alvo decrescente (excluída a inicialização). Isso não aprova o gate: o usuário vê o instante real, e os atrasos continuam reais.

## Reprodução e limites

Dados brutos: `target/phase2-dpms-supervisor/run/attempt-0004/2.11-vram-hevc4k-full.csv`, `.log`, `.check.log` e `outcome.json`. Extração das janelas e estatísticas: `target/phase2-attempt4-analysis/windows.json` e `target-stats.json`. Os valores são inteiros do CSV, sem alterar timestamps ou executar GPU.

Para cada linha:

- `fase_real_ns = audio_clock_ns − source_pts_us × 1000`;
- `erro_alvo_ns = actual_ns − target_ns`;
- `fase_no_alvo_ns = fase_real_ns − erro_alvo_ns`;
- `jitter_local_ns = actual_ns − actual_ns_anterior − 6015416`;
- `residual_checker_ns = fase_real_ns − jitter_local_ns`.

O código do candidato confirma que o CSV extrapola o relógio do alvo para o instante real somando `actual−target` (`gpu.rs`, fonte `8ba2d5b`). Portanto, retirar essa parcela recupera a estimativa no momento do alvo, não o tempo gasto em uma função. Não chamar `actual−target` de medição direta de duração da GPU ou de CPU.

## Supervisor

A versão rearmada pelo orquestrador tem SHA `4022aa1faed5ce995c7b6d5c7d015535ba492afa82fbdaa95d3a45df8c89d593` e segue em uso na tentativa 5. A nova fonte revisada tem SHA `06d2aff2784dc502bd68d748ba2c226206334d54c6ba061444f885c79a32c0cb` e aguarda aplicação após a prova: coleta em thread por tentativa, snapshot a cada segundo sem deduplicar, preservação de PID/nome/memória de gráficos, falha explícita de consulta, cancelamento sem espera no gate e barreira de escrita antes do veredito. Consultas síncronas podiam atrasar o DPMS; nomes deduplicados ocultavam instâncias novas. Todos tiveram regressões CPU e revisão independente.

54 testes de guarda verdes (`/tmp/quiet-run-nadom92r.log`), incluindo 22 do supervisor. A corrida de finalização falha ao retirar a barreira (`/tmp/quiet-run-p06v05kz.log`). O monitoramento de contextos indica presença, não atividade nem causalidade. Nenhum processo externo foi alterado. O supervisor da fase 2 e o candidato não foram reiniciados ou substituídos durante a tentativa 5. O waiter da 3.8 foi apenas repinado para a versão 4022 já em uso e segue WAITING, com candidato e demais 15 hashes intactos.
