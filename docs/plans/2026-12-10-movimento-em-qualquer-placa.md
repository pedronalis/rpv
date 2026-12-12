# Movimento em qualquer placa

Objetivo: Leve, Câmera e Completa (filme/HDR) funcionam em placas sem `VK_NV_optical_flow` (RTX 20, GTX 16, AMD, Intel) com um estimador de movimento nosso em compute; a cadeia de imagem passa a aceitar quadros decodificados no processador e a rede ganha caminho sem `shaderInt8`. Onde o fluxo NV existe, ele segue sendo usado.

## Contratos

- Saída do estimador = a mesma que a síntese consome hoje: imagens `fwd` e `bwd` `R16G16_SINT`, ponto fixo S10.5 (÷32), um vetor por bloco 4×4 (`grid=4`), extensão `Motion::vectors()` (`crates/rpv-vkvideo/src/motion.rs:1714`); resolução da fonte até 1080p, metade acima (`motion.rs:451`).
- Ponto único de troca: passo 2 de `flow_and_stats` (`motion.rs:1393-1430`). Com fluxo NV: igual a hoje. Sem: `estimate_flow` nosso (shader novo `estimate.wgsl` no mesmo crate).
- `Motion::new` deixa de exigir a fila `OPTICAL_FLOW_NV` (`motion.rs:461`; `crates/rpv-vkvideo/src/lib.rs:230-243`); `Gpu::no_optical_flow` (`crates/rpv/src/gpu.rs:746`) passa a escolher o estimador, não a desligar modos.
- Chave de teste: `RPV_TEST_NO_OPTICAL_FLOW=1` força o estimador nosso numa placa com fluxo NV (prova na 3080 Ti).
- Movimento global segue saindo do histograma em `pair` (`motion.wgsl:105-146`).

## Etapas

- [x] B1. Estimador global (busca grossa em pirâmide de luma 1/4 → 1/2 → 1, um vetor de câmera por par) libera o Leve sem fluxo NV. Prova: `motion_gpu.rs` com `RPV_TEST_NO_OPTICAL_FLOW=1`, pico global a ≤ 0,5 px do NV em 10 panorâmicas reais; Leve liga no isolado com a chave. ~20 min de máquina, isolado.
  - **Feito em 10/12, `feat/movimento-qualquer-placa` `0d12103`** (worktree `/home/pedro/dev/worktrees/rpv-cleitim-1012`). Pirâmide de 4 níveis com busca por bloco nos dois sentidos (`est_down`, `est_search`) e câmera por casamento da imagem inteira em 3 níveis (`est_global`, `est_pick`), gravada na palavra 6 das estatísticas; `finish` lê essa palavra no lugar do histograma quando o estimador nosso está ativo.
  - **Critério mudou:** de "≤ 0,5 px do NV" para "≤ 0,5 px de um juiz de imagem inteira na CPU em ≥ 90% das panorâmicas e menos erros que o NV". O NV erra em panorâmica rápida (videodrome: 19 px medidos contra ~35 px vistos nos quadros). Resultado: 46 de 49 pares em 11 clipes; o NV erra 25; 11 sem juiz. Custo medido: nosso 10 a 16 ms por par, NV 10 ms (ruidoso).
  - **Isolado com a chave (Mushoku S01E04, `interp=steady`):** 117 quadros inventados, estado `steady->steady`. A linha de estado dizia "desligado" em placa sem fluxo; corrigido.
  - **Visto e anotado:** com o fluxo NV, o Leve no isolado quase só entrega o quadro real (964 pares atrasados, 6 inventados); a 2026.12.7 publicada faz igual (900 e 0), então não é desta etapa.
- [x] B2. Estimador por bloco (block matching hierárquico + refino subpixel, ida e volta) no formato acima. Prova: erro médio de ponto final contra o NV nos clipes de `motion_gpu.rs` e custo ≤ 2× o NV por megapixel na 3080 Ti; Câmera e Completa (filme) ligam com a chave; voto interno de quadros inventados nos clipes de referência (a sessão decide). ~1 h, isolado. 🔍
  - **Feito em 10/12, `feat/movimento-qualquer-placa` `85a281f`.** Busca da câmera com candidato "parado", diferença cortada em 0,15 no nível fino, regra de parado na busca grossa e passe `est_settle` (blocos votam por casamento parado contra movido; dois a um zera a câmera). Busca por bloco conta só pixels sobrepostos, centra o nível grosso na câmera e não ajusta fração na borda. Todas as travas de modo sem fluxo NV removidas.
  - **Prova:** 62 de 68 panorâmicas reais a ≤ 0,5 px do juiz da CPU; custo do nosso 1,1 a 1,7× o NV por par; bateria GPU com a chave falha só onde o NV também falha (dado ausente ou referência velha); `blend_cost_at_1080p` falhou nos dois motores com a máquina em carga 39 (não usa o estimador). Isolado com a chave: Câmera no Mushoku S01E04 inventou 89 quadros, Completa no Beyond the Black Rainbow 470 (com NV: 2 e 114, o atraso conhecido do NV no isolado). Revisão Opus: 2 defeitos de borda, corrigidos.
  - **Acabamento anotado:** no logo de abertura do filme, o quadro do meio do nosso tem pontos escuros na borda de cima de duas letras; o NV não. Um quadro de 1/48 s.
- [x] B3. Cadeia de imagem sem Vulkan Video: quadros do decodificador por software entram no grafo (`gpu.rs:569`, `:719`; `Input::Retained` em `rpv-image-vk/src/production.rs`). Prova: chave de teste nova "sem Vulkan Video" + Básica/Restaurada ligadas no isolado com H.264 e HEVC. ~30 min. 🔍
  - **Feito em 10/12, `feat/movimento-qualquer-placa` `3c6ba32`.** O contexto da placa passa a existir sem Vulkan Video (`Requirements::compute_only`); o decodificador da placa recusa codec que ela não tem e o player cai no decodificador por software; os quadros entram na cadeia pelo envio da CPU que já existia. Chave `RPV_TEST_NO_VULKAN_VIDEO=1`; a linha `rpv: gpu:` do log ganhou `video_decode=`.
  - **Prova (isolado, com a chave):** Básica e Restaurada no Beyond the Black Rainbow (H.264) e no Mushoku S01E04 (HEVC): decodificador por software, cadeia de imagem ligada, quadro igual ao da mesma cena com Vulkan Video. Testes de biblioteca do `rpv` (661) e do `rpv-vkvideo` (49) e clippy da CI passam.
  - **Anotado:** no HEVC por software o Leve entregou poucos quadros inventados (21 e 8, com 231 e 149 pares atrasados); a imagem segue certa. Ver se é custo do envio de 10 bits quando houver placa real sem Vulkan Video.
- [x] B4. Rede sem `shaderInt8`: caminho fp16/fp32 (`crates/rpv-nn`). Prova: chave "sem int8" + saída a ≤ 1 nível de 8 bits do caminho int8 nos vetores do laboratório. ~30 min.
    - **Fechada em `7d02491` (10/12), com decisão diferente do plano.** O caminho genérico (a mesma conta de 8 bits em ponto flutuante) já existia; medido com `RPV_TEST_NO_INT8=1` no `rpv-nn-check time`: restauro 1× 1080p 3,16 → 256,7 ms por quadro, 2× 720p 2,00 → 598,9 ms (80 a 300 vezes). Saída contra o int8: diferença média 0,017 e 0,0003 de 255, máximo 2,1 e 3,1 de 255 em 0,2% e 0,004% dos valores (arredondamento do laço genérico). Inútil para tocar, então a rede segue desligada com o aviso "placa sem int8" nessas placas; o conserto é não montar as variantes empacotadas num dispositivo sem os recursos (antes montava e falharia) e o RIFE recusar pela sonda, caindo para Câmera.
    - Quem não tem: Mesa RADV (AMD) e ANV (Intel 9ª geração em diante) declaram `shaderInt8` e `shaderIntegerDotProduct` sempre verdadeiros; o Intel antigo (hasvk) a partir da 8ª geração. gpuinfo: 98,9% com `shaderInt8`, 99,8% com o produto inteiro. Drivers proprietários do Windows não conferidos (o site não abre a lista sem script).
    - Prova no isolado com `RPV_TEST_NO_INT8=1`, Mushoku E04: Redesenhada + Completa dá `net off=NoInt8` e `rife2x off, Invalid(the device was not created with shaderInt8…)`, modo cai para Câmera, saída em 0 s. Câmera sem int8 e sem fluxo NV: 85 interp, 17 atrasos, sem erro. Câmera com NV no isolado dá 0 interp com e sem a chave (o atraso antigo do NV no isolado, não desta etapa). Testes de biblioteca 661 + 47 passaram; clippy de CI limpo. Saídas em `scratchpad/b4/` e `prova-a8/out-b4/` da sessão.

Cada etapa vira uma versão; o Cleitim (RTX 2070) confere no Windows.

## Riscos

- Qualidade do estimador abaixo do NV em anime (traço fino, grandes áreas chapadas): a síntese já usa concordância ida/volta e textura para confiar; medir antes de liberar.
- Custo em placa média (RTX 2070, RX 6600): a queda automática por custo segue valendo.

## Decisões

- Fluxo NV continua onde existe (melhor e já aprovado); o nosso só onde falta.
- Descartado: NvOFFRUC / SDK da NVIDIA (terceiros); RIFE como fluxo geral (pesos de terceiros).
- Em aberto, para o Pedro: a Completa em anime usa pesos RIFE 4.26 (terceiros), já publicados.
