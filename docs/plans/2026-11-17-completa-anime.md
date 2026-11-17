# Completa boa em anime

## Contexto

Pedro testou a Completa no Arslan Senki 01 (BD 1080p) em 17/11: "está ruim, gerando muitos artefatos no movimento". Em 12/11 o mesmo modo já tinha deformado joelhos e mãos no Bokurano 18.

Causa: a Completa deforma a imagem com o fluxo do acelerador de vídeo da NVIDIA (`crates/rpv-vkvideo/src/motion.rs`, `analyze`/`synth`). Esse fluxo vem em grade 4×4, foi feito para codificar vídeo e erra no traço e nas cores chapadas do anime. A Câmera não sofre com isso porque só move a imagem inteira junto com a câmera.

Objetivo: a Completa gera movimento fluido em anime sem rasgar traço, medido nos pares onde o Pedro viu artefato. O player continua a 165 Hz sem perder quadro, com a restauração ligada.

## Abordagem

Trocar o fluxo do acelerador por fluxo de uma rede de interpolação já treinada (família RIFE 4.2x, pesos MIT, sem treino). A rede roda **uma vez por par** de quadros. A imagem de cada atualização da tela continua saindo do shader de síntese atual, porque rodar a rede a cada atualização custaria 7 vezes mais.

Antes de mexer no player, um protótipo fora dele decide se vale a pena: o Pedro vê lado a lado e escolhe.

## Contratos

- Modo: `Mode::All` ("Completa"). Só muda quando o conteúdo do arquivo é anime, pelo detector que já existe (`neural::Content`, `neural::with_shelf`, lido em `playback_buffered.rs`). Em filme, a Completa continua como hoje.
- Rede: arquivo `.rpvnn` (formato em `lab/nn/FORMAT.md`), exportado por `lab/nn/export.py`, rodado por `rpv-nn` (`crates/rpv-nn`).
- Operações novas no `rpv-nn`: deformar por fluxo (amostragem bilinear), redimensionar bilinear, LeakyReLU, ConvTranspose2d (ou reescrita exata como conv + PixelShuffle). Cada uma tem prova de igualdade com o PyTorch.
- Saída por par: fluxo nos dois sentidos mais a máscara de mistura. Isso entra no lugar do fluxo do acelerador em `Motion::synth`, e a síntese continua recebendo o instante `alpha`.
- Tremida desenhada: em anime, a Completa passa a mantê-la como foi desenhada (hoje `keep_shake = mode != Mode::All`, em `interp.rs`).

## Etapas

- [x] 1. **Base de hoje.** 6 pares do Arslan Senki 01 com personagem em movimento e 2 do Bokurano 18. Imagens intermediárias da Completa atual em t = 0,25 / 0,5 / 0,75, geradas pelo harness `film_pair_stills` (`target/f5-isolado/film_pair_stills.patch`) adaptado. Prova: PNGs em `target/completa-anime/base/`. Custo: ~5 min de CPU e ~1 min de placa, com o player do Pedro fechado.
  - Fechada 17/11. Descoberta: o Arslan Senki é desenhado quase todo em 3 e o player segura par com mais de 125 ms (3 quadros a 23,976 = 125,1 ms), sem interpolar. O artefato vem dos trechos em 1 e em 2 (ação, panorâmica, falcão). Os pares foram escolhidos só entre os que o player interpola: Arslan 01 em 470 s (2), 344 s (2), 420 s, 290 s; Bokurano 18 em 92 s (mulher andando) e 650 s (corrida no corredor). Os 8 mostram traço rasgado em t = 0,5 (braço, falcão, cabelo, pernas). Método e saídas: `target/completa-anime/README.txt`.

- [ ] 2. **Protótipo fora do player (lab, PyTorch na 3080 Ti).** RIFE 4.26 e 4.22-lite nos mesmos pares. Variante A: a rede roda a cada instante (referência de qualidade). Variante B: a rede roda uma vez por par e a imagem é deformada no instante (o que o player consegue pagar). Medir ms por par em 1080p fp16 e em meia resolução. Prova: artifact lado a lado sem rótulo (hoje · A · B), conferido por mim antes de publicar. Custo: download grátis dos pesos (~50 MB) e ~15 min de placa. **Portão: o Pedro escolhe. Se não vir melhora, o plano para aqui.**
  - **Resultado (17/11), esperando a escolha do Pedro.** Artifact: https://claude.ai/artifact/JBFCEQQZnU8eZtMHeFPhbE (8 cenas em t = 0,25, três painéis sem rótulo: hoje · A · H; ordem em `target/completa-anime/page/key.json`). A e B tiram o rasgo nos 8 pares; em t = 0,5 são quase iguais. Em t = 0,25, no par de maior movimento (falcão e rosto, arslan-b-1), B e H deixam o rosto duplicado de leve; A não.
  - Custo por par, 1080p fp16 na 3080 Ti (PyTorch, CUDA graph): entrada inteira ~20–23 ms (o `scale` 0,5 da própria rede quase não muda: o tempo é dominado pela cola presa à memória, `rife/out/profile-426-full.txt`). **H = B com a entrada reduzida a 960×540 e o fluxo ampliado ×2: 6,8 ms (4.26) e 5,7 ms (4.22-lite)** (`rife/out/half-timing.json`). A custa uma passada por atualização de tela (~7× mais). H é o candidato que o player paga.
  - **Portão (17/11): o Pedro reprovou as três opções** ("todos estão uma porcaria na movimentação"). Revisão em tamanho real, depois da reprovação: H duplica contorno e deixa parte transparente (rabo do falcão através da asa, bota dobrada), com pontilhado no traço; A não rasga, mas borra o que se mexe muito. A primeira conferência foi em miniatura de 400 px e só procurou rasgo, por isso não pegou isso. Pela regra do plano, as etapas 3–5 não seguem.
  - **Análise depois da reprovação (17/11).** (1) A do RIFE em t = 0,5, tamanho real: ainda deixa fantasma onde um pedaço cobre outro (asa sobre o rabo, perna cruzando); é o teto da rede. (2) O DRBA (referência da comunidade de anime, `routineLife1/DRBA`) roda a rede a cada instante, como A, e só corrige o ritmo do personagem; não resolve o fantasma. Fórum do SVP: o RIFE é o mais fluido, mas o artefato continua sendo a queixa principal; a máscara de artefato troca pedaços do quadro inventado pelo quadro real. (3) Misto por par (rede onde o movimento é pequeno, desenho onde é grande): no Arslan 01, ~39% dos pares que o player desliza têm mudança local grande (resíduo 95º > 15 de 255, `scan/arslan01/pairs.tsv`); no Bokurano 18, ~21%. O personagem alternaria entre deslizar e pular a cada poucos pares. (4) O modo Câmera nos mesmos 8 pares (`camera/`, `camera.sh`, chave `RPV_STILLS_LOCAL=0` no teste): nos 5 de câmera parada mostra o desenho do arquivo sem mexer; nos 3 de panorâmica, o desenho anda inteiro com a câmera, sem rasgo; em arslan-c, t = 0,5, sobram manchas pequenas na borda do estandarte e na orelha do cavalo (o que balança sozinho durante a panorâmica).
  - **GMFSS Fortuna union (17/11, a pedido "não tem forma melhor?")**: a rede mais forte treinada em anime (pesos de `HolyWu/vs-gmfss_fortuna`, splat em PyTorch puro do DRBA; `gmfss/g.py`, saída em `gmfss/out/`). Em tamanho real, nos mesmos pares: o fantasma onde uma parte cobre outra continua (rabo através da asa do falcão em t = 0,5; bota com borrão); braço e menino limpos, como no RIFE A. Custo: 530 ms por instante em fp32 sem TensorRT, longe de tempo real. Conclusão: nenhum gerador de desenho intermediário testado (acelerador, RIFE 4.26/4.22-lite, GMFSS) passa sem fantasma nas oclusões.
  - **Peças que deslizam inteiras (17/11, Pedro: "Sim" para medir)**: `target/completa-anime/layers/` (`layers.py`, `viz.py`, `run.sh`). Fluxo DIS em 480×270 nos pares que o player suaviza; conta peça rígida que anda na tela (> 1 px) com velocidade diferente da câmera. Episódio inteiro: Arslan 01 rígido 4,3% + misto 3,4% do tempo; Bokurano 18 rígido 3,5% + misto 3,7%. Trechos ≥ 1 s: 59 (171 s) e 56 (159 s). Conferência por cena (corrige a amostra inicial de 7 pares, que dava "~2%, Câmera é o teto"): 1 par do meio de 20 cenas ≥ 1 s por episódio (`shots.py` + `viz.py`). Reais: Arslan 7/20 (flechas, rei × parede, multidão × braço, personagens × multidão, menino × muro, passantes), Bokurano 8/20 (robô × cidade em 18 s, luzes × rosto, paisagem na janela do carro ×2, mão no piano, carro entrando, cadeira caindo, avião). Ruído: nuvens, estrelas e créditos, close, boca. Estimativa: ~20 cenas e 1–2 min por episódio de 24 min; o detector perde objetos em ângulo e paisagem borrada, então o teto é ~3 min. A cena do estandarte (Arslan 424 s), onde a Câmera deixa manchinhas, é desse tipo (pares "rígido" seguidos). Posição: vale montar "Câmera com planos" (cada peça que desliza inteira anda com o seu próprio movimento; o resto fica como a Câmera), começando por protótipo fora do player no estandarte e em 4 dessas cenas.
  - **Protótipo "Câmera com planos" (17/11, Pedro: "Sim")**: `target/completa-anime/planes/` (fora do git). `planes.py` compõe sobre a linha do tempo da Câmera a 165 Hz (`timeline.patch`, teste `anime_camera_timeline`): por par, DIS em meia resolução, peça = componente ≥ 0,5% do quadro que cai em b movida por um só deslocamento (fração casada ≥ 0,5 e ao menos 0,15 acima de ficar parada ou seguir a câmera; candidatos: mediana do fluxo e velocidades do par anterior), refino ±1,5 px em resolução cheia e borda decidida pixel a pixel; fundo carregado pela câmera da imagem que o mostra descoberto; o resto fica igual à Câmera. Testado e descartado: trocar no meio do par as partes redesenhadas mantidas paradas (pano branco ficou para trás). Resultado conferido 1:1: estandarte sem o emblema rasgado nem o rosto duplicado que a Câmera mostra; multidão limpa; robô anda com o próprio movimento; carro com pontinhos claros na borda da cabeça (paisagem na janela). Os dois lados não têm o deslocamento suave nem a pausa de cena curta do player. Comparação sem rótulo (lados sorteados, chave em `planes/cmp/key.txt`): artifact "Anime: qual lado anda melhor?". **Portão: o Pedro escolhe por cena.**
  - Proposta ao Pedro: no anime, a Completa faz o que a Câmera faz (desenho como foi desenhado, câmera lisa), e as manchas pequenas do estandarte entram na lista de acabamento da Câmera.
- [ ] 3. **Motor neural.** As operações novas e a exportação da rede escolhida. Prova: saída igual à do PyTorch nos 8 pares (erro < 1e-3 em fp32), validação Vulkan limpa e `cargo test -p rpv-nn` pelo guarda de CPU. Custo: ~10 min de CPU e ~5 min de placa. 🔍
- [ ] 4. **Player.** Na Completa com anime, o par usa o fluxo da rede (na fila de análise que já existe, sem esperar). A tremida desenhada é mantida. Portão de custo em 1080p e 4K com toda a restauração ligada, incluindo a placa fria (2–3× mais lenta depois de ociosa). Se não couber, a rede roda em meia resolução (parâmetro `scale` do RIFE). Prova: portão de CPU verde e portão de custo. Custo: ~15 min de CPU e ~10 min de placa. 🔍
- [ ] 5. **Player inteiro.** Ritmo de 60 s no hypr-isolado (Arslan Senki 01 e Bokurano 18, Completa) e dump do motor nos pares da etapa 1, publicados ao lado da base. Instalar a partir de `feat/restauro2` com cópia de volta. Prova: 0 cadência errada, dump conferido por mim e o Pedro confere na tela dele. Custo: ~5 min de placa.

Cada etapa cabe em cerca de uma sessão. Executo na própria sessão (Opus) e sem subagente executor; o /code-review das etapas 3 e 4 custa ~US$ 3–5 cada.

## Riscos

- **Custo na placa:** RIFE 1080p fp16 leva ~6–9 ms por inferência com TensorRT numa 3070 Ti. Nosso motor Vulkan não usa tensor cores e pode ser 2–4× mais lento. A 24 pares/s, isso pode passar de metade da placa. Saída: meia resolução para o fluxo (4× mais barato); a etapa 2 mede antes de qualquer código no player.
- **Variante B pior que A:** a rede foi treinada para cada instante. Esticar o fluxo do meio do par pode trazer artefato de volta. A etapa 2 mede; se só A servir, o plano volta ao Pedro com o custo de A.
- **RIFE também erra em anime** com movimento muito grande. O portão da etapa 2 é o olho do Pedro, não um número.
- **Desenho em 2s e 3s:** pares repetidos já são detectados (`PairVerdict::Duplicate`) e não passam pela rede.

## Decisões

- Tomadas: pesos prontos, sem treino (o portão N1 era sobre treinar na nuvem); a rede roda uma vez por par e a síntese por atualização continua no shader; a mudança vale só para anime, e a Completa em filme fica como está; protótipo antes do motor.
- Descartadas: GMFSS (melhor em anime, lento demais para tempo real); TensorRT ou CUDA dentro do player (o player é Vulkan puro e sem dependência pesada); só uma máscara de confiança no fluxo atual (reduz o artefato desligando o movimento exatamente onde ele importa).

## Verificação final

A queixa sumiu quando o dump do motor nos pares do Arslan Senki não mostra traço rasgado ao lado da base, o ritmo do player inteiro fica verde e o Pedro, assistindo na Completa, não vê os artefatos.

Aprovado pelo Pedro em 17/11.
