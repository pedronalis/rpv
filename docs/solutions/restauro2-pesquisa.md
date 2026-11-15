# Restauro nível 2 — notas da pesquisa (15/11/2026)

Notas de trabalho das duas frentes de pesquisa que sustentam `docs/plans/2026-11-15-restauro-nivel-2.md`. Scripts e fontes baixadas: `target/restauro2/pesquisa/` (fora do git).

## Notas: restauração sem rede neural (rpv) — início 13:28:57 (1794760137)
### Base (máquina)
- rpv.conf: image-quality/deband/clean/grain/chroma-guided = yes (Pedro com tudo ligado)
- Ampliação: polar (EWA, raio 2, cúbica polar) com antiring; croma guiada por Y.
- Limpeza: bilateral 3x3, força por QP; limite ±¼·passo·força. Descartados no plano: rede neural, deblock alinhado à grade.
### Itens do pedido
1 medir dano pelos pixels (bloco, ringing, ruído) — mpv/libplacebo/vs-jetpack/ffmpeg/literatura; robusto anime/filme grão
2 remover mosquito/ringing/blocos — dering máscara, guided, NLM shader, bilateral maior, deblock sem grade; custo; risco
3 serrilhado — nnedi3/eedi3 AA, SMAA/FXAA, Anime4K não neurais, RAVU/RAVU-zoom, descale; onde entra, custo, qualidade, licença
4a temporal MC reaproveitando vetores; 4b média de repetições (refutar)
5 ordem dos estágios
Entrega: 3-5 itens, ganho, ms 1080p, dificuldade WGSL, risco, licença; teste barato por item; descartes; fontes; lacunas
### Hipóteses (chance inicial)
H1 palpite 45%: medida por pixel (ruído Immerkaer/MAD + borda) libera a limpeza; dering com máscara de borda; ampliador dirigido por borda (RAVU/NNEDI3) para anime; temporal depois. Sobe se: shaders reais com custo baixo. Cai se: medição pixel falhar em grão/anime.
H2 20%: temporal compensado por movimento é o maior ganho (mosquito muda quadro a quadro). Sobe se: relatos de MC denoise >> espacial em fonte comprimida e vetores reaproveitáveis.
H3 20%: em anime o serrilhado vem de upscale de produção -> descale é a chave. Sobe se: descale em GPU tempo real existe e resolução nativa detectável.
H4 15%: média de duplicatas reduz mosquito. Cai se: repetições codificadas como skip (diferença ~0 entre repetições).
### Teste 4b (feito, 13:4x) — média de repetições
- Bokurano 18 (H.264 High10 720p, 3,1 Mbps), 600 s, 360 quadros: 63 pares repetidos (MAD<1 código 10-bit); só 59% pixels idênticos, MAD 0,72; p99 5 códigos 10-bit.
- GNOSIA E01 (CR WEB-DL 1080p H.264): 100 pares repetidos; 94,5% pixels idênticos (skip), MAD 0,26.
- Faixa do mosquito (2-3 px de borda forte): RMS de alta freq. 8,55 (Bok) / 5,57 (Gno) códigos 10-bit; mudança que a média faria: 0,52 / 0,54 → 6% / 10%. H4 REFUTADA: o artefato se repete igual.
- vs-jetpack (MIT, push 15/11/2026) hq_dering: máscara Prewitt mthr=60(8b) + mediana + histerese, expande 1, inflate, menos interior -> faixa em volta do traço; suavizado MinBlur + contrasharpening 1.4; repair modo 24; LimitFilter dark_thr=12 códigos 8-bit, bright_thr=3, elast=2. Muito maior que o ±¼·passo do rpv (~1,3 código).
- dehalo_alpha: gauss 1.4, máscara por gradiente morfológico orig vs borrado, clamp por min/max superamostrado 1.5x. É para halo de nitidez, não mosquito.
- deblock_qed: grade 8x8 (Deblock plugin) — depende da grade.
### Medições de dano por pixel (feito)
- Immerkaer ruído longe de borda (8b): Bok 0,27 Gno 0,32 Arion 0,11 Dragonslayer remux 0,64 Videodrome 0,21 ThirdMan remux 0,57. Razão faixa-borda/longe: 1,15 1,50 2,43 1,19 1,61 2,96 -> remux (limpo) tem a maior razão: métrica ingênua confunde grão/detalhe com mosquito.
- ffmpeg blockdetect (período 3-24, Muijs&Kirenko): Bok 1,101 Gno 1,107 Arion 1,109 Dragonslayer 1,305 Videodrome 1,149 ThirdMan 1,593 -> remux pontua MAIS blocado. Inútil como gatilho nesta biblioteca. blurdetect também incoerente.
- Espectro horizontal (dB rel. 0,3-0,4 Nyq, faixa 0,9-1,0 Nyq): Bok -20,1 | Gno -11,5 | Arion -13,7 | ThirdMan -11,3 -> Bokurano é ampliação de SD (corte em ~0,5 Nyq); GNOSIA não parece ampliado na horizontal.
- Protótipo hq_dering-like (Y, GNOSIA 300 s): mudança média faixa 0,606, traço 0, resto 0, máx 12 (8b); limpeza atual (força 1 hipotética, passo 5,9): faixa 0,26 resto 0,23 máx 1,09. Visual: diferença confinada ao contorno; no recorte o que aparece é chuvisco fino nas áreas lisas, não anel forte.
- Recorte Bokurano: traço macio, halo claro fino, pouca sujeira de codec visível.
### Fontes
- AN3223 nlmeans (LGPL-2.1+, deriva do vf_nlmeans): P3 R5; temporal: "may struggle more with noise that persists across multiple frames (compression or duplicate frames)"; guided "lower quality than LQ NLM and not necessarily faster".
- RAVU: LGPLv3, pesos em weights/*.py, código de treino ausente do repo (source branch). artoriuz: ravu-lite-ar-r4 PSNR 39,66 vs polar_lanczossharp 36,07 (1 imagem anime, box 50%).
- Anime4K v4.0.1 (2021, MIT): não neurais = Deblur DoG/Original, Denoise Bilateral Mean/Median/Mode, Thin, Darken, Clamp_Highlights, Upscale_Original/DoG; FXAA de linha só na v1 (+2ms +1ms).
- Dup (Graft): blend "significant noise reduction for duplicated frames", premissa: duplicatas que diferem por ruído (antes de codificar).
- FFmpeg configure: spp/fspp/pp7/uspp/owdenoise = gpl. nlmeans_vulkan existe (compute).
- Descale GPU tempo real: nada (websearch + gh search code glsl). descale MIT.
- Motion: NV optical flow, grade 4, fluxo na resolução da fonte até 1080p.

## Restauro neural rpv — notas (início 13:29, 1794760165)

### Base (máquina)
- mpv 0.41.0 + libplacebo 7.360.1 instalado; ~/.config/mpv/shaders tem ArtCNN_C4F16, ArtCNN_C4F32, Anime4K Restore CNN S..UL + GAN_UUL, Upscale x2, FSRCNNX 8/16, RAVU, nnedi3, KrigBilateral. Perfis em mpv.conf já usam ArtCNN_C4F16 e Anime4K VL. => régua local pronta sem baixar nada.
- vapoursynth: só RIFE (sem vs-mlrt/AnimeJaNai instalado).
- Driver 620.70.06, Vulkan 1.4.357; extensões VK_KHR_cooperative_matrix rev2, VK_NV_cooperative_matrix2, shaderFloat16, storageBuffer16BitAccess = true.
- naga 29.0.4 no Cargo.lock; ash git. Sem burn/candle/wonnx.
- Disco: /media/SSD 82G livres (96%), /home 101G livres.
- GPU: 2,7 GB usados de 12 GB agora.

### Pergunta de decisão
Qual arquitetura/ rota para restauração neural própria (1x fonte e 2x 720->1440), motor WGSL próprio, treino local; piloto mais barato.

### Lista de itens (pedido)
1. AnimeJaNai: arquiteturas por variante, canais/camadas/params, V2/V3/+, receita (dados, degradações, perdas, framework), o que corrige, como roda, tempos 3080-class, licença código e modelos.
2. Famílias leves: ArtCNN, CuNNy, Anime4K CNN, FSRCNNX, RAVU, ESPCN, SPAN, RealESR-animevideov3, RLFN, novidades 2026: params, camadas, tempo, comparação vs AnimeJaNai, código de treino, licença do código. Melhor por ms em (a) 1x e (b) 2x.
3. Motor: organização dos shaders mpv (4ch/textura, pesos const, gather, depth-to-space), truques; coop matrix NVIDIA série 30 + naga/wgpu; fp16 storage; custo conv3x3 1080p para 16/24/32/64 ch; crates Rust sem FFI usando device próprio; posição.
4. Treino 3080 Ti: frameworks, horas, disco, receita degradação (CRF, reduzir/ampliar, croma), dados (i) BD próprio (ii) aberto (iii) professor-aluno; posição.
5. Vídeo/riscos: cintilação, linhas inventadas, nitidez, grão de filme, rede 1x DeH264 compacta, HDR, quando ligar.
6. Avaliação: protocolo sintético + lado a lado; o que a comunidade usa.
Entrega: posição, tempos 720p/1080p, VRAM, receita, horas, disco, dados, reaproveitar fase 9; piloto; descartes; fontes; não conferido.

### Hipóteses rivais (antes de buscar)
- H1 palpite (45%): CNN plana compacta (estilo SRVGGNetCompact/ArtCNN: N conv3x3 + ReLU, resíduo global, pixel shuffle), ~16–32 canais, 4–8 camadas, só luma; motor WGSL próprio gerado dos pesos; treino traiNNer-redux/neosr em BD próprio degradado. Sobe se ArtCNN/CuNNy batem AnimeJaNai-SUC por ms; cai se SPAN/atenção leve ganha muito por ms.
- H2 (20%): SPAN-like (~400K params, 48ch) com fp16 coop matrix dá mais qualidade/ms. Sobe se tempos publicados mostram SPAN ~ Compact em ms com mais PSNR.
- H3 (20%): Rede neural de restauração não ganha do restauro clássico já pronto o bastante por ms; investir em 2x upscale (onde a rede ganha muito) e deixar 1x clássico. Sobe se 1x DeH264/ArtCNN-denoise ganham pouco vs deband+limpeza.
- H4 (15%): Rota de motor: burn/cubecl com device externo resolve sem escrever motor. Sobe se cubecl aceita VkDevice externo sem wgpu.
Engine: E1 passes WGSL gerados (palpite 70%); E2 cubecl/burn (20%); E3 coop-matrix obrigatória para caber (10%).

### Achados
- ArtCNN (MIT, v1.6.2 14/03/2026, push 22/10/2026): C4F16 ~12k params, C4F32 ~48k; C = convs + long skip; R8F64 926k, R16F96 4M. Treino: notebooks Keras/Flax/Torch, AdamW 5e-5, L1, 500 epochs batch 8. Variantes DS/DN, Chroma, JPEG420/444. Shader mpv: compute 12x16 threads, tile em shared mem com halo, 16 canais = textura 2x2 x RGBA, pesos inline mat4 f16, depth-to-space no fim. 8 passes C4F16.
- CuNNy (LGPL-3.0, push 08/2025): NxD; variante dp4a int8 (gpu-next vulkan). Treino PyTorch L1/L2, degradação: blur 0.1-0.5 (1.5 sharpen), sharpen, Box/CatRom 50%, jpeg 85-95. results.md: RTX 4090 1080p->4K frametimes (eyeballed): CuNNy-4x16 770us, ArtCNN-C4F16 1970, CuNNy-4x32 dp4a 2350 vs fp16 3050, CuNNy-8x32 fp16 5600, ArtCNN-C4F32 7200, C4F64 15300, Anime4K VL 1700, UL 2650, FSRCNNX16 2360. PSNR aoko: 8x32 36.42, C4F32 35.63, 4x16 34.90, C4F16 34.42, A4K UL 32.53, FSRCNNX16 31.73, lanczos 28.31.
- Anime4K MIT, sem código de treino no repo; cada degrau S->UL dobra o tempo (doc).
- vs-mlrt 3090 TRT fp16 1080p rgb: real-esrgan v2/v3 xsx2 16.65 fps 1 stream (955 MB), 22.5 fps 2 streams.
- traiNNer-redux (Apache-2.0, push 30/10/2026): presets compact 64x16, ultracompact 64x8, superultracompact 24x8 (srvgg). Benchmarks 4090 PyTorch fp16 CL 640x480: 2x SUC 1336 fps 45k; UC 459 fps 305k; compact 246 fps 601k PSNR 31.72; artcnn_r8f48 203 fps 31.82; r8f64 160 fps 32.10; span_s 111 fps 32.20; span 81 fps 32.24; 1x idem. Archs temporais TemporalSPAN (history_channels 12) e TSPANv2 (clip 5, 48ch). OTF só JPEG; vídeo via dataset offline.
- wtp_dataset_destroyer (MIT): compress h264 [23,32] hevc [20,34] mpeg2/4 vp9, sampling croma.
- naga 29.0.4 local: dot4I8Packed -> OpSDot; coop_mat8x8/16x16 com enable wgpu_cooperative_matrix.
- 3080 Ti local: integerDotProduct4x8BitPackedSignedAccelerated = true; VK_KHR_cooperative_matrix rev2 (só compute).
- MAC/px: C4F16 ~12k; C4F32 ~47.5k; SUC2x ~44.7k; UC 64x8 ~300k; compact 64x16 ~600k. 1080p = 2.07 MP.
- Estimativa por camada 3x3 1080p na 3080 Ti (derivada do CuNNy 4090 x 0,41): 16ch ~0,9 ms; 24 ~2; 32 ~3,4; 64 ~7,3.
- GA102 whitepaper (3080, 68 SM): FP32 29.8, FP16 non-tensor 29.8 (1:1!), INT32 14.9, FP16 tensor fp16acc 119, fp32acc 59.5, INT8 tensor 238. 3080 Ti ~x1.15.
  => fp16 em shader comum NÃO acelera conta no Ampere; dp4a = 2x MAC/clk vs fp32; coopmat f16/f32acc = 2x pico; f16acc = 4x.
- Agente naga: coopmat desde naga 29.0.0; só 8x8/16x16; experimental; exige VulkanMemoryModel; bugs SPIR-V abertos PR #10901 (coopStore stride não const; let m = coopLoad sem extensão). Inteiros em coopmat: PR fechado. naga/wgpu 30.0.2 de 12/11/2026. f16 storage desde 25.
- Crates: burn 0.22.1 / cubecl-wgpu 0.11.4 com cmma, mas device via wgpu (create_device_from_hal), compilador próprio rspirv; candle sem Vulkan; wonnx arquivado; tract sem GPU.
- ggml: 3090 shader comum conv3x3 32->64 ~17-18.5 TFLOPS (PR 15056 comentário); coopmat ~2,3x em matmul (PR 10597).
- Recalc per-layer 1080p 3080 Ti: 16ch 0,6-0,9 ms; 24 1,3-2; 32 2,3-3,4; 64 7,3-9,3 (estimativa, duas bases).
- PL 2338 sem exceção TDM em vigor (IAB 2026: ainda na Câmara).
- MEDIDO nos ONNX (uv+onnx): Performance b5f48 = 23 convs, 357.696 MAC por pixel da grade do corpo (1/4 da entrada) = 89,4k/px de entrada; Balanced 968.448 (242k/px); SUC V3 44.712/px em resolução cheia. Ops: Conv(3x3,1x1), Relu, Tanh, Mul, Add, Concat, DepthToSpace, Pad/Slice/Reshape/Transpose (unshuffle).
  => Performance tem 2x os MAC do SUC e roda 1,7x mais rápido no TRT (99,8 vs ~58 fps): canais largos em grade menor são bem mais eficientes.
- Release 3.3.0 citação conferida via gh api.
- CORREÇÃO: comentário ggml PR 15056 (3090) roda com "matrix cores: NV_coopmat2": conv grande 45 TFLOPS (acima do pico fp32 35,6) e 32->64 em 58x58x8 17,6 TFLOPS. Logo NÃO é shader comum; é tensor via coopmat2. Base de shader comum = só CuNNy.
  Tabela tensor (estimativa 17,6-45 TFLOPS) 1080p: 16ch 0,2-0,55; 24 0,5-1,2; 32 0,85-2,2; 64 3,4-8,7 ms. Shader comum (CuNNy): 0,9/2/3,4/7,3.
- AnimeJaNai submissão RTX 3080 (3.5.0, TRT, 1900 MHz): 720p Performance 216,5 fps (4,62 ms), Balanced 122,4 (8,2 ms); 1080p 99,8/59,2.
