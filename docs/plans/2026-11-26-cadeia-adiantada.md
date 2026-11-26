# Cadeia de imagem adiantada: 1080p liso com as opções do Pedro, e Câmera depois da cadeia

Objetivo: o quadro novo de 1080p (~20 ms de placa com o `rpv.conf` do Pedro) é preparado em fatias durante as
atualizações anteriores; na hora de mostrar só roda o passo final. Depois, a Câmera sintetiza a partir das imagens já melhoradas.

Aprovado por Pedro em 26/11 ("Sim"). Base: junção de `feat/painel-stats` com `fix/camera-pan` (instalada na etapa 0).

## Contratos
- Branch `feat/cadeia-adiantada`, worktree `~/dev/worktrees/rpv-cadeia`, sai da junção da etapa 0.
- `RPV_CHAIN_AHEAD=0` no ambiente volta ao caminho síncrono de hoje no mesmo binário (A/B intercalado). Padrão: ligado.
- Plano fatiado: `neural_slices::Scheduler` passa a conter os estágios clássicos de `production::record_video`, em ordem,
  com a rede no seu lugar. Uma fatia por atualização, como hoje (`submit_slice`).
- Saída por quadro de origem: imagem do tamanho da tela antes de OSD e legenda; duas (mostrada e em construção).
- Hora do quadro: só passo final (OSD, legenda, conversão `record_encode`) e cópia para a swapchain.
- Quadro não pronto a tempo: caminho síncrono de hoje, contado como atrasado; a regra de desistir (`settled_late`) vale para a cadeia inteira.
- `picture_ns` do Câmera (`interp::stride`) mede só o passo final, a partir da etapa 3. Na etapa 2 os quadros inventados seguem o
  caminho síncrono e não contam como atrasados da cadeia; a cadeia adiantada fica desligada com o `rife2x` pareado ativo.
- Etapa 3: `Motion::synth` com entrada do tamanho da tela (A e B já melhoradas); análise de movimento segue na origem, vetores escalados.

## Etapas
- [x] 0. Fechar o que está em voo: painel (commit, build, capturas no isolado, comparação com `painel-stats/v2/variant-b`),
  junção `feat/painel-stats` + `fix/camera-pan`, instalação com retorno, handoff.
  Prova: `sha256sum ~/.local/bin/rpv` igual ao binário da junção; capturas publicadas. Custo: ~20 min de máquina, PC usável.
- [ ] 1. Linha de base com o `rpv.conf`: o harness passa as opções como flags; 1080p e 720p anime, Estável e Câmera, 40 s,
  165 Hz, no isolado. Registrar perdidas, rede caindo, custo por estágio e custo do passo final à parte.
  Lição em `docs/solutions/`. Prova: tabela abaixo. Custo: ~10 min de placa, PC usável.
- [ ] 2. 🔍 Cadeia adiantada e fatiada (contratos acima). Estágio maior que a fatia (realce de bordas, 6,9 ms) em faixas
  horizontais; se o shader não aceitar, fatia própria maior (1 perdida por quadro em vez de 3), registrado.
  Provas: (1) dump do motor idêntico byte a byte novo × antigo, 1080p e 720p, com e sem rede; (2) Estável 1080p com o
  `rpv.conf`, perdidas em 40 s de ~558 para perto de 0, rede 1x ligada; (3) testes do fatiador e do cache pela guarda de CPU.
  Custo: ~2 sessões; provas ~15 min de placa, PC usável.
- [ ] 3. 🔍 Câmera depois da cadeia (vale para Câmera e Completa; `rife2x` pareado intacto).
  Provas: (1) Câmera 1080p com o `rpv.conf` numa panorâmica: perdidas perto de 0, inventados por segundo antes e depois;
  (2) dump de inventados antes e depois, lado a lado ampliados, voto do Pedro. Custo: ~1–2 sessões.
- [ ] 4. Instalar com retorno e handoff; refazer o zip do Windows (João) no mesmo commit.
  Prova: sha256; abrir no Wine dentro do isolado. Custo: ~15 min.

## Linha de base (etapa 1)
(preencher)

## Riscos
- Orçamento: a 165 Hz com 24 quadros/s cabem ~6 fatias; o teto de hoje (0,4 × intervalo ≈ 2,4 ms) dá ~14,5 ms contra ~20 ms.
  A cadeia precisa de teto próprio (~3,4 ms por fatia + passo final dentro de 6,06 ms), e a regra "passo maior que a fatia
  desliga a rede" muda junto. Se a etapa 1 confirmar ~20 ms, isso decide se o resultado prometido é alcançável.
- Uniforme de parâmetros: com estágios clássicos, toda fatia lê o buffer 0; o quadro adiantado precisa de cópia própria.
- Estado por quadro (rampa de grão, nível de perda, delta de tempo, histórico de pico) avança na hora do desenho: corrida
  descartada seguida de desenho síncrono não pode avançá-lo duas vezes. Prova 1 inclui quadro atrasado forçado e seek.
- `record_video_timed` descarta todas as imagens no começo: o desenho síncrono no meio de uma corrida a destrói.
- O OSD escreve na imagem `linear`: a guardada é a de antes do OSD; Prova 1 inclui mudança de OSD com quadro parado e
  confere pelos contadores que o quadro do dump passou mesmo pelo caminho adiantado.
- Realce de bordas em faixas: `rpv-nn/src/exec.rs` já usa `DISPATCH_BASE`; se o estágio 14 é por pixel, faixa sem mudar shader.
- Memória: duas imagens de tela (~30 MB cada) mais intermediários vivos entre fatias; cabe nos 8 GB da 2070.
- Legenda ou OSD dentro da cadeia invalidariam a reutilização; a etapa 1 mede o passo final.
- A imagem do inventado muda na etapa 3; o voto do Pedro decide.

## Decisões
- "Qualidade vence interpolação" continua: se não couber, a interpolação cai.
- Nenhuma etapa da imagem é desligada para ganhar tempo.
- Descartado: baixar opções de imagem; medir só sem o `rpv.conf`.
