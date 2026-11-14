# Etapa 1 — restore e deband

Estado: etapa 1 implementada e verificada na branch `feat/restauro`, worktree `/home/pedro/dev/worktrees/rpv-restauro`. Código commitado em a902c59, e794c8a e 0905a3b; documentação no commit de fechamento. Nenhuma instalação, publicação ou mudança no painel. Portão completo reservado ao motor no encerramento.

## Feito

- Padrões 1/3/16/4 e escala em milésimos da faixa inteira conferidos no cabeçalho local libplacebo 7.360.1 e fonte pública v7.360.0, citados na referência CPU.
- Referência `restore::deband`: seis testes cobrindo faixas de 24/32/48/64 pixels, borda e textura fortes, determinismo, grão, HDR, identidade e entradas inválidas.
- Modo 8 antes do modo 0, domínio codificado da fonte, Y16 empacotado aos pares e CbCr16 na resolução de croma. A leitura comum cobre CPU, placa e quadro retido; a semente chega por `prepare(source_id)` e a chave existente do player usa `picture`.
- Nenhum estágio/alocação com deband desligado ou formato fora de 4:2:0 8/10 bits. Identidade byte a byte provada também contra a saída SDR antiga para todos os 256 códigos de luma, em entradas de 8/10 bits.
- Scratch transiente compartilha a memória da segunda imagem float até o modo 0 consumi-lo; transição de alias antes da escala. Teto de 256 MiB e teste 4K original preservados; teste adicional cobre 4K com restauro ligado.
- `image-deband` aciona o filtro novo; modo 4 conserva dither/quantização. `noise::Deband`, `noise::deband`, seus 1817 vetores e testes protegidos permanecem intactos.
- Alvo `restore_gpu` com quatro testes, todos `#[ignore]`; validação Vulkan obrigatória. CPU versus shader, entrada CPU/placa/retido, SDR/PQ/HLG, dimensões ímpares, escala menor/maior e identidade desligada.

## Evidências

Todos os comandos CPU foram executados da raiz, pelo wrapper com `GUARDA_ESPERA_S=540`, que aplica `quiet-run` e o guard de CPU.

1. `bash /home/pedro/dev/despachos/rpv-restauro/cpu.sh cargo test --release -p rpv-image -p rpv-image-vk` — exit 0, zero falhas; seis testes `restore_deband` passaram, assim como vetores antigos, teste 4K e testes dos shaders. Log: `/tmp/quiet-run-39up1v2p.log`.
2. `bash /home/pedro/dev/despachos/rpv-restauro/cpu.sh cargo clippy --release -p rpv-image -p rpv-image-vk --all-targets -- -D warnings` — exit 0. Após o ajuste do runtime de validação, Clippy de `rpv-image-vk --all-targets -- -D warnings` novamente exit 0.
3. `bash /home/pedro/dev/despachos/rpv-restauro/placa.sh run` — exit 0 após corrigir a descoberta do runtime já existente: quatro testes passaram em 4,94 s, validação Vulkan sem erros. Erro contra referência ≤0,0081 código de 10 bits, incluindo quantização UNORM16 (até 0,007806) e margem FP32 de 0,0002. Log e recibo oficiais: `target/restauro/placa/placa.log` e `recibo.txt`, emitidos somente pelo script.
4. `bash /home/pedro/dev/despachos/rpv-restauro/placa.sh check` — exit 0; árvore de crates `5fc17e83df82baee3b67d64d27a3bf7efdaa79dd`.
5. `git diff --check` — exit 0; `git diff --exit-code` dos vetores noise, testes guard/jobs, suíte de produção e guards — exit 0. Nenhum teste ou portão afrouxado.
6. `bash /home/pedro/dev/despachos/rpv-restauro/cpu.sh gitnexus analyze --index-only --workers 4` — exit 0 em 57,9 s; índice local atualizado sem geração de instruções nem embeddings.

Falhas intermediárias corrigidas: orçamento excedido com buffer separado, stride extra do array de direções no Naga, duas iterações apontadas pelo Clippy e camada de validação ausente no caminho padrão. Decisões e alternativas em `DECISOES_RUN.md`.

## Próximo pedaço

- Etapa 1 fechada; nenhuma prova de placa dela pendente. O motor executa o portão completo antes de avançar.
- Próximo passo exato: ler o contrato 2 do plano, mapear os produtores CPU/GPU de H.264/HEVC/AV1/VP9 e definir o campo de passo do quantizador, registrando a escolha antes de implementar a calibração e `restore::level`.
- Não repetir referência/deband nem trocar `Settings` por parâmetro de quadro. Não alterar guards, RUN_GATE, vetores antigos ou o player instalado. O runtime de validação está em `target/vulkan-validation` (symlink para o checkout principal); o recibo da placa vale somente enquanto a árvore de crates não mudar.
