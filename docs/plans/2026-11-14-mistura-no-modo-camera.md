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
- Trava por pixel: `d` = diferença absoluta entre o vizinho alinhado e o central, ambos em luma passada por um filtro de ~5 px; peso do vizinho naquele pixel × `1 − smoothstep(T0, T1, d)`. `T0`, `T1` e o filtro saem da M1 e entram aqui verbatim. O croma usa o peso da luma.
- Mesmo reamostrador do player (`sample`, Lanczos-4 com trava).

**Placa (`crates/rpv-vkvideo`)**
```rust
/// `centre` mixed with `others` (picture, offset in source px, base weight). Returns a picture in
/// the source layout from the module's pool.
pub fn blend(&mut self, centre: &GpuFrame, others: &[(&GpuFrame, [f32; 2], f32)]) -> Result<GpuFrame>
```
- Passe novo `blend` em `motion.wgsl`; no máximo 4 vizinhos. A forma de ligar os 5 quadros (mais bindings ou acumulação) fica com o executor.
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

- [ ] **M1. Protótipo com a trava (só CPU).** `scripts/blend-proto.py`, reaproveitando `scripts/layers-proto.py` (`pairs`, `pgm`, `clip_ticks`) e os globais de `sweep.log` (os do motor, não o alinhamento refinado da investigação). Entradas: `~/dev/worktrees/rpv-ritmo/target/motion-f3` e `motion-f3-clouds`.
  - Portão: (a) panorâmica: mudança de 2–15 Hz nas mãos sem a boca ≤ 20% da de hoje; (b) boca: diferença para o quadro central ≤ 25% da que a mistura sem trava deixa; (c) caixa parada sobre fundo que corre 3 px por quadro (sintético): pixels da caixa iguais ao central a ≤ 1 nível; (d) nuvens (pares 74–99 de `motion-f3-clouds`, corte onde falta par): 100% dos quadros sem mistura pela regra do plano curto; (e) nitidez ≥ 94% nas mãos.
  - Sem portão, só relatado: plano do tremor (pares 3–73 de `motion-f3-clouds`, onde a mistura vai ligar): nitidez, fração de pixels que a trava segura e um recorte na folha.
  - Saída em `target/blend-proto/`: `gate.txt`, folha com boca e mãos (hoje · sem trava · com trava) para eu conferir, constantes finais.
  - Prova: `python3 scripts/cpu-proof-guard.py --heavy -- python3 scripts/blend-proto.py --gate` sai 0. Custo: ~40 min de relógio, ~10 min de CPU.
  - Reprovou: uma correção (ajuste fino do alinhamento por vizinho, ±0,25 px); reprovou de novo, paro e mostro.
- [ ] **M2. Placa.** Passe `blend`, `Motion::blend`, `synth` com `shown_a/shown_b`, imagens no pool.
  - Prova, pelo guard de tela como na G3: testes novos em `tests/motion_gpu.rs`: caixa parada sobre pan igual ao central a ≤ 1 nível; pan uniforme sem ruído: mistura igual ao central a ≤ 1 nível; `synth` com `shown = a, b` byte a byte igual a hoje; custo da mistura em 1080p impresso e pior caso ≤ 4 ms. Os 9 testes atuais verdes. Custo: ~1 h, ~10 min de placa fora da tela.
- [ ] **M3. 🔍 Player.** `kernel`, `Pic.shown`, fiação em `pump` e `frame`, coluna `taps`, `RPV_BLEND`.
  - Prova: `python3 scripts/cpu-proof-guard.py --heavy -- cargo test --release -p rpv --lib` verde com testes novos de `kernel` (corte, câmera parada, quadro faltando, renormalização) e Clippy `-D warnings`. A revisão de Opus desta etapa é o `/code-review` no diff de M2 + M3 (retenção de quadros do pool e ordem de espera na placa). Custo: ~50 min, ~5 min de CPU.
- [ ] **M4. Player inteiro, instala, você olha.** No Hyprland isolado, modo câmera: Bokurano 18 20:00–20:24 e 18:10–18:20 com `rpv-timing-check --interp` verde e 0 pares atrasados; `taps = 5` em ≥ 95% das linhas `interp` entre 20:06 e 20:13 e `taps = 1` nas nuvens; um arquivo VP9 por 60 s sem erro de pool; capturas da panorâmica e da boca conferidas por mim. Merge na `main`, build pelo guard, instala, origem no handoff.
  - Custo: ~30 min, ~5 min de placa, ~2 min da sua tela (prova de ritmo de 60 s no instalado, com o seu aviso).
  - Pronto = você abre 20:06 no modo câmera e a cintilada sumiu, sem rastro na boca.

## Riscos

- **Trava confunde tremor com movimento:** a borda que treme 0,5 px e a boca que abre diferem no filtro de 5 px (estimativa: ≤ 24 níveis contra ≥ 80). A M1 mede; é o portão que decide o plano.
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
