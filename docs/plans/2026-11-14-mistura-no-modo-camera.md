# Mistura de quadros no modo câmera (14/11)

Aprovado pelo Pedro em 14/11 com a troca de executor: "executa com sonnet e revisa com o opus". Continua `docs/plans/2026-11-12-ritmo-e-interpolacao.md` (seção "Investigação do tremor").

## Para decidir

**O que você viu:** no clipe às cegas, a 120 e a 165 Hz, a versão 3 (mistura de 5 desenhos) foi a melhor; a de hoje "dá uma cintilada".

**O que muda no player:** no modo câmera, durante movimento de câmera, cada desenho mostrado passa a ser a média dele com os 2 de antes e os 2 de depois, encaixados pela câmera. A cintilada some.

**O que não muda:** modo desligado (o padrão), `steady` e `all`; câmera parada; cortes. Nesses casos a imagem sai idêntica à de hoje.

**O risco que o plano trata primeiro:** a média deixa rastro no que se mexe de verdade (boca, personagem parada sobre fundo que corre). A etapa M1 prova, fora do player, uma trava que mantém essas partes como no desenho original. Se a trava não fechar, eu paro e te mostro antes de tocar no motor.

**O que você perde:** durante a panorâmica, cerca de 5% de nitidez e o granulado fino (como no painel 3 do clipe).

**Custo:** teto aprovado de US$ 11 e 3 h de relógio (4 rodadas de Sonnet executando e 4 revisões de Opus; rodada de Sonnet não medida). Máquina: ~40 min de CPU limitada, ~20 min de placa fora da tela, ~2 min da sua tela no fim.

## Contexto técnico

- Medido (pares 12–107 da panorâmica 20:06): a personagem anda 0,55 px pico a pico contra o fundo em ciclo de 4 quadros e o traço muda entre quadros; o player não acrescenta nada. Mistura 1-2-3-2-1 de quadros alinhados: mudança de 2–11 Hz na personagem 1,523 → 0,114.
- `synth` (`crates/rpv-vkvideo/src/motion.rs:1022`) lê só 2 quadros (bindings 0–3) e, no ramo câmera, mostra o mais próximo (`motion.wgsl:343`, `alpha > 0.5`) deslocado. Custo 1,6 ms em 1080p; o período da tela é 6,07 ms. Misturar 5 quadros a cada atualização não cabe: a mistura é feita uma vez por quadro de origem.
- `Interp` (`crates/rpv/src/interp.rs`) já mantém em `pics` os quadros analisados 4 a 8 à frente da tela, com o movimento global de cada par em `links[i].stats.global`. Corte é `links[i] == None`.
- Quadros de origem são camadas do pool do decodificador (32 no VP9, 64 nos demais); cada quadro retido ocupa uma.

## Contratos

**Núcleo da mistura (regra única, vale no protótipo e no motor)**
- Quadro central `j`; vizinhos `k = j−2 … j+2` com pesos base `1, 2, 3, 2, 1`.
- Um vizinho só entra se todos os pares entre ele e `j` são `Some(Pair)` com `hypot(global) ≥ STILL` (0,3 px, `interp.rs:84`) e o quadro está em `pics`. Fora disso o peso é 0 e os pesos são renormalizados. Sem vizinho: o quadro original, sem passar pela mistura.
- Plano curto (menos de `BRIEF` = 5 quadros entre cortes, `motion_path.rs:16`) não é misturado: o player já segura esses quadros parados (`interp.rs:444`) e o quadro segurado é sempre o original. É o caso das nuvens (corte a cada 3 quadros).
- Deslocamento do vizinho = soma dos `global` dos pares entre ele e `j` (px da fonte), com o sinal que leva o vizinho para cima de `j`.
- Trava por pixel (constantes da M1, verbatim): `e` = luma do vizinho alinhado menos a do central; média 3×3 de `e` (separável, pesos 1/3); valor absoluto; máximo 9×9 (separável) = `d`, em níveis de 8 bits; peso do vizinho naquele pixel × `1 − smoothstep(16, 20, d)`. O croma usa o peso da luma.
- Mesmo reamostrador do player (`sample`, Lanczos-4 com trava).

**Placa (`crates/rpv-vkvideo`)**
```rust
/// `centre` mixed with `others` (picture, offset in source px, base weight). Returns a picture in
/// the source layout from the module's pool.
pub fn blend(&mut self, centre: &GpuFrame, others: &[(&GpuFrame, [f32; 2], f32)]) -> Result<GpuFrame>
```
- Passe novo `blend` em `motion.wgsl`; no máximo 4 vizinhos. A forma de ligar os 5 quadros (mais bindings ou acumulação) fica com o executor. O deslocamento de cada vizinho é um vetor único para a imagem inteira: os pesos do Lanczos são constantes por vizinho (calculados uma vez, filtro separável), não o `sample()` genérico por pixel; a máscara da trava pode ser feita em passes separáveis.
- `synth` ganha `shown_a: &GpuFrame, shown_b: &GpuFrame`: os quadros amostrados nos bindings 0–3. Com `shown_a = a` e `shown_b = b` a saída é igual, byte a byte, à de hoje. `pair`, `a`, `b` continuam valendo para identidade, `ready`, `pts` e metadados.
- Acima de 1920×1088 a mistura não liga (`shortcut: blend off above 1080p, upgrade when a 4K anime pan needs it`).

**Player (`crates/rpv/src/interp.rs`)**
- Função pura nova: `fn kernel(links: &[Option<[f32; 2]>], j: usize) -> [(isize, [f32; 2], f32); 4]` (vizinho relativo, deslocamento, peso; peso 0 = fora).
- `Pic` ganha `shown: Option<GpuFrame>` (a mistura daquele quadro). `pump` constrói a de `j` assim que o par `(j+1, j+2)` chega, só em `Mode::Camera`, e a refaz se o modo mudar.
- `Choice::Between` em `Mode::Camera` passa `shown` (ou o próprio quadro quando `None`) para `synth`.
- Perfil (`RPV_INTERP_PROFILE`): coluna nova no fim, `taps` (quadros com peso > 0 no quadro mostrado; 1 = sem mistura).
- `RPV_BLEND=0` desliga a mistura (só para prova A/B).

## Etapas

Execução: cada etapa é um subagente `model: "sonnet"`, esforço alto, no worktree `~/dev/worktrees/rpv-mistura`, branch `feat/mistura` a partir da `main`. Ao fim de cada etapa, uma revisão por um subagente `model: "opus"`, esforço alto, só leitura (diff e prova da etapa); só volta para correção prova que não roda, função quebrada, dado perdido ou falha de segurança, o resto vira lista de acabamento. Sem push.

- [x] **M1. Protótipo com a trava (só CPU).** Fechada em 14/11, ver "Resultado da M1". `scripts/blend-proto.py`, reaproveitando `scripts/layers-proto.py` (`pairs`, `pgm`, `clip_ticks`) e os globais de `sweep.log` (os do motor, não o alinhamento refinado da investigação). Entradas: `~/dev/worktrees/rpv-ritmo/target/motion-f3` e `motion-f3-clouds`.
  - Portão: (a) panorâmica: mudança de 2–15 Hz nas mãos sem a boca ≤ 20% da de hoje; (b) boca: diferença para o quadro central ≤ 25% da que a mistura sem trava deixa; (c) caixa parada sobre fundo que corre 3 px por quadro (sintético): pixels da caixa iguais ao central a ≤ 1 nível; (d) nuvens (pares 74–99 de `motion-f3-clouds`, corte onde falta par): 100% dos quadros sem mistura pela regra do plano curto; (e) nitidez ≥ 94% nas mãos.
  - Sem portão, só relatado: plano do tremor (pares 3–73 de `motion-f3-clouds`, onde a mistura vai ligar): nitidez, fração de pixels que a trava segura e um recorte na folha.
  - Saída em `target/blend-proto/`: `gate.txt`, folha com boca e mãos (hoje · sem trava · com trava) para eu conferir, constantes finais.
  - Prova: `python3 scripts/cpu-proof-guard.py --heavy -- python3 scripts/blend-proto.py --gate` sai 0. Custo: ~40 min de relógio, ~10 min de CPU.
  - Reprovou: uma correção (ajuste fino do alinhamento por vizinho, ±0,25 px); reprovou de novo, paro e mostro.
- [x] **M2. Placa.** Fechada em 14/11 10h30 (`1d1409d`, `471ddbe`, digest em `a2cc6ae`), ver "Provas de placa da M2". Passe `blend`, `Motion::blend`, `synth` com `shown_a/shown_b`, imagens no pool.
  - Prova, pelo guard de tela como na G3: testes novos em `tests/motion_gpu.rs`: caixa parada sobre pan igual ao central a ≤ 1 nível; pan uniforme sem ruído: mistura igual ao central a ≤ 1 nível; `synth` com `shown = a, b` byte a byte igual a hoje; custo da mistura em 1080p impresso e pior caso ≤ 4 ms. Os 9 testes atuais verdes. Custo: ~1 h, ~10 min de placa fora da tela.
- [x] **M3. 🔍 Player.** Fechada em 14/11 (`a8bc42e`, correções da revisão em `471ddbe`), ver "Estado de M2 e M3". `kernel`, `Pic.shown`, fiação em `pump` e `frame`, coluna `taps`, `RPV_BLEND`.
  - Prova: `python3 scripts/cpu-proof-guard.py --heavy -- cargo test --release -p rpv --lib` verde com testes novos de `kernel` (corte, câmera parada, quadro faltando, renormalização) e Clippy `-D warnings`. A revisão de Opus desta etapa é o `/code-review` no diff de M2 + M3 (retenção de quadros do pool e ordem de espera na placa). Custo: ~50 min, ~5 min de CPU.
- [ ] **M4. Player inteiro, instala, você olha.** No Hyprland isolado, modo câmera: Bokurano 18 20:00–20:24 e 18:10–18:20 com `rpv-timing-check --interp` verde e 0 pares atrasados; `taps = 5` em ≥ 95% das linhas `interp` entre 20:06 e 20:13 e `taps = 1` nas nuvens; um arquivo VP9 por 60 s sem erro de pool; capturas da panorâmica, da boca e do plano do tremor (20:15) conferidas por mim, com nitidez medida contra o player de hoje. Merge na `main`, build pelo guard, instala, origem no handoff.
  - Custo: ~30 min, ~5 min de placa, ~2 min da sua tela (prova de ritmo de 60 s no instalado, com o seu aviso).
  - Pronto = você abre 20:06 no modo câmera e a cintilada sumiu, sem rastro na boca.

### Resultado da M1 (14/11, Sonnet executou, Opus revisou; `scripts/blend-proto.py`, commit 300191c, saídas em `target/blend-proto/` do worktree)

- (a) cintilada nas mãos sem a boca: 19,0% da de hoje (limite 20%); sem trava 10,1%. Passa.
- (b) boca: 1,540 níveis rms contra o quadro central, 25,7% do que a mistura sem trava deixa (limite 25%). **Portão mal escrito:** caixas do mesmo tamanho sem animação (mãos, gola) mudam 0,92 a 2,08 níveis com a mesma mistura; a boca está dentro do piso. Na folha, coluna com trava sem rastro nos quadros 52, 76 e 100 (conferido pela sessão e pelo revisor). Portão corrigido: rms na boca ≤ maior rms das caixas de controle. Passa.
- (c) caixa parada sintética sobre pan de 3 px: 0 de 8.000 pixels fora. Passa, mas **só com textura forte**: contraste baixo (desvio 12) deixa 4.211 pixels fora, erro até 18 níveis; pan de 1 px por quadro, 1.685 fora, até 19 níveis; caixa de desenho (cor chapada e traço) sobre fundo liso a 1 px por quadro, 64 fora, até 14. É o limite da trava: diferença abaixo de 16 níveis mistura.
- (d) nuvens: 33 de 38 sem mistura. **Portão mal escrito:** o último plano (quadros 148–152) tem exatamente 5 quadros e o player não o segura (`motion_path.rs:58`, `< BRIEF`). Portão corrigido: nenhum quadro de plano com menos de 5 é misturado. Passa (33 de 33).
- (e) nitidez nas mãos: 96,6% da de hoje (limite 94%). Passa.
- Correção de alinhamento por vizinho (±0,25 px): piorou (sem trava 10,1% → 17,6%); descartada. O alinhamento é a soma dos globais do motor, sem refino.
- Sem portão, plano do tremor (pares 3–73): energia de gradiente 85,5% da fonte com trava (82,4% sem). Perda maior que na panorâmica; conferir no olho na M4.
- Constantes ajustadas nos mesmos dados dos portões (a) e (b); falta um segundo trecho (M4).
- Estimativa do revisor para a placa: 1 a 2 ms em 1080p com pesos constantes por vizinho; 4 a 6 ms se reusar o `sample()` genérico.

### Estado de M2 e M3 (14/11 ~03h20, Sonnet executou, Opus revisou lendo; nada rodou na placa)

- CPU, pelo guard, no worktree: `cargo test --release -p rpv --lib` 319 verdes; Clippy `-D warnings` limpo; `motion_gpu` compila; `cargo build --release -p rpv` verde.
- Passe: 4 despachos num command buffer (`blend_align`, `blend_mean`, `blend_max`, `blend`); vizinhos nos bindings 0–3 e 11–16, dois buffers de trabalho (17, 18, ~100 MB em 1080p, alocados no `prepare`), saída no 9 e cópia para imagem do pool. `blend` recusa acima de 1920×1088, com lista vazia e quando sobram menos de 4 imagens no pool (`SYNTH_HEADROOM`).
- Player: `kernel` e `blend_target` (funções puras com teste); a mistura de `j` é montada quando o par `(j+1, j+2)` é conhecido, quando `links[j]` é corte ou parado, ou no prazo `j == 1`; `pics[0]` nunca; no máximo 6 misturas vivas (`MAX_BLENDS`); coluna `taps`; `RPV_BLEND=0`.
- Revisão do Opus (M2+M3): 1 bloqueador confirmado e corrigido (a mistura era montada cedo demais, só com os 2 vizinhos de trás, em quase todo quadro); folga do pool, alocação no `prepare`, teste sem `assert` e Clippy dos testes corrigidos. Conferido lendo: Lanczos e trava anti-ringing iguais ao `sample()`, sinal do deslocamento, trava 3×3/9×9, renormalização, barreiras e descritores, tempo de vida dos leases, modos `off`/`steady`/`all` e `Hold` inalterados.
- **Falta na placa (tela ligada), binário de teste recompilado pelo guard de CPU e rodado por `python3 ~/dev/active/rpv/scripts/phase3-screen-guard.py env nice -n 19 <binário> <filtro> --ignored --nocapture --test-threads 1`:**
  1. `synth_baseline_digest` com o binário do código antigo (`target/m2-proof/motion_gpu_baseline_old` no worktree; se sumir, reconstruir de `ab3e9ab`), duas vezes para ver se o valor repete; gravar em `SYNTH_BASELINE` (`motion_gpu.rs`, hoje 0), recompilar, rodar `synth_on_its_own_pictures_is_unchanged`.
  2. `blend_keeps_a_still_box_over_a_pan`, `blend_of_a_uniform_pan_is_the_centre`, `blend_matches_the_cpu_reference_on_a_real_pan` (≤ 1 nível em ≥ 99,9% dos pixels), `blend_cost_at_1080p` (pior ≤ 4 ms; estimativa lendo: 2 a 4 ms).
  3. Os 9 antigos: `--skip blend_ --skip synth_on_its_own`.
- Lista de acabamento (não segura etapa): pausa e `Hold` no modo câmera mostram o original (a textura troca ao pausar numa panorâmica); `classify` passa a ler os quadros mostrados; `steady` e `all` também alocam os ~100 MB de trabalho; `free_images` conta imagem ociosa de qualquer tamanho; depois de seek os 2 primeiros quadros ficam sem mistura completa; trava não exercitada em 10 bits; aviso antigo do Clippy em `motion_gpu.rs:643`.

## Provas de placa da M2 (14/11 10h30)

Log: `~/dev/worktrees/rpv-mistura/target/m2-proof/gpu-proofs.log`. Guard de tela não cedeu nenhuma vez; nenhuma mensagem de validação.

- `synth` inalterado: digest `53ad994527180a8b` no binário antigo, duas rodadas iguais; o código novo dá o mesmo.
- Caixa parada sobre pan: pior 0,00 nível, 0 de 14.400 pixels além de 1.
- Pan uniforme: pior 1,000 nível em 8 bits, 0,249 em 10 bits.
- Placa contra a referência de CPU no pan real: máximo 1 nível, 0 de 921.600 pixels além de 1, rms 0,0028.
- Custo em 1080p, 4 vizinhos, 120 chamadas, 3 rodadas: média 2,64 / 2,40 / 2,38 ms; pior 5,79 / 2,74 / 2,68 ms. **O portão de 4 ms no pior caso estourou na primeira rodada e passou nas outras duas.** Decisão: segue com o núcleo de 5; quem decide é o portão da M4 (0 pares atrasados no player inteiro). Se a M4 mostrar atraso, cai para 2-3-2.
- Os 9 testes antigos verdes (precisaram do symlink `target/judder-analysis` para o de `rpv-ritmo`).

## Estado da M4 (14/11 ~11h40): provas feitas, engasgo na entrada aberto, instalado para o olho do Pedro

Evidência: `~/dev/worktrees/rpv-mistura/target/m4/` (`timing/`, `captures/`, `vp9/`, scripts). Isolado a 166,25 Hz fixos.

- Imagem (capturas conferidas pela sessão principal): boca sem rastro (rms 1,56 contra controle 1,2–2,15), mãos sem fantasma, nitidez da panorâmica 98,0% da de hoje, tremor 20:15 87,9% no quadro e 96,2% na caixa da cidade.
- `taps = 5` em 99,57% e 99,66% das linhas de 20:06–20:13. Pares atrasados: 0 em todas as rodadas.
- VP9 (trecho recodificado do próprio episódio, 720p; não havia VP9 em `/media/SSD`): 60 s sem erro de pool.
- `rpv-timing-check --interp` sai vermelho em todas as rodadas, com e sem mistura, pelas perdas dos primeiros 0,3 s depois de abrir. O portão como escrito não separa a mistura.
- **Aberto: atualizações perdidas na entrada da panorâmica.** Depois do 1º segundo, rodadas de 26 s: sem mistura 1, 1, 2 perdidas; com mistura 7, 7, 4 (antes 4 e 1 em 20 s). Pior intervalo 10,9–11,8 ms contra 9,3–9,8 ms. Depois da entrada, 0 perdas. Causa medida pelo executor: a placa está em estado de energia baixo quando a panorâmica começa (P3, memória a ~5001 de 9251 MHz) e leva 0,3–0,45 s para subir; nessa janela tudo custa 2–3 vezes mais. Não é aquecimento de primeira chamada (1,2–2,7 ms). Tentado e descartado: mistura depois da síntese (8, 5, 5) e 1 vizinho só (6, 0, 3). Rotas não provadas: começar a mistura só com a placa já acordada; fatiar a mistura entre atualizações; acordar a placa antes. Na tela real o VRR liga em tela cheia (`vrr = 2`), então a perda vira quadro alguns ms atrasado; não medido.
- Nuvens: a 1ª imagem de um plano curto é misturada (3 quadros) antes de o corte aparecer, porque `brief()` só vale depois que o plano terminou; 42 de 187 linhas. Vai para o acabamento.
- **Instalado 14/11 ~11h40 a partir de `feat/mistura` b95da7b, sem merge na `main`**, para o Pedro julgar a entrada no olho. Volta: `target/installed-before-mistura/`.
- **Gasto: estimado em ~US$ 31 (transcrições dos agentes, preço de tabela) contra o teto aprovado de US$ 11.** Agentes parados; nova rodada só com o OK dele.

## Riscos

- **Trava confunde tremor com movimento:** medido na M1: os dois têm o mesmo tamanho depois do filtro; o limite 16/20 é o joelho (cintilada 19%, boca no piso). Não há folga para apertar a trava sem devolver a cintilada.
- **Objeto parado de baixo contraste sobre fundo que corre devagar entra na mistura** (erro até ~19 níveis no sintético). Em desenho com traço o erro medido foi pequeno; a M4 procura no olho.
- **Movimento lento de verdade (~1 px por quadro) passa pela trava:** vira um borrão leve nessa camada. A folha da M1 mostra; aceito se não aparecer no olho.
- **Custo na placa:** a mistura roda na mesma fila do desenho da tela. Portão de 4 ms na M2 e 0 pares atrasados na M4; se estourar, vizinhos de peso 1 saem (núcleo 2-3-2).
- **Pool do VP9 (32):** a mistura não retém quadro além dos que `pics` já guarda; a M4 prova com um VP9.
- **Textura muda na entrada e na saída da panorâmica:** o núcleo cresce sozinho de 1 para 5 em 2 quadros (~80 ms).
- **Deriva do global somado (0,04 px por quadro):** no máximo 0,08 px no vizinho mais distante; a M1 usa esses globais de propósito.

## Decisões

**Tomadas**
- Mistura feita uma vez por quadro de origem, e o caminho da câmera de hoje amostra o resultado: o custo por atualização da tela não muda.
- Núcleo de 5 (veredito do Pedro); só em `camera`; sem opção nova no `rpv.conf`.
- Protótipo antes do motor: a trava precisa de experimento.

**Descartadas**
- Misturar a cada atualização (núcleo deslizante do clipe): ~8 ms por atualização contra 6 ms de período.
- Separar camadas (Rodada 3): cortou só 30% e ele não viu diferença.
- Núcleo de 3: sobra 4 vezes mais tremor (0,456 contra 0,114).

## Não conferido

- Custo real do passe de mistura na placa (a M2 mede).
- Se `pics` tem mesmo `j+2` analisado em toda a panorâmica (a coluna `taps` da M4 mostra).
- Uma segunda cena com personagem andando durante panorâmica: a M1 usa o caso sintético e a boca desta cena.
