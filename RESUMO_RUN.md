# Revisão independente — A1 corrigido, A2 em reprodução

Branch `feat/restauro`, worktree `/home/pedro/dev/worktrees/rpv-restauro`. Sem push, PR, instalação ou subagentes.

## Feito

- A1 reproduzido antes da correção com `python3 scripts/test_restauro_review.py seek`: exit 101, a força após seek HEVC QP40→23 ficou em 0,125 em vez de zero. A regressão executa o bloco real de cálculo de grão com os tipos reais de Key/State/Ramp, isolando WSI/fences.
- `draw_quality` agora compartilha o mesmo delta, inclusive o reinício em zero, entre grão e Pipeline. O mesmo comando saiu 0; a reprodução contínua preserva a EMA e o seek remove o grão residual.
- Correção/testes no commit local `47d7780`. `cpu.sh cargo test --release -p rpv --lib image_quality`: exit 0, seis testes; `cpu.sh cargo test --release -p rpv --bin rpv gpu::quality`: exit 0, um teste; `cpu.sh cargo fmt --all --check`: exit 0 após ajustar o formato indicado pelo primeiro ensaio. `git diff --check`: exit 0.
- Teste A2 criado: `python3 scripts/test_restauro_review.py deband`. Compilou o verificador real; guard offscreen do checkout principal saiu 75. Ainda não houve reprodução vermelha A2 e nenhum código A2 foi alterado.
- Decisões/alternativas/limites em `DECISOES_RUN.md`. Portão original intacto.

## Falta

- Reproduzir A2 sob guard, transportar o quantizador explicitamente pelo executor da prova, conferir verde e commitar.
- Escrever `vereditos.json` com os dois comandos. Rodar somente checks afetados; portão completo automático uma vez no encerramento final.
- Recibo da placa precisa ser renovado por `placa.sh run` na árvore final commitada de crates, sem editar o recibo.

## Próximo pedaço

- A1 já tem vermelho→verde. Não repetir calibração, capturas ou benchmark sem falha/mudança que peça isso.
- A1 está commitado e seus checks terminaram; nenhum build/suíte fica pendente. Próximo passo exato: `python3 scripts/test_restauro_review.py deband` para observar a falha real dos três casos e só então corrigir A2. A API de prova tem wrappers `run`, `run_native`, `run_overlay` e seis literais `HistoryFrame` em dois arquivos; transportar quantizador por quadro de forma explícita, com `None` para os casos sem restauro e um quantizador de fixture com força 1 para deband. Todos os caminhos terminam em `run_impl`/`Pipeline::prepare`, que hoje passa `None`.
- Guard de tela principal admite; guard de offscreen rejeita a janela atual (exit 75 em todas as sondas). ESPERA_RUN pede retomada automática quando o guard de offscreen admitir, com limite de duas horas. Não acordar/apagar a tela, não fabricar lease nem modificar guards ou portão. Nenhum processo próprio fica pendente; não há CONTINUA_RUN. O portão completo ainda não foi executado nesta correção.

- Índice GitNexus atualizado pelo guard de CPU: `python3 scripts/cpu-proof-guard.py --heavy -- gitnexus analyze`, exit 0 em 36,4 s (27.928 nós/114.192 arestas).
