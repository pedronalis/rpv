# Etapa 6 — croma guiada concluída

Branch `feat/restauro`, worktree `/home/pedro/dev/worktrees/rpv-restauro`, base 71e8c46. Commits de código 9b20546, fd1b47b e 26e3334. Sem instalação, push, PR ou subagentes.

## Feito

- Referência FP64 `restore::chroma_guided`, quatro provas no arquivo contratual e prova unitária explícita dos pesos. Combinação convexa, transição menor na borda alinhada e polar exato em brilho constante, inclusive croma aleatória. Preservação do polar por reexpressão convexa antes da faixa bilateral, sem sharpen adicional.
- Shader modo 0 guiado por sample_code limpo/debandado, antes do grão genérico e medido. Grão genérico do deband adiado com o mesmo PCG somente nessa rota. Seis ChromaLocation, recorte/limites ímpares, 4:2:0 8/10 bits, bypass dos demais formatos. Sem buffer/despacho novo.
- Chave image-chroma-guided=no em arquivo/CLI, cache e todos os construtores; sem linha/texto de painel. Plano etapa 6 marcado, decisões e handoff atualizados.

## Verificação executada

1. `GUARDA_ESPERA_S=540 bash /home/pedro/dev/despachos/rpv-restauro/cpu.sh cargo test --release -p rpv-image -p rpv-image-vk -p rpv`: exit 0 em 65,2 s; quatro provas de croma e pesos, config/CLI/cache, orçamento 4K, vetores antigos e demais testes dos três crates. Log /tmp/quiet-run-agjt861h.log.
2. Referência final: `cpu.sh cargo test --release -p rpv-image --lib --test chroma_guided -- --nocapture`: exit 0 em 0,6 s (2 unitários + 4 integração); transição 0,389797–1,0→0,000214–0,001973 pixel, erro zero com brilho constante nas seis posições. Log /tmp/quiet-run-ymepz9ku.log. Provas vermelhas anteriores: legado não estreitava a borda; só lobo positivo errava 45,582224 códigos de 8 bits na croma com brilho liso. Ambas corrigidas sem enfraquecer o contrato.
3. `cpu.sh cargo clippy --release -p rpv-image -p rpv-image-vk -p rpv --all-targets -- -D warnings`: exit 0 em 7,8 s; log /tmp/quiet-run-v4_kkx_e.log. Após corrigir auxiliar de upload, Clippy final `-p rpv-image-vk --test restore_gpu -- -D warnings`: exit 0 em 4,3 s. Nenhum lint desligado. fmt/check e diff/check: exit 0.
4. `GUARDA_ESPERA_S=540 bash /home/pedro/dev/despachos/rpv-restauro/placa.sh run`: exit 0, 7 provas em 9,88 s; erro final RGBA zero contra referência em 8/10 bits, seis posições, recorte ímpar, polar/separável, limpeza/deband, grão genérico/medido, CPU/placa/retido. Brilho liso e legado com chave desligada byte a byte, validação Vulkan limpa. `placa.sh check`: exit 0; recibo real da árvore fed528777ce21d0a82f4d4f82813bb5f4834a07a. A primeira tentativa detectou alinhamento/dimensão ímpar no auxiliar de upload: corrigido sem trocar fixture, log preservado em target/restauro/placa/placa-odd-upload-failed.log.
5. Portão completo fica para o motor no encerramento; não foi rodado à mão e não há afirmação de que já passou.

## Próximo pedaço

- Etapa 6 não tem pendência. Próximo prompt: etapa 7, medição conjunta de custo, 18 capturas dos arquivos reais, recibo final de placa e fechamento do plano/handoff.
- Não repetir referência/provas das etapas 1–6, calibração ou varredura; não rodar workspace/Clippy inteiro à mão. Não editar guards, scripts do despachante, painel ou instalado. Não instalar nem publicar.
- Recibo atual já é verde. Se a etapa 7 mudar crates, deverá rodar a prova final novamente; custo real e capturas permanecem trabalho da etapa 7.
