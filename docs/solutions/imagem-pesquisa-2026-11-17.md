> **Leia primeiro: três pontos deste relatório foram corrigidos pelos testes do fim do arquivo ("Testes fechados depois da pesquisa").**
> 1. A regra de detecção do item 1 (queda ≥ 1,5 em ≥ 3 quadros) dá falso positivo nas alturas 720, 810, 900, 945 e 990; vale a regra com piso por altura.
> 2. O item 2 (cor do monitor) não foi confirmado pelo olho do Pedro numa cena clara; o modo sRGB do M32Q não liga por DDC. Vira chave desligada, fim da fila.
> 3. O item 7: os arquivos a 29,97 fps são ~220 episódios de verdade (não "quase todos extras"), com quadros realmente gravados a 30 fps.

# Pesquisa: qualidade de imagem do rpv sem mudar a obra (17/11)

## Topo (para o Pedro)

**Pergunta antes de tudo:** o monitor principal está no modo de cor "7500 K"; foi escolha sua ou nunca mexeu?

**Posição.** Começar por desfazer a ampliação do estúdio, só nos títulos em que a resolução original aparece com folga, e em paralelo testar 1 minuto o modo sRGB do monitor. O motivo: o desfazer é o maior ganho por título, mas a detecção precisa ser conservadora para não estragar a obra.

**O que muda em relação ao esperado.**
- Em fonte de streaming a pista some: um filme comum dá alarme falso maior que um 720 verdadeiro comprimido. Só o sinal forte é seguro; na amostra, 1 de 10 títulos passou (medi).
- Nesse título, dois jeitos de ampliar empatam quase (diferença de 1 a 5%); escolher às cegas na tela (medi).
- O monitor tem cor mais larga que a do vídeo e o player não converte: provável cor saturada (li no monitor; o efeito é inferência minha).
- Metade dos blocos dos quadros comprimidos não traz dado próprio (medi).

Decisão apertada; a rival mais forte é corrigir a cor primeiro, e ganha se o minuto no modo sRGB mostrar diferença grande.

**Teste que decide.** Feito: curvas em 10 títulos e dois controles. Falta: varredura da biblioteca (~30 min de CPU) e 1 minuto no modo sRGB.

## Resto (para a sessão que executa)

Notas, scripts e saídas: `/home/pedro/.cache/claude-tmp/claude-1000/-home-pedro-dev-active-rpv/2b1cfe70-b4c6-4680-af68-35d31d422bb9/scratchpad/pesquisa-imagem/` (`imagem-notas.md`, `getnative.py`, `getnative_borda.py`, `inverso.py`, `solo2.py`, `out/*.npy`, `qp/qp.py`).

Convenção: **medido** = rodei aqui; **lido** = fonte primária; **estimado** = conta minha.

### Ordem de execução e dependências

1. **Desfazer a ampliação (item 1), detecção** — varredura só em CPU, roda já; diz a parcela real e a lista de (título, altura, núcleo). Nada nela depende da cor.
2. **Cor de saída (item 2)** — em paralelo, 1 minuto do Pedro com o preset sRGB. Precisa fechar **antes dos votos às cegas** do item 1 (escolha bilinear × catrom em Solo Leveling) e dos itens 4–6, porque saturação e branco errados mudam o que parece "mais fiel".
3. **Desfazer a ampliação, caminho em tempo real** — depois do voto; muda o que a escala (6) e a rede 2× recebem.
4. **Quantizador por bloco (item 3)** — muda o limite da limpeza e do deband; fazer antes do 5.
5. **Deband com máscara (item 5)**.
6. **Croma (item 4)** — independente; contorno na croma é o pedaço barato.
7. **Escala 1080→1440 (item 6)** — por último entre os de imagem, porque o desfazer tira parte dos títulos desse caminho.
8. **29,97 com repetição (item 7)** — é frente de ritmo, não de imagem, e atinge poucos episódios (abaixo).

### Item 2 — Saída para o monitor

Fatos medidos na máquina:
- EDID do M32Q (DP-4): primárias R 0,679/0,316, G 0,269/0,643, B 0,144/0,056; área = 1,26× sRGB, 0,93× P3; gama 2,2; entrada declarada 10 bits. XG32V: 1,24× sRGB, 0,92× P3.
- DDC/CI (só leitura, `ddcutil --display 2 getvcp 14`): preset de cor atual = `0x06 7500 K`; o monitor oferece `0x01 sRGB` e `0x02 Display Native`.
- Hyprland 0.56.2: `cm_enabled=true`, preset `srgb` nos dois → o compositor trata o monitor como sRGB e **não converte** nada. O player envia BT.709 sem conversão (`Target::sdr` = primárias 1, saída BT.1886 → identidade para fonte SDR).
- Consequência (inferência, não medida com colorímetro): o EDID descreve o painel, não o modo ativo, e "7500 K" é o nome padrão do código no DDC (pode ser o modo "Normal" da Gigabyte); se o modo ativo usa a gama nativa, BT.709 aparece com a gama do painel (~25% mais área) e branco ~7500 K (azulado em vez de D65). Vale para todo vídeo e para o desktop.

Método recomendado, em ordem:
- **A. Monitor em modo sRGB** (`ddcutil --display 2 setvcp 14 01`; volta com `setvcp 14 06`). Custo 0 ms. Lido (Display Ninja, review do M32Q): o modo sRGB "com brilho ajustável, mas não os canais de cor" reduz a gama nativa de ~125% sRGB para ~100%. Afeta o desktop inteiro.
- **B. Se o modo sRGB do monitor for ruim** (brilho travado, branco errado): Hyprland `cm = "edid"` no `hl.monitor` do M32Q (lido na wiki: "primaries from edid (known to be inaccurate)"). Converte todas as janelas; o branco continua o do preset do monitor, então combinar com preset `6500 K` (`setvcp 14 05`).
- **C. Só no player** (se Pedro quiser o desktop vivo e só o vídeo correto): alvo com primárias do EDID; conversão 3×3 em luz linear + mapeamento de gama simples (BT.709 cabe inteiro dentro do painel, então é só matriz, sem compressão). Custo estimado <0,05 ms. O player já tem `rgb_to_xyz(target.primaries)` e já lê a descrição da saída pelo protocolo de cor do Wayland (`hdr_wayland.rs`), mas só o evento de primárias **nomeadas** (BT.2020 → 9, sRGB → 1, linhas 326–329); com o Hyprland em `srgb` ele recebe "sRGB" e nada muda. Para C: tratar também o evento de primárias numéricas, ou ler o EDID, e levar esse alvo ao caminho SDR.
- Curva: monitor declara gama 2,2; o player entrega BT.1886 sem conversão, como o mpv. Converter 2,4→2,2 escurece sombras → **chave desligada**.
- **10 bits:** 2560×1440@164,85 tem relógio 639,74 MHz (EDID) → 15,35 Gb/s em 8 bits e 19,19 Gb/s em 10 bits. DP 1.2 (HBR2) carrega 17,28 Gb/s úteis; lido (Display Ninja): "painel nativo de 8 bits, aceita 10 bits por dither; DisplayPort 1.2 só leva 10 bits até 120 Hz em 1440p" — bate com a conta (120 Hz = 14,93 Gb/s). Lacuna: a TFTCentral lista DP 1.4 (citado pelo avaliador; não li), e o relógio real do link não é legível sem root (tentei `nvidia-settings` e `/dev/drm_dp_aux*`). Com 1.4 os 19,19 Gb/s caberiam. Motivo que fica de pé nos dois casos: o painel é de 8 bits (Display Ninja), então 10 bits só troca o pontilhado do player pelo do monitor. Recomendação: ficar em 8 bits e melhorar o dither.
- **Dither:** hoje é ruído branco retangular de 1 passo, mesmo valor nos três canais, semente = `source_id` (muda a cada quadro da fonte) — `production.wgsl` ~836 e `kernels.wgsl` 201–209. O libplacebo usa por padrão ruído azul 64×64, **não temporal** ("temporal dithering commonly flickers on LCDs", `dithering.h`). Trocar por ruído azul fixo: custo estimado ~0,01 ms (uma leitura de textura). Ganho pequeno, só em degradê escuro.
- Prova que fecha: (1) Pedro olha 1 minuto com o preset sRGB e volta (grátis); (2) para C, captura do motor de um quadro de pele/céu antes e depois e conta de ΔE com as primárias do EDID (CPU, minutos).

### Item 1 — Desfazer a ampliação do estúdio

Medido (método getnative: desfaz na vertical por altura e núcleo, reamplia, mede o erro; luma, 3 quadros aos 400/640/900 s):
- **Controle sintético** (GNOSIA → 720 bilinear → 1080): queda de 510× em 720 com o núcleo certo; 6,4× com núcleo errado (catrom). O método funciona sem compressão.
- **Mesmo controle depois de x264 CRF 22, 8 bits:** a queda cai para **1,20×** (erro só nas bordas) e 1,11× (imagem toda). A compressão quase apaga a pista.
- **10 títulos do Pedro (alturas 540/600–1000, passo 1, bilinear, catrom, mitchell, b0c0, lanczos3):**
  - **Solo Leveling S01E01 (BD x264): nativo 878.** Razão 2,07 nas bordas; em 13 quadros (`discrim.py`, janela ±8), 8 dão queda em 878 e 5 não dão nada (100, 200, 1000, 1250, 1350 s). Quedas com bilinear por quadro: 3,84 / 3,28 / 2,78 / 2,21 / 2,15 / 1,90 / 1,44 / 1,19.
  - **Núcleo não decidido.** Erro absoluto em 878 (×10⁻⁴), bilinear × catrom: 13,2×13,8; 14,8×15,6; 10,9×11,2; 10,4×10,5; 12,3×12,4; 13,0×13,0; 14,0×13,2; 12,7×12,6. Bilinear menor em 5 de 8, catrom em 2, empate em 1; margens de 1–5%. Mitchell, bicúbica (0;0) e lanczos3 perdem sempre (lanczos3 com erro 1,5–2× maior). Decide por voto às cegas bilinear × catrom no dump do motor.
  - Sem queda clara (≤1,17): GNOSIA (CR), Frieren (BD), Black Clover 001 (BD), Mushoku (BD), Hikaru (NF), Takt Op (WEB), Sangoku (AMZN), Bokurano (720p). TO BE HERO X: quedas de 1,35 espaçadas a cada ~25 linhas = padrão, não nativo.
  - Quedas fracas repetidas em 945, 810, 675, 630, 540 aparecem em vários títulos, todas em razões simples da grade (7/8, 3/4, 5/8).
  - **Controle negativo (filme em película, Double Indemnity 1944 remux BD, 1080 nativo, quadros 1200/2400/3600 s cortados nas barras; arquivo `frames/film_*.y16`):** queda falsa em **810** (3/4). Por quadro (`discrim.py`): 1,14 / 1,23 / **1,40** com bilinear; catrom/mitchell/lanczos3 iguais ou maiores (até 1,39).
  - **Controle positivo comprimido por quadro** (720 verdadeiro, CRF 22): 1,22 / 1,28 / 1,06 com bilinear; catrom 1,19 / 1,25 / 1,05; e o erro absoluto é **menor com catrom e mitchell que com o núcleo certo**. A compressão apaga também a pista do núcleo. Mais colunas não ajudam (1,21 com 1/2 das colunas, `getnative_borda2.py`).
  - Consequência: entre 1,0 e 1,4 o falso e o verdadeiro se sobrepõem, por tamanho de queda **e** por núcleo. Nenhum limiar separa os dois nessa faixa; só queda acima do maior falso medido (1,40) é segura. Frieren/Mushoku/Black Clover em 945 ou 810 ficam **indecididos**, não "nativo 1080".
  - Leitura: com o controle comprimido dando 1,2×, "sem queda" em fonte web **não prova** que é 1080 nativo. Detecção confiável pede mais quadros e as duas direções.
- **Inverso truncado em shader (medido, `inverso.py`):** comparado ao sistema linear exato, ±8 taps erram no máximo 0,52 código de 10 bits e ±12 taps no máximo 0,061 (bilinear e catrom; alturas 720, 810, 873). Os pesos do inverso caem para 0,003 a 6 linhas do centro. Conclusão: duas passadas separáveis de 24 taps reproduzem o descale exato; não precisa resolver sistema na placa.
- Lido (JET guide, teoria): "a vasta maioria do anime moderno sai em 1080p … muitas produções não são produzidas nessa resolução" (540, 720, 810, 900, 873 ou fracionário 843,75); "raramente dá para desfazer o episódio inteiro" (créditos em 1080, cenas com nativo diferente); "pós-processo depois da ampliação, na vasta maioria dos casos, torna a fonte impossível de desfazer"; "NUNCA decidir só pelo gráfico". A lista de nativos conhecidos do JET se declara incompleta.
- Lido (vs-jetpack `vsscale/rescale.py`, MIT, push 17/11/2026): fluxo `Rescale` = descale → `doubled` (2×) → reduz ao alvo → mistura com o original **só na máscara de traço** (`default_line_mask`, Kirsch) e fora da máscara de créditos (`default_credit_mask`: diferença entre original e reampliado, `thr=0.216`, `expand=4`). Suporta altura fracionária e corte.

Método recomendado:
1. **Detecção na varredura de fundo** (por título, CPU): 40–60 quadros espalhados (fora dos 3 min iniciais e finais); luma; vertical e horizontal; alturas 540–1000 passo 1 + fracionário ±0,5 em volta do candidato; núcleos bilinear, bicúbica (0;0,5), (1/3;1/3), (0;0), lanczos3, spline36; erro só nos 15% de pixels de maior gradiente (`getnative_borda.py`). Regra conservadora (aceita só sinal acima do maior falso medido): queda ≥1,5 na mesma altura em ≥3 quadros e ≥25% dos quadros com movimento; a mesma altura vencendo nos quadros que passam; núcleo = o de menor erro absoluto na maioria desses quadros, e se dois ficam a menos de 5% vai para voto às cegas. Aplicada aos dados: Solo Leveling passa (6 quadros ≥1,9); o filme (máx. 1,40) e o 720 comprimido (máx. 1,28) não passam. Ela **perde** nativos muito comprimidos (o controle positivo) — falso negativo é o lado seguro para "não mudar a obra". Como reforço (não obrigatório), queda no eixo horizontal na largura fracionária = altura × 16/9. Medido em Solo Leveling no horizontal com largura inteira: queda fraca em 1562–1563 (1,12–1,15) em 2 de 4 quadros, nada nos outros 2; o certo é 1560,9, fracionário, que não testei (`solo_h.py`). Nenhum outro título da amostra passa. Custo estimado em Rust com o solucionador de banda: minutos de CPU por título; meu numpy levou ~25 s por núcleo para 400 alturas em 3 quadros.
2. **Em tempo real, só no Y, depois do restauro na resolução da fonte** (deband/limpeza/contorno antes, porque o inverso amplifica mosquito): descale em 2 passadas de 24 taps (pesos precomputados por fase) → 2× pelo EDI ou pela rede → 1440 (720 nativo: 2× exato; 878: 2× = 1756 e redução EWA para 1440).
3. **Proteções:** (a) reamplia o descalado com o mesmo núcleo e compara com a fonte; onde a diferença passa do ruído de compressão (ponto de partida `thr` 0,216 da máscara do vs-jetpack, dilatada 4 px) usa o caminho normal: cobre créditos e letreiros em 1080; (b) só troca o traço (máscara de borda) e deixa o resto do caminho normal: preserva grão e textura; (c) chave por cena: se o erro de reampliação do quadro inteiro não for menor que o de uma altura vizinha, desliga naquele plano (em Solo Leveling, 5 de 13 quadros). Essa chave é por plano; um plano escuro ou parado não dá queda e cai no caminho normal, o que é o lado seguro.
4. Croma fica no caminho normal (a croma 4:2:0 já foi gerada em 1080).
- Custo estimado: descale ~0,2 ms; reampliação para a máscara ~0,2 ms; máscara e mistura ~0,1 ms; 2× EDI a partir de 720 ≈ 0,44 × o custo do EDI em 1080 (≈4–5 ms, estimado a partir dos ~10 ms medidos pelo projeto); rede 2× em 720p 9,6 ms (medido pelo projeto). Total com EDI ≈ 9–10 ms, cabe nos 13,8 ms; com a rede ≈ 14–15 ms, estoura.
- Risco vanilla: núcleo ou altura errados dão halo e traço "duplo" → por isso só com detecção forte e a máscara de reampliação. Desfazer certo não afina nem move traço (é o inverso exato da ampliação).
- Parcela: anime 1080p = 57% da biblioteca; na amostra, 1 de 10 títulos passa na regra (10%), o único BD de bitrate alto com nativo fora da grade; com a regra conservadora, fontes de streaming quase nunca passarão (inferência pelo controle). **Prova que fecha:** (a) 1 episódio por série (~150 séries), 13 quadros cada, alturas 540–1000, núcleos bilinear e catrom: meu `discrim.py` levou 110 s para 13 quadros × 5 núcleos × 17 alturas; uma varredura completa em numpy custaria ~4–5 min por série → ~10 h, inviável; em Rust com o solucionador de banda e só 2 núcleos de reamostragem, estimado ~30 min de CPU no total (inferência); (b) captura do motor de Solo Leveling 640 s: caminho normal contra desfazer + 2×, voto às cegas.

### Item 3 — Dano de compressão com dado do decodificador

- Medido (PyAV/FFmpeg `export_side_data=venc_params`, GNOSIA E01 640 s, 24 quadros): QP por macrobloco varia dentro do quadro: p10–p90 de 12–13 a 16–17, extremos de 4–10 a 19–22, com o QP do quadro em 16. Cada 6 de QP dobra o passo: o limite atual (um passo por quadro) erra ~1,6× para cima ou para baixo na maioria dos blocos e até ~4–6× nos extremos.
- Medido: decodificar H.264 1080p 8,4 Mbps em 1 núcleo (FFmpeg) = 3,0 s de CPU para 240 quadros = 12,5 ms/quadro. A parte de entropia é uma fração disso (estimado 30–50%, 4–6 ms por quadro em 1 núcleo, cabe folgado nos 41 ms de um quadro a 24 fps).
- Lido no registro oficial do Vulkan (`vk.xml`, Vulkan-Headers main): o único mapa de quantização é `VK_KHR_video_encode_quantization_map`, só de codificação; nenhuma extensão de decodificação devolve QP. Por isso o mapa precisa sair de um leitor de entropia na CPU.
- Método: no caminho Vulkan, rodar só a entropia do decodificador por software do próprio rpv (`rpv-h264sw`/`rpv-hevcsw` já leem QP por bloco) numa thread, gerar mapa de passo por bloco de 16×16 (H.264) ou CU (HEVC), subir como textura pequena (120×68) e usar no lugar do passo do quadro em `clean_code` e no contorno. Blocos pulados: ver a linha seguinte (propagar o passo da referência).
- **Blocos pulados (medido, FFmpeg `-debug mb_type`, mesmo trecho, 66 quadros):** quadros P têm mediana de **56% dos macroblocos pulados** (mínimo 3%, máximo 100%); quadros I, 0%. Bloco pulado não tem resíduo nem QP próprio: o dano dele é o do bloco de referência. Logo, o mapa por bloco **precisa** propagar o passo da referência para os pulados (seguir o vetor de movimento até o bloco de origem no quadro anterior, ou, como atalho, guardar o passo do mesmo lugar no quadro anterior). Usar o QP do bloco pulado erraria em metade da imagem.
- Pulsação de quadro-chave: já segue o QP do quadro (quadro I tem QP menor). Blocos em cena escura: o mapa por bloco resolve parte, porque a quantização adaptativa do x264 muda o QP justamente em áreas lisas.
- Lido no código: `rpv-h264sw` lê `mb_qp_delta` (`entropy.rs` 313/490, `picture.rs` 1206) e `rpv-hevcsw` aplica `cu_qp_delta` por grupo de quantização (`decode.rs` 142/499/656); o dado já existe, falta expor só a parte de entropia sem reconstruir a imagem.
- Custo placa: ~0 (uma leitura a mais). Custo CPU: entropia num núcleo; se não der para separar a entropia da reconstrução, a decodificação inteira do FFmpeg custou 12,5 ms/quadro num núcleo (medido) e a do rpv não medi.
- Risco vanilla: baixo (só ajusta um limite que já existe).
- Prova que fecha: histograma do QP por bloco em 5 títulos (script pronto, `qp/qp.py`, ~1 min de CPU cada) + medir o custo só da entropia no rpv (build, fora desta rodada).

### Item 4 — Croma

- Lido no código: a limpeza (modo 9) e o deband agem na croma; o **contorno (modo 10) não**: copia a croma sem mexer (`restore_planes`, `dering_source(1u…)`). A ampliação da croma (`chroma_guided`, `production.wgsl` 685–722) é bilateral conjunta guiada pelo brilho (Cauchy, 4×4 taps polares, mistura com o polar antigo grampeado no mín./máx. local) — família do JointBilateral.
- **Candidatos:**
  - **KrigBilateral** (igv, gist atualizado 09/10/2026, **LGPL-3.0**): reduz o brilho à grade da croma em 2 passadas, depois por pixel resolve um sistema de krigagem 8×8 (N=8 amostras, ruído `sigma_nsq` 256/255²) com covariância por distância e por diferença de brilho. Custo estimado: 8×8 Cholesky por pixel de croma ≈ 0,3–0,6 ms em 1080p (inferência). Licença: portar o código para o rpv traz LGPL ao arquivo; reimplementar pela ideia, não.
  - **CfL** (Artoriuz, MIT, push 15/08/2026): regressão linear local croma←brilho misturada pela correlação com a reamostragem normal, depois bilateral. Custo estimado ~0,3 ms. Nenhum número de qualidade lido no repositório.
  - **Contorno na croma**: rodar o modo 10 também em U e V com a máscara de borda do brilho. Custo ~0,1 ms.
- Parcela: croma 4:2:0 é ~100% da biblioteca (H.264/HEVC de consumo); o ganho aparece só em cor saturada junto de traço (vermelho, azul forte), estimo 10–20% dos planos de anime (inferência, não contei).
- Ordem dentro do item: contorno na croma primeiro (barato, mesmo método já aprovado em Y); depois CfL × KrigBilateral × atual.
- Prova que fecha: **teste sintético em CPU** (não roda na placa): pegar 20 quadros RGB de master 4:4:4 (ou PNG de captura de BD reduzida a 960×540 como "verdade"), gerar 4:2:0, reconstruir com bilinear, o guiado atual (porte numpy de `chroma_guided`), CfL e Krig, e medir erro de croma nas bordas. ~1 h de trabalho + minutos de CPU. Depois, dump do motor em 3 quadros (Black Clover, GNOSIA) para voto às cegas.
- Risco vanilla: CfL e Krig podem criar borda de cor onde a correlação brilho-cor é baixa (letreiros coloridos sobre fundo de mesmo brilho) → mistura pela correlação e a prova sintética mede isso.

### Item 5 — Deband sem comer detalhe

- Lido no código: é o algoritmo do libplacebo (1 iteração, limiar 3/1000, raio 16, grão 4 — padrões do libplacebo confirmados em `sampling.h`).
- Método: máscara de detalhe antes do deband (faixa local 3×3 ou Sobel na fonte; acima de ~2 códigos de 8 bits, não mexe), o que permite subir o limiar só no escuro (ex.: 3→5) sem comer textura. É a ideia do GradFun3/detail mask do vs-jetpack; não li o código deles nesta rodada.
- Custo estimado ~0,1–0,2 ms. Risco: baixo com a máscara; subir o limiar sem máscara come grão.
- Prova: dump de 3 cenas escuras com faixa (contagem de degraus no histograma de uma rampa) e de 3 com grão (energia de alta frequência antes/depois). Minutos de placa.

### Item 6 — Escala 1080→1440

- Lido no código: escala de brilho atual é **polar Catmull-Rom raio 2 com antiring** (`filter.rs` 152–193: `POLAR_RADIUS 2.0`, `ANTIRING_FULL 1.0`, `ANTIRING_RADIUS 1.5`), escolhida "com o traço fino da Catmull-Rom separável em vez do borrão da jinc". Fica no fim da cadeia, depois do restauro e (quando houver) do desfazer + 2×.
- Candidatos (parâmetros de partida): (a) atual; (b) EWA lanczos (jinc, raio 3,2383, blur 0,9812505 = `ewa_lanczossharp` do mpv, antiring 0,6); (c) separável lanczos3 com antiring (já existe `Filter::Lanczos3`). Custo: taps polares crescem com r², (3,24/2)² ≈ 2,6× o atual na etapa de escala (inferência; o custo da etapa isolada não medi).
- Risco vanilla: (b) mais anel e cara de nitidez; jinc sem sharp borra o traço fino. Ganho esperado pequeno: a escala atual já foi escolhida por esse critério.
- Prova que fecha: dumps do motor de 4 quadros (traço fino, degradê, grão, letreiro) com (a)/(b)/(c), voto às cegas na tela já corrigida; ~10 min de placa dentro da guarda.

### Item 7 — 29,97/59,94

- Censo parcial (`fps.txt`, ffprobe em 905 de ~3000 arquivos antes do limite de 2 min): os 29,97/59,94 são quase todos **extras** (Ghost in the Shell SAC: 34 arquivos 59,94 e ~15 a 29,97, todos em `Extras` ou `SAC Specials`), featurettes de filme (Videodrome) e documentários. Episódios principais achados: Kurozuka 03 e Turn A Gundam 16 (ambos marcados 19001/634 ≈ 29,97).
- Cadência medida (`cad.py`, 240 quadros):
  - Kurozuka 03: 1 repetido a cada 5, sem mistura → filme 24 com repetição.
  - Turn A Gundam 16: sem repetição regular, 15/210 e 9/116 quadros com cara de mistura → misturado ou 30 de verdade.
  - Featurette de Videodrome: 0 repetidos, 0 misturados → vídeo 30 de verdade.
  - Documentário do Anno (Evangelion): 30 de verdade com trechos parados.
  - Ghost in the Shell SP 05 (59,94): 92% repetidos no trecho (estático).
- Método: só para o padrão de Kurozuka — retirar o quadro repetido (estilo VDecimate: de cada 5, o de menor diferença ao anterior) e exibir a 23,976. Entra **antes do relógio de exibição**, no demux/fila de quadros, não no shader; custo ~0 de placa (a diferença por quadro sai de uma redução 1/8 já usada). Vídeo 30 de verdade e misturado ficam como estão.
- Parcela: abaixo de 1% dos episódios principais na amostra; a frente vale mais pelo ritmo que pela imagem.
- Prova que fecha: terminar o censo (`find … | xargs -P4 ffprobe`, ~6 min de CPU) e rodar `cad.py` em 1 arquivo por pasta com 29,97 (~10 s cada).

### Item 8 — Outros achados

- Blocos pulados (item 3) e a sobreposição falso/verdadeiro do desfazer (item 1) mudam o método das duas frentes; não estavam no pedido.
- libplacebo, commits de 2025–2026 (lido via API do GitHub): o trabalho recente é quase todo de vetores de movimento (fora do escopo). Dois de dither cabem: `ef14f120cd` (23/06/2026) zera valores minúsculos antes do dither para **não levantar o preto puro**; `431c317016` (23/10/2026) faz o dither na grade real de códigos (antes, cinza liso em 10 bits ficava 0,43 código fora). Conferência no rpv: o arredondamento `floor(x·levels + ruído + 0,5)` com ruído de ±0,5 mantém o preto exato em 0 (leitura minha do código); vale um teste de 1 quadro preto no dump. Deband: `renderer: don't scale the deband grain with the SDR white level` (14/10/2026) — o rpv usa grão fixo, não afetado.
- Segunda rota (fóruns de encode, repositórios novos de shaders de mpv): não tentada por tempo.

### Chave desligada por padrão
- Converter BT.1886 (2,4) para a gama 2,2 do monitor (escurece sombras).
- Rede 2× depois do desfazer em 720 (estoura o orçamento de 13,8 ms; EDI cabe).
- Subir o limiar do deband sem máscara.

### Descartados (método, não frente)
- Separar nativo de falso pela escolha de núcleo em quedas fracas: no 720 comprimido, catrom e mitchell erram menos que o núcleo certo (medido).
- Decidir com 3 quadros por título: Solo Leveling teve 5 de 13 quadros sem queda.
- Resolver o sistema linear do descale na placa: o inverso truncado de 24 taps já erra <0,07 código de 10 bits.
- 10 bits na saída: o painel é de 8 bits (Display Ninja); em DP 1.2 nem cabe a 165 Hz (19,19 contra 17,28 Gb/s). A versão do DP está em disputa (1.2 × 1.4).
- Dither temporal: o libplacebo desliga por padrão porque cintila em LCD.
- Decidir o nativo pela altura de menor erro global: em todos os títulos o mínimo global é a altura máxima; só a queda local serve.

### O que não confirmei
- Precisão do modo sRGB do M32Q (branco e gama): a review diz só que trava os canais de cor; a review do irmão M32QC mede o modo sRGB um pouco estreito demais (92,7% de cobertura). Página oficial da Gigabyte e RTINGS recusaram o robô.
- Fração real de títulos descaláveis: 1 de 10 na amostra, mas o controle mostra que a compressão esconde.
- Custo real dos shaders novos: só estimado (sem placa nesta rodada).
- Versão do DisplayPort do M32Q: Display Ninja diz 1.2; TFTCentral, segundo o avaliador, 1.4. Relógio do link não legível: `nvidia-settings -q` sem resposta no Wayland, `/dev/drm_dp_aux0` só root e só da placa Intel.
- Censo de taxa de quadros: 905 de ~3000 arquivos (limite de 2 min por comando).
- Ganho real de CfL × KrigBilateral × atual: nenhum número lido nem medido; prova sintética descrita no item 4.
- Achados de 2025–2026 fora do libplacebo: só uma rota tentada.

### Fontes
- JET guide, teoria do descale: https://jaded-encoding-thaumaturgy.github.io/JET-guide/master/filtering/common/descaling/theory
- JET, resoluções conhecidas: https://jaded-encoding-thaumaturgy.github.io/JET-guide/filtering/descaling/known-resolutions
- vs-jetpack `vsscale/rescale.py`: https://github.com/Jaded-Encoding-Thaumaturgy/vs-jetpack
- descale (MIT): https://github.com/Jaded-Encoding-Thaumaturgy/vapoursynth-descale ; getnative: https://github.com/Infiziert90/getnative
- Hyprland wiki, cores do monitor: https://github.com/hyprwm/hyprland-wiki (content/configuring/core/monitors/colors.md)
- libplacebo, commits de dither: https://github.com/haasn/libplacebo/commit/ef14f120cd e https://github.com/haasn/libplacebo/commit/431c317016
- KrigBilateral (igv): https://gist.github.com/igv/a015fc885d5c22e6891820ad89555637
- libplacebo `dithering.h`, `dithering.c`, `sampling.h`: https://code.videolan.org/videolan/libplacebo
- CfL: https://github.com/Artoriuz/glsl-chroma-from-luma-prediction
- Display Ninja, review do M32Q: https://www.displayninja.com/gigabyte-m32q-review/
- Display Ninja, review do M32QC: https://www.displayninja.com/gigabyte-m32qc-review/
- Ficha do M32Q (varejo): https://memoryexpress.com/Products/MX00117240 ; https://zayoom.com/en/gaming/gigabyte-m32q-31-5-wqhd-gaming-monitor.html
- Registro do Vulkan (vk.xml): https://github.com/KhronosGroup/Vulkan-Headers/blob/main/registry/vk.xml

---

## Testes fechados depois da pesquisa (17/11, sessão principal)

Evidência em `target/imagem-pesquisa/` (não rastreado): `varredura/` (script `sweep.py`, um JSON + NPZ por série), `cor/`, `qp/`, scripts do pesquisador.

### Item 1: varredura da biblioteca (corrige a regra de detecção)

`varredura/sweep.py`: 1 episódio por série de anime 1080p, 13 quadros, alturas 540–1000, bilinear e catrom, 1 coluna a cada 16. 81 séries, 78 medidas (ficaram de fora Ghost in the Shell SAC, Ghost in the Shell SSS e Sword of the Stranger: arquivo curto ou ffmpeg lento no HD), 34 min em 4 núcleos.

- **A regra "queda ≥ 1,5 em ≥ 3 quadros e ≥ 25%" sozinha dá falso positivo.** As alturas de razão simples caem em quase todo título: p90 da biblioteca da queda (3º melhor quadro) é 1,21 em 945, 1,20 em 720 e 810, 1,12 em 900, 1,11 em 990, contra 1,02 nas demais. Kite, Vampire Hunter D e Yamato (película) "passavam" em 945 com 1,52–1,54.
- **Regra corrigida:** além da regra acima, a queda tem de exceder o piso daquela altura (p90 da biblioteca) em ≥ 1,35×. O piso por altura fica embutido como tabela.
- **Passam com a regra corrigida (8 séries, 137 arquivos de 1475 = 9%):**

| série | altura | queda (3º quadro) | excesso sobre o piso | arquivos |
|---|---|---|---|---|
| Solo Leveling (BD) | 878 | 2,14 | 2,07 | 12 |
| One Pace | 900 | 2,04 | 1,83 | 7 |
| Enen no Shouboutai | 900 | 1,87 | 1,67 | 24 |
| Knights of Sidonia | 625 | 1,58 | 1,56 | 25 |
| Fate | 923 | 1,58 | 1,48 | 27 |
| TO BE HERO X | 882 | 1,51 | 1,46 | 24 |
| Mashle | 900 | 1,56 | 1,39 | 12 |
| Spriggan | 900 | 1,55 | 1,38 | 6 |

  Fortes: as três primeiras. Sidonia é 3D e TO BE HERO X tem padrão periódico segundo o pesquisador: os dois pedem conferência visual antes de ligar. Bilinear e catrom empatam em todas (diferença < 5%): núcleo por voto às cegas, uma vez.
- Quase passam (2–3 quadros): Lazarus 844 (3,04 no melhor quadro), Rakuen Tsuihou 720, Kingdom 720, ReZero 720.

### Item 2: cor no monitor (o olho do Pedro não confirmou o defeito)

- `ddcutil setvcp 14 01` (sRGB) é ignorado pelo M32Q: o preset continua `06`. O `05` (6500 K) liga. Estado de antes restaurado e conferido (brilho 45, contraste 50, ganhos 128/120/114, nitidez 5).
- Às cegas, cena parada do Frieren E01 em 1055 s: 7500 K (atual) contra 6500 K → preferiu o atual. Cena original contra cena convertida de BT.709 para as primárias do EDID (R 0,679/0,316, G 0,269/0,643, B 0,144/0,056; matriz `[[0,8371 0,1432 0,0197] [0,0360 0,9615 0,0025] [0,0131 0,0247 0,9622]]`, gama 2,2) → "diferença mínima".
- **Decisão:** correção de gama de cores vira chave desligada por padrão, fim da fila; não bloqueia votos às cegas. Fica o ruído azul no dither.
- Não testado: `cm = "edid"` no Hyprland (reconfigura o monitor ao vivo; a tela piscou preto em 16–17/11 por modeset).

### Item 3: QP por bloco em mais títulos

Hikaru E01 (NF): QP do quadro 26, p10–p90 por bloco com largura 2, min–max 10 (maior 27). Bokurano 18: QP 29, largura p10–p90 5, min–max 12 (maior 20). Com GNOSIA (12–17 em torno de 16): a variação dentro do quadro é moderada; ganho esperado pequeno.

### Item 7: censo completo de fps (corrige "quase todos extras")

`scan.csv` (3011 arquivos): 334 acima de 26 fps, 261 fora de pasta de extras. Episódios de verdade: Yu-Gi-Oh 103 (SD), Shurato 38 (1440×1080), Claymore 26 (BD 1080p), Kaiji 26 + Kaiji 2 26 (480p), Dragon Ball 3, Kurozuka 2, GitS SAC 2, e avulsos. `cad.py` em 2 trechos de 240 quadros:

- 1 repetido a cada 5 (dá para tirar e voltar a 24): Shurato (700 s), Kaiji 2 (700 s), Kurozuka (pesquisa).
- Cadência mista no mesmo arquivo: Kaiji 1 (72–80% repetidos: animação a 8–12 fps sobre 30), Dead Leaves, Dragon Ball filme 3.
- Indeciso (movimento contínuo ou mistura): Yu-Gi-Oh GX, Claymore.

### Custo

Rodada de pesquisa: US$ 9,07 (`gasto-sessao.py` nos dois transcritos de subagente), 39,5 min.
