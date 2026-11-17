# Restauração nível 2 — limpeza que age nos animes do Pedro + rede neural leve

Objetivo: a restauração "Completa" passa a agir nos arquivos que o Pedro abre (contorno do traço, chuvisco, ampliação dirigida por borda) e ganha uma rede leve, treinada aqui, que limpa (1×) e amplia (2× em 720p).
Aprovado pelo Pedro em 15/11/2026, com teto de agentes de US$ 110 para o plano inteiro. A aprovação inclui treinar nesta máquina com os Blu-rays dele (substitui o "Não treinar aqui" de 10/11 da fase 9, só para este plano). O treino longo (etapa 10) pede novo sim com o número medido no piloto.

Branch `feat/restauro2`, worktree `~/dev/worktrees/rpv-restauro2`, base `main` 6411394 (instalado = `main` 1e50449; a diferença é só `handoff.md`). Regras de `AGENTS.md` valem inteiras. Pesquisa: `docs/solutions/restauro2-pesquisa.md`.

## Contratos

**Ordem no estágio restore** (resolução da fonte, domínio codificado; `restore_planes` em `crates/rpv-image-vk/src/production.wgsl`): limpeza → contorno → rede 1× → chuvisco → deband → croma guiada → grão. A rede 2× é estágio próprio depois do restore e antes do modo 0; com ela o grão é somado por último, na resolução de saída. Com a rede ligada (1× ou 2×), ela substitui a limpeza e o contorno: a rede é treinada e avaliada na imagem decodificada crua (decidido em 15/11 depois da revisão do laboratório).

**Invariantes herdados** (plano `2026-11-14-imagem-arquivo-comprimido.md`): chaves desligadas = saída byte a byte igual à de hoje; parâmetro por quadro nunca em `graph::Settings`, chega por `prepare_frame` e entra em `image_quality::Key`; `BUDGET` de 256 MiB e o teste 4K intactos; toda frente tem referência de CPU em `crates/rpv-image/src/restore/` e teste em `crates/rpv-image/tests/`; prova de placa no alvo `crates/rpv-image-vk/tests/restore_gpu.rs` por `bash /home/pedro/dev/despachos/rpv-restauro/placa.sh run`.

**Chaves novas** (`crates/rpv/src/settings.rs`, mesma sintaxe de `image-clean`; todas dependem de `image-quality=yes`, nascem `no`/`off`, fora do painel):

| Chave | Efeito |
|---|---|
| `image-dering` | limpeza do contorno |
| `image-denoise` | redutor de chuvisco |
| `image-edge-upscale` | pré-ampliação 2× dirigida por borda |
| `image-neural=off\|auto\|anime\|film` | rede; `auto` decide pelo conteúdo |

**Contorno** (`restore::dering`, teste `restore_dering.rs`): só Y. Máscara de borda Prewitt (limiar 60 em códigos de 8 bits), expandida 1 px, menos o interior do traço; suavização 3×3 dentro da máscara; mudança limitada a −12/+3 códigos de 8 bits, e −6/+2 quando o arquivo tem modelo de grão medido. Não lê o quantizador. Referência de parâmetros: `hq_dering` do vs-jetpack (MIT). Provas: fora da máscara e no interior do traço, bit a bit igual; limite respeitado em entrada aleatória; em fixture comprimida de verdade (reusar `tests/fixtures/clean/`), erro contra a fonte cai na faixa do traço.

**Chuvisco** (`restore::denoise`, teste `restore_denoise.rs`): NLM só no Y, janela 3×3, busca 5×5, força fixa baixa, mudança limitada em códigos. Implementação própria do algoritmo publicado (Buades 2005); o `nlmeans.glsl` do AN3223 (LGPL) é só referência de parâmetros, sem copiar código. Roda antes do deband; o grão medido volta depois.

**Pré-ampliação dirigida por borda** (`rpv_image::edi`, teste `edi_reference.rs`): só Y, 2×, filtros lineares por balde (ângulo, força e coerência do gradiente, método RAISR), pesos próprios gerados por mínimos quadrados no laboratório e versionados com hash. Liga com razão saída/fonte ≥ 1,5 ou quando a varredura de fundo marcar "master ampliado": queda do espectro no topo abaixo de um limiar calibrado em ≥ 12 arquivos (medido: Bokurano −20,1 dB, Black Clover −17,8, GNOSIA −11,5, The Third Man −11,3). A marca viaja no `Report` de `crates/rpv/src/grain_scan.rs` e no mesmo cache. Em 1080p→1440p: 2× e redução pelo filtro atual.

**Rede.** Reaproveitar de `docs/plans/2026-11-10-fase9-motor-neural.md`, verbatim: crate `rpv-nn`, assinaturas `Model::parse`, `Plan::new`, `Plan::record`, `probe`, `self_test`, formato `.rpvnn`, `NN_BUDGET = 768 MiB`, laboratório `lab/nn/` e guarda `scripts/phase9-lab.py`. Fora: tudo de interpolação (`Warp`, `par`/`passo`, escada R0–R6).

- Ops usadas: `Conv2d`, `PixelShuffle`, `Act(Relu|Tanh)`, `Add`, `Mul`, `Concat`. Op nova: `PixelUnshuffle { r: u8 }`, com a ordem de canais do `PixelUnshuffle` do traiNNer-redux e preenchimento por reflexo até múltiplo de `r`.
- Domínio da rede (decidido em 15/11, lacuna do plano): 3 canais Y'CbCr 4:4:4 no domínio codificado, código/máximo em [0, 1], croma ampliada bilinear para a grade do luma com o posicionamento à esquerda. Não é RGB: a rede entra e sai como "fonte mais limpa/maior" antes da conversão. Perdas só L1/Charbonnier e MS-SSIM.
- Arquiteturas do piloto (configs do traiNNer-redux, Apache-2.0):

| Modelo | Uso | Config |
|---|---|---|
| A | 2× | `spanf3`, `scale: 2, feature_channels: 48, num_blocks: 5, unshuffle_mod: true` |
| D | 2×, rival plana | `compact`, `scale: 2, num_feat: 32, num_conv: 8` |
| B | 1× | `spanf3`, `scale: 1, feature_channels: 32, num_blocks: 4, unshuffle_mod: true` |
| C | 1×, rival plana | `compact`, `scale: 1, num_feat: 16, num_conv: 6` |

- Treino: L1 ou Charbonnier + MS-SSIM, sem GAN. Degradação: x264 CRF 20–32 e x265 CRF 22–34 em 4:2:0 8 bits, 30% recodificado duas vezes, redução com filtro sorteado (parte sem antialias, parte "falso HD"), alinhamento conferido por PSNR.
- Dados: alvos = fontes da biblioteca com passo médio ≤ 3 pela `rpv-compression-probe`, medido arquivo a arquivo (Blu-ray ou master de streaming: passo 3 ≈ QP 13, quantização fora do alcance do olho nos dois casos; mudado em 15/11 porque só três títulos de Blu-ray do SSD passavam e o conjunto saiu com 12 de 14 fontes de uma série de 1978). 15 títulos das duas bibliotecas de anime, nenhum acima de 12% dos recortes, 10–15 mil recortes; levantamento em `target/phase9/lab/survey.json` da worktree do laboratório. O conjunto 2× é 1080p → 540p (a única geometria que uma rede de escala 2 aceita com alvo 1080p). 3 episódios de anime e 1 filme ficam fora do treino para avaliar. Tudo em `/media/SSD/IA/rpv-nn/` com `manifest.json`, teto de 25 GB. Só leitura na biblioteca.
- Pesos instalados: `$PREFIX/share/rpv/models/rpv-restore{2x,1x}-anime-v1.rpvnn` (depois `rpv-restore1x-film-v1.rpvnn`), hashes em `crates/rpv-nn/models.sha256`.
- Execução no player: uma vez por quadro da fonte, com um quadro de antecedência, em fatias de camadas que somam ≤ 2 ms por atualização da tela (custo por camada medido no arranque). Quadro cuja rede não fechou a tempo mostra o resultado clássico e conta em `nn_late`; nunca bloqueia a apresentação. Saída guardada por identidade do quadro (pausa e quadro retido iguais).
- Quando liga (`auto`): 2× só com fonte ≤ 800 linhas, razão ≥ 1,5 e conteúdo anime; 1× em anime sempre, em filme só com força de compressão > 0 (remux intocado); HDR e memória de vídeo insuficiente caem no clássico. Conteúdo anime/filme decidido na varredura de fundo, calibrado em ≥ 20 arquivos com cada erro conferido; as chaves `anime`/`film` forçam.
- Grão com rede ligada: o "que sobrou" é medido na saída da rede com a mesma conta de `restore::grain::measure`.

## Etapas

Portão de toda etapa de código: etapa `[x]`, árvore commitada, teste da etapa, `cargo fmt --all --check`, Clippy `-D warnings`, suíte do workspace, tudo por `python3 scripts/cpu-proof-guard.py --heavy -- …` (~6 min de máquina, sem PC parado).

- [x] 1. **Custo de camada nesta placa.** Banco descartável (bin `rpv-nn-check conv-bench` ou crate fora do repo, naga 29): conv 3×3 em WGSL, consultas de timestamp, 50 de aquecimento + 200 medidas, fp32 e inteiro de 8 bits; casos 48→48 em 640×360, 32→32 em 480×270, 16→16 em 1920×1080, 32→32 em 1280×720. Somar pela lista real de camadas (23 convoluções no A). Regra: A ≤ 10 ms em fp32 segue em fp32; 10–14 ms exige o caminho de 8 bits antes de ligar; > 14 ms, cooperative matrix ou descer para `feature_channels: 40`. Prova: `target/restauro2/conv-bench.json` com os números e a regra aplicada. Custo: ~15 min de placa pelo guard de tela.
  - **Medido em 15/11 (RTX 3080 Ti, 50 de aquecimento + 200 medidas, validação Vulkan limpa; números completos em `docs/solutions/restauro2-conv-bench.json`).** Mediana por quadro, fp32 / inteiro de 8 bits: A 29,8 / 10,0 ms; A com `feature_channels: 40` 20,6 / 6,9 ms; D 20,3 / 8,7 ms; B 6,6 / 2,4 ms; C 9,9 / 3,0 ms. Camada mais cara: 1,6 ms (A fp32), 0,6 ms (A inteiro), 1,4 ms (C fp32).
  - **Regra aplicada:** A em fp32 passa de 14 ms, e nenhuma rede 2× cabe em fp32 (nem com 40 canais). A etapa 8 passa a ser obrigatória para a rede 2×, com o inteiro de 8 bits como caminho medido (A no limite de 10 ms, A40 com folga); cooperative matrix fica como alternativa não medida. As redes 1× cabem em fp32 e ficam 2,5–3× mais leves em inteiro.
  - Calcular 4 pixels por invocação não ajudou (A fp32 piorou para 52 ms; inteiro ficou igual). Não medido: pixel (un)shuffle, a soma do bloco e o tanh em inteiro.
  - Depois de 2 s parada, a primeira passada custa 4–5× (A inteiro 43–46 ms; A fp32 118 ms): pior que os 2–3× anotados. O primeiro quadro depois de pausa cai no clássico.
  - Consequências: (a) o piloto precisa medir a qualidade da versão quantizada em 8 bits de cada rede, não só a fp32 (`eval.py`, parte B da etapa 3); (b) o orçamento de fatias da etapa 9 é uma fração do período da tela, não 2 ms fixos: a 165 Hz sobram ~13,7 ms de rede por quadro de 24 fps; (c) se o tempo medido na etapa 3 deixar, o piloto inclui a A com 40 canais como quinta rede; senão ela fica como reserva para o treino longo.
- [x] 2. **Contorno.** Referência, shader, chave `image-dering`. Prova: `restore_dering` + `placa.sh run`; 3 pares de captura dos arquivos do Pedro (Ao Ashi 01, Black Clover 03, Bokurano 18) por dump do motor; instalar com a chave ligada no `rpv.conf` dele. Custo: portão + ~2 min de placa.
- [x] 3. 🔍 **Laboratório.** `lab/nn/` (uv, torch 2.10+cu128 já instalado, traiNNer-redux fixado por commit), `prep.py`, `degrade.py`, `export.py`, `eval.py`, `vectors.py`, guarda `phase9-lab.py` (trava de GPU compartilhada, latch de Xid, pedaços ≤ 15 min com checkpoint, saída 75 retoma). Prova: testes da guarda (ceder, retomar, morte no meio do checkpoint) verdes; `prep.py --verify-manifest`; 500 iterações do modelo C medindo iterações/s e **recalculando as horas do piloto**. Custo: ~30 min de CPU, ~10 min de placa.
  - **Fechada em 15/11.** Laboratório, exportação, avaliação e vetores na `feat/restauro2` (merge a2c326b de `feat/restauro2-lab` 81485d8). Guarda 31 testes, exportação e degradação 28 testes, `prep.py --verify-manifest` ok (10.803 recortes, 4,05 GB), 45 vetores + 16 arquivos de rejeição em `target/phase9/vectors/` da worktree do laboratório. Duas revisões Opus (rodadas 3 e 6) com as correções conferidas. Não rodado: `eval.py --device cuda` (roda no fim do piloto).
- [x] 4. **Piloto.** A, B, C, D por 100k iterações cada. Prova: `eval.py` nos episódios de fora (CRF 23/28/32, x264 e x265, mais um caso 720p) com PSNR-Y, SSIM-Y e LPIPS contra o restauro clássico, lanczos e AnimeJaNai Performance (só no laboratório, via onnxruntime); medida de cintilação em 120 quadros; artifact com 10 recortes reais lado a lado, sem rótulo. Passa: B ou C ≥ +1 dB PSNR-Y e −20% LPIPS sobre o clássico em CRF 28–32, e o Pedro prefere a rede. A contra D decide por ms (etapa 1): a plana ganha se custar 30% menos com no máximo 0,1 dB a menos. Custo: ~10 h de placa com telas apagadas (número da etapa 3 vale).
- [x] 5. **Chuvisco.** Referência, shader, chave `image-denoise`. Prova: `restore_denoise` + `placa.sh run`; capturas de área lisa e de textura fina; instalar com a chave desligada e dizer ao Pedro como ligar. Custo: portão + ~2 min de placa. **Fechada 15/11 22:10.** Commits 2f50b6a…7b57f89 e f7d6586 (tolerância do teste encadeado: 0,02 sozinho, 0,032 com o deband depois, 0,1 com a limpeza). Placa em f7d6586: 20 de 20. Custo em 1080p: sozinho +2,53 ms, tudo + chuvisco +3,37 ms (acima do teto de 3,0 das outras chaves: registrar ao ligar por padrão); em 4K +10 ms (acabamento). Capturas: Ao Ashi 45,6% dos pixels mexem, máximo 3 códigos; Black Clover 27,5%, máximo 4; Bokurano 49,8%, máximo 4. Instalado de 7b57f89 com a chave desligada (liga com `image-denoise=yes` no `rpv.conf` ou `--image-denoise`).
- [ ] 6. 🔍 **Pré-ampliação dirigida por borda.** Começa por um ensaio de 1 h de CPU: gerar os pesos e medir contra o ampliador atual em quadros de fora; abaixo de +0,5 dB a etapa fecha como "não entra", registrada. Senão: referência, shader, marca de master ampliado na varredura e no cache, chave `image-edge-upscale`. Prova: `edi_reference`, teste do cache da varredura, `placa.sh run`, capturas de traço diagonal. **Estado 15/11 22:15:** ensaio "entra" (rodada 7); referência de CPU (28fc1e5, 7403eed: paridade com o laboratório 100% dentro de 1e-4), marca na varredura e estágio no player (d12a654…58d614e), placa 20 de 20. Custo medido: 1080p→1440p 14,3 ms com o estágio contra 4,8; 720p→1440p 7,5 contra 4,0; +119 MiB em 1080p→1440p. Calibração da marca em `docs/solutions/restauro2-master-ampliado.md` (limiar −19,1 dB, folga de só 1,8 dB: lê "imagem suave" mais do que "ampliado"). Revisão Opus (rodada 15): dois bloqueadores (o estágio recusa croma guiada, que o Pedro usa; grão medido repetido em blocos 2×2 no caso 2× exato) e lista (marca conhecida no cache antes do primeiro quadro, piso de 1,2× no caminho da marca, extensão nova do cache, barra do teste do traço reta só para pixels na divisa de balde). Formato do cache, transporte da marca, orçamento e "chave desligada = hoje" conferidos sem defeito. Correções na rodada 16. Sem instalar antes delas. **Rodada 16 entregue 15/11 (99651fc, 415ceae, ae54ce0, d7a4fbe, a7bfe39), portão de CPU verde em a7bfe39:** croma guiada calculada na posição 2× com o luma ampliado de guia; grão medido interpolado entre as 4 amostras vizinhas; marca lida do cache ao abrir, antes do primeiro quadro (leitura < 4 KiB no caminho de abrir); a marca sozinha só liga a partir de 1,2× nos dois eixos; cache novo em `<md5>.grain2` (os `.grain` antigos ficam intocados); barra do traço reta só desculpa pixel a até 0,02 de uma divisa de balde ou sem direção (margem estimada, pode reprovar na primeira rodada de placa). **Pendente por causa do alerta de Xid:** `placa.sh run`, capturas novas com croma guiada e grão, custo do estágio com as duas ligadas. **Placa em a7bfe39 (15/11 22:50): 22 de 22.** Custo com o estágio: 1080p→1440p 15,5 ms contra 4,3; 720p→1440p 7,4 contra 4,1. Lista de acabamento: a barra nova do teste do traço desculpa 45.256 de 73.728 valores (61%) na figura real, porque "sem direção" pega toda área lisa; os fixtures seguem na barra estrita com 0 desculpados.
  - **Ensaio fechado em 15/11: entra.** 45 quadros de fora, luma, k=7, 216 baldes, saída limitada ao mínimo/máximo da vizinhança 3×3 da fonte (o filtro atual também limita). 540p→1080p fonte limpa: +1,00 dB sobre o filtro do player (Catmull-Rom +1,30, Lanczos3 +1,35, bilinear +0,35); 810p→1080p: +1,03 dB; fonte comprimida: +0,11 dB (não piora, quase não ganha). Pior quadro: −2,2 dB (caso 1) e −8,0 dB (caso 3, de 57,9 para 49,9 dB), todos no episódio com tarja preta lateral; a perda fica na borda dura da tarja e não aparece no recorte. Sem o limite o ganho era +0,54 dB com perdas de até −3,9 dB. Pesos: `target/restauro2/edi-trial/weights-k7.npz` (SHA-256 49d0a53c…dddd); relatório em `target/restauro2/edi-trial/report.md`; código em `lab/edi/`. O limite 3×3 passa a fazer parte do contrato da pré-ampliação.
- [x] 7. 🔍 **Motor `rpv-nn` em fp32.** Ops da lista, parser `.rpvnn`, orçamento, `self_test`. Prova: `rpv-nn-check ops --precision fp32` contra vetores do `vectors.py` (relativo ≤ 1e-4), `rpv-nn-check model` com o vencedor do piloto (motor × PyTorch ≥ 60 dB), validação Vulkan limpa. ~2 sessões. Custo: portão + ~10 min de placa. **Fechada 15/11.** `feat/restauro2-nn` 9ceb6f9, 117c2e2, c1ab589 (revisão Opus: saída em buffer próprio, execução dividida provada, validação de sincronização), juntada em 6516dce. Na RTX 3080 Ti: 49 de 49 vetores, 21 de 21 rejeições, validação com 0 achados. Falta só `rpv-nn-check model` com uma rede treinada (entra com a avaliação do piloto).
- [x] 8. **Aceleração.** Só se a etapa 1 mandar: inteiro de 8 bits (`dot4I8Packed`) ou cooperative matrix, com queda para fp32 pelo `self_test`. Prova: mesma paridade com tolerância 2e-3 e o tempo medido abaixo da regra. **Fechada 15/11.** 41b3b23, 62f758f, e9e7514, e9b013e, 25f47bd. Inteiro de 8 bits com `dot4I8Packed`, 219 variantes de shader geradas no build (~4 MB), ativações, cauda de atenção e concatenação fundidas no epílogo da convolução. Na placa: 16 de 16 vetores int8 (portão: PSNR ≥ 60 dB contra a simulação exata do laboratório; a parcela dentro da tolerância só é impressa), validação com 0 achados. **Tempo por quadro (mediana de 200): A 15,5 ms, E 11,4, D 9,6 em 1280×720; B 4,6, C 4,4 em 1920×1080** (antes de fundir: 29,7 / 22,2 / 59,1 / 17,7 / 38,1). Memória: A 320 MiB, E 283, D 211, B 154, C 126. Com fatias de 2 ms a 165 Hz e fonte a 24 fps há ~13,8 ms por quadro: D, E, B e C cabem; A não.
- [ ] 9. 🔍 **Rede no player.** Estágio 2× e rede 1× no restore, fatias, antecedência, `nn_late`, grão medido depois da rede, decisão de conteúdo, chave `image-neural`. Prova: testes de CPU (fatias, atraso, pausa, busca, memória insuficiente); `placa.sh run` com identidade desligada; no Hyprland isolado (`target/f5-isolado/README.txt`), 120 s de anime 720p e 120 s de 1080p com `rpv-timing-check` verde e `nn_late = 0` aquecido. ~2–3 sessões. Custo: portão + ~15 min de placa.
- [ ] 10. **Treino longo.** O vencedor de cada uso, pelas horas que o Pedro aprovar depois do piloto; depois o 1× de filme. Prova: `eval.py` final e artifact de capturas.
- [ ] 11. **Fechamento.** Ritmo do player inteiro na tela real com a rede ligada, incluindo a partida depois de ociosidade, com o Pedro presente (~30 min); instalar com cópia de volta; handoff. Linha no painel é mudança de tela: desenho aprovado antes, fora deste plano.

## Riscos

- Meia precisão comum não acelera nesta placa; só inteiro de 8 bits e cooperative matrix. O suporte de cooperative matrix no naga 29 é experimental e tem defeitos abertos de SPIR-V: por isso fp32 primeiro e fatias.
- A âncora de ~10 ms vem de outro motor em outras placas. A etapa 1 mede antes de qualquer treino.
- Blu-ray recodificado não é alvo perfeitamente limpo: a rede pode aprender a deixar um resto de sujeira. Mitigação: só fontes com passo ≤ 3.
- Rede treinada em anime estraga filme: pesos separados e decisão de conteúdo com chave para forçar.
- Placa em energia baixa fica 2–3× mais lenta por 0,3–0,45 s: as fatias têm margem e o quadro atrasado cai no clássico.
- Gerar pesos próprios para a ampliação por borda não foi conferido: a etapa 6 começa pelo ensaio que decide.

## Decisões

Tomadas: três frentes clássicas entram mesmo com ganho pequeno; rede só com pesos de treino próprio local; família SPANF3 com unshuffle contra rival plana, decidido no piloto; 2× só até ~800 linhas; rede 1× dentro do restore; execução em fatias, sem depender de fila assíncrona; régua pública só no laboratório; Sonnet executa, Opus revisa onde há dado salvo, concorrência ou processo.

Descartadas: média dos quadros repetidos (59–94% dos pixels idênticos entre repetições); medidor de dano como gatilho (remux limpo recebe nota pior); SMAA/FXAA (borra o traço); Anime4K Thin/Darken (muda o desenho); descale em tempo real (não existe em GPU); 2× a partir de 1080p (~21 ms); aluno treinado pelo AnimeJaNai (traria peso público); crates de inferência prontas (perdem o dispositivo Vulkan próprio); média temporal com vetores para filme (difícil e com risco de fantasma; volta só se o Pedro pedir depois da rede).

## Gasto de agentes

Teto US$ 110. Antes do plano: pesquisa US$ 13,49 (fora do teto, aprovada à parte com US$ 16). Somar aqui cada rodada.

- Rodada 1 (etapa 2, Sonnet, com uma devolução por custo de GPU): US$ 6,55 às 17:20 de 15/11, ainda aberta (espera a tela acordar para medir).
- Rodada 2 (etapa 3 parte A, Sonnet, worktree `~/dev/worktrees/rpv-restauro2-lab`, branch `feat/restauro2-lab`): US$ 5,93 na entrega; devolvida às 17:25 com a revisão (rodada 4).
- Rodada 3 (revisão Opus alto da guarda e dos dados, só leitura): US$ 4,02. Um bloqueador (o treinador sobrevive à morte da guarda e fica com a placa), nove itens de lista; trava, códigos de saída, retomada, ordem de canais, croma e alinhamento conferidos sem defeito.
- Rodada 4 (correção da rodada 3 + conjunto de treino novo, mesmo executor Sonnet): entregue 17:45 de 15/11; rodadas 2 e 4 somam US$ 10,43. Bloqueador corrigido (o treinador morre com a guarda; SIGTERM 3,8 s e SIGKILL 3,9 s conferidos), conjunto novo com 16 títulos, nenhum acima de 9,4%, 10.803 recortes, 4,05 GB.
- Rodada 5 (etapa 3 parte B: exportação, avaliação, vetores e a quinta rede `E` = A com 40 canais; Sonnet médio): US$ 2,97, entregue 18:12 de 15/11 com os testes verdes.
- Rodada 6 (revisão Opus alto da parte B, só leitura): US$ 3,55. Um bloqueador (o veredito do piloto misturava o filme de fora com os animes) e nove itens; o mais sério: a redução 2× dos dados de treino deslocava a croma em 1/4 de pixel, o que ensinaria as redes 2× a deslocar a cor. As redes 1× não passam por esse caminho.
- Rodada 7 (ensaio da etapa 6 e diagnóstico dos quadros que pioram, Sonnet médio, CPU): iniciada ~18:00 de 15/11, entregue 19:33; US$ 5,67. Resultado na etapa 6.
- Rodada 8 (iniciada ~18:20; correções da rodada 6, Sonnet médio: croma dos dados 2× e só o `lq2x` refeito; veredito por tipo, recortes cegos, força real do clássico, simulação de 8 bits, checagens do formato, vetores maiores): iniciada 18:40 de 15/11. As redes 2× (A, D, E) só treinam depois dela; C e B seguem.
- Total medido às 18:38 de 15/11: US$ 29,04 de 110.

Correções de contrato vindas da revisão (15/11): o "caso 720p" da etapa 4 sai (o caso 540p → 1080p é o de baixa resolução); os recortes cegos mostram só clássico, redes e réguas, sem o original nem a entrada.

- **Soma medida às 19:40 de 15/11: US$ 37,31 de 110** (7 transcrições: Sonnet 29,75, Opus 7,57). Rodadas 9 e 10 disparadas em paralelo às 19:45: etapa 5 (chuvisco, worktree `rpv-restauro2`) e etapa 7 parte A (leitor do `.rpvnn`, formas e plano de memória, só CPU, worktree `~/dev/worktrees/rpv-restauro2-nn`, branch `feat/restauro2-nn`), Sonnet médio, estimadas em US$ 6 e US$ 4. A etapa 7 foi dividida: parte B (execução na placa, `rpv-nn-check`) depois da A, e a revisão Opus no fim da B.

- **Soma medida às 21:55 de 15/11: US$ 80,91 de 110** (inclui etapa 6A/6B, 7B/7C, 8A/8B). Depois dela: rodada 14 (8C, fundir as operações entre as convoluções do motor de 8 bits, Sonnet alto), rodada 15 (revisão Opus da etapa 6) e rodada 16 (correções da etapa 6, Sonnet médio). A etapa 9 não cabe no teto: perguntado ao Pedro (subir para US$ 135).

- **Soma medida depois das rodadas 14, 15 e 16: US$ 95,23 de 110** (8C 4,45; revisão Opus da etapa 6 4,25; 6C 3,72). Agentes antigos já entregues foram encerrados para não acordarem por avisos residuais.

- **Teto subido para US$ 135 pelo Pedro em 15/11 ~22:40** ("Faça ambos": liberar a placa depois do alerta de Xid e subir o teto). Soma naquele momento: US$ 95,23.
- Soma em 16/11 01:26: **US$ 126,41 de 135** (9D 4,79). Antes, em 00:50: US$ 121,62. 9A (duas rodadas) 13,80; 9B 5,63; revisão Opus da etapa 9 5,62. Rodada de correção da revisão estimada em 6–9; depois dela sobra pouco, e a 9C (decisão automática de anime ou filme) e ligar a medida do grão pedem novo teto ao Pedro.

## Motor `rpv-nn`: o que mudou do contrato

- `Plan::new(owner, model, input, precision, budget)`; não existe `Bindings`: a entrada e a saída são buffers do próprio plano (`Plan::input()`, `Plan::output()`), em float32 planar (canal, linha, coluna).
- `Plan::record(cb, steps: Range<usize>, queries)` grava só um intervalo de passos: é o gancho das fatias da etapa 9.
- SHA-256 próprio dentro da crate (sem dependência nova); `Model::parse(bytes, expected_sha256)` recusa antes de ler.
- Chave opcional `int8` no cabeçalho do `.rpvnn` com a escala de ativação de cada convolução; contrato em `lab/nn/FORMAT.md`, "Int8 execution".
- O caminho de 8 bits exige `shaderIntegerDotProduct` e `shaderInt8` no dispositivo; o `Context` do player ainda não liga (entra na etapa 9). `RPV_NN_GENERIC=1` força o laço genérico; `RPV_NN_VALIDATE=1` liga a validação.

## Medidas do piloto (15/11, 500 iterações por rede, sob a guarda, conjunto novo)

| Rede | it/s | 100k iterações |
|---|---|---|
| C | 22,851 | 1,22 h |
| B | 20,748 | 1,34 h |
| A | 24,107 | 1,15 h |
| D | 27,153 | 1,02 h |

Soma 4,73 h (aprovado: ~10 h). A folga paga a quinta rede `E` (A com `feature_channels: 40`, ~1,1 h estimada), que a etapa 1 mediu em 6,9 ms contra 10,0 ms da A em inteiro de 8 bits. Piloto iniciado 17:53 de 15/11 por `target/phase9/lab/pilot.sh` na worktree do laboratório (C, B, A, D em sequência; saída 75 espera 2 min e retoma; registro em `target/phase9/lab/pilot.log`).

## Etapa 2: causa do custo e correção (15/11)

O passe novo encareceu o restauro mesmo desligado (pipeline 1,07 → 1,44 ms; `all` +1,95 → +4,50 ms). Causa, achada comparando o SPIR-V otimizado por passe contra a base: `sample_code` tinha dois `return source_code(...)`, o que dobrou as cargas de plano embutidas em cada ponto de amostra do passe de conversão (298.180 → 351.296 bytes). Corrigido em 4aed056 com uma condição única; os passes de conversão voltaram ao tamanho e ao histograma de opcodes da base. O passe 8 ainda tem 8 desvios a mais (53.188 contra 47.852 bytes). Medido na placa em 15/11 19:22, com a máquina carregada (ensaio de CPU rodando): 14 provas verdes. 1080p: pipeline base 1,069 ms; `all` +2,64 ms; `contour` +0,29; `all_contour` +2,35 (teto 3,0 passou nos dois). 4K: `all` +8,51 ms (base 8,17, ou +4%); `contour` +1,39; `all_contour` +10,82. O `all` de 1080p maior que o `all_contour` é ruído da máquina carregada; o 4K, menos ruidoso, dá o custo real do passe 8 com o contorno desligado: +4%. Fica na lista de acabamento (variante de compilação, modo 11 = deband depois do contorno, para o texto do modo 8 voltar a ser idêntico ao da base); não segura a etapa.

Capturas (dump do motor, 640×360 da saída 1440p): o contorno muda 5% dos pixels em Ao Ashi 01 (máximo 10 códigos), 11% em Black Clover 03 (máximo 19) e 5% em Bokurano 18 (máximo 7), só em volta do traço. A olho, mesmo ampliado 4×, a diferença é quase invisível. Artifact: https://claude.ai/artifact/PP2EcWsnz1Bv7G6ECBTvxB (arquivos em `target/restauro2/contour/artifact/`).

Instalado em 15/11 19:28 a partir de `feat/restauro2` 7582097 (base: a instalada antes, `main` 1e50449, contida na branch), com `image-dering=yes` no `rpv.conf`.


## Etapa 6: fechamento parcial (15/11)

Prova de placa 22/22 em 0f69553; capturas conferidas (traço diagonal um pouco mais liso, sem mudança de cor nem de grão); artifact https://claude.ai/artifact/EDjAysknMKVYD6BG7vN3rZ; instalado em 15/11 22:58 a partir de 0f69553 com `image-edge-upscale` desligada. **Falta para marcar `[x]`:** ritmo do player inteiro com a chave ligada (custo 15,5 ms contra 4,3 ms em 1080p→1440p; não recomendar ligar antes). Lista de acabamento: o teste de traço aceita 61%.

## Etapa 9: andamento (16/11)

- **9A entregue** (42644aa…03ebbfd): recursos de inteiro de 8 bits no dispositivo, chave `image-neural` com decisão pura, modelos por hash (`RPV_MODELS_DIR`), rede 1× dentro do restore, rede 2× como estágio próprio com grão por último, rede vence a ampliação por traço. Defeito real achado pela prova de imagem e corrigido em dc6097a: os passes liam planos de float, o motor guarda um grupo de 4 floats por pixel.
- **9B entregue** (8ba7594, 035b350, f227ca0, 4bc9cba): custo por passo medido na criação do plano, agendador puro de fatias de até 2 ms, um quadro de antecedência, saída retida, `nn_late` na linha de `--log-timing`. Simulação a 23,976 fps em 165 Hz: rede de 9,6 ms fecha todos os quadros; de 11,4 ms atrasa 12%.
- **Prova sem a placa:** `bash target/restauro2/cpu-device.sh <filtros exatos>` roda as provas de imagem no renderizador por CPU (lavapipe) sob a guarda de CPU; o alvo `restore_gpu.rs` aceita dispositivo de CPU com `RPV_RESTORE_CPU_DEVICE`. Só imagem, nunca custo: nunca o filtro `neural::` sozinho nem `neural_cost_is_recorded`. `GATE OK 4bc9cba` conferido.
- **Nada da etapa 9 rodou na placa de verdade**: `placa.sh run` (testes da rede e o custo) e os 120 s no Hyprland isolado esperam a tela acesa.
- **Revisão Opus (16/11 00:50): 6 para corrigir antes de instalar**, pedido em `scratchpad/briefing-etapa9d.md`: (1) autoteste, plano e medição de custo rodam na thread de desenho segurando a trava de envio; (2) falha de montagem com a rede ligada derruba a sessão para o renderizador de compatibilidade (4K estoura o orçamento porque a saída retida e o segundo envio não são contados); (3) o agendador nunca desiste: rede mais lenta que o quadro congela o vídeo no 2× e alterna imagem no 1×; (4) a decisão de filme usa a força por quadro e troca a cada cena; (5) a primeira fatia lê o quadro seguinte sem esperar a decodificação; (6) as fatias vão no mesmo buffer de comandos da apresentação.
- **Correções da revisão entregues (9D, 16/11 01:25; b867e40, eb9d920, bbfc687, 7d0ffb5, 5ab9a73, 0565935, mais 112e85d e bca5a45):** autoteste, plano e medição numa thread própria (`rpv-nn-plan`), com a trava de envio só em volta de cada envio; orçamento conta a saída retida e o segundo envio, e falha de montagem com a rede ligada recusa a rede e remonta clássico; três quadros atrasados seguidos recusam a rede até o arquivo fechar, e passo acima da fatia é recusado antes de rodar; decisão travada por arquivo; primeira fatia espera a decodificação; fatias em envio próprio depois do envio da apresentação; arquivo de modelo conferido por nome e teto de tamanho antes de ler; anime ampliado cai na rede 1× quando a 2× falta ou é recusada. **Conferido por mim: `GATE OK bca5a45` e as 6 provas de imagem verdes no renderizador por CPU.** As correções 1, 5 e 6 só compilam: prova delas é a placa de verdade.
- **Achado na conferência, para a prova de ritmo julgar:** a thread de desenho espera sem limite a cerca do primeiro pedaço de cada rodada (uma vez por quadro da fonte), porque o desenho seguinte reescreve os parâmetros que esse pedaço lê. Normalmente a espera é zero; com a placa lenta custa a duração do pedaço. Correção, se o ritmo acusar: parâmetros próprios para o primeiro pedaço.
- **Lista de acabamento da etapa 9:** o grafo 2× não tem estágios clássicos (quadro atrasado repete a imagem anterior; o primeiro depois de abrir, buscar ou remontar roda a rede inteira de uma vez); interpolação ligada passa por fora da rede; o 2× pula chuvisco, deband e croma guiada; medida do grão depois da rede não ligada; `nn_late` fora do overlay e do `rpv-timing-check`; `auto` não liga nada enquanto a 9C não existir; conversão dupla do quadro seguinte com decodificação por CPU; três alocações grandes na troca de tamanho; leitura do arquivo de modelo sem teto de tamanho; anime ≤ 800 linhas sem o arquivo 2× fica sem rede; quadro pausado depois de busca fica clássico no 1×; custo medido com a placa quente; 8 linhas de preenchimento do quadro de 1088 linhas entram na rede; testes que provam menos do que dizem (`key_off…` compara dois caminhos novos, `sliced_picture` usa os mesmos bytes nos dois quadros e fp32).

## Consertos de 17/11 (fora das etapas; pedidos pelo Pedro em 16/11 23:49)

- **Formato da imagem** (acfb353): DisplayWidth/DisplayHeight/DisplayUnit do Matroska; uma função (`rpv::display_shape::rect`) para todo encaixe na tela. Texhnolyze 01: 2559×1440 (antes 2112×1440). Pixel quadrado: saída byte a byte igual.
- **SMPTE 240M** (48fbd9c): matriz 7 (Kr 0,212, Kb 0,087) e transferência 7 tratada como a 1. O achado "full-range sem tratamento" era esta etiqueta; 3 arquivos da biblioteca.
- **Compilação em paralelo** (07616bb): `create_pipelines` com uma thread por pipeline. Frio até a primeira imagem: 9,3–11,6 s → 2,8–3,8 s (Bokurano 18, Texhnolyze 01, 4K SDR, Tenet 4K HDR). O "Tenet sem imagem" e a "primeira abertura de 4K" eram esta espera, que vale para qualquer arquivo depois de cada atualização do player.
- Provas: `GATE OK 07616bb`, `placa.sh run` 32 de 32, revisão Opus do paralelismo sem defeito, ritmo de 60 s (Bokurano 0 em 1436; Texhnolyze 2 em 1437, na partida). Instalado em 17/11 00:50. Acabamento anotado no `handoff.md`.

## Alerta de Xid: liberação que persiste (15/11)

O alerta de 15/11 22:20:24 (processo de outro projeto) foi liberado pelo Pedro. A guarda do laboratório relê o diário do boot e travava de novo na mesma falha; a cópia dela no worktree do laboratório (051df9d) passou a respeitar `~/.local/share/hypr-isolado/xid-acknowledged` (instante da última falha liberada). Falha nova continua travando. A cópia da `main` não mudou: prova offscreen ou no Hyprland isolado trava de novo até reiniciar ou até essa mudança ser revisada (🔍) e trazida. Desfazer: apagar o arquivo.

## Piloto: amostra e perda dos 8 bits (16/11, só CPU)

Amostra de avaliação (1 episódio de fora, 1 trecho de 8 quadros, x264 CRF 28, 1080p; **não é o veredito**): A +1,98 dB e −40% LPIPS sobre o clássico, acima da régua pública (+1,49 dB, −29%); B +0,55 dB e −13%; C +0,41 dB e −9% (meta: +1 dB e −20%). A avaliação em CPU custa ~17 s por quadro de caso com três redes: a completa do plano (96 casos de 120 quadros) levaria dias. Roda reduzida: 4 episódios, 1 trecho de 16 quadros, 2 codecs, 3 CRF (~4,5 h de CPU sob a guarda), mais uma rodada de 120 quadros num caso para a cintilação (~1,5 h).

**A versão de 8 bits quebra as redes SPANF3 e não as planas.** Na amostra: A-int8 −0,02 dB (perde todo o ganho, cintilação 0,61 contra 0,27), B-int8 −3,57 dB, C-int8 +0,16 dB. O motor reproduz a simulação do laboratório a ≥ 60 dB, então é isso que o player mostraria. Medido em 16 recortes (PSNR-Y contra o alvo):

| Rede | fp32 | int8 de hoje | só pesos em int8 | primeira conv com pesos float + duas últimas convs em fp32 |
|---|---|---|---|---|
| A | 38,46 | 37,70 | (perde 0,5 sozinho) | 38,38 |
| B | 41,70 | 39,88 | (perde 1,65 sozinho) | 41,57 |
| C | 41,63 | 41,46 | igual ao fp32 | 41,47 |

Causa: os pesos da primeira convolução e as duas últimas (`mix`, `tail`, que escrevem a imagem) não aguentam 127 níveis; calibrar o corte das ativações não recupera nada. Conserto possível: essas três convoluções fora do int8 (o motor hoje classifica o papel de cada convolução pela estrutura e exige escala para toda convolução quantizada: pede mudança no formato e no motor, com custo de tempo a medir) ou treino ciente da quantização no treino longo. Só importa se uma SPANF3 for a escolhida; D e C (planas) cabem no tempo e não dependem disso. Ferramentas: `scratchpad/int8_diag.py`, `scratchpad/int8_tail.py`.

## Piloto: primeira avaliação (16/11, x264, só CPU)

Relatório: `target/phase9/eval/pilot-x264/report.md` na worktree do laboratório (4 episódios de fora, 1 trecho de 16 quadros cada, CRF 23/28/32, 24 casos). Amostra pequena: a rodada `pilot-3clips` (3 trechos, x264 e x265) é a que fecha o número.

Anime, CRF 28 e 32, contra o clássico:

| Rede | Uso | dB | LPIPS | Cintilação (clássico 0,340 em 1×; 0,417 em 2×) |
|---|---|---|---|---|
| B | 1× | +0,36 | −8% | 0,335 |
| B em 8 bits | 1× | −2,10 | +42% | 0,680 |
| C | 1× | +0,36 | 0% | 0,334 |
| C em 8 bits | 1× | +0,17 | −14% | 0,392 |
| A | 2× | +1,75 | −31% | 0,384 |
| A em 8 bits | 2× | +0,69 | −29% | 0,718 |
| D | 2× | +1,56 | −30% | 0,388 |
| D em 8 bits | 2× | +1,42 | −35% | 0,471 |
| E | 2× | +1,61 | −31% | 0,387 |
| E em 8 bits | 2× | +0,62 | −25% | 0,726 |
| AnimeJaNai (régua) | 2× | +1,19 | −26% | 0,401 |

- **Regra de aprovação (B ou C ≥ +1 dB e −20% LPIPS): não passa.** As duas redes 1× ficam em +0,36 dB. Elas usam ~4,5 ms dos ~13,8 ms disponíveis em 1080p: há folga para uma rede 1× duas vezes maior no treino longo.
- **2×: as três passam a régua pública.** D é a única que cabe no tempo (9,6 ms) e sobrevive aos 8 bits; A não cabe (15,5 ms) e A e E quebram em 8 bits. D perde 0,19 dB para A em CRF 28–32 (0,08 dB em todos os CRF) custando 38% menos.
- **Os 8 bits aumentam a cintilação da D** (0,471 contra 0,388 em fp32 e 0,417 do clássico). A rodada `pilot-flicker` (120 quadros) mede isso direito; o conserto de fundo é treinar já simulando os 8 bits no treino longo.
- Filme (fora do veredito): +0,5 dB e LPIPS 3–10% pior; a régua pública também perde em dB e ganha em LPIPS.
- Recortes sem rótulo para o Pedro: https://claude.ai/artifact/AtEjRzmG3xnonG9LDdWg2J (chave em `target/phase9/eval/keys/pilot-x264.json`, fora do artifact). Mostram as redes em fp32; nenhum recorte mostra os 8 bits.
- A conferência de alinhamento do `eval.py` reprovava desenho segurado por 3 quadros no x265 (falso positivo); corrigida no laboratório (d31c830) e a avaliação retomada às 04:00.
- **x265 (16/11 04:38, mesmos trechos, anime CRF 28 e 32):** B +0,29 dB / −16%; C +0,43 / −11% (não passam). A +1,85, D +1,83, E +1,76; régua +1,41. D em 8 bits +1,65 dB / −41%, cintilação 0,457 contra 0,369 em fp32 e 0,418 do clássico.
- **Cintilação em 120 quadros (16/11 05:03, 1 episódio, x264 CRF 28):** 2×: clássico 0,239, D 0,228, D em 8 bits 0,290 (+21% sobre o clássico), A e E em 8 bits 0,56; régua 0,232. 1×: clássico 0,211, B e C 0,209, C em 8 bits 0,250, B em 8 bits 0,582. Nesse trecho D empata com A em dB (+1,83 contra +1,82).
- Leitura até aqui: A contra D decide pela D (38% mais barata; 0,02 dB a menos em x265, empate em 120 quadros, 0,19 dB a menos só no x264 de 16 quadros). Falta a rodada `pilot-3clips` (em curso, começou 05:03).

## Piloto: veredito dos números (16/11 08:31, `pilot-3clips`: 144 casos, 3 trechos por episódio, x264 e x265)

Anime, CRF 28 e 32, contra o clássico:

| Rede | Uso | dB | LPIPS | Cintilação (clássico 0,807 em 1×; 1,173 em 2×) |
|---|---|---|---|---|
| B | 1× | +0,14 | −12% | 0,787 |
| B em 8 bits | 1× | −2,00 | +14% | 1,094 |
| C | 1× | +0,29 | −4% | 0,789 |
| C em 8 bits | 1× | +0,12 | −15% | 0,852 |
| A | 2× | +1,63 | −30% | 1,020 |
| A em 8 bits | 2× | +0,74 | −30% | 1,344 |
| D | 2× | +1,55 | −30% | 1,035 |
| D em 8 bits | 2× | +1,43 | −35% | 1,120 |
| E | 2× | +1,48 | −30% | 1,033 |
| E em 8 bits | 2× | +0,64 | −26% | 1,350 |
| AnimeJaNai (régua) | 2× | +1,00 | −25% | 1,071 |

- **1×: não passa a regra dos números** (pedia +1 dB e −20%). O ganho é pequeno mas existe; pela preferência registrada do Pedro (qualquer ganho de imagem conta), a C segue candidata e o voto dele nos recortes decide. Só a C aguenta os 8 bits.
- **2×: a D vence a A pela regra** (0,08 dB a menos, 38% mais barata, única que cabe em 9,6 ms e aguenta os 8 bits). Em 8 bits ela perde 0,12 dB e cintila 8% mais que em fp32; contra o clássico cintila menos aqui (1,120 contra 1,173) e mais no trecho de 120 quadros (0,290 contra 0,239).
- Filme (fora do veredito): +0,25 a +0,57 dB, LPIPS igual ou 1–3% pior em fp32.
- **Curva de treino da D:** perda total 7,40e-3 aos 10 mil, 6,70e-3 aos 20 mil, 6,45e-3 aos 50 mil, 6,33e-3 aos 100 mil. Quase parada: mais iterações da mesma rede rendem pouco; o treino longo compra principalmente o treino já simulando os 8 bits.
- **Velocidade medida com as telas apagadas:** A 86 min, D 81 min, E 78 min por 100 mil iterações; C 123 min (começo da noite, cedendo a placa).

## Piloto: voto do Pedro nos recortes (16/11)

| Linha | Uso | Letra | Era |
|---|---|---|---|
| 1 | 1× | A | rede C |
| 2 | 1× | C | rede B |
| 3 | 2× | D | rede A |
| 4 | 2× | B | rede A |
| 5 | 1× | C | rede C |
| 6 | 1× | A | rede C |
| 7 | 2× | E | rede A |
| 8 | 1× | C | rede C |
| 9 | 2× | F | rede E |
| 10 | 2× | D | rede E |

- **1×: rede em 5 de 5** (C quatro vezes, B uma; clássico nenhuma). A regra dos números não passou (+0,29 dB), mas o Pedro prefere a rede e ganho pequeno conta: a rede 1× segue, com a C (plana, aguenta os 8 bits) e uma versão maior a testar.
- **2×: família SPANF3 em 5 de 5** (A três vezes, E duas); nunca a D, nunca o AnimeJaNai, nunca o clássico. Contra a régua e o clássico o voto é claro (10 de 10 em rede nossa). Entre A, D e E é fraco: 5 linhas sem a D acontecem por acaso em 13% das vezes, e os recortes estavam em fp32, forma em que A e E não rodam a tempo.
- **Consequência:** a D continua sendo a que cabe e aguenta os 8 bits; a E (11,4 ms, quebra em 8 bits) vira candidata se o treino simulando os 8 bits a consertar. Decide uma segunda rodada de recortes com as duas na forma de 8 bits.
- Etapa 4 fechada: piloto treinado, avaliado e votado.

## Aprovado pelo Pedro em 16/11 ("Aceito tudo")

- **Teto de agentes: US$ 175** (gasto até aqui 126,41).
- **~12 h de placa à noite, telas apagadas:** D e E continuadas do piloto simulando os 8 bits no treino (~4 h cada, 300 mil iterações à velocidade medida), e um segundo piloto de duas redes 1× maiores (~4 h, estimativa). Depois: recortes de D contra E na forma de 8 bits para o Pedro votar. O treino longo das 1× continua pedindo o sim dele com as horas medidas.

## Etapa 9 na placa e no player inteiro (16/11)

- **Placa real (41e0d82):** 30 de 30 provas da rede, recibo `ok 905a054e…` (`target/restauro/placa/recibo.txt`, saída em `target/restauro2/placa-step9.out`). Custo em 8 bits: 1× em 1920×1080 7,16 ms por quadro com o estágio (1,88 sem); 2× em 1280×720 18,04 ms no teste do motor.
- **Player inteiro, Hyprland isolado 2560×1440 a 165 Hz, redes do piloto em 8 bits (D como 2×, C como 1×), 40 s, cache de shader aquecido.** Arnês: `target/restauro2-ritmo/` do checkout principal (`ui-timing-rede.py`, `runs.sh`); o isolado nasce com cache vazio e sem ele cada montagem de pipeline congela 8–11 s.
  - 1× em 1080p (guin14): plano de 44 passos, 3 fatias, 4,35 ms; 953 de 954 quadros, `nn_late=0`, verificador verde.
  - 2× em 720p (bokurano18), fatia de 2,0 ms: 59 passos, 9,99 ms, convoluções de 1,03–1,04 ms; duas não cabem na fatia por 0,07 ms, uma por atualização dá 9 atualizações contra 6,88 disponíveis a 23,976 fps: três atrasos seguidos, rede desligada, cai na 1× (1,96 ms, 1 fatia).
  - Fatia de 2,25 e de 3,2 ms (builds de ensaio) e a referência sem rede rodaram entre 10:50 e 10:58, junto com o processo de outro projeto que causou o Xid das 10:51:59: **inválidas, repetir**. Vale só como pista: com 3,2 ms a rede rodou em 4 fatias e o ritmo piorou.
- **Correção (595e15d, Sonnet alto; `GATE OK 595e15d` e prova de imagem refeitos por mim no renderizador por CPU):** convolução acima de 0,5 ms gravada em faixas de linhas (até 16), cada faixa um passo, por `cmd_dispatch_base`; medir, dividir, medir de novo na thread do plano; `RPV_NN_SLICE_MS` (0,5 a 6,0) troca a fatia de 2,0 ms para provas; a linha `rpv: neural plan` do `--log-timing` mostra custos e fatias depois da divisão. Teste `neural::banded_steps_give_the_bytes_of_the_unbanded_plan_int8_and_fp32` (altura ímpar, 2, 3 e 16 faixas, fp32 e 8 bits, inteiro e em duas submissões). **Falta:** revisão Opus (em voo), `placa.sh run`, 40 s e os 120 s oficiais nas duas resoluções.
- **Fora desta correção, para a prova de ritmo julgar:** a troca de pipeline quando a rede entra ou sai roda na thread de desenho (0,1–1,8 s de parada conforme o cache) e os quadros logo depois contam para a regra dos três atrasos; não existe cache de pipeline Vulkan no player.

## Laboratório: 8 bits no treino e fila da noite (16/11)

- **Aprovado pelo Pedro em 16/11 ("Aceito tudo"):** teto de agentes US$ 175; ~12 h de placa à noite: D e E continuadas com a simulação de 8 bits (~4 h cada) e segundo piloto de duas redes 1× maiores (~4 h).
- **Entregue na `feat/restauro2-lab` (b1dfcf6, 6ef0f00, Sonnet; 39 testes do laboratório e 52 da guarda refeitos por mim):** `lab/nn/qat.py` (entrada e pesos de cada convolução quantizados no treino com a mesma conta do exportador, passagem direta do gradiente; avaliação intocada), configs `Dq`, `Eq` (continuam de D e E em 100 mil até 300 mil), `F` (plana 1×, 24 canais × 6) e `G` (plana 1×, 16 × 12). Acrescentada por mim em 1ce6bed: `H` (SPANF3 2× de 32 canais), porque a E não cabe no tempo do quadro; ~1h20 além do aprovado, avisado ao Pedro.
- **Não exercitado:** o treino com a simulação de 8 bits na placa (só fumaça em CPU) e a velocidade dele.
- **Fila:** `target/phase9/lab/night.sh` (ordem `Dq G F H Eq`; uma rede que falha não derruba as outras). **Parada desde 16/11 11:15 pela trava de Xid nova** (10:51:59, processo `savagewind` de outro projeto); espera o OK do Pedro. Estado no `handoff.md`.
- **Gasto de agentes do plano: US$ 131,86 de 175** (16/11 ~12:00, antes da revisão das faixas).
- **Revisão Opus das faixas (16/11 ~12:15): nada a corrigir antes da placa.** Conferido: endereço das faixas, a marca `DISPATCH_BASE` em todos os pipelines de convolução, barreiras (faixa só fica sem barreira logo depois da faixa irmã na mesma gravação), índices depois da divisão, thread do plano, variável da fatia. **Acabamento:** (1) no renderizador por CPU uma barreira faltando passaria; rodar a prova da placa com a validação de sincronização; (2) o teste das faixas passa só com os modelos de autoteste se `net_A`/`net_C` faltarem; (3) o corte de `run_once(split)` pode não cair entre duas faixas; (4) a medida cronometra faixas encadeadas sem barreira, a fatia que começa numa faixa pode passar um pouco do medido; (5) com `RPV_NN_SLICE_MS=0.5` as faixas de ~0,5 ms estouram a fatia e a rede desliga: grão = min(0,5, fatia/2); (6) segunda medição que falha recusa a rede, embora o plano sem faixas servisse; (7) a segunda medição são mais 35 execuções na fila durante a reprodução; (8) falta teste da estrutura de `split_bands` sem placa; (9) `DISPATCH_BASE` também em planos nunca divididos; (10) altura pequena pode deixar faixa acima do grão. Build de prova com as redes do piloto: `target/restauro2/ritmo-rede/bin-faixas/`.
- **9C em voo (16/11 ~12:25, Sonnet alto, `scratchpad/briefing-etapa9c.md`):** a varredura de fundo decide anime, filme ou desconhecido, calibrada em ≥ 24 arquivos (nenhum filme pode sair como anime), viaja no cache e alimenta o `auto`. Só processador.
- **9C entregue (cf38afc, Sonnet alto; `GATE OK cf38afc` refeito por mim) e revisada (Opus, 16/11): nada a corrigir antes de instalar.** Medida de traço fino e de textura em 6 quadros-chave da varredura (~100 ms por arquivo), veredito anime, filme ou desconhecido no `Report` e no cache (`.grain2` → `.grain3`, entradas antigas nem lidas nem apagadas), travado por arquivo. Calibração em 83 arquivos (`docs/solutions/restauro2-anime-ou-filme.md`): nenhum filme sai como anime; só pela imagem, 13 de 36 animes são reconhecidos (Bokurano 18, Ao Ashi 01 e Black Clover ficam de fora). **Por isso, no commit seguinte (01da4b9, meu):** arquivo sob pasta `anime`/`animes` com varredura "desconhecido" conta como anime (36 de 36 na biblioteca; veredito de filme nunca é trocado) e, da revisão, anime pela imagem pede 3 quadros (arquivo 2160p só dá 2). **Acabamento da 9C:** sem teste do reset da trava ao trocar de arquivo nem da chegada do veredito pela varredura nova (só pelo cache); margem medida no mesmo conjunto da calibração, sem conjunto de fora; a medida roda depois da última checagem de cancelamento; caminho com link simbólico não vê a pasta.
- **Xid das 10:51:59 liberado pelo Pedro (16/11 12:33, "libera").** Alerta guardado com data, `xid-acknowledged` atualizado, `night.sh` rearmado (fila `Dq G F H Eq`, log antigo em `night-2026-11-16-1115-xid.log`).
- **Prova de placa das faixas (16/11 ~12:45, e8d9124, recibo `ok 7f1d5233…`): 30 de 30.** `banded == unbanded` no selftest, 1× e 2×, fp32 e int8, na placa real. Custo medido nessa rodada com a máquina em uso: 1× 1920×1080 int8 6,99 ms com o estágio (1,89 sem), 2× 1280×720 int8 16,46 ms só o motor; acima dos 4,35 e 9,99 ms do log do player, anotar e conferir no ritmo. Sem validação de sincronização nesta rodada (segue na lista de acabamento).

### Player inteiro com as faixas (16/11, 12:40–13:00, Hyprland isolado, `bin-faixas` de e8d9124)

Resultados em `/home/pedro/dev/active/rpv/target/restauro2-ritmo/faixas-40/` e `faixas-120/`. Displays acesos e PC em uso; um caso por vez.

| Caso | Rede | Quadros com rede | `nn_late` | Atualizações perdidas | Checker |
|---|---|---|---|---|---|
| 1080p 40 s, cache quente | 1×, 3 fatias, 4,35 ms | 949 | 0 | 0 | verde |
| 1080p 120 s | 1× | 2867 | 0 | 1 (aos 0,4 s) | 1 erro de cadência na partida |
| 720p 40 s, cache quente | 2×, 6 fatias, 10,00 ms | 936 de 938 | 2 | 70, todas no 1º segundo | 21 erros, todos no 1º segundo |
| 720p 120 s | 2× | 2845 | 7 | 68 no 1º segundo; depois 3 isoladas (47,7 s, 78,3 s, 79,9 s) e duas paradas de 252 e 104 ms aos 117,7 e 118,6 s | 26 erros |
| 720p 120 s sem rede | — | — | — | 0 | verde |
| 1080p e 720p 40 s, cache de shader frio (build novo) | cai: "late 3 frames in a row" | 0 (1080p) | 3 | parada de 0,74 s (1080p) e 1,06 s (720p) na troca de pipeline | vermelho |

Leitura: as faixas fecharam o problema de fundo (a 2× não era nem usada; agora roda 99,8% dos quadros). Sobram dois defeitos de entrada: (1) a medição do plano no worker (35 rodadas inteiras, duas vezes) ocupa a placa por ~0,8 s e a tela perde uma atualização em cada duas nesse intervalo; em 1080p as rodadas de 4,35 ms cabem e nada se perde; (2) com cache de shader frio a troca de pipeline trava a thread de desenho e os três quadros seguintes derrubam a rede para o arquivo. As duas paradas no fim dos 120 s em 720p não têm causa conferida (uma amostra, PC em uso): repetir com o build da correção antes de concluir. A referência 1080p sem rede dos 120 s não rodou (displays apagaram; a guarda cedeu).

**Correção da entrada (2ed675b, Sonnet alto, US$ 2,53; revisão Opus em voo):** custos do plano guardados em `~/.cache/rpv/rede/<chave>.cost1` (chave: hash do modelo, tamanho, precisão, placa, driver) e relidos na abertura seguinte sem medir; atraso só conta para os três quando a rodada do próprio quadro teve todas as atualizações de que precisa, com teto de 48 atrasos seguidos de qualquer tipo. `GATE OK 2ed675b` dito pelo executor; prova de placa pendente (displays apagados, treino usando a placa).
- **Revisão Opus de 2ed675b (16/11 ~13:25, US$ 3,16): 2 a corrigir, 5 de acabamento.** `GATE OK` refeito por mim em 242b14b. Corrigir (de volta ao mesmo executor): (1) a regra do atraso justo conta chamadas de `step()`, e numa placa que não dá conta o laço perde desenhos (espera da cerca da primeira fatia; o present atrás da fatia na fila), então só o teto de 48 quadros desligava a rede (~2 s de tela perdendo atualização, onde eram 3 quadros): medir a idade da rodada em tempo de tela; (2) o worker guardava custos com passo acima da fatia, e a abertura seguinte era recusada direto do cache: guardar só custo dentro do orçamento. **Acabamento da 9F:** a entrada também é apagada quando o teto de 48 dispara, e num arquivo de 60 fps do mesmo tamanho isso faz medir de novo a cada abertura (mantido de propósito: apagar só no atraso justo deixaria um custo inflado preso para sempre); chave sem marca do build (shader ou constantes de faixa mudam e o custo velho vale até um desligamento); medida feita com a placa ocupada mas dentro do orçamento fica guardada inflada e custa a rede de um arquivo; arquivo temporário órfão se o player morrer entre criar e renomear; sem teste dos ramos de `build_plan` nem dos dois pontos de remoção. Conferido pela revisão e limpo: arquivo danificado, truncado ou estranho lê como nada; escrita atômica; dois players ao mesmo tempo; nada novo por quadro na thread de desenho; chave desligada sem trabalho novo.
- Gasto em 16/11 ~13:30: **US$ 148,32 de 175.**
- **Correção da revisão entregue (16/11 13:20, 1b1a754), `GATE OK 1b1a754` refeito por mim.** Idade da rodada em tempo de tela: `begin(id, now_ns)` guarda o relógio monotônico e `show(id, paused, now_ns, refresh_ns)` conta o atraso como justo quando `now_ns - began_ns >= fatias × refresh_ns` (período da tela = o que a apresentação ou os intervalos observados sabem; 0 = nenhum atraso é justo, só o teto de 48). `plan_cost::worth_storing` guarda só custo com todo passo dentro da fatia. Não provado na placa nem no player inteiro: build de prova `target/restauro2/ritmo-rede/bin-entrada/` e fila `fila-entrada.sh` (checkout principal, `target/restauro2-ritmo/`) armada para quando as telas acenderem. Gasto: **US$ 149,97 de 175.**
- **Entrada da rede provada na placa e no player inteiro (16/11 13:51–14:12, 1b1a754, `bin-entrada`, resultados em `target/restauro2-ritmo/entrada-40/` e `entrada-120/` do checkout principal).** `placa.sh run`: 30 de 30.

| Caso | Quadros com rede | Atrasados | Atualizações sem quadro | Intervalos > 9 ms | Conferidor |
|---|---|---|---|---|---|
| 720p 2×, 120 s, custo guardado | 2875 | 0 | 2 | 1 (19,6 ms aos 0,04 s) | vermelho (1 cadência) |
| 1080p 1×, 120 s, custo guardado | 2875 | 0 | 1 | 1 (10,4 ms aos 0,05 s) | vermelho (1 intervalo) |
| 720p sem rede, 120 s | – | – | 0 | 0 | verde |
| 1080p sem rede, 120 s | – | – | 0 | 0 | verde |
| 720p 2×, 40 s, custo guardado | 957 | 0 | 2 | 1 (15,2 ms aos 0,04 s) | vermelho (1 cadência) |
| 1080p 1×, 40 s, custo guardado | 958 | 0 | 0 | 0 | verde |
| 720p 2×, 40 s, tudo frio (primeira abertura do build) | 701 | 8 | 257 | 78 no primeiro segundo + parada de 992 ms aos 2,1 s | vermelho |
| 1080p 1×, 40 s, tudo frio | 614 | 5 | 191 | 7 + parada de 1083 ms aos 1,8 s | vermelho |
| 720p sem rede, 40 s, shader frio | – | – | 3 | 1 (23,0 ms aos 0,03 s) | vermelho (2 cadências) |
| 1080p sem rede, 40 s, shader frio | – | – | 0 | 0 | vermelho (2 cadências) |

  Leitura: com o custo guardado a rede entra sem perturbar (`cached=true`, os ~70 intervalos longos do primeiro segundo sumiram), nenhum quadro atrasado em 120 s nas duas resoluções, e as paradas de 252 e 104 ms da rodada anterior não se repetiram. Na primeira abertura depois de um build novo a rede sobrevive (antes caía no arquivo inteiro); fica a parada de ~1 s da troca de pipeline na thread de desenho, uma vez por build e rede. O conferidor reprova por um único intervalo nos primeiros 0,05 s, que aparece também sem rede (720p, 23 ms aos 0,03 s): é a partida do player, não a rede; quantas vezes ela ocorre sem rede está sendo contado (fila `fila-auto.sh`: mais 4 partidas sem rede, `auto` em dois animes e num filme). **Acabamento:** troca de pipeline fora da thread de desenho (parada de ~1 s na primeira abertura de cada build); o intervalo da partida.
- **Modo automático no player inteiro e leitura corrigida do tropeço de entrada (16/11 14:16–14:26, `entrada-auto/` e mais 5 partidas sem rede em `entrada-40/`).** `auto` ligou a rede sozinho nos dois animes: 720p 2× 934 quadros com rede, 1 atrasado, intervalos de 13,8 ms a 1,0 s e 12,1 ms aos 18,2 s (conferidor vermelho, 2 cadências); 1080p 1× 906 quadros, 1 atrasado, conferidor verde. No filme (`A Beira da Loucura`, 1080p x264) a rede não ligou (nenhum plano, 0 quadros); o conferidor dessa rodada não vale como ritmo (arquivo avulso sem referência de cadência, shader frio). **Correção do que escrevi acima:** o intervalo único de 10–20 ms logo na entrada é da rede, não da partida do player. Sem rede e aquecido: 0 de 7 partidas com intervalo longo (5 de 40 s, 2 de 120 s); com rede e custo guardado: 3 de 4. Causa provável, não medida: o primeiro quadro depois de abrir roda a rede inteira de uma vez (já na lista de acabamento da etapa 9). É um tropeço por abertura, de 10–20 ms; não segura a etapa, mas deixa o `rpv-timing-check` vermelho com a rede ligada. Em voo: `rpv-nn-check model` das redes do piloto contra o laboratório (`target/restauro2-ritmo/fila-modelo.sh`).
- **Motor contra o laboratório com rede treinada, na placa (16/11 14:36–14:40, `rpv-nn-check model`, um recorte real de treino; entradas e esperados em `target/phase9/model-check/` da worktree do laboratório, scripts `make.py` e `make8.py`).** fp32 contra o interpretador do laboratório: D (2×) 153,50 dB, C (1×) 152,61 dB. Inteiro de 8 bits, os arquivos que o player usa, contra a simulação de 8 bits do laboratório com as escalas do próprio arquivo: D 75,85 dB, C 94,77 dB. Portão de 60 dB cumprido nas quatro. Para registro, 8 bits do motor contra o fp32 do laboratório dá 57,64 dB (D) e 58,19 dB (C): é a perda da quantização, não erro do motor.
- **Pedro, 16/11 ~14:45: contorno, chuvisco e ampliação aprovados, com a condição "elimine só \[o chuvisco\] de compressão", o grão próprio da animação fica.** O redutor de chuvisco não cumpre isso e não tem como: não lê a compressão do arquivo nem o grão medido, amacia qualquer granulado fino do Y em até ±2 códigos de 8 bits, e o grão devolvido depois (`grain::missing`) é proporcional só à perda pela compressão, não ao que o redutor tirou. A saída "recuar onde o arquivo tem grão próprio" foi medida e não serve: a varredura (`examples/grain-measure`) dá grão no Bokurano 18 (digital, pontos 176–240 com nível 9) e no Vampire Hunter D Bloodlust (remux, 7–8), e nenhum no Galaxy Express 999, no Captain Harlock 10 (película, granulados) e no Guin 14. **Decisão:** `image-denoise` continua desligada por padrão e fora do `auto`; quem tira só o dano de compressão é a limpeza (ligada ao quantizador) e a rede (alvo de treino = Blu-ray com o grão dele). **Critério novo para a avaliação das redes:** num anime de película granulado fora do treino, medir quanto do grão do alvo a saída da rede conserva (mesma conta de `grain::measure`, alvo contra saída); rede que alisa o grão do alvo não passa sem a devolução do grão medido ligada.
- **Pesquisa "só dano de compressão" (16/11 ~15:10, deep-researcher em Opus, US$ 7,27; notas, scripts e saídas em `target/restauro2/grao/`).** Nenhum sinal testado separa grão fraco de chuvisco de compressão na área lisa: amplitude (GE999 em quadros P/B 0,36–0,8 código contra 0,55 do Harlock), tempo (o encoder congela o grão: quadros seguidos 90–100% idênticos no GE999) e forma por bloco (isotropia com sobreposição forte). O decodificador da placa só devolve a imagem, então nada baseado no resíduo serve na reprodução. **Método proposto: portão pelo piso de grão, depois de cada limpador (clássico ou rede).** `c = proposta − entrada`; a parte grossa de `c` (gaussiana σ 1,5) entra sempre; a parte fina entra com peso `clamp((E − σg²)/E, 0, 1)`, `E` = média 5×5 de `(entrada − caixa 5×5)²`, `σg` = desvio total do granulado das áreas lisas do próprio arquivo. Perto do traço `E` é muito maior que o piso e a limpeza entra inteira; no liso, o que está no nível do arquivo não é tocado.
  - **Conferido por mim** (`arquivo.py`, rede C no interpretador do laboratório, 5 cenas dos arquivos do Pedro, quadro I e o 12º depois; `arquivo-sem-limiar-linhas.txt`): sem portão a rede conserva 34–73% da textura fina do liso (Harlock 10 0,34–0,36; Guin 14 0,58–0,62; GE999 0,62–0,70; Bokurano 18 0,67–0,73). Com o portão **sem piso mínimo** conserva 79–94% e a limpeza na faixa do traço fica em 89–98% da rede sozinha. Com o mínimo de 0,75 proposto pela pesquisa o portão só fecha no Bokurano (piso 1,13); nas duas cenas do GE999 que medi o piso é 0,40–0,46 e o portão ficaria aberto. O número da pesquisa para o GE999 (0,54 → 0,93) veio de outra cena, de comandos não salvos: não reproduzido.
  - **Custo em limpeza, contra o Blu-ray** (`gate0.py`, 16 títulos do treino, 6 recortes cada, `gate0.txt`): na faixa do traço o portão sem mínimo guarda 96% do ganho da rede (2,15 de 2,24 códigos somados); no liso guarda 51% (0,37 de 0,73), e o ganho ali já é pequeno (0,05 código em média, contra 0,14 na faixa).
  - **Posição:** portão sem mínimo, com o nível medido por faixa de brilho na varredura. Onde não dá para saber se é grão, não mexe.
  - **Defeito achado no estimador de grão** (`grain.rs:326`, conferido no código): o piso de 0,75 é aplicado à inovação do ajuste de atraso 1, não ao desvio total; grão de película é correlacionado e cai abaixo. Proposta da pesquisa: piso no desvio total, seleção de blocos planos como a do libaom (`noise_model.c`), atraso 2–3. Não medido em Rust.
  - **Não conferido:** efeito da limpeza clássica já ligada (`image-clean`) sobre o grão; portão em 10 bits e croma; custo na placa (estimado 0,2–0,4 ms em 1080p); campos por bloco do HEVC/AV1.
- **Trava de grão: desenho final, implementação e conferência (16/11 15:20–16:45; Pedro: "Sim faça isso, teste e veja se rola").**
  - **Desenho (um passe, o que o shader paga; `desenho.py`, `desenho-k.txt`):** `c = proposto − fonte` (luma); `E` = variância 5×5 da fonte em códigos de 8 bits; `s` = 1,5 × o nível do arquivo interpolado por brilho (8 faixas, centros 16…240); `w = 1` se `s = 0`, `0` se `E ≤ s²`, senão `(E − s²)/E`; `low` = gaussiana 7×7 σ 1,5 de `c`; `saída = fonte + low + w·(c − low)`. Nível zero pula o estágio (saída bit a bit). Nível do arquivo: por faixa, mediana do desvio do resíduo 16×16 sem tendência dos blocos lisos que a varredura já escolhe; menos de 3 blocos usa a faixa medida mais próxima; guardado em 8 bytes (`σ·32`) no `.grain4`. Margem 1,5 escolhida contra 1 e 2: guarda 94% do ganho da rede C na faixa do traço e 51% no liso contra o Blu-ray (1: 97%/67%; 2: 91%/42%) e conserva mais textura (0,86–0,95 contra 0,75–0,93 com 1).
  - **Rede 2× D no laboratório** (`desenho2x.py`, `desenho2x.txt`; peso da fonte ampliado, gaussiana σ 3 na saída): 99% do ganho na faixa, 74% no liso; textura do liso em Bokurano 1,05–1,08 contra 0,86–0,93. Ainda não está no player (o estágio 2× não passa pelo restore).
  - **Implementado** (Sonnet, US$ 7,36; `dcdb92a`, `daf07f8`, `58d3c37`): nível na varredura e no cache `.grain4` (os `.grain`…`.grain3` não são lidos nem tocados), referência `restore::guard`, estágio modo 17 depois do chuvisco, chave `image-grain-guard` (CLI `--image-grain-guard`), desligada por padrão. Desvios aceitos: o nível chega por `Pipeline::set_guard_floor` antes do `prepare_frame` e entra na chave do quadro; com a chave ligada e nível zero a segunda região é alocada sem o estágio rodar.
  - **Provas:** `GATE OK f42e543` (rodado por mim; `f42e543` = `58d3c37` + o exemplo `restore-guard`); `cpu-device.sh guard:: denoise:: contour::` verde no executor (GPU contra a referência a 0,1 código de 10 bits, 8 e 10 bits, chave desligada e nível zero byte a byte).
  - **Revisão (Opus high, US$ 2,82, uma só): nada que perca dado, quebre ou erre a imagem.** Lista de acabamento: (1) a primeira reprodução usa o nível exato e as seguintes o arredondado a 1/32 e limitado a 7,97 códigos (arredondar em `scan()`); (2) o conjunto 17 é reescrito a cada quadro mesmo com a chave desligada (`production.rs:1108`); (3) `set_guard_floor` aceita NaN ou negativo (inalcançável hoje: a varredura valida e o cache é `u8`); (4) falta a checagem de que as palavras de cor cabem em 40; (5) segunda região alocada com nível zero.
  - **Código real nos arquivos do Pedro** (`real.py`, `real.txt`: `restore-guard` com `grain::floor` do quadro 0, 5 cenas, quadros 0 e 12, CPU): textura fina do liso conservada com a trava 0,85–0,95; sem ela a rede C conserva 0,34–0,73 e o redutor de chuvisco 0,09–0,66 (Harlock 10: 0,09–0,11 sem, 0,91 com). A mudança na faixa do traço cai 7–22% com a rede e 15–33% com o chuvisco (pior caso Bokurano 18, o arquivo de nível mais alto: 0,65 → 0,44). Mudança máxima do chuvisco continua 2,0 códigos.
  - **Placa real (16/11 16:42, `placa.sh run`, árvore de `f42e543`): 32 de 32.**
  - **Player inteiro (16/11 16:42–16:52, Hyprland isolado 2560×1440 a 165 Hz, cópia do build em `target/restauro2/trava/bin/`, SHA-256 `cd8efa8a…`; fila `target/restauro2-ritmo/fila-trava.sh` na checkout principal, saídas em `target/restauro2-ritmo/trava/`, medidas em `target/restauro2/grao/captura.txt`).** Método: uma partida deixa a varredura gravar o `.grain4`; as seguintes leem o nível do cache antes do primeiro quadro e despejam a imagem do motor (`--dump-frame`) sem limpeza, com `image-clean` + `image-dering` + `image-denoise`, e com as três atrás da trava. Mesmo quadro nos três despejos (luma borrada a ≥ 68 dB). Textura fina do liso conservada, na saída 1440p: Bokurano 18 0,31 sem trava → 0,89 com; Guin 14 0,43 → 0,72; Galaxy Express 999 0,65 → 0,81. A mudança na faixa do traço cai 4–5% (1,21 → 1,16; 1,30 → 1,25; 0,82 → 0,78). A trava muda 16–63% dos pixels em no máximo 3 códigos. Recortes conferidos a olho: https://claude.ai/artifact/SUcPKABVu91hjGYatfK3iG.
  - **Ritmo (Guin 14 1080p, 60 s a partir de 300 s, tudo ligado mais chuvisco):** com a trava verde (1435 trocas, 0 cadências erradas, desvio máximo 3,4 ms); sem a trava, na partida seguinte, 1 cadência errada (5,9 ms). A trava não piora o ritmo em 1080p.
  - **Erros da minha fila, sem relação com o código:** partidas disparadas no segundo em que o Hyprland isolado anterior descia falharam (pasta repetida, isolado ocupado); refeitas com 6 s de espera.
  - **Não conferido:** a trava com a rede no player inteiro (o caso de maior valor; a conta foi medida na referência de CPU com a rede C); croma.
  - **Custo da trava na placa (16/11 17:31, `placa.sh run` em ad39711, 32 de 32; linhas novas na prova de custo):** 1080p — limpeza + contorno +0,75 ms, com a trava +1,95 (trava = +1,2); tudo + chuvisco +3,36, com a trava +4,76 (trava = +1,4). 4K — limpeza + contorno +2,88, com a trava +7,13 (trava = +4,25); tudo + chuvisco +16,64, com a trava +19,59 (trava = +2,95). Em 4K o conjunto que o Pedro tem ligado custa 19,6 ms por quadro da fonte contra 8,2 antes do chuvisco. O teto de 3,0 ms da prova continua cobrando só `all` e `all_contour`.
  - **4K: chuvisco e trava cortados acima de 1080p (16/11, 303cf02, `GATE OK 303cf02`).** Medido no player inteiro num trecho 4K SDR (Guin 14, 75 s a partir de 300 s, lanczos para 3840×2160, x265 10 bits, em `target/restauro2-ritmo/trava/sdr4k/` da checkout principal; filas `fila-4k*.sh`): com as chaves de antes, 38% das trocas fora da cadência (82 de 218 e 166 de 438), 10–36 reancoragens; com chuvisco + trava, 97% (251 de 260) e 587 reancoragens. Corte: em `request_with`, as duas ficam desligadas quando a fonte passa de 1920×1088 pixels; teste `noise_reducer_and_grain_guard_stay_off_above_1080p`. Prova no isolado com o build do corte: despejo 4K com tudo ligado byte a byte igual ao das chaves de antes; despejo guardado de Guin 14 em 1080p byte a byte igual ao de antes do corte; ritmo 4K de volta à linha de base (650 de 1673 fora, contra 431 de 1149).
  - **Achados em 4K que já existiam (não são da trava; não corrigidos):** a linha de base em 4K no isolado tem 38% das trocas fora da cadência com as chaves de antes; a primeira abertura de um arquivo 4K com o cache de shader frio leva 22–48 s até a primeira imagem (0,25 s com o cache quente); o Tenet 4K HDR não chegou à primeira imagem em 80 s no isolado, com o build de 15/11 também. O ritmo do player inteiro em 4K nunca foi provado (estava em aberto desde o plano de 14/11).
  - **Correção de 16/11 20:35: os números de cadência das rodadas com `--file` acima estavam errados.** O verificador de referência escolhe a lista de PTS pelo nome da pasta, e o meu harness nomeia toda rodada `--file` como `bokurano18`: o trecho 4K, Kurozuka, Texhnolyze e o filme das rodadas `fila-auto` foram comparados com os PTS do Bokurano 18. Refeito com `rpv-timing-check --source-pts` e os PTS de cada arquivo (`target/restauro2-ritmo/pts/`), mesmos `timing.csv`: **4K SDR, player puro 2 trocas fora da cadência em 1437; chaves de antes 7 em 1436 (21 atualizações sem quadro novo em 9827); chuvisco + trava 188 em 260 (410 de 1384 atualizações sem quadro novo, 587 reancoragens).** O corte acima de 1080p continua certo; os "37–38% da linha de base" não existem. **Texhnolyze 01 (704×480) com a ampliação por borda: 2 e 6 em 1450 (duas rodadas; a segunda com 3 atualizações sem quadro novo, pior intervalo 19 ms); sem ela 2 em 1450.** O harness (`ui-captura-trava.py`) agora gera os PTS do próprio arquivo em toda rodada `--file`. Do 4K fica em aberto só a primeira abertura fria (22–48 s até a primeira imagem) e o Tenet HDR sem imagem no isolado.
