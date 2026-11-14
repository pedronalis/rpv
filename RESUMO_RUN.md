# Etapa 3 — limpeza proporcional à compressão

Implementada e verificada na branch `feat/restauro`. Nenhuma instalação, push ou PR.

## Feito

- Referência FP64 bilateral 3×3, sigma e limite ±¼·passo·força proporcionais à profundidade; força zero bit a bit. Quatro provas (três do contrato e proporcionalidade/validação adicional).
- Fonte com traço fino, área lisa e textura realmente comprimida com x265 QP40; cabeçalho confirma 26+0+14=40. Fixture HEVC 2.946 bytes; testes leem Y8 original/decodificado, sem ffmpeg.
- Shader modo 9 antes do deband modo 8; passa força/passo por quadro e omite o modo 9 em zero/desconhecido. Duas regiões compactas no scratch compartilhado, sem terceira imagem float; orçamento 4K intacto. Limite reaplicado depois de UNORM16.
- image-clean no arquivo/CLI, padrão no, sem linha/texto novo no painel. Flag CLI ativa image-quality; execuções automatizadas não herdam a chave do arquivo.
- Medições CPU em Arion (PTS 3181470) e Videodrome (PTS 2364112), conferidos contra timestamps da extração nativa. Luma: 1.546.153 pixels alterados, máximo 2,323182820/limite 3,1875 em Arion; 1.966.726, máximo 3,800967229/limite 5,34375 em Videodrome (códigos de 10 bits). Todos os planos em docs/solutions/restauro-limpeza.md e target/restauro/clean/measurement.json.

## Evidências

- `cpu.sh cargo test --release -p rpv-image --test restore_clean -- --nocapture`: exit 0, quatro testes. Traço MSE 112,315049226 → 82,910195700; lisa 0,704545455 → 0,700288253; textura 46,995332792 → 26,123324713. Filtro identidade provisório reprovou a prova do traço antes da implementação.
- `cpu.sh cargo test --release -p rpv-image -p rpv-image-vk`: exit 0; 46 unitários do grafo, vetores antigos e testes 4K preservados. Provas novas de ordem/bypass e memória reprovaram antes da implementação e passaram depois.
- `cpu.sh cargo test --release -p rpv`: exit 0, incluindo config/CLI/cache/guard; 122,7 s de máquina no total. `cpu.sh cargo clippy --release -p rpv-image -p rpv-image-vk -p rpv --all-targets -- -D warnings`: exit 0 (44,9 s com espera por build lock). Fmt/check e diff sem erros.
- `cpu.sh python3 scripts/restauro-clean-fixture.py`: exit 0 (QP verificado, 2.946 bytes). `cpu.sh cargo build --release -p rpv-image --example restore-clean` e `cpu.sh python3 scripts/restauro-clean-measure.py`: exit 0 (medição 1,4 s).
- Commits locais: b7501c2 (referência/fixture/medição), b1dc8c5 (shader/config/CLI/provas). `placa.sh run`: exit 0, cinco provas em 7,28 s, validação Vulkan limpa, duas forças e identidade em zero, erro ≤0,0081 código de 10 bits. `placa.sh check`: exit 0.

## O que ficou

- Nenhum requisito da etapa 3 pendente. A etapa não instala nem publica. O portão completo roda uma vez pelo motor no encerramento; não foi invocado manualmente.
- As medições de custo das quatro frentes e capturas finais pertencem à etapa 7, como previsto no plano; não foram antecipadas.

## Próximo pedaço

- Etapa 3 fechada, sem CONTINUA_RUN. Próximo trabalho autorizado: etapa 4 de docs/plans/2026-11-14-imagem-arquivo-comprimido.md, medição do grão (referência, varredura de quadros-chave e cache).
- Não repetir limpeza, calibração da etapa 2, medições reais ou prova de placa desta árvore. Não mexer em guards/portão, não instalar nem publicar.
- Palavras 832/833/834 = força/passo/conhecido; 835 = flags fixos deband/clean. Nunca colocar metadados por quadro em Settings nem reutilizar 13/14/15. O recibo de placa perde validade quando crates mudar.
