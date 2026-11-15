# Revisão independente — A1/A2 corrigidos; recibo final pendente

Branch `feat/restauro`, worktree `/home/pedro/dev/worktrees/rpv-restauro`. Sem push, PR, instalação ou subagentes.

## Feito

- A1 commitado em `47d7780`: grão e limpeza compartilham o delta zero no seek/abertura. Vermelho prévio: força 0,125 após seek HEVC QP40→23; verde: zero e modelo residual vazio, preservando EMA em reprodução contínua.
- A2 commitado em `e2fbc02`: quantizador explícito por quadro nos três wrappers e em HistoryFrame, chegando a Pipeline::prepare_frame; reset usa delta zero. Fixture deband usa HEVC QP40/força 1; demais provas declaram None. Referência CPU, tolerâncias, guards e portão intactos.
- Vermelho A2: `python3 scripts/test_restauro_review.py deband`, exit 1, 42.759 componentes diferentes nos três casos. Os dois arquivos A2 eram idênticos ao commit pré-revisão 4448afe (git diff vazio). Verde final: mesmo comando, exit 0, três comparações reais na GPU.
- `python3 scripts/test_restauro_review.py seek`: exit 0 na árvore final.
- `python3 scripts/cpu-proof-guard.py --heavy -- cargo test --release -p rpv-image-vk --lib`: exit 0, 47 testes.
- Mesmo guard, `cargo test --release -p rpv-image-vk --bin rpv-image-production-check`: exit 0, sete testes. Clippy do crate --all-targets -D warnings: exit 0. fmt/check: exit 0 após corrigir a quebra de linhas indicada; diff/check: exit 0.
- `/home/pedro/.codex/runs/despacha-revisao/rpv-restauro/vereditos.json`: A1/A2 corrigidos, com os comandos isolados acima. O portão automático ainda precisa comprovar ambos contra 4448afe, copiando somente os testes.
- `GUARDA_ESPERA_S=60 bash /home/pedro/dev/despachos/rpv-restauro/placa.sh run`: compilação exit 0 em 3,5 s; execução da GPU exit 75 antes de iniciar. Não há recibo para a árvore final `378dd219fc08b7be611a2944814d37d121cfce7f`.

## Retomada 15/11 02:35 -03

- `GUARDA_ESPERA_S=60 bash /home/pedro/dev/despachos/rpv-restauro/placa.sh run`: exit 75; a compilação guardada terminou exit 0 em 0,2 s e a guarda impediu iniciar a GPU.
- `bash /home/pedro/dev/despachos/rpv-restauro/placa.sh sonda`: exit 75. Diagnóstico da mesma implementação: `GPU unavailable: supervisor active, displays dark, stale state or Xid`; player do desktop inativo e isolado livre. Monitor DP-4 com DPMS off; HDMI-A-4 desabilitada. Nenhuma tela foi acordada.
- `bash /home/pedro/dev/despachos/rpv-restauro/placa.sh check`: exit 1, sem recibo para a árvore final `378dd219fc08b7be611a2944814d37d121cfce7f`.
- `python3 /home/pedro/dev/active/rpv/scripts/phase7-offscreen-guard.py -- true`: exit 0. Esta janela admite a regressão A2, mas ainda não admite a prova final de placa.
- Nenhuma mudança de código nesta retomada; os commits A1/A2 e os vereditos foram conferidos. Não repetir os ciclos vermelho→verde já documentados. RUN_GATE completo segue reservado ao encerramento definitivo pelo motor.

## Falta

- Renovar recibo final por placa.sh run quando o guard de tela admitir. Não escrever recibo manualmente.
- Depois, encerrar para o motor executar RUN_GATE completo uma vez; não foi invocado manualmente nesta correção.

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

## Próximo pedaço

- Feito: duas correções locais, dois ciclos vermelho→verde, checks afetados e vereditos preenchidos. Nenhum processo próprio fica pendente ao encerrar.
- Última checagem: 15/11 08:37 -03; sonda de tela 75 por DPMS, check do recibo 1, sonda offscreen 0. Espera externa renovada; nenhum trabalho de código adicional identificado.
- Próximo passo exato, após a SONDA admitir trabalho: `GUARDA_ESPERA_S=60 bash /home/pedro/dev/despachos/rpv-restauro/placa.sh run`; em sucesso, `bash /home/pedro/dev/despachos/rpv-restauro/placa.sh check`.
- Se guard de tela sair 75, registrar ESPERA_RUN com sonda do guard principal; não acordar a tela nem mudar guards. A sonda foi provada nesta retomada: exit 75, DP-4 em DPMS off e HDMI-A-4 desabilitada; isolado livre. Estados atuais sem filho: startup STOPPED/exit 0, sequência PROOFS_FINISHED_NOT_PHASE_ACCEPTANCE e fase 2 ACCEPTED.
- A regressão A2 exige guard offscreen, que só admite a janela escura atual; placa.sh exige guard de tela, que exige saída física ativa. Após renovar o recibo, sondar `python3 /home/pedro/dev/active/rpv/scripts/phase7-offscreen-guard.py -- true` antes do encerramento final. Se sair 75, nova ESPERA_RUN para essa sonda; evitar consumir tentativa do portão por janela ocupada.
- Não repetir calibração, captura, benchmark ou etapas 1–6. Nenhuma mudança no player instalado. RUN_GATE fica intacto. Sem CONTINUA_RUN.
