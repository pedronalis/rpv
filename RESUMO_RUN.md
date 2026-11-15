# Etapa 7 — fechamento na placa concluído

Branch `feat/restauro`, worktree `/home/pedro/dev/worktrees/rpv-restauro`. Código final 41ec652; recibo da árvore de crates `a04d428f506a4d85c24ac77f99cb3506380145af`. Nenhum push, PR, instalação, subagente, mudança de painel ou interferência no player do Pedro.

## Feito

- Corrigida identidade com força zero sem modelo: deband/croma antes continuavam ativos. Nova regressão falhou na placa antes da correção; bytes e despachos exatos agora cobrem CPU/placa/retido em 8/10 bits. Todas as 16 combinações gravam sem erro; referências das quatro frentes passam.
- Oráculo antigo usa o template completo de 9390150, congelado byte a byte só no teste. Cruzado contra produção sem filtro e contra a referência antiga de CPU com filtro, sempre executando o shader na placa.
- `placa.sh run`: exit 0, 12 testes em 36,58 s, validação limpa, recibo real. `placa.sh check`: exit 0. Logs e recibo em `target/restauro/placa/`; falhas iniciais de identidade e uso STORAGE do auxiliar preservadas e corrigidas sem enfraquecer prova.
- Custo por frente e total em `target/restauro/custo.json`: quatro frentes somam 1,949472 ms em 1080p aquecida (teto 3,0 passou), 7,755360 ms em 4K. Após 2 s ocioso, incrementos 9,372192/32,111936 ms; pipelines novos completos 11,792032/49,874592 ms. Fonte 10-bit/saída RGBA8 nativa, dither desligado no microbenchmark. Pipeline antigo completo aquecido 1,070048/4,150528 ms. Intervalos brutos/amostras/pipeline anterior também registrados.
- 21 candidatos reais decodificados em software, nove selecionados com PTS/quantizador nativo conferidos. 18 PNG de 640×360, pixels exatos da saída 1440p do shader, em `target/restauro/capturas/`; modelos/forças/tempo/quadro em `indice.json`. Nove pares conferidos visualmente, recorte escuro do remux ajustado para excluir faixa preta; galeria `comparar.html` e folhas `target/restauro/*-pares.png`.
- `cpu.sh python3 scripts/restauro-captures-verify.py`: exit 0, 1,1 s; confere CRC/dimensões/recorte byte a byte contra dump GPU, nove PTS, hashes, modelos, forças, os 18 nomes exatos e todos os custos. Relatório `target/restauro/verification.json`.
- `cpu.sh cargo test --release -p rpv-image-vk`: exit 0, 14,5 s. `cpu.sh cargo clippy --release -p rpv-image-vk --all-targets -- -D warnings`: exit 0, 4,9 s. `cpu.sh cargo fmt --all --check`: exit 0, 3,3 s. Guards/portão externo intactos; suíte inteira e Clippy workspace ficam para o portão automático no encerramento.
- Sete etapas marcadas no plano, seção de evidências/custos/limites e seção nova no topo do handoff com chaves, artefatos, estado e acabamento.

## Limites explícitos

- Remux é controle de preservação com força zero, não cena com compressão fabricada para exibir defeito. Contra o deband antigo ligado há diferenças máximas de 1 código em 340/748/285 pixels dos três recortes. Zero novo sem modelo é byte a byte igual à rota sem frentes. Arion tem modelo medido vazio. Decisões/alternativas/custo registrados em `DECISOES_RUN.md`.
- Duas esperas próprias de 2 s não forçam estados/clocks idênticos da placa. Os picos estão medidos e impedem concluir que o player manterá ritmo na partida; não houve prova do player inteiro, instalação ou aprovação visual do Pedro.

## Como verificar

- Recibo e etapa: `bash /home/pedro/dev/despachos/rpv-restauro/etapa.sh 7` (após a árvore estar commitada).
- Artefatos existentes: `bash /home/pedro/dev/despachos/rpv-restauro/cpu.sh python3 scripts/restauro-captures-verify.py`.
- Nova rodada de placa somente por `GUARDA_ESPERA_S=540 bash /home/pedro/dev/despachos/rpv-restauro/placa.sh run`, sob o guard e com o manifesto privado `target/restauro/capture-manifest.json`. Mudança de crates invalida o recibo; não o escrever à mão.

## Próximo pedaço

- Etapas 1–7 concluídas neste worktree; nenhum build, suíte, agente ou comando próprio fica em segundo plano. Sem `CONTINUA_RUN` ou espera externa necessária.
- Próximo passo fora do run: Pedro julgar `target/restauro/capturas/comparar.html`. Instalação, ritmo na tela real, padrões das chaves e painel dependem desse julgamento e não foram executados.
- Não repetir calibração, medição de grão ou rodadas de placa já verdes sem mudança/falha nova. Não instalar, publicar, alterar guards/portão ou inventar grão/defeito no remux. O motor executa o portão completo uma vez ao encerrar.
