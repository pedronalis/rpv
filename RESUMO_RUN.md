# Etapa 5 — síntese do grão concluída

Branch `feat/restauro`, worktree `/home/pedro/dev/worktrees/rpv-restauro`. Base 325035d. Commits de código: 599b1be e e61362a. Sem instalação, push, PR ou subagentes.

## Feito

- Gerador/tabela AV1 compartilhados, referência synthesize e cinco provas de determinismo, amplitude ≤10%, forma, vazio, intensidade e rampa. Precisão interna de 12 bits conserva o grão fraco; AV1 de fluxo mantém sua aritmética.
- Grão por último depois da croma, modelo no cache e semente por quadro; intensidade faltante nunca negativa, rampa de 1 s só em quadros novos. Config/CLI image-grain=no fora do painel. Bypass HDR/formatos não suportados/AV1 com grão de fluxo.
- Prova GPU implementada e aprovada; orçamento 4K preservado. Plano etapa 5 marcado e decisões/solução/handoff atualizados.

## Verificação executada

1. `GUARDA_ESPERA_S=540 bash /home/pedro/dev/despachos/rpv-restauro/cpu.sh cargo test --release -p rpv-image -p rpv-image-vk -p rpv-av1sw -p rpv-core -p rpv-vkvideo -p rpv`: exit 0 em 147,0 s, incluindo as cinco provas grain_synth; log /tmp/quiet-run-ppwd601t.log.
2. `GUARDA_ESPERA_S=540 RPV_CONFORMANCE_FILTER=film_grain RPV_AV1SW_REQUIRE_EQUAL=4 bash /home/pedro/dev/despachos/rpv-restauro/cpu.sh cargo test --release -p rpv-av1sw --test conformance -- --ignored --nocapture`: exit 0, 4 vetores/40 quadros iguais ao libdav1d, 0 diferentes/fora/erros; log /tmp/quiet-run-u0pchiul.log.
3. `GUARDA_ESPERA_S=540 bash /home/pedro/dev/despachos/rpv-restauro/cpu.sh cargo clippy --release -p rpv-image -p rpv-image-vk -p rpv-av1sw -p rpv-core -p rpv-vkvideo -p rpv --all-targets -- -D warnings`: exit 0 em 8,8 s; log /tmp/quiet-run-q3yylwfg.log. Nenhum lint desligado.
4. `GUARDA_ESPERA_S=540 bash /home/pedro/dev/despachos/rpv-restauro/placa.sh run`: exit 0, 6 provas em 9,96 s; erro final contra referência ≤1 código RGBA (8/10 bits), CPU/placa/retido, vazio/fluxo/HDR exatos, validação limpa. `placa.sh check`: exit 0; recibo da árvore 94835cbffd8df5a3dd7a6ede47c79f3864d669cb em target/restauro/placa/.
5. `cargo fmt --all --check` e `git diff --check`: exit 0. Portão completo fica para o motor no encerramento, sem alegar que já rodou.

## Próximo pedaço

- Etapa 5 não tem trabalho pendente. O próximo prompt executa a etapa 6, croma guiada: referência chroma_guided + shader com guia limpo anterior ao grão, mistura com polar_uv e chave oculta padrão no.
- Não repetir síntese/medição/calibração, não rodar o portão completo à mão, não editar guards/painel/instalado. Não criar outro gerador nem parâmetros por quadro em Settings. Custo e capturas dos arquivos reais ficam na etapa 7.
