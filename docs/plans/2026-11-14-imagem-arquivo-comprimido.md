# Imagem para arquivo comprimido (restauro)

Objetivo: arquivo de bitrate baixo (Arion 2,3 Mbps, Videodrome 2,1 Mbps) sai sem faixas, sem sujeira em volta do traço e com grão de volta; arquivo bem codificado (remux) sai idêntico ao de hoje. Quatro frentes, nesta ordem: remoção de faixas no método do mpv, limpeza na medida da compressão, grão medido e ressintetizado, croma guiada pelo brilho. Rede neural de restauração fica fora.

- Branch `feat/restauro`, worktree `~/dev/worktrees/rpv-restauro`, base `feat/mistura` 9390150 (o instalado é 9fb546e da mesma branch; a diferença é só de documentos).
- Execução: `despacha-codex`, `gpt-6.1-sol`/`xhigh`, uma etapa por prompt. Prompts e portões em `/home/pedro/dev/despachos/rpv-restauro/` (fora do worktree; o run não os altera).
- O run não instala, não publica, não mexe no painel de configurações e não roda prova de ritmo do player inteiro.

## Contratos

### Onde o restauro entra

Hoje: `record_video_timed` grava os modos 0 (YCbCr para RGB linear na resolução da fonte, croma por `polar_uv`/`wide_uv`), 1, 2, (6, 7), 3; `record_encode` grava o modo 4 (deband antigo, dither, quantização, na resolução de saída).

Novo: um estágio **restore** antes do modo 0, na resolução da fonte e no domínio codificado (valores de código Y, Cb, Cr, como o mpv faz), lendo pela mesma rota de `sample_code` (cobre quadro de CPU e quadro de placa) e gravando planos restaurados que o modo 0 passa a ler.

Ordem dentro do estágio, fixa:

1. **limpeza** (Y, Cb, Cr), força pelo nível de compressão do quadro;
2. **deband** (Y, Cb, Cr), sobre o resultado da limpeza;
3. **croma guiada**: a reconstrução da croma no modo 0 usa como guia o brilho já limpo e sem faixas, **antes do grão**;
4. **grão**: somado por último, depois de a croma ter sido reconstruída. O guia da croma nunca enxerga o grão sintético.

Invariantes, cada um com teste:

- **Identidade:** com as quatro frentes desligadas, ou ligadas com nível de compressão zero e sem modelo de grão, o estágio não é gravado e a saída é idêntica, byte a byte, à de hoje. Os vetores e casos existentes (`tests/noise_reference.rs`, a suíte `scripts/phase7-production-suite.py`, `tests/jobs.rs`, `tests/guard.rs`) continuam passando sem alteração.
- **Formatos:** 4:2:0 de 8 e 10 bits. Qualquer outro formato passa direto, sem estágio.
- **Parâmetro por quadro nunca entra em `graph::Settings`** (mudar `Settings` recria o pipeline em `draw_quality`). Nível de compressão, semente e modelo de grão chegam por `prepare()` (ou equivalente por quadro) e entram na chave de cache do quadro (`image_quality::Key`), para que quadro retido (`Input::Retained`) e pausa mostrem o mesmo resultado.
- **Memória:** o teste `four_k_paths_fit_without_half_precision_or_a_third_float_image` e o `BUDGET` de 256 MiB ficam como estão. Os planos restaurados são compactos (Y em 16 bits, CbCr em 2×16 bits na resolução da croma), não uma terceira imagem float.
- **Todos os produtores:** o nível de compressão é preenchido por todo produtor de quadro H.264, HEVC, AV1 e VP9, de placa e de software. Codec sem leitura do nível vale "desconhecido", que significa sem limpeza. Nenhum caminho fica com valor inventado.
- **Deband antigo:** `rpv_image::noise::Deband`, `noise::deband` e os 1817 vetores ficam no repositório, intactos. A produção deixa de chamá-los quando `image-deband` está ligado; o modo 4 fica só com dither e quantização.

### Referência de CPU (crate `rpv-image`, módulo novo `restore`)

Toda frente tem uma função de referência em CPU, determinística, em ponto flutuante de precisão dupla onde a ordem das contas importa, e um arquivo de teste com o nome exato abaixo. O shader é provado contra essa referência.

| Frente | Função de referência | Arquivo de teste (`crates/rpv-image/tests/`) |
|---|---|---|
| Deband | `restore::deband` | `restore_deband.rs` |
| Nível de compressão | `restore::level` (passo do quantizador para força) | `restore_level.rs` |
| Limpeza | `restore::clean` | `restore_clean.rs` |
| Medição do grão | `restore::grain::measure` | `grain_measure.rs` |
| Síntese do grão | `restore::grain::synthesize` | `grain_synth.rs` |
| Croma guiada | `restore::chroma_guided` | `chroma_guided.rs` |

Prova de placa: alvo de teste chamado `restore_gpu` (no crate que conseguir criar o dispositivo sem janela, como `crates/rpv-vkvideo/tests/motion_gpu.rs`), todos os testes `#[ignore]`, localizando dados por `env!("CARGO_MANIFEST_DIR")`. Roda só por `bash /home/pedro/dev/despachos/rpv-restauro/placa.sh run`.

### 1. Deband (método do mpv)

- Algoritmo do libplacebo (`pl_shader_deband`): por iteração, média de quatro amostras em direções pseudoaleatórias a uma distância aleatória até o raio; troca o pixel pela média só quando a diferença fica abaixo do limiar daquela iteração; grão opcional no fim. Fonte de referência: código do libplacebo 7.360 (cabeçalho local `/usr/include/libplacebo/shaders/sampling.h`; o `.c` vem do repositório público). Os padrões e a escala do limiar são conferidos na fonte, não citados de memória. Padrões do cabeçalho: `iterations = 1`, `threshold = 3.0`, `radius = 16.0`, `grain = 4.0`.
- Padrões do rpv = os do mpv/libplacebo, com uma exceção: o grão do deband vale zero em fonte HDR (PQ/HLG), como o libplacebo recomenda.
- Gerador pseudoaleatório próprio do rpv, igual em CPU e placa (inteiro, sem depender de precisão de `sin`), semeado por posição e por quadro.
- Provas da referência: degradê quantizado em faixas de 24 a 64 pixels sai com o maior degrau reduzido pelo menos pela metade; borda acima do limiar sai intocada, bit a bit; textura com variação acima do limiar sai intocada; mesma entrada e semente dão a mesma saída.

### 2. Limpeza na medida da compressão

- **Nível por quadro:** campo novo que viaja com o quadro (em `VideoFrame`/`GpuFrame` ou em `rpv_core::VideoMetadata`; a escolha fica registrada em "Decisões"). Conteúdo: o passo do quantizador de luma do quadro, normalizado para unidades de código de 8 bits, ou "desconhecido".
  - H.264: `26 + pps.init_qp + slice.qp_delta` (`rpv-h264/src/syntax.rs`), média das fatias do quadro.
  - HEVC: `26 + init_qp_minus26 + slice.qp_delta` (`rpv-hevc/src/slice.rs`), média das fatias.
  - AV1: `quant.base_q_idx` (`rpv-av1/src/parameters.rs`) pela tabela de quantizador da profundidade do vídeo.
  - VP9: `base_q_idx` (`rpv-vp9/src/header.rs`) pela tabela da profundidade.
  - A normalização entre codecs é calibrada por medição, não por fórmula de memória: a mesma fonte codificada com `libx264`, `libx265`, `libsvtav1` e `libvpx-vp9` em cinco qualidades cada, erro real medido contra a fonte, tabela ou curva resultante gravada em `rpv-image` com o teste `restore_level.rs`.
- **Força:** `restore::level` converte passo em força entre 0 e 1 por uma rampa com dois limiares calibrados nos arquivos reais. Abaixo do limiar de baixo a força é exatamente 0 e o estágio de limpeza não é gravado. A força é suavizada no tempo (quadros I, P e B têm passos diferentes) e quantizada em degraus com histerese, para não piscar.
- **Calibração obrigatória nos arquivos reais (só leitura):** os quatro remux (`/media/SSD/Filmes/The.Third.Man.1949.1080p.Blu-ray.Remux.AVC.FLAC1.0-CiNEPHiLES.mkv`, o `Touch.of.Evil…REMUX`, o `Dragonslayer.1981…Remux`, `/media/SSD/Animes/Kite.UNCUT.98.BD1080p.Remux`) dão força 0 em todos os quadros amostrados; Arion e Videodrome dão força maior que 0. Tabela com o passo medido de pelo menos 12 arquivos da biblioteca em `docs/solutions/restauro-nivel-de-compressao.md`.
- **Filtro:** bilateral sem grade de bloco (o player não sabe onde estão os blocos depois de escala e recorte do decodificador), raio pequeno, sigma de faixa proporcional ao passo, e a mudança de cada pixel limitada a ±k·passo. Pixel nunca muda mais do que o erro que a compressão pode ter causado.
- Provas da referência: força 0 é identidade bit a bit; a mudança máxima respeita o limite ±k·passo em entrada aleatória; em fonte sintética comprimida de verdade (x265 em qualidade baixa), o erro contra a fonte original cai em volta do traço e não sobe nas áreas de textura.

### 3. Grão medido e ressintetizado

- **Modelo:** o mesmo do grão AV1 que o rpv já sintetiza (`crates/rpv-vkvideo/src/grain.rs`, `grain.wgsl`, `crates/rpv-av1sw/src/grain.rs`): curva de amplitude por brilho (pontos de escala), coeficientes autorregressivos (forma e tamanho do grão), relação da croma. A síntese reaproveita esse gerador; não se escreve um segundo gerador.
- **Medição (`restore::grain::measure`, CPU pura):** entra uma lista de quadros decodificados; sai o modelo. Usa os blocos mais lisos (menor variância de baixa frequência) dos quadros menos comprimidos, separa o grão por um passa-altas, estima amplitude por faixa de brilho e a correlação espacial. Quadro sem grão mensurável dá modelo vazio (sem grão), nunca grão inventado.
- **Quando mede:** varredura em segundo plano ao abrir o arquivo, com os decodificadores de software (`rpv-h264sw`, `rpv-hevcsw`, `rpv-av1sw`, `rpv-vp9sw`), em prioridade baixa, sobre quadros-chave espalhados pelo arquivo (são os mais preservados). O precedente é a miniatura decodificada em segundo plano da tela inicial. Resultado guardado em `~/.cache/rpv/grao/`, com chave por caminho, tamanho e data do arquivo. Enquanto a medição não chega, não há grão; quando chega, entra em rampa de 1 segundo.
- **Arquivo AV1 que já traz grão no fluxo:** o grão do fluxo vale; a medição não soma um segundo grão.
- **Intensidade:** o grão devolvido é o que falta. Amplitude sintetizada = amplitude medida nas áreas preservadas menos a amplitude que sobrou no quadro atual (estimada pelo nível de compressão), nunca negativa.
- Provas da referência: grão sintético de parâmetros conhecidos sobre degradê é medido com erro de amplitude de até 15% e a forma (correlação no primeiro vizinho) com erro de até 0,1; imagem sem grão dá modelo vazio; a síntese é determinística por semente e sua amplitude medida bate com o modelo em até 10%.

### 4. Croma guiada pelo brilho

- Bilateral conjunta: cada amostra de croma em resolução cheia é uma combinação de amostras de croma vizinhas com pesos não negativos que somam 1, onde o peso cai com a diferença de brilho entre o pixel e a posição da amostra. Combinação convexa: o resultado fica sempre dentro do intervalo das amostras vizinhas, logo não inventa cor.
- Onde o brilho é liso (sem borda), o resultado é o da reconstrução atual (`polar_uv`), por mistura contínua. A posição da amostra de croma (`ChromaLocation`) é respeitada como hoje.
- Provas da referência: saída dentro do mínimo e máximo das amostras do suporte em entrada aleatória; em borda de cor alinhada com borda de brilho, a largura da transição de croma cai em relação a `polar_uv`; em área lisa a diferença para `polar_uv` é nula ou abaixo de 1 código de 10 bits.

### Chaves

| Chave (`rpv.conf` e linha de comando) | Padrão | Efeito |
|---|---|---|
| `image-deband` (existente) | como hoje | passa a ligar o deband novo |
| `image-clean` | `no` | limpeza na medida da compressão |
| `image-grain` | `no` | grão medido e ressintetizado |
| `image-chroma-guided` | `no` | croma guiada pelo brilho |

Todas dependem de `image-quality=yes`. As três novas seguem a sintaxe de `image-deband` na linha de comando e **não ganham linha no painel de configurações** (linha nova é mudança de tela, fora deste plano). Ficam desligadas por padrão até o Pedro aprovar a olho.

### Custo

Com as quatro frentes ligadas, o estágio restore soma no máximo 3,0 ms por quadro em fonte 1080p com a placa aquecida (RTX 3080 Ti), medido no `restore_gpu` e gravado em `target/restauro/custo.json` junto com o custo em 4K e o custo logo depois de a placa ficar parada (estado de energia baixo, 2 a 3 vezes mais lenta por 0,3 a 0,45 s). O teto de 3,0 ms é teste; os outros dois números são registro.

## Etapas

Portão de toda etapa (`gate.txt` + `etapa.sh <N>`): etapa marcada `[x]` aqui, árvore commitada, teste da etapa, `cargo fmt --all --check`, Clippy `-D warnings` e a suíte do workspace, tudo pelo guard de CPU. Custo medido na base: ~6 min de máquina por rodada de portão (4 núcleos, prioridade baixa), sem PC parado.

- [x] 1. **Estágio restore e deband.** Planos restaurados, estágio antes do modo 0, invariante de identidade, deband do libplacebo em CPU e shader, `image-deband` ligado ao deband novo. Prova: `etapa.sh 1` (`restore_deband`). Prova de placa oportunista: `placa.sh run`. 🔍
  - Evidência (14/11): `cpu.sh cargo test --release -p rpv-image -p rpv-image-vk` e Clippy dos crates com `--all-targets -- -D warnings`: exit 0; seis provas de `restore_deband`, vetores antigos e teste 4K preservados. `placa.sh run`: quatro testes passaram, validação Vulkan limpa, identidade byte a byte e erro ≤0,0081 código de 10 bits; recibo em `target/restauro/placa/`. Código: a902c59, e794c8a, 0905a3b. Portão completo executado pelo motor no encerramento.
- [x] 2. **Nível de compressão.** Campo por quadro em todos os produtores H.264/HEVC/AV1/VP9, calibração entre codecs, rampa com histerese, tabela dos arquivos reais. Prova: `etapa.sh 2` (`restore_level` e `docs/solutions/restauro-nivel-de-compressao.md`). Custo extra estimado: ~20 min; medido: 10,6 s nas vinte codificações pequenas pelo guard de CPU. 🔍
  - Evidência (14/11): `cpu.sh cargo test --release -p rpv-image --test restore_level -p rpv-probe --test compression -p rpv-h264sw --test quantizer`: exit 0 (8+2+1 testes); `quantizer` dos outros três produtores de software e `rpv-vkvideo --lib compression`: exit 0 (todos os quadros com 1/2 threads, quatro snapshots de placa). `rpv --lib image_quality`: 4 passaram, nível muda cache sem recriar pipeline. `rpv-image-vk --lib`: 44 passaram, incluindo preservação do ABI e orçamento 4K. Clippy afetado com `--all-targets -- -D warnings` e fmt: exit 0. `cpu.sh python3 scripts/restauro-calibrate.py` e `restauro-library.py target/restauro/library-manifest.json`: exit 0 (20×48 imagens, 12×216 amostras). `placa.sh run`: exit 0, quatro testes em 1,52 s, identidade byte a byte com metadado alterado/retido, validação limpa; `placa.sh check`: exit 0. Código e ferramentas: eca5170, 816509d, ad635e6. Portão completo executado pelo motor no encerramento.
  - Cobertura por produtor (fixtures reais dos parsers/decodificadores; placa usa o mesmo ponto de anexação de metadados chamado pela sessão):

    | Produtor | Teste |
    |---|---|
    | `rpv-h264sw::Decoder::prepare` | `rpv-h264sw/tests/quantizer.rs`, todos os 48 quadros com 1/2 threads |
    | `rpv-hevcsw::Decoder`, serial e paralelo | `rpv-hevcsw/tests/quantizer.rs`, todos os 48 quadros com 1/2 threads |
    | `rpv-av1sw::to_video` | `rpv-av1sw/tests/quantizer.rs`, todos os 10 quadros com 1/2 threads |
    | `rpv-vp9sw::Frame::to_video` | `rpv-vp9sw/tests/quantizer.rs`, todos os 4 quadros com 1/2 threads |
    | `rpv-vkvideo::Session` (H.264) | `compression::tests::h264_gpu_picture_quantizer`, 48 imagens |
    | `rpv-vkvideo::HevcSession` | `compression::tests::hevc_gpu_picture_quantizer`, 48 imagens |
    | `rpv-vkvideo::Av1Session` | `compression::tests::av1_gpu_picture_quantizer`, 48 imagens |
    | `rpv-vkvideo::Vp9Session` | `compression::tests::vp9_gpu_picture_quantizer`, 48 imagens |

- [x] 3. **Limpeza.** Filtro em CPU e shader, força por quadro via `prepare`, chave `image-clean`. Prova: `etapa.sh 3` (`restore_clean`). Prova de placa oportunista.
  - Evidência (14/11): `cpu.sh cargo test --release -p rpv-image --test restore_clean -- --nocapture`: exit 0 (quatro provas, três do contrato); fixture x265 QP40 real de 2.946 bytes, MSE do traço 112,315049226→82,910195700, lisa 0,704545455→0,700288253, textura 46,995332792→26,123324713. `cpu.sh cargo test --release -p rpv-image -p rpv-image-vk` e `cpu.sh cargo test --release -p rpv`: exit 0; ordem/bypass, memória 4K, vetores antigos, config e CLI preservados. Clippy dos três crates `--all-targets -- -D warnings` e fmt/check: exit 0. `placa.sh run`: exit 0, cinco provas em 7,28 s, limpeza isolada e antes do deband contra referência (erro ≤0,0081 código de 10 bits), duas forças, CPU/placa/retido, identidade byte a byte e validação Vulkan limpa; `placa.sh check`: exit 0. `cpu.sh cargo build --release -p rpv-image --example restore-clean` + `cpu.sh python3 scripts/restauro-clean-measure.py`: exit 0, 1,4 s; Arion (3181,470 s): 1.546.153/2.073.600 pixels de luma alterados, mudança máxima 2,323182820 ≤3,1875; Videodrome (2364,112 s): 1.966.726/1.987.048, máxima 3,800967229 ≤5,34375 (códigos de 10 bits). Três planos e reprodução em `docs/solutions/restauro-limpeza.md`; dados em `target/restauro/clean/`. Código: b7501c2, b1dc8c5. Portão completo fica para o motor no encerramento.
- [x] 4. **Medição do grão.** `restore::grain::measure`, varredura em segundo plano, cache por arquivo. Prova: `etapa.sh 4` (`grain_measure`). 🔍 (dado salvo em disco, concorrência com a reprodução)
  - Evidência (14/11): `cpu.sh cargo test --release -p rpv-image -p rpv`: exit 0, 120,9 s; sete provas de `grain_measure` (amplitude ≤15%, primeiro vizinho ≤0,1 em 8/10 bits, relação croma, vazio/determinismo/curva e persistência) e sete de varredura/cache (quatro decodificadores nativos, cancelamento/prioridade real, cache atômico/versão/corrupção, identidade por caminho/tamanho/data e integração Playback). Clippy afetado `--all-targets -- -D warnings`, fmt/check e diff: exit 0. `cpu.sh cargo build --release -p rpv --example grain-measure` e `cpu.sh python3 scripts/restauro-grain-measure.py target/restauro/grain-manifest.json`: exit 0, varredura conjunta 6,8 s, seis quadros-chave por arquivo; Arion 2,080 s (vazio: sem inovação mensurável nas áreas preservadas), Videodrome 1,465 s (Y), The Black Hole 0,851 s (Y/Cb/Cr), ID:INVADED 01 digital 2,319 s (vazio nos três planos). Modelos completos em `target/restauro/grain/`, tabela/curvas/AR e reprodução em `docs/solutions/restauro-grao-medido.md`. Síntese/rampa continuam na etapa 5; nenhuma instalação nem prova de ritmo antecipada. Portão completo fica para o motor no encerramento.
- [x] 5. **Síntese do grão.** Grão do modelo medido somado no fim do estágio, rampa de entrada, chave `image-grain`, sem dobrar grão em AV1 com grão no fluxo. Prova: `etapa.sh 5` (`grain_synth`). Prova de placa oportunista.
  - Evidência (14/11): `cpu.sh cargo test --release -p rpv-image -p rpv-image-vk -p rpv-av1sw -p rpv-core -p rpv-vkvideo -p rpv`: exit 0 em 147,0 s, cinco provas `grain_synth`, cache/rampa/config/CLI, metadados AV1 de software/placa, orçamento 4K e vetores anteriores preservados. `RPV_CONFORMANCE_FILTER=film_grain RPV_AV1SW_REQUIRE_EQUAL=4 cpu.sh cargo test --release -p rpv-av1sw --test conformance -- --ignored --nocapture`: exit 0, quatro vetores/40 quadros iguais ao libdav1d. Clippy dos seis crates afetados `--all-targets -- -D warnings`: exit 0 em 8,8 s; fmt/check e diff/check: exit 0. `placa.sh run`: exit 0, seis provas em 9,96 s; síntese em 8/10 bits contra referência após croma (erro final RGBA ≤1 código), CPU/placa/retido, vazio/fluxo/HDR byte a byte, validação limpa. `placa.sh check`: exit 0, árvore de crates 94835cbffd8df5a3dd7a6ede47c79f3864d669cb. Código: 599b1be, e61362a. Portão completo fica para o motor no encerramento.
- [x] 6. **Croma guiada.** Referência e shader, mistura com `polar_uv`, chave `image-chroma-guided`. Prova: `etapa.sh 6` (`chroma_guided`). Prova de placa oportunista.
  - Evidência (14/11): `cpu.sh cargo test --release -p rpv-image -p rpv-image-vk -p rpv`: exit 0 em 65,2 s; quatro provas `chroma_guided` e prova unitária dos pesos, config/CLI/cache, orçamento 4K e vetores anteriores. Referência final reconferida por `cpu.sh cargo test --release -p rpv-image --lib --test chroma_guided -- --nocapture`: exit 0 em 0,6 s; combinação convexa, largura de transição 0,389797–1,0→0,000214–0,001973 pixel nas seis posições, erro zero em brilho constante mesmo com croma aleatória. Clippy dos três crates `--all-targets -- -D warnings`: exit 0 em 7,8 s; Clippy final do alvo `restore_gpu`: exit 0 em 4,3 s; fmt/check e diff/check: exit 0. `placa.sh run`: exit 0, sete provas em 9,88 s, erro final RGBA zero contra referência em 8/10 bits, seis posições, recorte ímpar, polar/separável, limpeza/deband, grão genérico/medido e CPU/placa/retido; brilho liso e caminho desligado byte a byte, validação limpa. A primeira prova detectou e corrigiu alinhamento/dimensão ímpar no auxiliar de upload, sem trocar o fixture nem afrouxar teste. `placa.sh check`: exit 0, árvore de crates fed528777ce21d0a82f4d4f82813bb5f4834a07a. Código: 9b20546, fd1b47b, 26e3334. Portão completo fica para o motor no encerramento.
- [x] 7. **Fechamento.** `placa.sh run` verde no commit final (referência contra shader nas quatro frentes, identidade, custo), `target/restauro/custo.json`, 18 recortes lado a lado em `target/restauro/capturas/` (Arion, Videodrome e um remux; desligado e ligado; três cenas cada), este plano e o `handoff.md` atualizados. Prova: `etapa.sh 7`. Custo: ~10 min de placa, só quando o guard de tela admitir (tela acesa e player do Pedro parado); senão a etapa espera fora da sessão.
  - Evidência (14/11): `GUARDA_ESPERA_S=540 bash /home/pedro/dev/despachos/rpv-restauro/placa.sh run`: exit 0, 12 testes em 36,58 s, validação Vulkan limpa, shader contra referência nas quatro frentes, todas as 16 combinações CPU/placa/retido em 8/10 bits e identidade exata em zero sem modelo. Recibo real da árvore final de crates `a04d428f506a4d85c24ac77f99cb3506380145af`, código final 41ec652. `cpu.sh cargo test --release -p rpv-image-vk`: exit 0 em 14,5 s; Clippy do crate `--all-targets -- -D warnings`: exit 0 em 4,9 s. `cpu.sh python3 scripts/restauro-captures-verify.py`: exit 0 em 1,1 s, 18 PNG exatos, nove PTS/modelos/forças conferidos. Conferidos visualmente os nove pares. Detalhes e ressalvas abaixo; portão completo reservado ao motor no encerramento.

Fora deste run, para depois do olho do Pedro nas capturas: instalar, prova de ritmo do player inteiro na tela real, ligar as chaves por padrão, linhas no painel.

## Evidências de fechamento

RTX 3080 Ti, fonte 10-bit 1080p ou 4K, saída RGBA8 na mesma resolução, força 1 e modelo AV1 Y. Microbenchmark com dither desligado nos dois pipelines; as capturas usam dither ligado. Tempos de GPU por timestamps Vulkan, mediana de 40 quadros após ≥0,6 s de aquecimento contínuo. Cada frente é medida isoladamente; o total é medido junto. Custo do restauro = incremento no intervalo conversão/restauro contra o caminho sem frentes. Decodificação, preparação do grão no host e apresentação ficam fora.

| Medição (ms/quadro) | 1080p | 4K |
|---|---:|---:|
| Deband, incremento aquecido | 0,173984 | 0,670464 |
| Limpeza, incremento aquecido | 0,257216 | 0,997696 |
| Croma guiada, incremento aquecido | 1,708256 | 6,775168 |
| Grão, incremento aquecido | 0,074976 | 0,291168 |
| Quatro frentes, incremento aquecido | **1,949472** | **7,755360** |
| Pipeline anterior completo, aquecido | 1,070048 | 4,150528 |
| Pipeline novo completo, aquecido | 3,007616 | 11,854848 |
| Quatro frentes, incremento após 2 s ocioso | **9,372192** | **32,111936** |
| Pipeline anterior completo após 2 s ocioso | 1,071936 | 17,991136 |
| Pipeline novo completo após 2 s ocioso | 11,792032 | 49,874592 |

O teto de 3,0 ms do incremento aquecido passou sem alteração. O arranque ocioso continua caro: a pausa de 2 s é entre submissões próprias, sem forçar clock/energia nem parar trabalho alheio. Não se afirma que as duas primeiras submissões tenham clocks idênticos. Os intervalos brutos de ambas estão no JSON; isso não prova ritmo do player.

- `target/restauro/custo.json`: todas as amostras e intervalos brutos, por frente, aquecido/ocioso e comparação anterior. Passe anterior é o template completo de saída de 9390150, congelado byte a byte só no teste, incluindo deband/dither antigos.
- `target/restauro/capturas/comparar.html`: nove pares sem redimensionar os PNG, desligado à esquerda. `indice.json`: filme, PTS/tempo/quadro, passo, força, modelo medido/efetivo, saída 2560×1440 e coordenadas dos recortes. `target/restauro/verification.json`: hashes, conferência do recorte contra o dump completo da GPU e diferenças por cena.
- Nove quadros reais decodificados por software, selecionados entre 21 candidatos; `-desligado` usa o deband RGB antigo na placa, `-ligado` as quatro chaves novas. Arion: degradê escuro/contorno/vegetação; Videodrome: porta escura/vestido vermelho/rosto e tecido; The Third Man: parede escura/chapéu/roupa e pele. Os nove pares foram inspecionados; o recorte escuro do remux foi deslocado para não incluir a faixa preta codificada no arquivo.
- **Ressalva do remux:** é controle de preservação, não exemplo de defeito de compressão a apagar. Força de limpeza zero nos três. Contra o deband antigo ligado, diferenças máximas de 1 código em 340/748/285 dos 230.400 pixels (escura/borda/textura); o bypass novo em zero é byte a byte igual ao caminho sem frentes. Não se declara identidade exata com o filtro antigo ligado, nem aprovação visual do Pedro.
- Reproduzir os artefatos existentes: `bash /home/pedro/dev/despachos/rpv-restauro/placa.sh run`, depois `bash /home/pedro/dev/despachos/rpv-restauro/cpu.sh python3 scripts/restauro-captures-verify.py`. O manifesto privado selecionado é `target/restauro/capture-manifest.json`; dados e mídia permanecem ignorados pelo Git e locais.

## Riscos

- **Tela apagada segura a etapa 7.** O guard de tela cede com as telas dormindo; a etapa espera por `ESPERA_RUN` com sonda e volta sozinha quando o Pedro estiver no PC e sem player aberto. O código das seis etapas anteriores não depende disso.
- **Defeito de shader só visto na placa.** As etapas 1, 3, 5 e 6 tentam a prova de placa uma vez; se o guard ceder, a pendência é anotada aqui e a etapa 7 a cobra.
- **Nível de fatia não é nível de bloco.** Codificador com quantização adaptativa varia o passo dentro do quadro; o passo da fatia é a média grosseira. A limitação ±k·passo é o que impede dano; a calibração nos arquivos reais mede se a rampa serve.
- **Medição de grão em fonte que nunca teve grão** (anime digital): modelo vazio, nenhum grão. Teste dedicado.
- **Custo na entrada de panorâmica com interpolação ligada:** a mistura já perde atualizações com a placa em energia baixa (defeito aberto no handoff). O restauro soma custo no mesmo instante; o número fica em `custo.json` para a decisão de instalar.

## Decisões

Tomadas:

- Estágio único antes do modo 0, na resolução da fonte e no domínio codificado: é onde as faixas e a sujeira nascem; depois da escala o raio certo vira dezenas de pixels a mais e o grão já foi borrado.
- Nível de compressão lido do próprio fluxo, não o bitrate do arquivo: um anime liso de 3 Mbps pode estar bem codificado; um filme com grão a 3 Mbps não.
- Chaves novas desligadas por padrão e fora do painel: o Pedro julga a olho, lado a lado, antes de valer.
- Medição do grão em varredura à parte, sobre quadros-chave, com cache: o modelo fica estável e pronto em segundos, em vez de derivar durante a reprodução.
- Etapa 1: planos em buffer storage, Y UNORM16 empacotado aos pares e CbCr UNORM16 na resolução de croma; memória transiente compartilhada com a segunda imagem float até o consumo pelo modo 0, com reinicialização explícita da imagem antes da escala. O teste adicional de 4K mostrou que alocação separada ultrapassaria o teto; o teste original e os 256 MiB permanecem intactos. Redução e ampliação passaram na placa com validação Vulkan.
- Etapa 1: PCG inteiro e direções em Q14/distância Q8 iguais em CPU e shader evitam divergência de seleção de texel por sin/cos; discretização angular máxima de 2,8125°. As provas de borda/textura isolam o filtro com grão zero; o degradê usa perfil médio de linhas para separar a remoção de faixas da variação pseudoaleatória. Grão, semente e HDR têm provas próprias; detalhes e alternativas em `DECISOES_RUN.md`.
- Etapa 1: `Settings` preserva o portador público `noise::Deband`, mas a produção usa somente `enabled` e os padrões novos conferidos no libplacebo 7.360; nível, semente e modelo continuam fora de `Settings`. A camada Vulkan já existente no checkout principal é carregada pelos filhos dos testes, sem instalação nem mudança de guard.
- Etapa 2: `VideoMetadata::quantizer` guarda codec e passo físico em códigos de 8 bits; os quatro parsers fornecem o extrator compartilhado pelos oito produtores e pela sonda. Fatias usam média dos passos, não passo do QP médio. AV1/VP9 usam tabela AC por profundidade; QPY com sinal de H26x já cancela a normalização da profundidade.
- Etapa 2: vinte codificações reais da mesma fonte sintética geraram quatro curvas passo→RMSE em `restore::level`. Nos 12 arquivos (216 amostras cada), o maior erro esperado de remux foi 2,391237; limiares 2,5/6,0 preservam os remux e mantêm Arion/Videodrome positivos. Kite é MPEG-2: desconhecido/zero, com pacotes explicitamente identificados na tabela. Dados e mídia só em `target/restauro/`; números e origem documentados em `docs/solutions/restauro-nivel-de-compressao.md`.
- Etapa 2: EMA de erro de 350 ms antes da rampa, degraus de 1/8 e histerese 0,035. Um teste reprovou o bypass imediato de I de QP baixo; suavizar antes da rampa removeu a alternância. Abertura/seek reinicia, desconhecido zera, pausa não avança. `prepare_frame` transporta a força sem consumo pelo shader nesta etapa; chave de cache inclui o metadado, `Settings` fica intacto.

- Etapa 3: bilateral de raio 1, pesos espaciais ½/1/½ separáveis, sigma de faixa ¼·passo com suporte de três sigmas; correção limitada a ±¼·passo·força em códigos nativos. Duas regiões compactas do mesmo SSBO quando limpeza/deband estão juntos, sem terceira imagem float; consumo reaplica o limite após UNORM16. Zero omite o modo 9 e lê a fonte diretamente. O modo 9 precede o 8; parâmetros por quadro continuam nas palavras 832/833/834, flags fixos na 835.
- Etapa 3: chave oculta image-clean fora da lista de opções do painel; arquivo aceita o mesmo booleano de image-deband e CLI usa --image-clean (liga também image-quality). A gravação das opções existentes preserva sua linha. Fixture com ipratio/pbratio=1 para o QP40 ser real no quadro I (cabeçalho confere 26+0+14); original/decodificado preservados para a prova não depender de ffmpeg. Medição real confere PTS do quadro contra o quantizador nativo e usa a força suavizada da etapa 2. Alternativas e limites em DECISOES_RUN.md.

- Etapa 4: `restore::grain::Model` é o próprio `StdVideoAV1FilmGrain` dos dois geradores; persistência versionada enumera os campos, sem padding. FP64 em blocos 16×16 selecionados por brilho/baixa frequência nos quadros menos quantizados, AR causal lag 1 com luma co-localizada para croma. Amplitude vem da mediana de energia da inovação por bloco depois de quantizar AR, e conserva bins zero; piso sigma 0,75 em códigos de 8 bits, calibrado para não promover resíduos digitais. RMS inicial reprovou na biblioteca; a mediana eliminou o falso positivo no controle ID:INVADED. Arion mediu vazio; não se inventa grão. Limite: grão fraco/ausente no arquivo ou de correlação mais longa pode ficar de fora.
- Etapa 4: varredura inicia no ponto único `App::start`, depois do buffering; dono `Playback`, cancelamento RAII/cooperativo sem join na apresentação, resultado por canal. Software de um worker, nice19/SCHED_IDLE/I/O idle, seis seeks espalhados; retenção limitada a 32 milhões de amostras. Cache com chave de caminho canônico/tamanho/mtime, identidade reconferida, checksum/versão e temporário exclusivo+sync+rename. Testes sempre recebem diretório explícito; o caminho pessoal só é escolhido pela aplicação. Alternativas, correções medidas e limites em `DECISOES_RUN.md`.

- Etapa 5: gerador AV1/tabela extraídos para `rpv-image::av1_grain`; decodificador mantém profundidade/arredondamento original e passou 40 quadros bit a bit contra libdav1d. Restauro usa o mesmo gerador a 12 bits internos para preservar delta fracionário na rampa: a síntese nativa em 8 bits reprovou sigma 0,75 (16,7% acima). RMS físico confere nove amplitudes nos três planos, inclusive abaixo do piso da medição, sem relaxar os 10%.
- Etapa 5: templates/LUT/blocos preparados pelo gerador compartilhado em CPU, funções do shader AV1 extraídas no build, buffer de parâmetros dimensionado pela fonte. Soma no modo 0 depois da reconstrução, croma sintética na malha AV1 4:2:0; nenhum guia vê grão. O grão genérico do deband é zero quando image-grain está habilitado ou há grão no fluxo. BUDGET/testes 4K intactos, sem terceira imagem float.
- Etapa 5: restante estimado = medido × (1 − força de compressão suavizada/calibrada); devolvido = medido − restante, não negativo. Modelo efetivo na chave de cache, semente pela identidade e rampa por um segundo da fonte em quadros novos; pausa/retido não avançam. Metadado stream_grain vem dos dois produtores AV1; testes acompanham saídas reais, não referências internas invisíveis. HDR PQ/HLG fica sem síntese medida nesta versão. Chave image-grain=no fora do painel. Alternativas/custos em DECISOES_RUN.md.

- Etapa 6: o alvo polar com antiring é reexpresso por pesos convexos entre a média do lobo positivo e um extremo do suporte, com empates distribuídos por módulo do peso espacial. Depois, pesos multiplicados pela faixa racional 1/(1+(ΔY/σ)²), σ=4 códigos de 8 bits, e normalizados. Sem sharpen adicional nem peso final negativo; preserva exatamente polar em brilho liso, inclusive borda só de cor. Só o lobo positivo reprovou essa equivalência por 45,582224 códigos de 8 bits e foi descartado; suporte/offsets/limites iguais em CPU e shader. Detalhes/prova explícita da normalização em `DECISOES_RUN.md` e testes.
- Etapa 6: modo 0 substitui polar/separável apenas com flag fixo 837 em 4:2:0 8/10 bits; sem novo buffer/despacho. Guia bilinear usa sample_code limpo/debandado em coordenadas absolutas e ChromaLocation. Grão opcional do deband é adiado para depois da croma só na rota guiada, com o mesmo PCG; medido segue no ponto da etapa 5. Flag desligado conserva operações anteriores e provas de identidade. Chave oculta image-chroma-guided=no, configuração/CLI/cache em todos os call-sites; nenhuma linha/texto de painel.

- Etapa 7: força zero sem modelo efetivo desativa os dois despachos e a croma guiada no preparo compartilhado, também quando `set_grain` atualiza o modelo. Regressão vermelha de pixels na GPU antes da correção, seguida de prova dos bytes/despachos exatos; nenhuma tolerância antiga afrouxada. Alternativa de manter deband ativo em zero violaria a identidade.
- Etapa 7: comparação antiga executa na própria GPU o template completo de 9390150, separado da produção; prova cruzada sem filtro contra produção e com filtro contra a referência antiga de CPU sobre a imagem float lida da GPU. O modelo vazio medido de Arion continua vazio e o remux recebe força zero, sem inventar grão/defeito para preencher a comparação. A exigência de defeito visível em todos os recortes do remux conflita com sua preservação; a rota mais próxima é o controle explícito acima. Manter o deband RGB antigo na produção para igualar esses poucos pixels violaria o contrato do modo 4. Alternativas, custo da decisão e provas vermelhas em `DECISOES_RUN.md`.

Descartadas:

- Rede neural de restauração (mesmo bloqueio de treino da interpolação).
- Deblocking alinhado à grade de blocos: o decodificador já aplica o filtro do codec, e o player não conhece a grade depois de recorte.
- Remover o deband antigo do repositório: os vetores dele continuam valendo como regressão do modo 4.
- Parâmetro por quadro dentro de `graph::Settings`: recriaria o pipeline a cada quadro.
