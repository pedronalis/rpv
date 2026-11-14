# Etapa 2 — nível de compressão por quadro

Implementada e verificada na branch `feat/restauro`. Sem instalação ou publicação. Portão completo fica para o motor no encerramento.

## Feito

- Campo opcional em VideoMetadata, extratores dos quatro parsers e transporte pelos oito produtores (CPU/placa), inclusive serial/paralelo e quadro retido.
- Curvas de erro medidas em vinte codificações reais da mesma fonte; 12 arquivos reais com 216 amostras cada. Remux todos zero; Arion/Videodrome todos positivos. Kite é MPEG-2/desconhecido (pacotes explicitamente identificados).
- Rampa 2,5/6,0, EMA 350 ms antes da rampa, oito degraus e histerese 0,035. Teste de I/P/B atravessando limiar pegou e corrigiu oscilação.
- prepare_frame recebe nível/delta; chave de cache inclui nível, Settings não muda. Nenhum filtro ou painel novo.
- Sonda nativa, scripts de reprodução e documento completo com fonte dos números; mídia e amostras só em target/restauro.

## Evidências

- `cpu.sh cargo test --release -p rpv-probe --test compression -p rpv-image --test restore_level -p rpv-h264sw -p rpv-hevcsw -p rpv-av1sw -p rpv-vp9sw --test quantizer --no-fail-fast`: exit 0, 8 provas de nível, 2 da sonda, quatro produtores de software em 1/2 threads.
- `cpu.sh cargo test --release -p rpv-vkvideo --lib compression`: exit 0, quatro produtores de placa (anexação de metadados, sem GPU).
- Unitários dos 13 crates afetados: exit 0. `cpu.sh cargo test --release -p rpv --lib image_quality`: exit 0, 4 testes, cache sem recriar pipeline.
- Clippy dos 14 crates afetados com `--all-targets -- -D warnings`: exit 0 (5,1 s após simplificação H.264); última mudança em prepare_compression conferida com Clippy de rpv-image-vk/rpv, exit 0 (3,5 s). Fmt/diff sem erros.
- `cpu.sh python3 scripts/restauro-calibrate.py`: exit 0, 20×48 imagens; `cpu.sh python3 scripts/restauro-library.py target/restauro/library-manifest.json`: exit 0, 12×216 amostras e asserts de remux/alvos.
- `cpu.sh cargo test --release -p rpv-image-vk --lib`: 44 passaram. Teste novo detectou colisão de palavras no ABI e passou após mover nível para 832/833/834; preserva todas as 832 palavras antigas. Teto de 256 MiB e teste 4K intactos.
- `placa.sh run`: exit 0, quatro provas em 1,52 s, validação Vulkan limpa, bytes preservados com nível alterado e quadro retido. `placa.sh check`: exit 0, árvore `ccc56c3e18336dfa9f7a602d3d69fd8f126189d3`.
- Commits locais: `eca5170` (oito produtores, nível e testes), `816509d` (prepare/cache e ABI), `ad635e6` (sonda e reprodução). Plano marcado, matriz de oito produtores e medições em docs/solutions/restauro-nivel-de-compressao.md. Nenhum teste existente removido/desligado/afrouxado; guards e RUN_GATE intactos.

## O que ficou

- Nenhum requisito de implementação da etapa 2 aberto. O portão completo roda uma vez pelo motor; não foi invocado manualmente.
- Kite é MPEG-2: desconhecido/zero pelo contrato; sua linha identifica explicitamente 216 pacotes, sem inventar quantizador ou contagem de imagens decodificadas.

## Próximo pedaço

- Etapa 2 fechada. Próximo trabalho autorizado do plano: etapa 3, restore::clean (referência CPU, bilateral sem grade de bloco, limite ±k·passo, chave image-clean e shader).
- Consumir as palavras por quadro 832/833/834 (força, passo e conhecido); não reutilizar 13/14/15, que controlam antiring/dither/profundidade. Pipeline::prepare_frame e VideoMetadata::quantizer já fazem o transporte; não adicionar nível a Settings.
- Não repetir calibração/biblioteca nem deband; não mudar tabelas/limiares sem medição nova. A próxima mudança de crates invalida o recibo de placa e deve renová-lo pelo wrapper.
