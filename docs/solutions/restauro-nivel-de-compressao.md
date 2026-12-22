# Nível de compressão por quadro

Medição local em 14/11/2026. O nível vem do fluxo, não do bitrate. A etapa 2 apenas transporta o nível e prepara a força: nenhum filtro de limpeza está ativo.

## Contrato e extração

`VideoMetadata::quantizer: Option<Quantizer>` acompanha o quadro e sua referência, inclusive reordenação, download da placa, repetição por ocultação e `show_existing_frame`. `None` significa desconhecido. O construtor comum inicia todos os demais codecs em `None`.

- H.264: QPY = `26 + pps.init_qp + slice.qp_delta`, convertido pela escala de dequantização de seis posições e potência de dois. Média dos passos de todas as fatias; uma imagem sintética de referência ausente fica desconhecida.
- HEVC: QPY = `26 + init_qp_minus26 + slice.qp_delta`. Média dos passos dos segmentos; segmento dependente herda o QP do último independente. A leitura usa `slice::parse` sobre as NALs já delimitadas pelo parser. Falha de leitura não fabrica valor.
- Os QPY de H.264/HEVC mantêm o sinal. O offset de profundidade da especificação e a conversão para códigos de 8 bits se cancelam; não se divide novamente por quatro em Main10.
- AV1 e VP9: índice base de luma pela tabela AC da profundidade (8/10/12), dividido por oito (escala Q3 do transformado) e por `2^(depth-8)`. Os 768 valores são conferidos contra as tabelas nativas de cada decodificador de software.

Fontes: [H.264, 7.4.3 e 8.5](https://www.itu.int/rec/T-REC-H.264), [HEVC](https://www.itu.int/rec/T-REC-H.265), [AV1, Ac_Qlookup](https://aomediacodec.github.io/av1-spec/av1-spec.pdf), [VP9, 8.6.1](https://storage.googleapis.com/downloads.webmproject.org/docs/vp9/vp9-bitstream-specification-v0.6-20160331-draft.pdf). Implementações locais de dequantização em `rpv-h264sw`, `rpv-hevcsw`, `rpv-av1sw::tables` e `rpv-vp9sw::tables{,_q}`.

A média de fatia é um indicador grosseiro: não mede deltas adaptativos por bloco, matrizes customizadas nem detalhe já perdido numa codificação anterior. Não é um escore universal de qualidade.

## Calibração entre codecs

Fonte determinística gerada em `target/restauro/calibration/source.yuv`: 320×180, 48 quadros a 24 fps, YUV420 de 8 bits, degradê, curva suave, borda móvel e região texturizada com ruído determinístico. SHA-256: `fedf95f84f83fbe623bc0ad7e4e45998c0fa085b3f7f8013e4380d45f36470bf`. Nenhum trecho ou arquivo da biblioteca foi modificado ou enviado para serviço externo.

FFmpeg 9.0.2 de `/home/linuxbrew/.linuxbrew/bin`, quatro threads sob `cpu.sh`. x264/x265 em QP constante (AQ desligado, razões I/P/B unitárias); SVT-AV1 em CRF com AQ desligado, preset 8; VP9 em CRF, deadline good, cpu-used 4. Todos os argumentos e a geração da fonte estão em `scripts/restauro-calibrate.py`.

Erro real = `sqrt(mean((Y_decodificado - Y_fonte)^2))` nos 2.764.800 pixels de luma de cada codificação, na ordem de apresentação. A sonda nativa leu 48 quadros conhecidos de cada arquivo; FFmpeg apenas codificou e forneceu os pixels do oráculo. A tabela no código interpola os pares passo médio/RMSE de cada codec, com origem (0,0) e saturação no último ponto medido. O erro esperado continua em códigos de luma de 8 bits.

| Codificador | QP/CRF | Passo médio | RMSE real Y |
|---|---:|---:|---:|
| libx264 | 12 | 2.500000 | 0.631103 |
| libx264 | 20 | 6.500000 | 1.404268 |
| libx264 | 28 | 16.000000 | 3.487870 |
| libx264 | 36 | 40.000000 | 6.672120 |
| libx264 | 44 | 104.000000 | 7.213537 |
| libx265 | 12 | 2.500000 | 0.752803 |
| libx265 | 20 | 6.375000 | 1.789413 |
| libx265 | 28 | 16.000000 | 4.223899 |
| libx265 | 36 | 40.000000 | 6.723087 |
| libx265 | 44 | 102.000000 | 7.252877 |
| libsvtav1 | 12 | 6.059896 | 1.362411 |
| libsvtav1 | 24 | 11.463542 | 2.599605 |
| libsvtav1 | 36 | 25.447917 | 5.798673 |
| libsvtav1 | 48 | 60.664062 | 6.586284 |
| libsvtav1 | 60 | 150.945312 | 6.739595 |
| libvpx-vp9 | 8 | 4.130208 | 1.009416 |
| libvpx-vp9 | 20 | 9.132812 | 2.146868 |
| libvpx-vp9 | 32 | 18.468750 | 4.237001 |
| libvpx-vp9 | 44 | 42.890625 | 6.596143 |
| libvpx-vp9 | 56 | 106.036458 | 6.863244 |

Os arquivos, logs, CSVs por quadro e `measurements.json` ficam só em `target/restauro/calibration/`. A curva versionada está em `rpv_image::restore::level::CALIBRATION`; a normalização entre codecs usa estes vinte pontos medidos, além da conversão física das unidades de cada codec.

## Biblioteca e limiares

Nove janelas por arquivo, em `0/9` a `8/9` da duração, seek para quadro-chave e 24 imagens de apresentação por janela: 216 amostras por arquivo. Cada janela reinicia o estado temporal, como numa abertura/seek. O CSV guarda o alvo do seek e o PTS real: o quadro-chave pode anteceder o alvo. A amostra de Kite contém 216 **pacotes de vídeo**: seu codec é MPEG-2, portanto não há leitura de quantizador nem alegação de contagem de quadros decodificados; o resultado em qualquer quadro desse codec é desconhecido/zero por construção.

A coluna Mbps é a taxa total do contêiner, obtida só para caracterizar a variedade da biblioteca. Ela não participa de nenhuma conta de força.

| Arquivo | Codec | Mbps total | Passo mín. / médio / máx. | Erro esperado máx. | Força temporal mín.–máx. | Amostras com força 0 |
|---|---|---:|---:|---:|---:|---:|
| The Third Man (remux) | H264 | 34.602 | 0.8750 / 1.8286 / 2.5625 | 0.6432 | 0.000–0.000 | 216/216 |
| Touch of Evil (remux) | H264 | 40.557 | 0.6250 / 2.7998 / 6.1875 | 1.3439 | 0.000–0.000 | 216/216 |
| Dragonslayer (remux) | H264 | 19.504 | 1.0000 / 5.5839 / 11.0000 | 2.3912 | 0.000–0.000 | 216/216 |
| Kite (remux) | Mpeg2 | 30.676 | desconhecido | 0.0000 | 0.000–0.000 | 216/216 |
| Arion | Hevc | 2.329 | 12.7500 / 17.8275 / 20.0000 | 4.6404 | 0.250–0.500 | 0/216 |
| Videodrome | Hevc | 6.204 | 14.2500 / 24.5833 / 28.5000 | 5.5256 | 0.375–0.750 | 0/216 |
| Ideon | H264 | 3.554 | 2.0000 / 7.2477 / 18.0000 | 3.7532 | 0.000–0.000 | 216/216 |
| The Black Hole | H264 | 2.309 | 2.0000 / 17.5035 / 44.0000 | 6.7060 | 0.000–0.750 | 69/216 |
| A Beira da Loucura | H264 | 9.162 | 0.6875 / 4.7086 / 16.0000 | 3.4879 | 0.000–0.000 | 216/216 |
| Amantes Eternos | H264 | 20.144 | 0.8750 / 4.1782 / 5.5000 | 1.2110 | 0.000–0.000 | 216/216 |
| Jacobs Ladder | Hevc | 7.699 | 5.6250 / 18.7216 / 25.5000 | 5.2132 | 0.125–0.625 | 0/216 |
| Lisa and the Devil | Hevc | 2.230 | 20.0000 / 33.3981 / 40.0000 | 6.7231 | 0.625–1.000 | 0/216 |

Limiar inferior **2,5 códigos RMSE**: o maior erro esperado entre os remux foi 2.391237 (Dragonslayer, passo 11,0). A margem de 0.108763 mantém exatamente zero em todas as amostras dos quatro remux. O limiar superior **6,0** antecede o platô de perda da textura da fonte sintética (~6,7). A rampa linear é `clamp((erro - 2,5) / (6,0 - 2,5), 0, 1)`.

Arion e Videodrome permanecem acima de zero em todas as suas 216 amostras. Não foi necessário elevar o limiar para sacrificar um deles. Os quatro arquivos adicionais variam de 2,230 a 20,144 Mbps totais e incluem AVC e HEVC. Ideon e A Beira da Loucura têm picos instantâneos acima do limiar, mas a força temporal permanece zero nas janelas de 24 quadros: a rampa é aplicada depois da suavização, e o início de cada janela parte do quadro-chave.

## Suavização e cache

EMA do erro esperado, constante de tempo de 350 ms, antes da rampa; degraus de 1/8 e histerese de 0,035 em torno das fronteiras. Suavizar antes da rampa evita que um I de QP baixo desligue a limpeza entre P/B mais comprimidos. Uma sequência inteira abaixo do limiar produz exatamente zero; histórico de material comprimido decai ao atravessar uma cena limpa. Abrir/seek (delta nulo/inválido) reinicia o histórico, e desconhecido zera imediatamente. Em pausa, repetir a mesma identidade e o mesmo quantizador não avança a EMA.

`image_quality::Key` inclui o quantizador por meio de `VideoMetadata`. A decisão de reconstruir pipeline compara exclusivamente `graph::Settings`, que não recebeu campo novo. `Pipeline::prepare_frame` recebe identidade, quantizador e delta de tempo; as palavras por quadro 832/833/834 carregam força, passo e presença no buffer de parâmetros, depois da tabela PQ existente. O shader ainda não as consome, portanto esta etapa não modifica pixels. Um teste de regressão preserva todas as 832 palavras antigas, inclusive antiring/dither/profundidade; o teste de placa altera o quantizador de uma entrada retida, verifica configurações/alocação constantes, e mantém as provas existentes de imagem idêntica.

## Reprodução e evidências locais

1. `bash /home/pedro/dev/despachos/rpv-restauro/cpu.sh cargo build --release -p rpv-probe --bin rpv-compression-probe`
2. `bash /home/pedro/dev/despachos/rpv-restauro/cpu.sh python3 scripts/restauro-calibrate.py` — vinte codificações, 48 quadros conhecidos por codificação; exit 0 em 10,6 s nesta máquina.
3. `bash /home/pedro/dev/despachos/rpv-restauro/cpu.sh python3 scripts/restauro-library.py target/restauro/library-manifest.json` — doze arquivos, 216 amostras cada, asserts de remux e alvos comprimidos; exit 0. Manifesto, CSVs e resumo numérico em `target/restauro/`.
4. Para um arquivo: `bash /home/pedro/dev/despachos/rpv-restauro/cpu.sh cargo run --release -p rpv-probe --bin rpv-compression-probe -- <arquivo> 9 24`. A ferramenta usa somente demuxers/parsers do rpv, sem bitrate ou FFmpeg para obter o passo.
5. `restore_level` cobre zero exato, desconhecido/NaN, monotonia, alternância I/P/B inclusive atravessando o limiar, histórico reiniciado, suavização e pausa. `quantizer` nos quatro crates de software cobre todos os quadros de fixtures em um/dois threads. Os quatro testes `compression::*_gpu_picture_quantizer` usam as mesmas funções de snapshot chamadas pelas sessões de placa, sem exigir uma GPU. A matriz completa está no plano.
6. `bash /home/pedro/dev/despachos/rpv-restauro/placa.sh run` — exit 0, quatro testes em 1,52 s com validação Vulkan limpa; bytes idênticos, CPU/placa/retido e nível alterado sem recriar pipeline. `placa.sh check` — exit 0 para a árvore de crates commitada em `ad635e6`. `cpu.sh cargo test --release -p rpv-image-vk --lib` — 44 passaram, incluindo preservação do ABI anterior e teto 4K de 256 MiB.

Arquivos exatos amostrados (raízes `/media/SSD/`):

- `Filmes/The.Third.Man.1949.1080p.Blu-ray.Remux.AVC.FLAC1.0-CiNEPHiLES.mkv`
- `Filmes/Touch.of.Evil.1958.Reconstructed.1080p.BluRay.REMUX.AVC.FLAC2.0-CALiGARi.DUAL-wastaken.mkv`
- `Filmes/Dragonslayer.1981.1080p.BluRay.Remux.AVC.TrueHD.7.1.Atmos-oldtime.Dual-CM.mkv`
- `Animes/Kite.UNCUT.98.BD1080p.Remux/Kite.UNCUT.98.BD1080p.Remux.mkv`
- `Animes/Arion (1986)/[#AnimeNSK]_Arion_[BD_1920x1080]_[HEVC_10Bit]_(DD161396).mkv`
- `Filmes/Videodrome (1983) (1080p BluRay x265 HEVC 10bit AAC 1.0 Silence)/Videodrome (1983) (1080p BluRay x265 Silence).mkv`
- `Animes/[Armagedon Fansubs] Densetsu Kyojin Ideon/[Armagedon Fansubs] Densetsu Kyojin Ideon 01 [942529CC].mkv`
- `Filmes/The Black Hole (1979)/The Black Hole (1979) [WEBRip] [1080p] [YTS.AM]/The.Black.Hole.1979.1080p.WEBRip.x264-[YTS.AM].mp4`
- `Filmes/A Beira da Loucura.1994.1080p.BluRay.X264-AMIABLE.Dual.Tontom.mkv`
- `Filmes/Amantes.Eternos.2013.1080p.BluRay.DTS.x264-Ivandro.DUAL-N3G4N.mkv`
- `Filmes/Jacobs.Ladder.1990.1080p.BluRay.x265.HEVC.EAC3-SARTRE/Jacobs.Ladder.1990.1080p.BluRay.x265.HEVC.EAC3-SARTRE.mkv`
- `Filmes/Lisa.and.the.Devil.1974.1080p.BluRay.x265/Lisa.and.the.Devil.1974.1080p.BluRay.x265.mp4`

> Scripts de medição citados aqui (`restauro-library.py`) saíram do repositório em 22/12/2026; seguem no histórico do git.
