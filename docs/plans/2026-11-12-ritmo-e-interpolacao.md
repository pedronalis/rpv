# Ritmo exato no VRR e interpolação pela placa (12/11)

Objetivo: tirar o tranco 6/7 de panorâmica lenta no M32Q pedindo horário ao driver dentro da faixa do VRR, e depois interpolar quadros com o circuito de fluxo óptico da 3080 Ti, sem treino. A rede neural só entra se a interpolação pela placa não satisfizer.

Pedido do Pedro (12/11): "vamos começar com essas, planeja". Branch `feat/ritmo`, worktree `~/dev/worktrees/rpv-ritmo`, base `main` 93b7eac (mesmo código da instalada `main` dfe4e0d).

Conferido na aprovação: driver 620.70.06 com `presentAtAbsoluteTime = true`; `VK_NV_optical_flow` numa família própria (transfer + optical flow, 1 fila); Hyprland 0.56.2 com `wp_commit_timing_v1` e `wp_fifo_v1`; ash pinado (git 8844f6b) com `ash::nv::optical_flow`.

## Contratos

### Ritmo (R)

**Capacidade.** `gpu.rs` lê `present_at_absolute_time_supported` da superfície (ao lado de `present_timing_supported`) e `refresh_duration` + `refresh_interval` de `get_swapchain_timing_properties_ext`. Vira `PresentCaps { absolute: bool, monotonic: bool, vrr: bool, min_refresh_ns: u64 }`. `monotonic` só é verdadeiro se o domínio escolhido em `setup_timing` for de fato `CLOCK_MONOTONIC` (hoje cai em silêncio no índice 0). O sinal exato de VRR e de período mínimo sai do texto da especificação, conferido na R1. Sem período mínimo conhecido, fica o ritmo atual.

**Present com horário.** `present(target: Option<u64>)` monta `PresentTimingInfoEXT` com `target_time = target`, absoluto, `flags` vazias, `target_time_domain_present_stage` = o mesmo estágio das consultas. Chamadores: `gpu.rs` (present direto), `gpu_video.rs`, `gpu_quality.rs`. Só há alvo quando `absolute && monotonic`.

**Módulo `crates/rpv/src/pacing.rs`.**
- `pub fn slots(step_ns: u64, min_refresh_ns: u64) -> u32`: o maior `m ≥ 1` com `step_ns / m ≥ min_refresh_ns`.
- Cada quadro fonte k é mostrado `slots(d_k, min)` vezes, igualmente espaçadas. `d_k` = intervalo REAL até o próximo pts (`pending.front()`); sem próximo quadro decodificado, `d_k = frame_step`.

| Fonte | M32Q (`min` 6.066.232 ns) | XG32V (`min` 6.945.796 ns) |
|---|---|---|
| 23,976 | 6 (143,86 Hz) | 6 (143,86 Hz) |
| 25 | 6 (150 Hz) | 5 (125 Hz) |
| 29,97 | 5 (149,85 Hz) | 4 (119,88 Hz) |
| 50 | 3 (150 Hz) | 2 (100 Hz) |
| 59,94 | 2 (119,88 Hz) | 2 (119,88 Hz) |
| 55 ms | 9 | 7 |

- `PaceClock` converte o instante de mídia de cada vez na tela em alvo monotônico, com base em `audio.clock()` (que continua mestre). Correção lenta: o intervalo entre vezes muda no máximo 0,1 % de uma para a outra. Reancora na busca, na pausa e quando o erro passa de 20 ms. Meta: desvio áudio-vídeo ≤ 2 ms (o checker aceita 10).

**Escolha do quadro.** Com ritmo exato, o quadro de cada vez na tela é o do instante pedido, sem previsão nem meio-período. Sem ritmo exato, o caminho atual não muda (`SelectionClock`). Pausado: as vezes continuam no último espaçamento. Apresentação atrasada não faz rajada: segue a grade e conta como atrasada.

**Configuração.** `rpv.conf`: `pacing=auto|nearest` (padrão `auto`, liga quando `vrr && absolute && monotonic`). CLI: `--pacing auto|nearest|exact`; `exact` força alvo mesmo sem VRR, só para prova.

**Painel.** Linha "Tela": `143,86 Hz · VRR · 6 por quadro`. Sem ritmo exato, como hoje.

**CSV de tempo.** Colunas iguais (os binários congelados das provas leem o mesmo formato). Em ritmo exato, `target_ns` = alvo pedido ao driver.

**Checker.** `rpv-timing-check <csv> --fps <f> --exact` acrescenta: |actual − target| ≤ 1 ms em 99,9 % das vezes, máximo 3 ms; dentro de cada quadro fonte, maior intervalo − menor intervalo ≤ 0,5 ms. Linhas novas: "erro de horário p99/máx" e "irregularidade dentro do quadro".

**Prova no monitor.** `scripts/verify-monitor.sh` ganha `--seconds N` e `--exact`. Com `refresh_ns = 0`, mede a taxa pela mediana dos intervalos do CSV.

### Interpolação (I)

**Device.** `create_device` habilita `VK_NV_optical_flow` e a feature `optical_flow` quando existem, e cria a fila da família com `QUEUE_OPTICAL_FLOW_BIT_NV`. Sem a extensão: "indisponível nesta placa".

**Crate `crates/rpv-motion`.** ash + WGSL por naga no `build.rs` (como `rpv-image-vk`); pool, timeline e `Lease` no molde de `rpv-vkvideo/src/grain.rs`.
- `Motion::supported(instance, phys) -> Option<FlowCaps>` (formatos e menor grid de `get_physical_device_optical_flow_image_formats_nv`).
- `Motion::new(device, caps, flow_family, graphics_family, extent, depth) -> Result<Motion>`.
- `pair(&mut self, a: &SourceViews, b: &SourceViews, ...) -> Result<PairTicket>`: uma vez por par, sem esperar na CPU. Shader copia a luma para R8 (converte P010, reduz à metade acima de 1080p); fluxo nos dois sentidos com custo (`BOTH_DIRECTIONS | ENABLE_COST`) na fila do fluxo; fim num timeline.
- `verdict(&self, &PairTicket) -> Option<PairVerdict>`; `enum PairVerdict { Motion, Cut, Duplicate }`.
- `step(&mut self, &PairTicket, alpha_q12: u16) -> Result<Synth>`: uma vez por vez na tela, fila gráfica. `Synth { views: SourceViews, ready: (timeline, value), lease }` entra no grafo como `Input::Gpu`.

**Síntese.** No espaço da fonte (YUV, resolução da fonte, fp32 no warp), antes do grafo de imagem. Fluxos até t a partir dos dois fluxos do par; deforma o quadro mais próximo de t; o outro só preenche onde o mais próximo está oculto (ida e volta > 1 px); sem média fora das oclusões; onde nenhum é confiável, o quadro real mais próximo.

**Regras de hold (fase 9, linha 52).** α quantizado a 1/4096; hold em corte; hold em repetido (média < 0,5/255 e máxima local < 4/255); hold em intervalo > 125 ms; hold em par atrasado (`late_pair`, nunca bloqueia a tela); pausa congela, busca descarta os pares, `i` alterna sem pausar. Corte = mais de 40 % dos blocos sem consistência ida e volta (calibrado na I2).

**Escopo.** Só `Frame::Gpu` com qualidade de imagem ligada. CPU e caminho sem qualidade: hold.

**Orçamento.** p99 de (síntese + grafo) ≤ 50 % do intervalo entre vezes. Estourou por 2 s: interpola a cada 2 vezes; de novo: desliga com aviso. Falta de memória na placa: desliga com aviso, a reprodução segue.

**Configuração e painel.** `rpv.conf`: `interp=auto|on|off`, padrão `off` até a I4. Tecla `i`. Painel: "Interpolação: ligada · fluxo da placa" / "desligada" / "indisponível nesta placa".

**Perfil.** `RPV_INTERP_PROFILE=<csv>`, cabeçalho `seq,kind,alpha_q12,pair_ns,synth_ns,image_ns,total_ns`, `kind` ∈ `source|interp|hold_cut|hold_dup|hold_gap|hold_off|late_pair`.

**Checker.** `--interp` (gate da fase 9): na síntese, |audio_clock_ns − (pts_i + α·Δ)| ≤ 10 ms; cadência ±1 ms; 0 perdas; 0 `late_pair`. Combina com `--exact`.

## Etapas

- [x] R1. 🔍 Ritmo exato no código, provado fora da tela do Pedro: capacidade, `present(target)`, `pacing.rs`, `PaceClock`, escolha por vez na tela, `pacing=`, painel, `--exact` no checker e `verify-monitor.sh`.
  - Prova: testes de `slots` (tabela) e de `PaceClock` (espaçamento com jitter no relógio do áudio, reâncora na busca e na pausa); no isolado (62 Hz fixo), `ui-timing.py` com `pacing=nearest` igual a hoje (0 perdas, 0 cadência); `--pacing exact` com o padrão de teste: nenhuma apresentação antes do horário pedido e nenhuma mais de 1 atualização depois.
  - Custo: ~15 min de CPU pelo guard e ~5 min de isolado; telas acesas e player do Pedro fechado; o PC não fica parado.
- [ ] R2. Monitor real com o Pedro na frente (M32Q; XG32V se ele quiser): sonda imprime VRR, absoluto e MONOTONIC e `hyprctl monitors` mostra `vrr: true` com o rpv em tela cheia; 60 s do Bokurano 18 com som real, `--log-timing`, `rpv-timing-check --fps 23.976 --exact` verde; o Pedro vê uma panorâmica lenta com `nearest` e com `auto`, 30 s cada. Pronto = ele não vê mais o tranco. Depois: merge em `main`, instalação, origem no handoff.
  - Custo: ~10 min da tela dele; nada mais rodando.
- [ ] I1. Motor do fluxo: device, fila e extensão, crate `rpv-motion`, cópia da luma e `pair` nos dois sentidos.
  - Prova offscreen, pelo guardião de GPU, validação Vulkan ligada: deslocamento sintético conhecido com erro ≤ 0,25 px; dois pares reais (panorâmica do Videodrome e de anime) com fluxo coerente a olho; tempo por par em 1080p medido.
  - Custo: ~10 min de CPU e ~5 min de GPU offscreen.
- [ ] I2. Síntese e decisões do par, offline: `step`, oclusão, corte e repetido.
  - Prova "deixa um de fora": N+1 sintetizado de N e N+2 em 4 trechos (panorâmica live-action, panorâmica de anime, personagem de anime de 2 em 2, grão forte), contra "repetir" e "média simples" por PSNR e energia de alta frequência (meta ≥ 0,9 da real); 20 cortes reais, 20/20 em hold; página real · interpolado · média conferida por mim antes do Pedro.
  - Custo: ~10 min de GPU offscreen.
- [ ] I3. 🔍 No player: retenção do próximo quadro, `pair` assíncrono, `step` por vez na tela no `draw_quality`, hold, orçamento, `i`, `interp=`, painel, perfil e `--interp` no checker.
  - Prova: testes de α e das regras de hold; isolado 60 s com interpolação ligada, checker `--interp`, sem perdas e sem `late_pair`.
  - Custo: ~20 min de CPU e ~5 min de isolado.
- [ ] I4. Monitor real com o Pedro: 60 s com interpolação a 143,86 Hz, `--interp --exact` verde; ele assiste 3 trechos alternando com `i`; ele decide o padrão de `interp` para live-action e anime. Depois: instalação e handoff.
  - Custo: ~15 min da tela dele.
- [ ] N1. Decisão do Pedro depois da I4. Se a interpolação pela placa não satisfizer, retomar a fase 9 com treino na nuvem. Antes de gastar: orçamento por rodada (~US$ 50–150) e o sim dele.

## Riscos

- O horário pode ser aceito e ignorado no caminho Wayland/Hyprland; o VRR pode não ligar para o rpv (`refresh_ns = 0` hoje não distingue). R1 prova o horário no isolado, R2 o VRR no M32Q. Se falhar, o ritmo atual continua.
- XG32V pela HDMI pode não ter VRR no driver NVIDIA: fica como hoje (143,97 Hz, um quadro de 7 a cada ~8,6 s).
- `slots` sem margem abaixo do período mínimo: premissa de que apresentação antes do mínimo espera microssegundos; a R2 mede.
- Anime desenhado à mão pode deformar mal; hold no repetido e na baixa confiança limita; o Pedro decide na I4.
- Grafo de imagem em toda vez na tela com a interpolação: 4K ~3,3 ms contra 3,47 ms; o 4K provavelmente cai para "a cada 2 vezes".
- Placa quase cheia por outros projetos (11,7 de 12 GB): o fluxo não aloca e a interpolação desliga com aviso.
- Com o mais próximo deformado, o grão anda junto por 1/24 s; o olho do Pedro decide.

## Decisões

**Tomadas**
- Várias vezes por quadro dentro da faixa do VRR, não 1 vez a 24 Hz: abaixo de 48 Hz depende da compensação do driver; barra, legenda animada e interpolação usam as vezes.
- Vezes por quadro saem do intervalo real de cada quadro, não do fps nominal.
- Alvo do relógio do áudio com correção lenta: primeiro espaçamento igual, depois sincronismo (≤ 2 ms).
- Interpolação no espaço da fonte, antes do grafo: a cor da v29 não muda e a legenda não deforma.
- Sem média dos dois quadros fora das oclusões (grão).
- Interpolação desligada por padrão até a I4.
- Regras de hold, perfil e gate da fase 9, para a rede neural entrar no mesmo encaixe.

**Descartadas**
- Mudar a velocidade em 0,08 % sem VRR: estacionado; volta só se a R2 mostrar que o VRR não liga.
- NvOFFRUC ou biblioteca pronta de interpolação (regra do projeto).
- Fila do fluxo na lista de compartilhamento das imagens do decodificador: cópia própria da luma isola o decodificador e resolve P010 e 4K.
- Rede neural agora: portão N1.

## Histórico

- **12/11, R1 (código em `feat/ritmo` bc3337e..cd23b1b, revisão 🔍 em curso):**
  - Texto da especificação: VRR é `refreshInterval == UINT64_MAX`; sob VRR, `refreshDuration` é o período mínimo; FRR é `refreshInterval == refreshDuration`.
  - O driver só oferece o domínio `PRESENT_STAGE_LOCAL` (não `CLOCK_MONOTONIC`). Os horários passam por `vkGetCalibratedTimestampsKHR` (diferença medida: −136 ns, ou seja, o mesmo relógio), recalibrada a cada 256 apresentações. `monotonic` = domínio monotônico ou calibração que funcionou.
  - No isolado o driver não informa `refreshDuration` (0). A taxa observada não é mais atualizada por apresentações com horário: antes ela acompanhava o próprio ritmo e derrubava 6 → 1 vez por quadro.
  - Atraso fixo do estágio (~0,64 ms) compensado só com VRR; em tela fixa a imagem cai na batida.
  - Prova `nearest` (60 s, Bokurano 18, isolado 165 Hz): 9.953 quadros, 0 perdas, 0 cadência, pior 6,38 ms — igual a antes (`target/pacing/bokurano18-ui-20261112-143449`).
  - Horário pedido, padrão de teste `--pacing exact`: com o compositor seguindo os envios, erro p99 0,62 ms, máx 1,53 ms, 6 vezes em todos os 719 quadros (143,82 Hz); com o compositor preso a 165 Hz (mouse mexendo), 0 imagens antes do horário (12 a ≤ 0,06 ms, ruído de calibração) e pior 6,87 ms = 1 batida + 0,64 ms fixos (`…-143344`, `…-143953`).
  - Episódio com `--pacing exact` em tela fixa e compositor preso a 165 Hz: cadência 5–6, 348 erradas — esperado; por isso o `auto` só liga com VRR.
  - Desvio do plano: `present(target)` virou `Gpu::aim(target)` lido pelo próprio `present`, sem mudar a assinatura dos três chamadores.
- **12/11, R1 revisão 🔍 (/code-review high, 10 achados):** 8 corrigidos — troca de quadro perdia a 1ª vez por arredondamento de 1 ns (seleção com folga de 1 µs); travada em pausa esticava o espaçamento (pausa mantém o último); viés crescia em tela fixa (só com VRR, zera na recriação); calibração que falha no início desligava o exato para sempre (recalibra e liga; contador zera mesmo na falha); calibração com domínio de outro tipo (passa o tipo); `--exact` reprovava 2 vezes por quadro (runs de 2); âncora no relógio preso em 0 no início do arquivo (segura até o áudio andar); contagem de perdas com 1 vez por quadro (usa o espaçamento planejado). Recusados: rótulo do modo no painel (não há linha de ritmo no painel); log por recriação (fica uma linha).
  - Depois das correções, sob carga de outros projetos (média 22–39): padrão de teste exato p99 2,47 ms, 0 antes do horário além de 0,03 ms; `nearest` 1 cadência errada. A instalada, na mesma carga, deu 22 perdas e 5 cadências erradas (`…-145548`): a piora é da carga. Repetir a prova de 60 s com a máquina calma antes da R2.
