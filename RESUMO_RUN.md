# Revisão independente — A1/A2 confirmados contra a base; portão completo entregue ao motor

Branch `feat/restauro`, worktree `/home/pedro/dev/worktrees/rpv-restauro`. Sem push, PR, instalação ou subagentes.

## Feito

- A1 commitado em `47d7780`: grão e limpeza compartilham o delta zero no seek/abertura. Vermelho prévio: força 0,125 após seek HEVC QP40→23; verde: zero e modelo residual vazio, preservando EMA em reprodução contínua.
- A2 commitado em `e2fbc02`: quantizador explícito por quadro nos três wrappers e em HistoryFrame, chegando a Pipeline::prepare_frame; reset usa delta zero. Fixture deband usa HEVC QP40/força 1; demais provas declaram None. Referência CPU, tolerâncias, guards e portão intactos.
- Vermelho A2: `python3 scripts/test_restauro_review.py deband`, exit 1, 42.759 componentes diferentes nos três casos. Os dois arquivos A2 eram idênticos ao commit pré-revisão 4448afe (git diff vazio). Verde final: mesmo comando, exit 0, três comparações reais na GPU.
- `python3 scripts/test_restauro_review.py seek`: exit 0 na árvore final.
- `python3 scripts/cpu-proof-guard.py --heavy -- cargo test --release -p rpv-image-vk --lib`: exit 0, 47 testes.
- Mesmo guard, `cargo test --release -p rpv-image-vk --bin rpv-image-production-check`: exit 0, sete testes. Clippy do crate --all-targets -D warnings: exit 0. fmt/check: exit 0 após corrigir a quebra de linhas indicada; diff/check: exit 0.
- `/home/pedro/.codex/runs/despacha-revisao/rpv-restauro/vereditos.json`: A1/A2 corrigidos, com os comandos isolados acima. `vereditos.py` confirmou ambos agora e contra 4448afe às 10:26 de 15/11, copiando somente os testes; exit 0.
- `GUARDA_ESPERA_S=60 bash /home/pedro/dev/despachos/rpv-restauro/placa.sh run`: compilação exit 0 em 3,5 s; execução da GPU exit 75 antes de iniciar. Não há recibo para a árvore final `378dd219fc08b7be611a2944814d37d121cfce7f`.

## Retomada 15/11 02:35 -03

- `GUARDA_ESPERA_S=60 bash /home/pedro/dev/despachos/rpv-restauro/placa.sh run`: exit 75; a compilação guardada terminou exit 0 em 0,2 s e a guarda impediu iniciar a GPU.
- `bash /home/pedro/dev/despachos/rpv-restauro/placa.sh sonda`: exit 75. Diagnóstico da mesma implementação: `GPU unavailable: supervisor active, displays dark, stale state or Xid`; player do desktop inativo e isolado livre. Monitor DP-4 com DPMS off; HDMI-A-4 desabilitada. Nenhuma tela foi acordada.
- `bash /home/pedro/dev/despachos/rpv-restauro/placa.sh check`: exit 1, sem recibo para a árvore final `378dd219fc08b7be611a2944814d37d121cfce7f`.
- `python3 /home/pedro/dev/active/rpv/scripts/phase7-offscreen-guard.py -- true`: exit 0. Esta janela admite a regressão A2, mas ainda não admite a prova final de placa.
- Nenhuma mudança de código nesta retomada; os commits A1/A2 e os vereditos foram conferidos. Não repetir os ciclos vermelho→verde já documentados. RUN_GATE completo segue reservado ao encerramento definitivo pelo motor.

## Falta

- O motor executar RUN_GATE completo no encerramento. A linha anteriormente vermelha, `vereditos.py`, passou nesta retomada; não declarar antecipadamente que as demais linhas foram reexecutadas.
- Recibo final já válido para a árvore atual. Não há espera externa pendente neste encerramento.

## Retomada 15/11 05:36 -03

- `bash /home/pedro/dev/despachos/rpv-restauro/placa.sh sonda`: exit 75. Observação pela implementação do guard confirmou DP-4 com `dpmsStatus=false` e HDMI-A-4 com `disabled=true`; player inativo, isolado livre e ambos os latches Xid ausentes. O estado observado estava atualizado e sem filho.
- `bash /home/pedro/dev/despachos/rpv-restauro/placa.sh check`: exit 1; recibo ainda ausente para `378dd219fc08b7be611a2944814d37d121cfce7f`.
- `python3 /home/pedro/dev/active/rpv/scripts/phase7-offscreen-guard.py -- true`: exit 0, processo concluído. Essa janela continua admitindo offscreen, mas não a prova de placa exigida pelo portão.
- Não houve mudança de código nem nova execução de testes, build ou GPU. `git diff --check`: exit 0 antes do registro; `git status --porcelain -- crates`: vazio. Commits A1/A2 e vereditos presentes; ciclos vermelho→verde anteriores preservados, sem alegar nova verificação dessas regressões.
- Não repetir `placa.sh run` enquanto a sonda retornar 75: ela usa o mesmo guard, e recompilar não resolve DPMS. Nova ESPERA_RUN com prazo de três horas e a sonda real do guard. Nenhum processo próprio ficou pendente; RUN_GATE não foi executado manualmente.

## Retomada 15/11 08:37 -03

- `bash /home/pedro/dev/despachos/rpv-restauro/placa.sh sonda`: exit 75. Segunda rota, observação pela implementação real do guard: estado WAITING atualizado, sem filho, DP-4 com `dpmsStatus=false` e HDMI-A-4 com `disabled=true`; player inativo, isolado livre e latches Xid ausentes. O próprio `require_gpu_available()` também saiu 75.
- `bash /home/pedro/dev/despachos/rpv-restauro/placa.sh check`: exit 1; continua sem recibo da árvore final `378dd219fc08b7be611a2944814d37d121cfce7f`.
- `python3 /home/pedro/dev/active/rpv/scripts/phase7-offscreen-guard.py -- true`: exit 0, processo concluído. A disponibilidade offscreen não autoriza a prova de placa sob o guard de tela.
- Branch e commits A1/A2 conferidos; `git status --porcelain -- crates` vazio e `git diff --check` exit 0. Nenhuma alteração de código, build, teste ou prova GPU nesta retomada. Os ciclos vermelho→verde anteriores não foram repetidos nem apresentados como novas verificações.
- ESPERA_RUN renovada com limite de três horas e a sonda real. Nenhuma tela acordada, nenhum guard/portão alterado, nenhum processo próprio pendente. RUN_GATE completo permanece reservado ao motor no encerramento definitivo.

## Retomada 15/11 09:48 -0300

- A sonda de tela finalmente saiu 0. `GUARDA_ESPERA_S=60 bash /home/pedro/dev/despachos/rpv-restauro/placa.sh run`: exit 0, compilação guardada 0,2 s; **12 testes de GPU passaram em 36,74 s**, validação limpa, com CPU/placa/retido em 8/10 bits e todas as 16 combinações.
- `bash /home/pedro/dev/despachos/rpv-restauro/placa.sh check`: exit 0. Recibo real `ok 378dd219fc08b7be611a2944814d37d121cfce7f`, idêntico a `git rev-parse HEAD:crates`.
- `python3 scripts/cpu-proof-guard.py --heavy -- python3 scripts/restauro-captures-verify.py`: exit 0 em 1,2 s; 18 recortes PNG exatos 640×360, nove PTS de software, modelos/custos presentes e remux com limpeza zero. Log completo `/tmp/quiet-run-w29luo75.log`.
- A prova de placa regravou o custo obrigatório: incremento aquecido 1080p **1,954176 ms** (teto 3 ms passou), 4K **8,173152 ms**; após 2 s ociosos, incremento **8,572512/37,248032 ms**. Estes números são do estágio de GPU controlado; não provam ritmo do player inteiro. Log e custo desta rodada preservados em `target/restauro/placa/placa-review-final.log` e `custo-review-final.json`.
- `python3 /home/pedro/dev/active/rpv/scripts/phase7-offscreen-guard.py -- true`: exit **75**, `protected proof or physical display changed`. Segunda rota: a implementação real observou DP-4 ativa (`dpmsStatus=true`, `disabled=false`) e HDMI-A-4 desabilitada; `require_available()` recusou pelo mesmo motivo. Estados protegidos sem filho: startup STOPPED/exit 0, sequência PROOFS_FINISHED_NOT_PHASE_ACCEPTANCE, fase 2 ACCEPTED.
- Nenhuma mudança em código, testes, vereditos, guards ou RUN_GATE. Nenhuma instalação/publicação ou alteração de monitores. Os ciclos vermelho→verde anteriores não foram repetidos. Os dois comandos próprios iniciados nesta sessão terminaram (GPU e verificador de capturas, ambos exit 0).
- Nova ESPERA_RUN com prazo de três horas e a sonda **offscreen**, pois o recibo de placa já está resolvido. RUN_GATE completo continua reservado ao motor no encerramento definitivo.

## Retomada 15/11 10:05 -0300

- `bash /home/pedro/dev/despachos/rpv-restauro/placa.sh check`: exit 0; recibo continua válido para `git rev-parse HEAD:crates` = `378dd219fc08b7be611a2944814d37d121cfce7f`. Não se repetiu a prova de placa.
- `python3 /home/pedro/dev/active/rpv/scripts/phase7-offscreen-guard.py -- true`: exit 0; a janela offscreen foi admitida pelo guard canônico, sem mudar monitores nem guards.
- `python3 scripts/test_restauro_review.py deband`: exit 0; build guardado em 0,2 s, três comparações reais de produção passaram. A execução da GPU ficou sob o guard offscreen e terminou sem processo pendente.
- `python3 scripts/test_restauro_review.py seek`: exit 0; compilação/execução pelo guard de CPU em 0,9 s. EMA contínua preservada, seek reinicia compressão e grão residual.
- Commits A1/A2, achados e vereditos conferidos; `scripts/test_restauro_review.py` é novo desde `4448afe`, conforme exigido pelo portão. Nenhuma mudança em código, testes, tolerâncias, guards ou RUN_GATE nesta retomada. Os vermelhos anteriores não foram repetidos nem apresentados como nova execução contra a base.
- Sem ESPERA_RUN, CONTINUA_RUN ou IMPOSSIVEL_RUN. Encerramento definitivo para o motor rodar RUN_GATE uma vez; a comparação automática contra a base e as suítes finais ainda não foram executadas nesta sessão.

## Retorno do portão e diagnóstico 15/11 10:18 -0300

- O motor executou `vereditos.py`: `ok A1 corrigido: python3 scripts/test_restauro_review.py seek`. A2 foi recusado antes da comparação: build exit 0/0,1 s, guard rc=75, `protected proof or physical display changed`. Isso não é nova divergência de pixels nem prova contra a correção A2.
- `python3 /home/pedro/dev/active/rpv/scripts/phase7-offscreen-guard.py -- true`: exit 75 com a mesma mensagem. Segunda rota, observação pela implementação real: DP-4 `dpmsStatus=true`, `disabled=false`; HDMI-A-4 desabilitada. `require_available()` também retornou 75. Startup STOPPED/exit 0, sequência PROOFS_FINISHED_NOT_PHASE_ACCEPTANCE e fase 2 ACCEPTED, todos sem filho.
- `bash /home/pedro/dev/despachos/rpv-restauro/placa.sh check`: exit 0; árvore `378dd219fc08b7be611a2944814d37d121cfce7f` preservada. Nenhum build, teste, GPU ou calibração foi repetido nesta retomada; os probes concluíram e não deixaram processo próprio pendente.
- Decisão: ESPERA_RUN com limite máximo de três horas e SONDA do guard offscreen canônico, para o motor esperar fora da sessão e retomar assim que a janela abrir. Nenhuma mudança em código, testes, portão, vereditos, tolerâncias, guards ou monitores. Não afirmar portão verde nem encerrar definitivamente com o bloqueio ativo.

## Retomada 15/11 10:23–10:27 -0300

- `python3 /home/pedro/dev/active/rpv/scripts/phase7-offscreen-guard.py -- true`: exit 0, concluído sem alterar monitores ou guards.
- `bash /home/pedro/dev/despachos/rpv-restauro/placa.sh check`: exit 0. Recibo `ok 378dd219fc08b7be611a2944814d37d121cfce7f`, idêntico a `git rev-parse HEAD:crates`. Não se repetiu a prova de placa.
- `quiet-run python3 /home/pedro/.codex/despacha/releases/f0f193fcde223b14/vereditos.py /home/pedro/.codex/runs/despacha-revisao/rpv-restauro 4448afeacc86248f01adcb8e3c197568d4f9c2f5`: **exit 0 em 161,8 s**, `ok A1 corrigido`, `ok A2 corrigido`, `VERDE: 2 achados · 2 corrigidos · 0 descartados`. Ambos passaram na árvore atual e falharam na base com somente os arquivos de teste transferidos pelo verificador real. Builds sob guard de CPU e GPU sob guard offscreen.
- Saída integral preservada em `target/restauro/review-vereditos-final.log`, copiada de `/tmp/quiet-run-s4cyeoyb.log`. Não houve mudança em código, testes, vereditos, tolerâncias, guards ou RUN_GATE; os dois commits corretivos anteriores foram preservados.
- Todos os comandos próprios concluíram; o verificador removeu os worktrees temporários. Sem ESPERA_RUN, CONTINUA_RUN, IMPOSSIVEL_RUN, instalação, publicação ou subagentes. `git diff --check`: exit 0 antes dos registros.

## Próximo pedaço

- Feito: A1 `47d7780` e A2 `e2fbc02` confirmados agora/contra 4448afe pelo verificador real, exit 0. Vereditos preenchidos; recibo final válido para `378dd219fc08b7be611a2944814d37d121cfce7f`.
- Próximo passo exato: encerramento definitivo para o motor executar RUN_GATE completo uma vez. Não antecipar o resultado das demais linhas; a linha reprovada anterior já foi comprovada nesta sessão.
- Se o motor devolver novo exit 75, conferir o guard correspondente e usar ESPERA_RUN/SONDA se a condição externa continuar bloqueada. Preservar a prova verde atual; indisponibilidade posterior não é divergência de pixels.
- **Não repetir placa.sh run, calibração, capturas, benchmark ou etapas 1–6.** Não alterar monitores/guards para obter a janela e não afrouxar teste ou portão. Nenhum processo próprio pendente.
