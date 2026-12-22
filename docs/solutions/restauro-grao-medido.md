# Medição de grão por arquivo

Etapa 4 de `docs/plans/2026-11-14-imagem-arquivo-comprimido.md`, 14/11/2026. Esta etapa mede/persiste; não soma grão à imagem.

## Modelo e método

`rpv_image::restore::grain::Model` é um alias de `ash::vk::native::StdVideoAV1FilmGrain`, exatamente o parâmetro dos geradores de `rpv-vkvideo/src/grain.rs` e `rpv-av1sw/src/grain.rs`. Não existe conversão intermediária ou segundo gerador. Persistência versionada enumera todos os campos AV1, inclusive flags, pontos, coeficientes, multiplicadores e offsets; padding nativo nunca vai para disco.

`measure(&[Frame])` recebe planos 4:2:0 em códigos nativos de 8/10 bits e o passo do quantizador de cada quadro. Escolhe quadros com passo até 1,25× o menor conhecido, ou todos se não há passo conhecido. Por plano e faixa de brilho, mantém a metade dos blocos 16×16 com menor variância de baixa frequência (médias 4×4), rejeitando estrutura acima de 4 códigos². Remove o plano ajustado em FP64, ajusta os quatro vizinhos causais de lag 1, quantiza em Q7 e mede a inovação após essa quantização. A mediana da energia por bloco define a amplitude por faixa; evita que poucos blocos de textura/ringing contaminem uma região lisa.

A regressão de croma inclui a luma co-localizada, reduzida 2×2, quando seu residual de baixa frequência é liso. A relação é convertida do domínio de códigos para o domínio anterior à escala do gerador existente. Os modelos mantêm curvas independentes de Cb/Cr, multiplicadores de identidade para índice por código de croma, coeficientes espaciais e o coeficiente adicional de luma.

A sequência gaussiana existente tem desvio próximo de 512; com os shifts escolhidos, a inovação em códigos de 8 bits é aproximadamente escala/8. O piso conservador de sigma 0,75 não transforma resíduos de subcódigo em grão. Bins medidos abaixo dele conservam pontos zero; se todos são zero, o plano tem zero pontos AV1. Não se inventa grão quando ele desapareceu do arquivo. Grão mais fraco que esse piso ou de correlação mais longa que lag 1 pode ficar de fora.

## Varredura e cache

O ponto único `App::start` inicia a varredura depois de iniciar o buffer de reprodução. O proprietário é `Playback`: descartar/trocar o arquivo cancela seu `Scan` antes de descartar o decodificador de reprodução. A abertura só cria a thread; nem metadados do arquivo, nem cache, nem busca/decodificação ocorrem na thread de apresentação. O resultado é consultado por canal sem espera. Um resultado antigo não alcança outro arquivo.

A thread usa nice 19, SCHED_IDLE e I/O idle no Linux. Cada decodificador de software usa um worker: H.264, HEVC, AV1 ou VP9; nenhum dispositivo ou decodificador de placa. Seis seeks em 10%, 26%, 42%, 58%, 74% e 90%, aceitando o PTS do quadro-chave sinalizado pelo container; timestamps repetidos são omitidos. Cancelamento é checado entre pacotes, janelas e antes/depois da medição/publicação. Uma chamada de I/O/decodificação em andamento termina cooperativamente, sem join bloqueante ao fechar. Scans de janelas sucessivas são serializados por uma trava exclusiva da varredura, sem participação da reprodução. Retenção de planos limitada a 32 milhões de amostras (~244 MiB FP64); fontes 4K podem fornecer menos de seis janelas.

Diretório padrão: `$XDG_CACHE_HOME/rpv/grao`, ou `~/.cache/rpv/grao`. A chave contém caminho canônico, tamanho e mtime em nanossegundos. A identidade é reconferida depois da varredura. Cache tem versão, identidade e checksum; leitura limitada a 4096 bytes. Versão antiga, truncamento, campo inválido ou checksum incorreto causam nova medição. Erro de cache não descarta o modelo nem atinge a reprodução. Escrita usa temporário exclusivo no mesmo diretório, `sync_all` e `rename`; leitores concorrentes enxergam o arquivo inteiro anterior ou o novo. Todos os testes injetam diretórios temporários; o construtor de playback dos testes não inicia cache pessoal.

## Arquivos reais

Manifesto privado e caminhos completos: `target/restauro/grain-manifest.json`. Mídia original somente leitura. Modelos AV1 completos: `target/restauro/grain/{0,1,2,3}.grain`; JSON numérico e logs no mesmo diretório. Nenhum caminho ou mídia foi enviado a serviço externo.

A tabela de resultados e os tempos da rodada final estão abaixo. Ponto = `(brilho, escala AV1)`; inovação aproximada = escala/8 em códigos de 8 bits. Os coeficientes são os valores com sinal, antes de adicionar 128. O quinto coeficiente de croma é a relação com luma.

| Arquivo | Quadros-chave | Tempo da varredura | Modelo observado |
|---|---:|---:|---|
| Arion | 6 | 2,080 s | Vazio nos três planos |
| Videodrome | 6 | 1,465 s | Pontos Y/Cb/Cr: 7/0/0 |
| The Black Hole | 6 | 0,851 s | Pontos Y/Cb/Cr: 7/4/4 |
| ID:INVADED 01 (digital) | 6 | 2,319 s | Vazio nos três planos |

### Arion

PTS (s): 708.583000, 1858.356000, 3004.668000, 4149.062000, 5298.251000, 6439.516000.

- Y: pontos `[]`; AR `[-82, 90, 10, 108]`.
- Cb: pontos `[]`; AR `[-65, 80, 12, 96, 0]`.
- Cr: pontos `[]`; AR `[-75, 82, 11, 103, 1]`.

### Videodrome

PTS (s): 528.361000, 1383.173000, 2233.523000, 3080.160000, 3935.431000, 4785.072000.

- Y: pontos `[[16, 0], [48, 6], [80, 10], [112, 13], [144, 19], [176, 20], [208, 21]]`; AR `[-90, 112, -9, 102]`.
- Cb: pontos `[]`; AR `[-44, 46, 25, 90, 0]`.
- Cr: pontos `[]`; AR `[-42, 54, 6, 82, 0]`.

### The Black Hole

PTS (s): 583.708125, 1524.606417, 2462.668542, 3399.270875, 4339.460125, 5278.356417.

- Y: pontos `[[16, 0], [48, 7], [80, 10], [112, 7], [144, 7], [176, 7], [240, 0]]`; AR `[-37, 53, 9, 91]`.
- Cb: pontos `[[80, 8], [112, 0], [144, 11], [176, 23]]`; AR `[-22, 38, 6, 73, 2]`.
- Cr: pontos `[[80, 8], [112, 0], [144, 0], [176, 6]]`; AR `[-15, 33, 3, 60, -7]`.

### ID:INVADED 01 (digital)

PTS (s): 146.876000, 380.943000, 621.934000, 855.417000, 1095.407000, 1331.393000.

- Y: pontos `[]`; AR `[19, -31, 59, 61]`.
- Cb: pontos `[]`; AR `[11, -72, 16, 8, 7]`.
- Cr: pontos `[]`; AR `[28, -60, 33, 34, 1]`.

Arion vazio é o resultado observado: nas áreas lisas dos quadros menos quantizados amostrados, não sobrou inovação acima do piso. Isso não afirma que o filme original não tinha grão nem autoriza sintetizar um modelo fixo. ID:INVADED é o controle digital que a varredura final exige vazio nos três planos. Demon Slayer foi outro candidato: sua luma ficou vazia, mas houve residual mensurável numa faixa rara de Cr; ele não foi declarado controle sem grão nem teve seu resultado apagado. Candidatos/diagnósticos foram preservados em `target/restauro/grain/`.

## Reproduzir

```sh
GUARDA_ESPERA_S=540 bash /home/pedro/dev/despachos/rpv-restauro/cpu.sh cargo test --release -p rpv-image --test grain_measure
GUARDA_ESPERA_S=540 bash /home/pedro/dev/despachos/rpv-restauro/cpu.sh cargo test --release -p rpv --lib grain_scan
GUARDA_ESPERA_S=540 bash /home/pedro/dev/despachos/rpv-restauro/cpu.sh cargo build --release -p rpv --example grain-measure
GUARDA_ESPERA_S=540 bash /home/pedro/dev/despachos/rpv-restauro/cpu.sh python3 scripts/restauro-grain-measure.py target/restauro/grain-manifest.json
```

As sete provas da referência cobrem amplitude ≤15%, primeiro vizinho ≤0,1 em 8/10 bits e correlações 0/0,35/0,65; vazio, determinismo, escolha dos quadros menos comprimidos, entradas inválidas, preservação de todos os campos do modelo, piso digital, pontos zero por brilho e relação de croma conhecida. Os testes do player cobrem recuperação de cache, identidade por caminho/tamanho/data, publicação concorrente/atômica, cancelamento sem espera, prioridade real da thread, troca de identidade durante scan, erro de gravação, consulta pelo playback e os quatro codecs nativos. Não houve instalação, acesso à placa ou prova de ritmo do player inteiro, fora do escopo desta etapa.


## Síntese — etapa 5

O gerador inteiro AV1 7.18.3 e a tabela gaussiana foram extraídos para `rpv-image::av1_grain`; `rpv-av1sw` usa a mesma implementação, com a profundidade original do fluxo. `restore::grain::synthesize` usa esse gerador a 12 bits internos e acrescenta o delta fracionário à imagem FP64, preservando grão mais fraco que um código durante a rampa. Modelo vazio conserva inclusive valores fracionários, exatamente. As funções de ruído/escala do shader são extraídas de `rpv-vkvideo/src/grain.wgsl` no build, sem outro gerador.

A amplitude restante é estimada como a medida × (1 − força de compressão calibrada/suavizada da etapa 2). A síntese devolve medida − restante, nunca negativa, multiplicada pela rampa de um segundo. A rampa avança pelo tempo da fonte em quadros novos; quadro retido e pausa não a avançam. O modelo efetivo participa da chave de cache e a semente vem da identidade do quadro, fora de `graph::Settings`.

O modo 0 soma o delta depois da reconstrução `polar_uv`/`wide_uv`, antes da matriz e transferência. A croma sintética permanece na malha AV1 4:2:0, sem passar pelo filtro de reconstrução: o guia lê só a imagem limpa e sem faixas. O grão genérico do deband é desativado quando a chave de grão medido está habilitada ou o fluxo AV1 já traz grão. O metadado do fluxo acompanha software, placa, cópia e retenção. PQ/HLG não recebem síntese medida nesta versão; `image-grain=no` é o padrão, com opção no arquivo/CLI e sem linha no painel.

`grain_synth` cobre determinismo por semente, identidade exata, amplitude/forma recuperadas pela medição, nove amplitudes (incluindo abaixo de um código), três planos em 8/10 bits, intensidade faltante e rampa congelada em retenção. A energia abaixo do piso intencional da medição é conferida por RMS físico; a tolerância continua 10%. O teste de GPU compara RGBA contra a referência após a croma, nos caminhos CPU/placa, e exige identidade byte a byte para vazio, AV1 com grão do fluxo, HDR e retenção.

```sh
GUARDA_ESPERA_S=540 bash /home/pedro/dev/despachos/rpv-restauro/cpu.sh cargo test --release -p rpv-image --test grain_synth
GUARDA_ESPERA_S=540 RPV_CONFORMANCE_FILTER=film_grain RPV_AV1SW_REQUIRE_EQUAL=4 bash /home/pedro/dev/despachos/rpv-restauro/cpu.sh cargo test --release -p rpv-av1sw --test conformance -- --ignored --nocapture
bash /home/pedro/dev/despachos/rpv-restauro/placa.sh run
```

Custo conjunto, prova visual dos arquivos reais e calibração de HDR continuam na etapa apropriada: custo/capturas na etapa 7; HDR fora desta versão.

> Scripts de medição citados aqui (`restauro-grain-measure.py`) saíram do repositório em 22/12/2026; seguem no histórico do git.
