# Etapa 4 — medição de grão concluída

Branch `feat/restauro`, worktree `/home/pedro/dev/worktrees/rpv-restauro`. Commits locais efc7ab1 (referência/modelo) e c178ad5 (varredura/cache). Sem instalação, GPU, push, PR ou subagentes.

## Feito

- Modelo é o próprio `StdVideoAV1FilmGrain` dos geradores existentes; persistência sem padding, versionada, todos os campos preservados.
- `restore::grain::measure`: FP64, escolha dos quadros menos quantizados e blocos lisos por luminosidade, curvas de amplitude, AR causal lag 1 e relação luma/croma. Mediana de energia de inovação por bloco, bins zero preservados, piso conservador sigma 0,75 em códigos de 8 bits.
- Varredura em thread nice19/SCHED_IDLE/I/O idle, decodificadores nativos de software H264/HEVC/AV1/VP9 com um worker; seis quadros-chave espalhados, cancelamento cooperativo ao trocar/fechar. Apresentação só cria thread/consulta canal, sem I/O, mutex ou join.
- Cache por caminho canônico/tamanho/mtime, identidade reconferida, checksum/versão, temporário exclusivo+sync+rename. Corrupção/versão antiga refeitas; erro de cache não atinge o player. Diretório de teste sempre injetado.
- Plano marcado e decisões, método, curvas/AR, seis PTS de cada fonte e comandos em docs/solutions/restauro-grao-medido.md. Handoff atualizado, origem do instalado preservada.

## Evidências

- `cpu.sh cargo test --release -p rpv-image -p rpv`: exit 0 em 120,9 s. grain_measure: 7 passaram; cache/scanner: 7 passaram; rpv lib: 328 passaram, 17 ignores pré-existentes. Demais testes dos dois crates verdes, nenhum teste existente alterado/desligado.
- A referência prova amplitude até 15%, primeiro vizinho até 0,1 em 8/10 bits, relação conhecida de croma, vazio/determinismo, escolha dos quadros, validação, campos AV1 sem perda, piso digital e bins zero por brilho. A prova reprovou antes da implementação e os falsos positivos da biblioteca levaram à correção de RMS para mediana.
- `cpu.sh cargo clippy --release -p rpv-image -p rpv --all-targets -- -D warnings`: exit 0, 9,5 s no código final. `cargo fmt --all --check` e `git diff --check`: exit 0.
- `cpu.sh cargo build --release -p rpv --example grain-measure`: exit 0. `cpu.sh python3 scripts/restauro-grain-measure.py target/restauro/grain-manifest.json`: exit 0, 6,8 s de máquina, 24 quadros-chave reais. Arion 2,080 s: vazio; Videodrome 1,465 s: Y; The Black Hole 0,851 s: Y/Cb/Cr; ID:INVADED 01 digital 2,319 s: vazio nos três planos. Modelos completos, manifesto privado e logs em target/restauro/grain/.

## O que ficou

- Nenhum requisito de implementação da etapa 4 pendente. O portão completo fica para o motor no encerramento, uma vez; não foi rodado manualmente.
- Síntese/rampa/AV1 sem grão duplicado pertencem à etapa 5. Arion não fornece grão mensurável nas áreas selecionadas; não se fabricou grão. Grão abaixo do piso ou de correlação mais longa pode ficar de fora. Candidato Demon Slayer manteve residual de Cr; resultado preservado, sem ser declarado controle vazio.
- Não houve prova de ritmo do player inteiro nem instalação, conforme o escopo do plano.

## Próximo pedaço

- Etapa 4 fechada, sem CONTINUA_RUN. Próxima etapa autorizada: 5 do plano, síntese com o gerador AV1 existente.
- Próximo passo exato: ler os contratos e consumir `Playback::grain_model()` (inclusive modelo vazio) pela preparação por quadro, mantendo Settings intacto. Implementar referência/provas grain_synth, chave image-grain, rampa de 1 s, intensidade que falta e prevenção de grão duplo em AV1.
- Não repetir etapas 1–4, não rodar portão completo manualmente, não tocar guards/painel/instalado. Não aumentar o piso para esconder residual; controle final ID:INVADED já vazio com mediana. Palavra 835 mantém flags fixos, 832/833/834 seguem força/passo/conhecido; futuros dados por quadro precisam de palavras livres/ABI testado.
