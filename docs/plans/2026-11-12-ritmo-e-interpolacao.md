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

**Motor (`rpv-vkvideo/src/motion.rs`, no molde de `grain.rs`).** Desvio do plano original (crate `rpv-motion`): a imagem nova precisa sair como `GpuFrame`, cujos campos são do crate. O 3080 Ti expõe (12/11, `rpv-vkprobe`): grade 1×1/2×2/4×4, dois sentidos, custo, fluxo global; entrada `R8_UNORM`/NV12; fluxo `R16G16_SFIXED5_NV`; custo `R8_UINT`.
- `Motion::new(ctx, width, height) -> Result<Motion>`: sessão `BOTH_DIRECTIONS | ENABLE_COST | ENABLE_GLOBAL_FLOW`, grade 1×1 até 1080p e 2×2 acima.
- `analyze(&mut self, a: &GpuFrame, b: &GpuFrame) -> Result<Pair>`: luma em R8 (uma vez por quadro), fluxo na fila própria, estatísticas num buffer visível pela CPU. Não espera na CPU.
- `Pair::stats(&self) -> Option<PairStats>` (`None` até ficar pronto): `global: [f32; 2]` px, `consistent` (fração de pontos com ida e volta ≤ 1 px), `camera` (fração que anda com a câmera), `diff_mean`, `diff_max`. `verdict()` → `Motion | Cut | Duplicate`.
- `synth(&mut self, pair, a, b, alpha, camera_shift: [f32; 2]) -> Result<GpuFrame>`: fila de computação, saída no formato da fonte (NV12/P010) de um pool, `pts` do instante pedido.

**Caminho uniforme da câmera (mudança de contrato, análise de 12/11).** Sem ele, a imagem nova pelo tempo do arquivo troca o tranco por um balanço de velocidade (clipe 3; erro 1,21 px contra ~0 do clipe 1, que o Pedro escolheu).
- `crates/rpv/src/motion_path.rs`: posição da câmera `c_k` = soma dos `global` dos pares; caminho = regressão linear ponderada sobre até 8 quadros (3 atrás, 4 à frente), avaliada no instante da vez na tela. `shift = caminho(t) − (c_k + α·g_k)`.
- O `shift` vale só para os pontos que andam com a câmera (|fluxo − global| < 1 px). Letreiro, camada parada e personagem seguem o tempo do arquivo. Era isso que o clipe 1 errava ao empurrar a imagem inteira (o rastro que o Pedro viu).
- Limite: |shift| ≤ meio passo da câmera no par; acima disso (aceleração, troca de plano), o caminho reancora no tempo do arquivo.
- Lookahead: o player decodifica 6 quadros à frente com a interpolação ligada (hoje 4); com menos à frente, a janela encolhe.

**Cintilação.** O clipe 1 tinha cintilação leve: a nitidez do Lanczos-3 muda com a fração de pixel, 24 vezes por segundo. Na síntese, a amostragem é um sinc janelado de 8 pontos (resposta quase plana até 0,8 de Nyquist) e o quadro real também passa por ela quando o deslocamento não é zero. A prova da I2 mede a energia de alta frequência por fração (variação ≤ 3 %).

**Síntese.** No espaço da fonte (YUV, resolução da fonte, fp32), antes do grafo de imagem. Deforma o quadro mais próximo de t pelo fluxo até t (mais o `shift` nos pontos da câmera); o outro quadro só preenche onde o mais próximo está oculto (ida e volta > 1 px); sem média fora das oclusões; onde nenhum é confiável, o quadro real mais próximo.

**Regras de hold (fase 9, linha 52).** α quantizado a 1/4096; hold em corte; hold em repetido (média < 0,5/255 e máxima local < 4/255); hold em intervalo > 125 ms; hold em par atrasado (`late_pair`, nunca bloqueia a tela); pausa congela, busca descarta os pares, `i` alterna sem pausar. Corte = mais de 40 % dos blocos sem consistência ida e volta (calibrado na I2).

**Escopo.** Só `Frame::Gpu` com qualidade de imagem ligada. CPU e caminho sem qualidade: hold.

**Orçamento.** p99 de (síntese + grafo) ≤ 50 % do intervalo entre vezes. Estourou por 2 s: interpola a cada 2 vezes; de novo: desliga com aviso. Falta de memória na placa: desliga com aviso, a reprodução segue.

**Configuração e painel.** `rpv.conf`: `interp=auto|on|off`, padrão `off` até a I4. Tecla `i`. Painel: "Interpolação: ligada · fluxo da placa" / "desligada" / "indisponível nesta placa".

**Perfil.** `RPV_INTERP_PROFILE=<csv>`, cabeçalho `seq,kind,alpha_q12,pair_ns,synth_ns,image_ns,total_ns`, `kind` ∈ `source|interp|hold_cut|hold_dup|hold_gap|hold_off|late_pair`.

**Checker.** `--interp`: cadência ±1 ms; 0 perdas; 0 `late_pair`; nos pontos da câmera, o tempo pode sair até meio quadro do arquivo (era 10 ms); nas panorâmicas, o passo da câmera por vez na tela varia ≤ 5 % (a medida do clipe 1). O perfil ganha `shift_x,shift_y` (px). Combina com `--exact`.

## Etapas

- [x] R1. 🔍 Ritmo exato no código, provado fora da tela do Pedro: capacidade, `present(target)`, `pacing.rs`, `PaceClock`, escolha por vez na tela, `pacing=`, painel, `--exact` no checker e `verify-monitor.sh`.
  - Prova: testes de `slots` (tabela) e de `PaceClock` (espaçamento com jitter no relógio do áudio, reâncora na busca e na pausa); no isolado (62 Hz fixo), `ui-timing.py` com `pacing=nearest` igual a hoje (0 perdas, 0 cadência); `--pacing exact` com o padrão de teste: nenhuma apresentação antes do horário pedido e nenhuma mais de 1 atualização depois.
  - Custo: ~15 min de CPU pelo guard e ~5 min de isolado; telas acesas e player do Pedro fechado; o PC não fica parado.
- [~] R2. Monitor real com o Pedro na frente (M32Q; XG32V se ele quiser): sonda imprime VRR, absoluto e MONOTONIC e `hyprctl monitors` mostra `vrr: true` com o rpv em tela cheia; 60 s do Bokurano 18 com som real, `--log-timing`, `rpv-timing-check --fps 23.976 --exact` verde; o Pedro vê uma panorâmica lenta com `nearest` e com `auto`, 30 s cada. Pronto = ele não vê mais o tranco. Depois: merge em `main`, instalação, origem no handoff.
  - Custo: ~10 min da tela dele; nada mais rodando.
  - **Resultado (12/11): não resolveu.** O driver não informa VRR (`refreshInterval`) nem com `vrr: true` no Hyprland; `--pacing exact` forçado ficou pior que `nearest` (B) e o M32Q a 144 Hz (C) igual a `nearest`. O tranco é do arquivo: ver Histórico. `nearest` segue padrão; o ritmo exato fica no código para quando o driver informar VRR.
- [x] I1. Motor do fluxo: device, fila e extensão, `rpv-vkvideo/src/motion.rs`, cópia da luma e `pair` nos dois sentidos.
  - Prova offscreen, pelo guardião de GPU, validação Vulkan ligada: deslocamento sintético conhecido com erro ≤ 0,25 px e `global` igual a ele; a panorâmica do Bokurano 18 (20:06) com `global` seguindo o `scan-bokurano18.csv` (±0,5 px); dois pares reais (panorâmica do Videodrome e de anime) com fluxo coerente a olho; tempo por par em 1080p medido.
  - Custo: ~10 min de CPU e ~5 min de GPU offscreen.
- [x] I2. Síntese e decisões do par, offline: `step`, oclusão, corte e repetido.
  - Prova "deixa um de fora": N+1 sintetizado de N e N+2 em 4 trechos (panorâmica live-action, panorâmica de anime, personagem de anime de 2 em 2, grão forte), contra "repetir" e "média simples" por PSNR e energia de alta frequência (meta ≥ 0,9 da real); 20 cortes reais, 20/20 em hold; página real · interpolado · média conferida por mim antes do Pedro.
  - Custo: ~10 min de GPU offscreen.
- [x] I3. 🔍 No player: retenção do próximo quadro, `pair` assíncrono, `step` por vez na tela no `draw_quality`, hold, orçamento, `i`, `interp=`, painel, perfil e `--interp` no checker.
  - Prova: testes de α e das regras de hold; isolado 60 s com interpolação ligada, checker `--interp`, sem perdas e sem `late_pair`.
  - Custo: ~20 min de CPU e ~5 min de isolado.
- [ ] I4. Monitor real com o Pedro: 60 s com interpolação no M32Q (ritmo `nearest` a 164,85 Hz, decisão da R2), `--interp` verde; ele assiste 3 trechos alternando com `u` (o `i` é o painel, como no mpv); ele decide o padrão de `interp` para live-action e anime. Depois: instalação e handoff.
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
- **12/11, R2 no M32Q e análise do tranco (Fable, esforço alto):**
  - VRR ligado no Hyprland, mas o driver nunca informa `refreshInterval` VRR: `auto` fica em `nearest`. `exact` forçado com compensação do atraso: 89 % das vezes dentro de 1 ms, 3,3 % além de 2 ms, 27 batidas sem imagem nova em 12 s. O Pedro preferiu `nearest` (A) ao exato (B); a 144 Hz (C) ficou igual ao A.
  - O tranco está no arquivo: na panorâmica de 20:06 os passos são 4,7 · 4,7 · 6,3 · 9,5 px (o maior é o dobro do menor, 6 vezes por segundo); 4 de 10 panorâmicas do episódio têm passo desigual. Erro rms contra movimento uniforme: hoje 2,34 px; teto de qualquer ajuste de ritmo 1,83; imagens novas pelo tempo do arquivo 1,21; caminho uniforme ~0. O ritmo pesa 5× menos que o arquivo. O mpv do Pedro mostraria o mesmo (`video-sync=audio` desliga `interpolation`).
  - Clipes cegos (`target/judder-analysis/clips`, 9,6 s de 20:05): 1 = caminho uniforme, 2 = arquivo, 3 = tempo do arquivo, 4 = passos igualados. O Pedro: 1 e 4 mais lisos, 1 melhor, com rastro leve e cintilação leve. Decisão dele: construir o caminho uniforme "até o estado da arte".
- **12/11, I1 fechada (`crates/rpv-vkvideo/src/motion.rs`, `tests/motion_gpu.rs`, validação Vulkan limpa, guarda de tela do checkout principal):**
  - Grade 4×4 com interpolação bilinear entre vetores: 6× mais rápida que 1×1 e mais firme na câmera. O nível do acelerador sai do tempo entre quadros (até metade dele): 720p/1080p a 24 qps no lento.
  - O fluxo global do acelerador vem em passos de 4 px e com sinal errado: descartado. A câmera é o pico do histograma de 1/8 px dos pontos com textura e ida e volta coerente. Áreas lisas do desenho votam zero e puxavam a panorâmica para 1,7 px (real 2,55); a mediana também cedia a camadas paradas.
  - Repetido exige câmera parada (< 0,3 px) além da diferença pequena: panorâmica lenta de anime tem diferença média de 0,5 a 0,8/255.
  - Prova: deslocamento conhecido (−3, +2) medido (−3,02, +2,00); letreiro parado intacto na síntese a 0,5 e com correção de câmera; a correção move só o fundo. Panorâmica do Bokurano 18: 37/37 pares rígidos dentro de 0,5 px da busca na CPU (pior 0,19); câmera parada com personagem animado lida como parada.
  - Tempo (3080 Ti): análise por par 5,4 ms em 720p, 11 ms em 1080p e em 4K (luma pela metade); síntese 1,0 ms em 1080p e 3,4 ms em 4K. A análise espera na CPU: no player ela vai para fora da linha de desenho (I3).
  - Não feito: par do Videodrome (vai para a página da I2).
- **12/11, I2 fechada (`tests/motion_gpu.rs`, 6 provas com validação Vulkan limpa):**
  - Modo padrão "só a câmera" (`synth(..., local: false)`): o que anda com a câmera é carregado rígido pelo movimento da câmera (+ correção do caminho uniforme); o que anda sozinho (5 de 9 vetores vizinhos com textura, ida e volta coerente e movimento diferente da câmera) fica como no arquivo e troca no horário do arquivo. Áreas lisas seguem a câmera (o acelerador dá zero nelas). `local: true` interpola também o movimento próprio (fica para a I4 decidir).
  - Por quê: interpolar tudo rasgava contorno de desenho (joelho, mãos) e embaralhava o grão do filme (detalhe +24 %, oscilação de nitidez 33 %); com a câmera rígida o grão anda inteiro (detalhe 0,97, oscilação 12 %) e o desenho não deforma.
  - Deixa um de fora (estrutura em blocos 4×4, sem o grão que ninguém prevê): panorâmica de anime 43,7 dB contra 31,9 repetir e 37,1 média; desenho com câmera parada 44,49 = repetir; filme com mão rápida e câmera parada 35,4 ≥ repetir 35,2, detalhe 0,97.
  - Cortes: 20/20 reais seguram (10 do Videodrome, 10 do Bokurano 18), 0 falsos em 220 pares. Corte = ida e volta < 10 %, ou < 25 % com diferença média > 8/255.
  - Cintilação: anti-ringing (limite aos 4 vizinhos) tirou o halo do traço que pulsava com a fração (detalhe do anime 1,34 → 1,02); oscilação de nitidez por instante: anime 7,4 %, filme 11,8 % (meta do plano 3 %).
  - Tempo: síntese 2,0 ms em 1080p, 8,8 ms em 4K (4K vai interpolar a cada 2–3 atualizações).
  - Lista de acabamento: oscilação de nitidez acima de 3 %; 4K lento (o deslocamento rígido permite filtro separável, 4× menos leituras); panorâmica rápida e borrada de filme (Videodrome 530 s): o fluxo não acompanha (câmera < 5 % dos pontos) e 4 de 30 pares seguram o quadro; mão rápida no filme fica meio transparente com `local: true`.
  - Desvio: a página real · interpolado · média para o Pedro foi substituída pela conferência dele na tela (I4); as capturas que eu conferi estão em `target/motion-i2/`.
- 12/11, I3 (b0cdff3). Interpolação no player:
  - `crates/rpv/src/interp.rs`: guarda as imagens distintas do quadro atual e da leitura antecipada (6 quadros); analisa um par por vez sem nunca esperar; segura o quadro real em corte, desenho repetido, intervalo > 125 ms e par atrasado; câmera parada mostra o quadro do arquivo. Tecla `u`, `--interp off|camera|all`, detalhe "câmera interpolada" na linha Tela do painel, `RPV_INTERP_PROFILE` (`seq,kind,alpha_q12,shift_x,shift_y,cpu_ns`), `rpv-timing-check --interp <perfil>`, `ui-timing.py --interp`.
  - Descoberto na prova: o Bokurano 18 é H.264 de 10 bits, decodificado no processador. O motor ganhou `upload` (cada quadro vai uma vez para a placa) e o player passa ao grafo de imagem sempre a cópia na placa enquanto a interpolação está ligada: trocar entre quadro do processador e da placa reconstrói o grafo (~3 s).
  - Sincronia: o fluxo óptico tem contador de conclusão próprio (sinalizar um contador só para cima; a fila do fluxo termina fora de ordem com a de cálculo e travava o player), e a etapa de estatísticas só é enviada depois do fluxo, para a fila de desenho nunca esperar o acelerador. Memória e pipelines preparados na abertura; no máximo uma análise nova a cada 2 atualizações.
  - Prova (isolado, Bokurano 18, 60 s a 166 Hz, deband como no rpv.conf): 0 perdas, 0 sem relatório, 0 pares atrasados, desvio do áudio 0,5 ms, passo do instante 0,4 ms; 4209 de 9413 atualizações com quadro construído. Sem interpolação, a mesma prova: 1 perda. Custo na CPU por atualização: p99 ~1,5 ms.
  - Desvio: sem chave `interp=` no rpv.conf e sem orçamento medido em tempo real (4K usa estimativa por pixel para construir a cada 2–3 atualizações); a chave entra quando o Pedro escolher o padrão na I4.
  - Revisão de código (alta, a2c57dc..b0cdff3), corrigido: troca de device (qualidade/deband) recriava o grafo mas mantinha o motor no device antigo; instante do quadro reaproveitado em 4K registrado com o horário novo; estatísticas sem espera formal no contador do fluxo; nível de qualidade do fluxo escolhido pelo intervalo da tela em vez do da fonte (agora o mesmo das provas da I2); `--interp` contava par atrasado na abertura; pausar jogava fora os pares analisados; aviso e painel diziam "ligada" com a qualidade de imagem desligada ("Indisponível"); desligar mantinha a memória do motor.
  - Prova depois da revisão: 0 pares atrasados, desvio do áudio 3,3 ms, passo do instante 0,03 ms (medido em atualizações inteiras: um present atrasado do compositor não é do player); 2 perdas nos primeiros 0,3 s depois de abrir, 0 no resto do minuto (sem interpolação: 1 perda no minuto).
  - Acabamento (I3): 2 perdas na abertura; o primeiro `u` de um arquivo prepara o motor dentro da atualização (pausa curta); envio de 4K de 10 bits copia duas vezes na CPU.

## Rodada 2 — panorâmica lisa: o que sobra depois do VRR (12/11)

O Pedro viu a panorâmica dos 20:05 com o ritmo novo: "trava e sobe, trava e sobe". O ritmo da tela já está certo (164 de 166 trocas a menos de 1 ms do ideal, VRR, 3 por quadro). O "trava e sobe" está no arquivo: passo desigual desenhado (4,7 · 4,7 · 6,3 · 9,5 px) e 24 imagens por segundo paradas 42 ms cada.

| Cenário (panorâmica 20:06, erro contra movimento uniforme) | Erro rms | Pico a pico |
|---|---|---|
| Antes de hoje (165 Hz fixo, tranco 6/7) | 2,34 px | 11,5 px |
| Hoje (VRR, ritmo exato): o teto sem mexer na imagem | 1,83 px | 6,3 px |
| Passos igualados, sem imagens novas (clipe 4) | não medido | não medido |
| Imagens novas pelo tempo do arquivo (clipe 3) | 1,21 px | 5,4 px |
| Imagens novas no caminho uniforme (clipe 1) | ~0 | ~0 |

O alvo é a linha 5 (clipe 1, escolhido pelo Pedro). O motor já existe (I1–I3); falta ligá-lo ao ritmo novo, provar no M32Q e o Pedro julgar.

### Contratos (Rodada 2)

**Regra de ritmo com interpolação**
- Interpolação ligada e disponível: uma imagem por atualização na taxa máxima da tela (164,85 Hz no M32Q), pelo caminho `nearest` já provado (`SelectionClock`). O VRR do Hyprland continua ligado; o player só deixa de pedir horário.
- Interpolação desligada, indisponível ou caída por orçamento: ritmo exato com VRR, como hoje (3 por quadro em 23,976).
- Ponto único da decisão: `main.rs`, onde se calcula `exact`. Trocar de modo zera `pace`, `interp` e `selection_clock`.
- Plano B, só se a F1 mostrar atualizações perdidas a 165 Hz com VRR: ritmo exato com 6 por quadro (143,86 Hz) enquanto a interpolação constrói.

**Modo "passo igual"**
- `--interp steady` e `Mode::Steady` em `interp.rs`: cada quadro do arquivo aparece inteiro, sem imagem nova entre dois quadros; só é deslocado para o caminho uniforme da câmera (`CameraPath::shift` no instante do próprio quadro, α = 0).
- Ritmo: exato com VRR, igual ao modo desligado. Segurar: as mesmas regras (corte, repetido, intervalo > 125 ms, câmera parada).

**Tecla e configuração**
- `u` gira: desligada → passo igual → câmera. O aviso mostra o nome do modo.
- `rpv.conf`: `interp=off|steady|camera|all`. Padrão `off` até a F2.

**Partida**
- Em tela cheia num monitor onde o Hyprland liga VRR, o player segura a primeira imagem até saber se o VRR ligou, no máximo 500 ms.

**Checker com VRR**
- `rpv-timing-check --exact` com VRR mede o que o olho vê: intervalo entre trocas de quadro a ±2 ms do passo em 99,5 % das trocas (era ±1 ms; o Pedro aprovou a troca em 12/11 depois da medida da dispersão do driver), máximo 5 ms; contagem por quadro constante. As réguas de "atualização sem quadro novo" e de vblank não se aplicam com VRR. O CSV não muda.

### Etapas (Rodada 2)

- [x] F1. Juntar interpolação e ritmo, e deixar a prova verde. Regra de ritmo, modo `steady`, `u` girando, partida, checker com VRR.
  - Prova: `python3 scripts/cpu-proof-guard.py --heavy -- cargo test --release -p rpv --lib` (~1 min); 3 rodadas de 60 s no M32Q, Bokurano 18 a partir de 20:00, uma por modo, com `--log-timing` e `RPV_INTERP_PROFILE`: desligada `--fps 23.976 --exact` verde; `steady` o mesmo + 0 pares atrasados; `camera` `--fps 164.847 --interp` verde, 0 pares atrasados, 0 atualizações perdidas depois do 1º segundo.
  - Custo: ~1 sessão; ~3 min da tela do Pedro; ~2 min de CPU.
  - **12/11 23h20, código pronto, prova na tela pendente.** Regra de ritmo, `steady`, `u` girando, `interp=` no `rpv.conf`, partida que espera o VRR aparecer nas próprias apresentações (3 seguidas fora da grade), checker com VRR. 310 testes da lib verdes, Clippy `-D warnings`.
  - Medido no M32Q (rodadas `target/f1-steady.*` e `f1-camera.*`, que por engano rodaram sem `--image-quality`, então valem como "desligada"): 3 por quadro em todos os quadros, 0 pulados, pior troca 5,5 ms; só 97,3–97,6 % das trocas a ±1 ms (régua 99,5 %). Causa: o driver põe cada imagem com dispersão de p1 −0,8 ms a p99 +0,8 ms (carga média 9 de outros projetos); as trocas fora vêm em pares ±1,0–1,3 ms.
  - O Hyprland marca VRR ~450–500 ms antes de o monitor sair da grade de 165 Hz: a partida espera quase o teto de 500 ms.
  - Rodadas com interpolação de verdade (`target/f1b-*`) invalidadas: 2–3 s depois de abrir, uma janela de outro projeto (`openbot`) abriu no mesmo monitor, tirou o rpv da tela cheia e o VRR desligou. Repetir com a tela livre: `scratchpad/f1-runs.sh` da sessão (3 × 60 s, `--image-quality --image-deband`).
  - **12/11 23h40, 3ª tentativa (`target/f1c-*`):** meta de troca passou a ±2 ms (aprovada pelo Pedro). Rodada antiga limpa passa (1.418 de 1.424, pior 3,2 ms); a outra não (98,4 %, trecho ruim 44–54 s).
    - `steady` fechou com `ERROR_OUT_OF_DATE_KHR`: os caminhos de vídeo não recriavam a tela quando ela fica desatualizada ao pegar a imagem (defeito também na instalada). Corrigido como no padrão de teste.
    - `camera`: 3.564 imagens novas, 0 pares atrasados, mas 13 atualizações perdidas em grupos (6 s, 36 s ×7, 47 s ×3, 54 s) e saltos de A/V acima de 10 ms: checker `--interp` reprovado. Não deu para separar perturbação de fora do risco "redesenho do Hyprland a 165 Hz com VRR" (plano B).
    - Desligada: de novo atrapalhada (VRR desligado pelo Hyprland com a janela em tela cheia e paradas de até 455 ms, sinal de algo por cima no DP-4).
    - Próximo: repetir as 3 rodadas com o Pedro fora do PC; se a `camera` limpa ainda perder atualizações, aplicar o plano B.
  - **13/11 ~07h50, no Hyprland isolado (165 Hz fixo, sem VRR; `target/f1-iso/`), a pedido do Pedro.** Depois do 1º segundo:
    - `off`: 0 perdidas, cadência certa. `steady`: 0 perdidas, 0 pares atrasados, 3.287 imagens deslocadas (registro corrigido: grava o tempo do quadro do arquivo, não o do desenho repetido).
    - `camera`: 3.186 imagens novas, 0 pares atrasados, A/V 6,7 ms; um tropeço aos 6,1 s (início da panorâmica de 20:06): 1 perdida e ~10 instantes até 5 ms fora em 0,15 s. Cada par novo custa ~1 ms de processador ali (classificação); o relógio de escolha se reajusta 4 vezes.
    - Partida (todos os modos): nos primeiros 0,02 s, 1–2 perdidas e a primeira troca 16–30 ms adiantada; não deu para comparar com a instalada (o guarda cedeu 3 vezes ao Pedro usando o PC).
    - No M32Q, a `camera` também perdeu em grupos aos 36 e 47 s; com VRR a 165 Hz isso não se repetiu no isolado, que não tem VRR. Fica para a F2 dizer se é visível.
- [x] F2. O Pedro julga na tela (o I4): 20:05, 18:13 (camada parada) e personagem andando sem câmera, girando com `u`. Pronto = ele escolhe o padrão de `interp` para anime. ~5 min da tela.
  - 13/11, só a panorâmica 20:06–20:13,7 (camera e steady): "câmera: quadradinhos em cima da personagem; passo igual: uma mexida no fundo; off ok". Padrão continua `off`. 18:13 e personagem andando não foram vistos.
- [ ] F3. Uma rodada de acabamento só no que ele apontar na F2 (reproduzir com `motion_gpu.rs`, corrigir a causa maior, medir antes e depois). Não existe se a F2 sair limpa.
  - Quadradinhos: a boca e os olhos mudam de desenho; o motor marcava esses blocos de 4 px como "anda sozinho" e os segurava parados enquanto o rosto andava com a câmera, rachando a borda. Correção: um bloco só fica parado se o desenho dele ficou parado na tela de a para b (`stays` em `motion.wgsl`). `f3_pan_renders` em 20:08,5–20:13,5 (172 pares): pixels segurados 1,19% → 0,15%; o pior par perde os degraus no lábio e no queixo.
  - Mexida no fundo (passo igual): a correção estava certa no miolo do plano (bate com o tranco do arquivo, correlação 0,96) e melhora fundo (0,52 → 0,35 px) e personagem (0,68 → 0,24 px). Os trancos estavam nas pontas: o corte seguinte, conhecido 4 quadros antes, apagava o caminho e os últimos quadros do plano perdiam a correção; e os quadros ainda parados antes de a câmera arrancar eram puxados até 1,1 px. Correção em `motion_path.rs`: planos separados sem apagar o anterior; correção limitada também pelo passo de entrada.
  - Fora do alcance: o fundo e a personagem já têm passos desiguais diferentes no arquivo (balanço de 1,3 px entre eles, igual em todos os modos).
  - **2ª volta (13/11, Pedro: "ainda está aparecendo os artefatos").** Causa: a camada da personagem tem cadência própria (boca, sombra do lábio, às vezes o rosto inteiro parado com a câmera andando) e a decisão dura por bloco de 4 px rasgava o desenho. Correção (8155b53): decisão por pixel com peso suave (`stays_at`) dentro de uma área de camada com borda esfumada (`layer_share`). 172 pares: pixels de emenda 1350 → 498, segurados 8391 → 4249; sobra a sombra do lábio quando a boca fecha (~3 px por par).
  - **Binário velho.** A revisão das 11h58 e as capturas `f3soft/`, `f3soft2/` usaram o player das 07h45, anterior à 1ª correção: build chamado pelo guard do repo principal cai no `target` do repo principal. Build do player sempre com o `scripts/cpu-proof-guard.py` do próprio worktree; conferir a hora do binário antes de abrir.
  - **Conferência do player novo (13h10).** 24 capturas limpas em tamanho real; os pontos mais quadriculados são letras da legenda. Entre atualizações (`RPV_F3_SWEEP=<px>`, 6 intermediários por par): a personagem acompanha a câmera a 0,06 px; no meio do par (troca de a para b) há um salto de até 0,5 px na fonte (1 px na tela) em ciclo de 4 quadros, mais a troca de desenho da boca. Anotado, não corrigido.
  - **A sessão do Pedro das 13h55 (`target/f3-olho.Rbxd`) não foi teste justo.** Player aberto 38 min antes com a tela apagada; ao acordar, o driver informou 60 Hz por 4,3 s (1,3 s da panorâmica a 60 imagens/s), depois 0,3 s de reajustes com 5 imagens voltando 4–7 ms no tempo. De 20:07,6 em diante: 165 imagens/s, 10 atualizações dobradas, 0 voltas. Estacionado: partida depois de tela apagada.
  - **3ª volta (13/11 14h15, Pedro com partida limpa: "agora a interpolação está mexendo no cenário").** Não confirmado com ele qual cenário; assumidos os dois planos sem personagem logo depois da panorâmica, onde ele saiu (20:22,6). (1) Tremor do chão, 20:15,56–20:18,5: a câmera anda ~6 px de lado e sobe e desce ±1 a ±6 px por quadro; o caminho uniforme tirava cada quadro da altura desenhada (até 4,2 px) e deslizava pelo zigue-zague. Correção: eixo com 2 ou mais viradas de direção (passos ≥ 0,25 px) em volta do par não é igualado nem deslizado, em `camera` e `steady` (`CameraPath::shift(.., keep_shake)`; `all` continua igualando). (2) Nuvens, 20:18,9–20:20: corte a cada 3 quadros; `camera` deslizava 2 pares e parava no 3º. Correção: plano já encerrado com menos de 5 quadros sai como desenhado (`CameraPath::brief`, `HoldCut`, todos os modos). Conferido no isolado (20:12–20:24, `camera`): no tremor o deslocamento vertical desfaz o deslize par a par; nas nuvens todas as linhas são `hold_cut`; 0 reajustes. O andar de lado do plano do tremor continua igualado e deslizado.
  - Falta: veredito do Pedro com o player das 14h20 (abrir uns 10 s antes da panorâmica, com ele na tela).
- [x] F4. 🔍 `/code-review` de `pacing.rs`, `hypr_vrr.rs`, `content_type.rs`, `gpu.rs`, `interp.rs`, `motion.rs`; merge em `main`; instalar; origem no handoff; reescrever o `handoff.md`. Prova: Bokurano 18 no instalado, 60 s, checker verde no padrão escolhido.
  - **13/11 ~17h10:** revisão sem bloqueador (3 itens de acabamento no handoff), merge 8d9d769, instalado (rpv `f2a551a5…`). Prova de 60 s na tela inconclusiva: pausada aos 11 s; ritmo 260 de 260 trocas a ±2 ms; checker vermelho por som e imagem 15,8 ms afastados na partida em 20:00, fechando 0,5 ms/s (régua 10 ms). Repetir com a tela livre.
  - **13/11 ~18h20, fechada:** prova repetida com a tela livre (`target/f4-installed.x60ogowf`, carga 10): checker verde, 1.416 de 1.423 trocas a ±2 ms (pior 4,8 ms), 3 por quadro, 0 pulados, som e imagem nunca acima de 10 ms. Handoff reescrito.
- [ ] F5. Filme (Videodrome): `camera` contra `all`. Decide o padrão para filme. ~5 min da tela.
  - **13/11 ~19h, fora da tela (`target/f5-isolado/`, README com os comandos):** 3 trechos de 20 s (travelling 1640 s, plano parado com gente 4472 s, biblioteca com 25 cortes 2360 s). Custo por imagem intermediária em 1080p: `camera` 1,5–1,7 ms (pior 5,1), `all` 2,1–2,8 ms (pior 11,6); análise do par 13–14 ms nos dois. Imagens intermediárias dos pares de maior movimento (`stills/`): `camera` abre buracos escuros e rasgos em quem se mexe contra a panorâmica; `all` pontilha contornos e desmancha em blocos um primeiro plano desfocado (`w3-cuts/1-197-198`); em panorâmica de 88 px os dois quebram. Faltam as 6 medições de ritmo (`bash target/f5-isolado/timing-runs.sh`, ~3 min de placa; a 1ª tentativa disputou a placa com um jogo do Pedro e não vale) e o veredito do olho dele. O teste que gera as imagens ficou em `target/f5-isolado/film_pair_stills.patch`, fora do repo.
- [ ] N1 continua fechada: só se F2 e F3 não satisfizerem, com orçamento (~US$ 50–150 por rodada) e o sim do Pedro.

### Riscos (Rodada 2)

- A 165 Hz com VRR, um redesenho extra do Hyprland pode derrubar uma atualização; a F1 mede; plano B acima.
- Girar `u` troca o modo de ritmo e dá um soquinho único na troca (aceito).
- Camada parada (18:13): nunca vista na tela; borda tremendo vira item da F3.
- Imagem até ±19 ms fora do tempo do arquivo numa panorâmica desigual: preço do caminho uniforme, aceito no `--interp`.
- Fonte 4K: uma imagem nova a cada 2 atualizações (já implementado).

### Decisões (Rodada 2)

- Tomadas: o alvo é o clipe 1, não mais ajuste de ritmo (teto 1,83 px); interpolação usa a taxa máxima pelo caminho provado (165 contra 144 imagens/s); entra o "passo igual" sem pixel inventado (pedido de "o mais vanilla possível"; clipe 4 também ficou mais liso); padrão desligado até a F2; uma rodada de acabamento guiada só pelo que ele apontar.
- Descartadas: mais ajuste de VRR/Hyprland para esta queixa; um present por quadro a 24 Hz (abaixo de 48 Hz); mexer na barra Noctalia ou no cursor; mistura de quadros vizinhos (borra o grão); biblioteca pronta e rede neural agora.

## Rodada 3 — panorâmica 20:06: personagem e fundo, cada um no seu caminho (13/11)

4ª volta da F3. A rodada 2 (F1 a F5) continua valendo. Aprovada pelo Pedro em 13/11.

**O que ele viu:** na panorâmica (20:06 a 20:13), no modo câmera, a personagem treme contra o fundo liso.

**Causa, medida:** no arquivo, a personagem e o fundo sobem com passos diferentes. Mesma velocidade média, mas a cada imagem um anda até 0,6 px a mais ou a menos que o outro. O player mede um movimento só para a tela inteira (uma média dos dois) e alisa essa média. Sobra um vai e vem de 1,6 a 2,1 px na tela entre a personagem e o fundo, 6 vezes por segundo, com um pulinho no meio de cada par de imagens.

**Correção:** o player separa duas camadas (fundo e personagem), mede o passo de cada uma e alisa cada uma no seu próprio caminho. Nenhuma pose é deformada.

**O que não muda:** modo desligado, modo `all`, cortes, o plano do tremor (20:14) e toda cena sem duas camadas ficam idênticos. A separação só liga quando as duas camadas são claras e a diferença é menor que 1 px por imagem.

**Se a separação não fechar na G1:** plano B de 1 rodada, o caminho passa a seguir a personagem (ela fica lisa, o fundo fica com o vai e vem).

### Contexto técnico (Rodada 3)

- Panorâmica 20:06, passo por imagem em px da fonte (ciclo de 4): global 2,50 · 2,58 · 3,23 · 4,37; cidade 2,58 · 2,64 · 3,25 · 4,41; personagem 2,37 · 2,37 · 3,21 · 4,81.
- O global é a moda do histograma do fluxo (`pair` em `motion.wgsl`, caixas de 1/8 px): uma mistura das duas camadas.
- No ramo câmera de `source()` tudo anda por `g` único. Uma camada com passo `g + d` salta `d` na troca de imagem próxima (α = 0,5 em `synth_point`).
- O caminho da câmera e o ritmo estão limpos na sessão `target/f3-olho.GGCq` (posição mostrada rms 0,062 px; 165 linhas/s; 0 atualização dobrada depois de 20:06).
- Viabilidade medida fora do player (`target/layers-proto/ref/twolayer.py`, 40 pares): um ajuste de movimento residual por região, com 3 a 4 voltas de reatribuição, separa as duas camadas. Esse teste usou uma dica (caixa no centro) e os rótulos trocaram em 2 pares; o motor não pode depender disso.

### Contratos (Rodada 3)

**Blocos (placa, `crates/rpv-vkvideo`)**
- Bloco = 16×16 px de fluxo. `cols = ceil(flow_w/16)`, `rows = ceil(flow_h/16)`; 80×45 em 720p.
- `pub struct Block { pub xx: f32, pub xy: f32, pub yy: f32, pub xt: f32, pub yt: f32 }`: as cinco somas do ajuste de movimento residual do bloco (equações normais), com `b` já puxado de volta pelo global. Pixel sem textura não soma.
- `Pair` ganha `pub blocks: Vec<Block>` (linha a linha, `cols` por linha) e `pub cols: u32`.
- Estimador: primeiro tentar as médias por bloco dos vetores de fluxo já lidos no passo `pair` (custo zero em tempo de execução; equivale a `xx = yy = n`, `xy = 0`, `xt = −Σdx`, `yt = −Σdy`). Vale se reproduzir o δ do protótipo a ±0,05 px em 90% dos pares da panorâmica. Senão, passo novo `layers` no shader (um grupo de trabalho por bloco, somas em variáveis de grupo, como `block`/`agree` no `pair`), rodado depois que o global é conhecido.
- `Motion::set_layers(&mut self, pair: &mut Pair, delta: [f32; 2], mask: &[u8])`: grava a máscara (um byte por bloco, 0 = camada 0, 255 = camada 1) num buffer do próprio `PairFlow` (binding 11, `layer: array<u32>`), uma vez, antes da primeira síntese do par. `delta` = movimento da camada 1 menos o da camada 0, px da fonte.
- `Motion::synth` ganha `lift: [f32; 2]` = correção de caminho da camada 1 menos a da camada 0. `Params` ganha `delta_x, delta_y, lift_x, lift_y`.
- Shader, ramo câmera (`pc.local == 0`) de `source()` e `stays_at()`:
  `m = layer_mix(p)` (máscara interpolada entre centros de bloco, 0 a 1, lida em `p − α·g0 − shift0`);
  `g = (global_flow() + m·delta_fluxo) · scale`; `shift = shift0 + m·lift`.
  Com `delta = 0`, `lift = 0` ou máscara zerada a saída é igual, byte a byte, à de hoje. O ramo `local == 1` não muda.

**Camadas (CPU, arquivo novo `crates/rpv/src/layers.rs`, Rust puro)**
```rust
pub struct Layers { /* score por bloco, cols, rows, idade */ }
impl Layers {
    pub fn reset(&mut self);
    /// Movimento de cada camada no par (px da fonte). Iguais ao global quando a separação está desligada.
    pub fn push(&mut self, global: [f32; 2], blocks: &[Block], cols: usize) -> [[f32; 2]; 2];
    /// Máscara do par recém-empurrado, um byte por bloco; tudo zero quando desligada.
    pub fn mask(&self) -> &[u8];
}
```
- Por par: desloca o `score` pelo global (bilinear) e o enfraquece; resolve `d0` e `d1` somando as equações dos blocos com peso `1 − m` e `m`; a evidência de cada bloco é a diferença de resíduo entre `d0` e `d1`, calculada só das cinco somas; o `score` soma a evidência com peso proporcional a `|d1 − d0|`. Par com diferença pequena não muda a máscara, só usa.
- Partida sem dica: solução por bloco bem condicionado, divisão em dois grupos ao longo do eixo principal, 3 voltas de reatribuição. Camada 0 = grupo com mais blocos.
- Liga só se, por 6 imagens seguidas: cada camada tem 8% ou mais dos blocos com textura, `|d1 − d0| ≤ 1 px` e os rótulos não trocaram. Corte (`push(.., None)` do caminho) chama `reset`.
- Constantes finais (bloco, decaimento, ganho, limiares) saem da G1 e entram aqui verbatim.

**Caminhos (`crates/rpv/src/interp.rs`)**
- `path: CameraPath` vira `paths: [CameraPath; 2]`; `CameraPath` não muda. Os dois recebem `push` em todo ponto onde hoje há um (`links` com veredito `Motion`, corte, salto), com o movimento da sua camada.
- `decide` continua decidindo com o global e o caminho 0. `Choice::Between { alpha, shift, lift }`, `lift = shift1 − shift0`. Vale para `Mode::Camera` e `Mode::Steady`; em `Mode::All`, `lift = 0`.
- Perfil (`RPV_INTERP_PROFILE`): duas colunas novas no fim, `delta_y` e `lift_y`.

### Etapas (Rodada 3)

Execução: cada etapa é um subagente Opus, esforço alto, no worktree. A sessão principal confere o resultado entre etapas e só então dispara a seguinte.

- [ ] **G1. Protótipo fora do player (só CPU).** Python em `scripts/layers-proto.py`, a partir de `target/layers-proto/ref/twolayer.py`: somas por bloco de `a.pgm`/`b.pgm`, o algoritmo de `Layers` sem dica, e o portão. Entradas: `target/motion-f3` (172 pares, globais em `sweep.log`) e `target/motion-f3-clouds` (101 pares, `gpu-tests9.log`; pares 3 a 73 = plano do tremor, 74 a 99 = nuvens). Saídas em `target/layers-proto/`: `blocks.bin`, `delta.csv`, folha com a máscara em 6 pares.
  - Portão (medido por correlação de fase, método independente do ajuste): pulo no meio do par ≤ 0,1 px na caixa da personagem e na faixa do fundo (hoje 0,2 a 0,5); posição relativa mostrada pico a pico ≤ 0,2 px (hoje 0,8 a 1,05); ligada em 90% ou mais dos pares depois dos 12 primeiros; nenhuma troca de rótulo; trecho do tremor: desligada em 100% dos pares.
  - Prova: `python3 scripts/cpu-proof-guard.py --heavy -- python3 scripts/layers-proto.py --gate` sai 0. Custo: ~40 min de relógio, ~5 min de CPU.
  - Reprovou: corrigir uma vez; reprovou de novo, plano B (caminho segue a personagem) e avisar o Pedro.
  - **13/11 15h20, reprovou duas vezes (`scripts/layers-proto.py`, f519a52).** Miolo claro da personagem: pulo no meio do par 0,47 → 0,07 px (passa). Fundo: faixa esquerda 0,21 → 0,31, direita 0,25 → 0,17 (meta 0,1). Posição relativa mostrada 0,87 → 0,75 px (meta 0,2). Ligada em 100% da panorâmica, 0 de 71 no tremor.
  - **A premissa "personagem contra fundo" estava errada (medido pela sessão principal em `blocks.bin`).** Movimento menos o global, por fase do ciclo: miolo claro da personagem (rosto, mãos, gola) −0,09 · −0,16 · +0,01 · +0,40; contorno escuro da própria personagem +0,16 · +0,15 · −0,09 · −0,04; cidade à esquerda +0,09 · +0,05 · +0,01 · +0,03; à direita +0,02 · −0,02 · +0,01 · +0,18. Quem destoa é só o miolo claro; o contorno dela anda quase com a cidade. As imagens têm a mesma nitidez em todas as fases (não é mistura de quadros).
  - Consequência: o plano B ("caminho segue a personagem") levaria o tremor do rosto para o contorno dela e para a cidade (até 0,44 px). Antes dele, 3ª tentativa curta do protótipo: camada 1 = região contínua que destoa (miolo claro), todo o resto na camada 0; a máscara ganha coerência entre blocos vizinhos, porque na 2ª rodada blocos soltos da cidade caíam na camada do miolo.
  - **13/11 15h40, 3ª tentativa (2ad2e1e): portão reprova de novo, mas a região que destoa ficou isolada.** São as mãos cruzadas, os braços e a gola (um X no meio da tela, ~240 blocos); o rosto anda com o global (+0,09 · 0,00 · −0,02 · +0,07) e fica fora. Variante escolhida: camada 0 = global exato (fora da máscara a saída é a de hoje). Pulo no meio do par nessa região 0,36 → 0,06 px; caixa da personagem 0,46 → 0,08; contorno 0,13 → 0,13; faixas do fundo 0,21 → 0,21 e 0,25 → 0,19 (meta 0,1: é o valor de hoje, o fundo não é rígido). Ligada em 100% da panorâmica, 0 de 71 no tremor, nenhuma repartida dentro do plano, cidade limpa (1,8% dos blocos).
  - Balanço das mãos contra o resto da imagem, posição mostrada a cada atualização (medido pela sessão principal com o `CameraPath` do protótipo; a posição das mãos vem do mesmo ajuste, conferido por correlação de fase a 0,06 px): parte rápida (dentro do ciclo de 4 imagens) rms 0,17 → 0,05 px, pico a pico 0,55 → 0,27; maior passo entre duas atualizações 0,47 → 0,21 px. Cai cerca de 3 vezes, não zera; a meta de 0,2 px pico a pico não fecha.
  - Critérios do portão que não fazem mais sentido com a medida nova: fundo ≤ 0,1 (supunha fundo rígido) e "um rótulo por caixa" (a caixa da personagem mistura mãos, rosto e contorno).
  - Constantes da 3ª tentativa: `L_MIN_TEX 400 · L_COND_MIN 200 · L_COND_RATIO 0.1 · L_DECAY 0.85 (só em par com evidência) · L_GAIN 1.0 · L_SAT 0.5 · L_NREF 4000 · L_EV_CLIP 1.5 · L_D_SMALL 0.08 · L_CONF 0.75 · L_NEIGH 4 · L_SHARE1 0.08 · L_SHARE0 0.5 · L_D_MAX 1.0 · L_HOLD 6 · L_SWAP 0.5 · L_ROUNDS 3 · L_SEED 0.25 · L_OWN0 False`. Soma por bloco e formatos: cabeçalho de `scripts/layers-proto.py`.
  - **Decisão do Pedro (13/11 ~16h): clipe de comparação antes do motor.**
  - **Clipe (0f73eb6, `--clip`):** `target/layers-proto/pan-ab.mkv`, pares 12–108, 667 imagens a 6.066.232 ns exatos, 1280×720 só luma, sem perdas; A (esquerda) = separação, B (direita) = hoje, gabarito em `pan-ab.txt`, sem rótulo na imagem. Medido nas próprias imagens (mãos/gola menos o resto, y, entre atualizações): passo p99 0,132 (A) contra 0,341 (B); máximo 0,210 contra 0,429; balanço no ciclo de 4 imagens 0,119 contra 0,352 px. Em A as mãos ficam abaixo de 0,022 px na troca; o que sobra é o resto da imagem pulando até 0,10 px, igual em B (a camada 0 segue o global).
  - **Mostrado ao Pedro às 16h20** no mpv 0.41 (`--no-config --vo=gpu-next --video-sync=display-resample`, tela cheia, DP-4 164,847 Hz com VRR). Nos primeiros ~12 s o mpv estimou a tela em ~60 Hz (72 imagens atrasadas); depois ficou em 164,8 Hz, 0 atrasadas, 0 perdidas, velocidade real. Causa do começo ruim não investigada. A janela foi fechada depois de ~40 s; veredito dele pendente.
  - **Veredito do Pedro (13/11 ~16h35), segunda exibição (164,8–165,4 Hz desde o início, 0 atrasadas, 0 perdidas em 24 s): "me parece exatamente igual".** A redução medida (maior passo 0,43 → 0,21 px) não aparece para ele. G2–G4 não se justificam: a separação em duas camadas fica só no protótipo. Limite do clipe: o recorte (colunas 320–960) deixa quase todo o fundo de fora, e a queixa original era a personagem contra o fundo. Em aberto: se o clipe reproduz o tremor que ele vê no player.
  - **Resposta do Pedro (13/11 ~16h40): os dois lados tremem, igual ao player.** O clipe reproduz a queixa, e cortar o pulo das mãos pela metade não muda o que ele vê. **Rodada 3 encerrada: G2–G4 canceladas.** O tremor da personagem na panorâmica 20:06 em `camera` fica como limite conhecido; a causa do que ele percebe não está fechada (o pulo das mãos no meio do par não é, sozinho, o que aparece). Segue a F4 com `interp` padrão `off`. Protótipo e clipe ficam na `feat/ritmo` (`scripts/layers-proto.py`), sem uso pelo player.
- [ ] ~~G2~~ (cancelada 13/11) **G2. `Layers` em Rust e a fiação no player.** `layers.rs` com as constantes da G1, `paths: [CameraPath; 2]`, `lift` em `Choice`, colunas do perfil. Sem placa: `Pair.blocks` existe mas chega vazio (separação desligada).
  - Prova: `python3 scripts/cpu-proof-guard.py --heavy -- cargo test --release -p rpv --lib` verde, com testes novos: duas camadas sintéticas recuperam δ a ±0,02 px; camada única fica desligada; rótulo não troca; `blocks` vazio dá saída igual à de hoje; teste que lê `target/layers-proto/blocks.bin` (pulado se o arquivo faltar) reproduz `delta.csv` a ±0,02 px. Custo: ~40 min, ~3 min de CPU.
- [ ] ~~G3~~ (cancelada 13/11) **G3. Placa.** Estimador (regra dos Contratos), `set_layers`, binding 11, `layer_mix` no shader, `synth` com `lift`.
  - Prova, pelo guard de tela (`~/dev/active/rpv/scripts/phase3-screen-guard.py`): `f3_pan_renders` com medida nova, pulo no meio do par por região ≤ 0,1 px na panorâmica; saída byte a byte igual à de hoje no trecho do tremor e com `delta = 0`; `analysis_and_synthesis_fit_the_frame_budget`, `leave_one_out_beats_repeat_and_blend` e `real_cuts_are_held` verdes. Custo: ~1 h, ~10 min de placa fora da tela.
- [ ] ~~G4~~ (cancelada 13/11) **G4. Player inteiro, depois o Pedro olha.** Hyprland isolado, modo câmera, 20:00 a 20:24 e 18:10 a 18:20: `rpv-timing-check --fps 164.847 --interp` verde, 0 pares atrasados, `delta_y` diferente de zero entre 20:06 e 20:13 e zero no trecho do tremor. Commit, nota no plano e no handoff. Então abrir na tela dele a partir de 19:55.
  - Custo: ~20 min, ~3 min de placa, ~2 min da tela do Pedro.
  - Pronto = ele olha a panorâmica e a personagem não treme mais contra o fundo.

### Riscos (Rodada 3)

- **Vetores de fluxo sem precisão para 0,3 px:** aí entra o passo `layers`, que custa uma segunda ida à placa por par. O teste de orçamento da G3 mede; se estourar, o passo roda em meia resolução.
- **Borda entre camadas:** a máscara é por bloco de 16 px e suave. O erro máximo na borda é a própria diferença (≤ 0,6 px) espalhada em 16 px; não rasga.
- **Camada falsa numa cena comum:** as travas (8% dos blocos, 6 imagens, ≤ 1 px, sem troca de rótulo) seguram; a G1 prova no trecho do tremor e a G4 em 18:10.
- **Mais de duas camadas:** fica com as duas maiores; a terceira segue a mais parecida. Aceito.
- **Protótipo e motor divergirem:** o teste da G2 compara os dois nos mesmos blocos.

### Investigação do tremor da panorâmica 20:06 (13/11, depois da Rodada 3)

Medido nos quadros do arquivo (pares 12–107 de `target/motion-f3` do worktree; scripts só no scratchpad da sessão).

- **O player não acrescenta nada.** Mudança na retina de quem segue a panorâmica, caixa da personagem, 2–15 Hz: filtro do player 1,348; sem trava 1,352; spline 1,352; filtro ideal 1,353; arquivo sozinho 1,405. Desligado: 2,728. Posição mostrada menos a perseguição: rms 0,033 px.
- **A causa está no arquivo.** A caixa da personagem anda contra o fundo em dente de serra de 4 quadros: dy rms 0,169 px, pico a pico 0,552 px. Isso explica 49% da mudança por pixel acima de 1,5 Hz (ciclo de 4: 51,7%; par/ímpar da compressão: 5,3%; fase de amostragem: igual ao controle aleatório). Pico em 5,99 Hz; a nitidez alterna quadro a quadro (~5% da energia de gradiente).
- **O clipe da Rodada 3** cortou 57% da parte de 6 Hz nas mãos e 30% do total de 2–15 Hz nelas; nada no resto. Bate com o "exatamente igual" do Pedro.
- **Candidata:** mistura temporal dos quadros alinhados pela câmera. Potência 2–11 Hz na personagem / nitidez mantida: quadro mais próximo 1,523 / 100%; 3 quadros 0,456 / 97,7%; 5 quadros (1-2-3-2-1) 0,114 / 97,1%; 7 quadros 0,045 / 96,9%. Custo no motor: mais quadros retidos e proteção por área contra rastro em parte animada.
- **Teste para o olho (13/11 ~23h55):** clipe de três painéis sem dizer a ordem, 1 = desenho parado deslizando (controle), 2 = hoje, 3 = mistura de 5 (scratchpad da sessão, `clip3/`; no clipe: tremor de 2–15 Hz nas mãos sem a boca 1,881 hoje, 0,153 mistura, 0,067 parado; nitidez da mistura 94,9% nas mãos). Veredito do Pedro: "os tres estão lisos o 1 ta liso mas a mulher nao mexe a boca o 2 está liso mas dando uma cintilada o 3 é o melhor de todos". Ressalva: ele viu a primeira abertura com o monitor em 120 Hz (sobra da transmissão para a sala; o clipe é de 164,847 imagens/s e perdia quadros); reaberto a 165 Hz sem perda, e ele confirmou: "continuou igual a 3 é a melhor a 2 é ok e a 1 ta o frame parado". Próximo: plano para levar a mistura ao modo `camera` do motor.
- Não fechado: pico perto de 3,9 Hz que só apareceu na primeira simulação (a perseguição dela seguia o global somado, que deriva ~1 px/s); mudança de 2–5 Hz na altura do rosto, igual nos dois lados do clipe.

### Decisões (Rodada 3)

- Tomadas: duas camadas rígidas, cada uma com um `CameraPath` próprio (reaproveita caminho, corte, tremor e limites, sem código novo de caminho); a lógica fica em Rust puro na CPU, a placa só soma por bloco e lê a máscara; protótipo em Python antes do motor (o algoritmo precisa de experimento e isso custa minutos fora do player, horas dentro); padrão do `interp` continua `off` até a F4.
- Descartadas: modo `all` para anime (deforma as poses); rede neural (portão N1 fechado); tirar só o pulo do meio do par (o vai e vem de 6 vezes por segundo continua); dica fixa de região (só serve para esta cena).

### Não conferido (Rodada 3)

- Se os vetores de fluxo da placa separam 0,3 px (não há vetores salvos; a G3 mede em ~10 min).
- A diferença entre os dois métodos de medida do passo por camada (ajuste: −0,36 · −0,43 · +0,18 · +0,60; correlação de fase: −0,21 · −0,27 · −0,04 · +0,40). Por isso o portão da G1 mede o resultado na imagem, não o δ.
- Quanto da cota semanal as 4 rodadas de Opus consomem.
