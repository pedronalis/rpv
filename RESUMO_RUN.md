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

## Falta

- Renovar recibo final por placa.sh run quando o guard de tela admitir. Não escrever recibo manualmente.
- Depois, encerrar para o motor executar RUN_GATE completo uma vez; não foi invocado manualmente nesta correção.

## Próximo pedaço

- Feito: duas correções locais, dois ciclos vermelho→verde, checks afetados e vereditos preenchidos. Nenhum processo próprio fica pendente ao encerrar.
- Próximo passo exato: `GUARDA_ESPERA_S=60 bash /home/pedro/dev/despachos/rpv-restauro/placa.sh run`; em sucesso, `bash /home/pedro/dev/despachos/rpv-restauro/placa.sh check`.
- Se guard de tela sair 75, registrar ESPERA_RUN com sonda do guard principal; não acordar a tela nem mudar guards. A sonda já foi provada: exit 75, estado WAITING sem filho, DP-4 em DPMS off e HDMI-A-4 desabilitada; isolate livre.
- A regressão A2 exige guard offscreen, que só admite a janela escura atual; placa.sh exige guard de tela, que exige saída física ativa. Após renovar o recibo, sondar `python3 /home/pedro/dev/active/rpv/scripts/phase7-offscreen-guard.py -- true` antes do encerramento final. Se sair 75, nova ESPERA_RUN para essa sonda; evitar consumir tentativa do portão por janela ocupada.
- Não repetir calibração, captura, benchmark ou etapas 1–6. Nenhuma mudança no player instalado. RUN_GATE fica intacto. Sem CONTINUA_RUN.
