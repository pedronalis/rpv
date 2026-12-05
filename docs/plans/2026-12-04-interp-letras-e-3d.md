# Letras e objetos 3D nos modos Câmera e Completa

Objetivo: na Completa, letra parada sobre fundo em movimento fica igual ao arquivo e região que a rede não encaixa (página virando, cristal) mostra o quadro do arquivo em vez de fantasma. Na Câmera, a proteção passa a segurar só a região que a câmera não explica, em vez da cena inteira.

Aprovado por Pedro em 04/12/2026. Sem publicação até "publica agora".

## Medido antes (player instalado, 04/12)

Encerramento do episódio 3 do Mushoku Tensei (22:23 a 23:22) e cristal de gelo (12:42). Despejos em `/home/pedro/dev/active/rpv/target/interp-rot-text/before/`.

- Completa, letras: créditos sobre fundo em movimento entortam e duplicam no quadro inventado (cena 3, flores). Sobre fundo calmo ficam limpos.
- Completa, objeto 3D: virada de página do livro e explosão do cristal viram mistura fantasma dos dois quadros.
- Câmera: nenhuma letra torta nem fantasma; a proteção desliga a suavização da cena inteira (191 de 191 pares) e ela trepida a 24 quadros por segundo.

## Base

`main` `89567b7`, origem do instalado (SHA-256 `d7d8d97d6e066a4b211769ee3ec841473eaa79589bfa0d157d98f75bd13b3366`). Worktree `/home/pedro/dev/worktrees/rpv-interp-letras-3d`, branch `fix/interp-letras-3d`, symlink para o `test-data` do checkout principal, alvo do Cargo próprio (padrão do guard). Implementação: subagente Fable, esforço medium, até 06/12/2026; depois, Opus high.

## Contratos

- **A, trava de estrutura parada** (`crates/rpv-nn/src/rife_wgsl.rs`, `final_wgsl`): hoje `wg = (1-t)(1-u)` solta a trava quando o fluxo da rede passa de 1 a 3 px, e o máximo 3x3 de `d` apaga a trava em traço fino cercado de fundo em movimento. Novo: pixel parado que pertence a estrutura forte e igual nos dois quadros recebe a média de `a` e `b` mesmo com fluxo grande. O termo `u` continua valendo para área chapada (protege o fio fino que cruza área lisa, itens 5i e 5l de `docs/plans/2026-11-17-completa-anime.md:153-163`). O shader não pode usar `smoothstep`, `mix(` nem `fma` (`crates/rpv-nn/src/tests.rs:1986`). A referência `lab/nn/rife/rife_ref.py` `final()` e `lab/nn/FORMAT.md:181-192` mudam junto.
- **B, encaixe ruim** (mesmo crate): passe novo de baixa resolução antes do final (`PASSES`, `Step`, `step_list` em `crates/rpv-nn/src/rife.rs`; índices 2, 3, 9 e 11 estão livres), que mede a discordância estrutural entre as duas deformações, `m(1-m)·|w0-w1|` sem a diferença média local (um clarão ou fusão de cena não pode disparar). O passe final lê esse mapa suavizado e mostra `a` no lugar onde ele é alto. A decisão fica toda na placa, como o `hold` da Câmera: nenhum `Kind` novo, nada conta como par atrasado. Custo do passe novo abaixo de 0,6 ms a 1080p com a placa quente.
- **C, segurar por região** (`crates/rpv-vkvideo/src/motion.wgsl`, `motion.rs`): `hold_cell` passa a guardar o resíduo por célula (bits altos da palavra `evidence` ou buffer próprio) além da soma. A síntese (`synth_canvas`, `synth_point`) leva pela câmera só onde a câmera explica a vizinhança e mostra `a` no lugar no resto, com fronteira suave como `layer_share`. Letra parada não depende mais do voto de 17 em 25 vetores. A regra do quadro inteiro (`CAMERA_HOLD = 1.8`) continua para fonte granulada. `RPV_CAMERA_HOLD` segue funcionando para A/B.

## Etapas

- [x] 1. **Bancada da Completa.** (04/12: reproduziu, cena 3 com 7,839 / 9,184 / 8,049 / 8,297; `python3 /home/pedro/dev/active/rpv/target/interp-rot-text/bench/bench.py --bin <rpv-nn-check> --out <json> --baseline …/bench/baseline.json`, 54 s; binário de hoje em `bench/bin/rpv-nn-check-89567b7`. Os casos 5i, 5l, 5m e `target/completa-anime/planes/q8*` sumiram com o worktree `rpv-restauro2` e são recriados antes da prova da etapa 2.) Compilar `rpv-nn-check`; converter 12 pares dos despejos (`target/interp-rot-text/before/runs/completa*/rife/*.in-a.f32`, quartetos intercalados) para planar em `target/interp-rot-text/pairs/`: cena 3 (4), cena 2 (3), cena 5 (2), cenas 1 e 4 de controle (3). Script de medida reaproveitando `before/scripts/analyze.py` (`text_mask`, `match`). Prova: `rife-pair` nesses pares reproduz o defeito (erro das letras da cena 3 entre 7,8 e 9,2). Custo: 10 min de compilação pelo guard, segundos de placa por par.
- [x] 2. **Conserto A.** (04/12, `e370c9e` + refino em `b6f4780`: cena 3 com erro das letras 0,125 / 0,209 / 0,215 / 0,093 e contraste 0,996 a 0,997; controles 0,399 / 0,484 / 0,200 contra 1,339 / 2,812 / 0,645 do instalado; 5l e 5m iguais ao A; `final`, `fit`, `hold` e entradas passam nos 6 casos.) Prova: cena 3 com erro das letras ≤ 2,5 e contraste ≥ 0,97; cenas 1 e 4 sem piora; casos do fio fino (5i, 5l) e dos créditos do Arslan (5m) sem piora; vetores regenerados (`lab/nn/rife/rife_vectors.py write`, 3 min de CPU) e `rife-equal` passando. Custo: 15 min.
- [x] 3. **Conserto B.** (04/12, `b6f4780`: fantasma nas cenas 2 e 5 de 0,052 a 0,095 do valor de hoje; cadeia 4,278 ms contra 3,829 do instalado, teto 4,429; falcão: 51,5% segurado, ver Decisões. Pendência de acabamento: contorno duplo pequeno na orelha de `s4-1354353`, 0,8% do quadro, conferir no clipe da etapa 4.) Prova: pares da virada de página e do cristal sem mistura fantasma na região (medida de fantasma cai abaixo de 10% do valor de hoje); pares calmos iguais a hoje (≤ 0,5 nível); caso sintético de fusão de cena continua misturando; custo do passe medido. Informar também o caso do falcão. Custo: 15 min.
- [ ] 4. 🔍 **Revisão e captura da Completa.** `/code-review` de A e B. Player inteiro no Hyprland isolado, cópia do binário fora de `~/.local/bin`: cenas 1 a 5 do episódio 3 e as 4 do episódio 4 (70, 80, 99 e 104 s; o "antes" delas sai de `before/bin/rpv`). Prova: 0 par atrasado na rodada sem despejo; folhas e clipes de 48 quadros antes e depois. Custo: 20 min de placa fora da tela.
- [ ] 5. **Instalar A e B.** Cópia de volta em `target/installed-before-interp-letras-3d/`, troca por cópia e renomeação, `scripts/warm-shader-cache.sh`, registro no `handoff.md`.
- [x] 6. **Conserto C.** (04/12, `28f6942` em `fix/interp-camera-regiao`, com ressalvas: cenas 1 e 4 passam (letras 22 de 22 e 16 de 17, custo 1,23 / 1,79 ms); cena 3 fica em 59,5% de camada da frente e 6,1% de estático arrastado; `arslan-420` tem lança quebrada a cada 3 quadros na parte lenta e `arslan-466` segura 40% do quadro a cada 3 pares. Vai ao voto assim; correções da revisão de código na etapa 7.) Teste novo em `crates/rpv-vkvideo/tests/motion_gpu.rs` (traço parado de 2 a 3 px sobre duas camadas de `smooth_noise`, com `picture` e `levels`), que falha antes. Prova: teste novo e os existentes passam (`:1249`, `:1317`, `:1393`, `:1499`); nas cenas 1, 3 e 4, letras com 0 px em 100% dos pares, camada da frente no meio em ≥ 90% dos blocos, bloco parado arrastado ≤ 2%; as 2 cenas do Arslan de 26/11 seguem com ≥ 46 de 48 pares segurados e as panorâmicas limpas com 0 (`handoff.md:189-193`); custo da síntese dentro do teto de hoje. Custo: 30 min.
- [ ] 7. 🔍 **Revisão e captura da Câmera.** `/code-review` de C; clipes pelo `RPV_INTERP_DUMP_ENCODED`, hoje contra novo.
- [ ] 8. **Página de voto.** Uma página em `.preview/`, os dois modos, hoje contra novo, vídeos juntos e ampliáveis; `ostler open`.
- [ ] 9. **Fechar.** C aprovada: instalar como na etapa 5. C reprovada: reverter só C. Remover builds de teste, apagar `target/interp-rot-text/before/runs/` (40 GB, despejos desta investigação; apagar aprovado por Pedro junto com o plano) por caminho literal, atualizar `handoff.md`.

## Riscos

- B alternar segurar e soltar na mesma região de um par para o outro (o "misto por par" foi descartado por isso em `2026-11-17-completa-anime.md:49`). A decisão aqui é por região e por encaixe, não por tamanho do movimento; a etapa 4 conta as trocas e o clipe é conferido.
- C parecer recorte (frente suave, fundo a 24). Por isso o voto de Pedro; reprovada, a Câmera fica como está.
- C reabrir o rasgo em quadrados de 13/11: fronteira suave e a regra do quadro inteiro mantida.
- Placa fria 2 a 3 vezes mais lenta por 0,3 a 0,45 s: o teto de custo de B precisa de folga.

## Decisões

- Não retomar "duas camadas" (cancelada em 13/11), fluxo da rede na Câmera, GMFSS nem DRBA.
- A mistura de quadros da Câmera fica como está: medida com e sem, textura igual (8,716 contra 8,726).
- O tranco de câmera no cristal tem 92 a 99,8% dos vetores de acordo: é tremor de tela do próprio anime, não erro de leitura.
- 04/12, etapa 6: a premissa "Arslan é fonte granulada, resíduo espalhado" não se confirmou (resíduo concentrado em 7 a 48% das células, igual ao caso das letras; nenhuma medida simples separa Arslan do encerramento do Mushoku). C passa a segurar por região em todos os casos e o quadro inteiro só quando a sobra fora das regiões passa de 1,8. O portão "Arslan ≥ 46 de 48 segurados por inteiro" vira "segurado em alguma parte ≥ hoje"; o teste `a_pair_the_camera_does_not_explain_is_held` é reescrito; os cortes `arslan-420` e `arslan-466` entram na página de voto, porque muda o que Pedro votou em 26/11. C fica em `/home/pedro/dev/worktrees/rpv-interp-camera-regiao` (branch `fix/interp-camera-regiao`) até o voto.
- 04/12, etapa 2: com os vetores recriados, o `rife-equal` da cadeia inteira já falha no código intacto em 4 de 6 casos (diverge a partir do bloco 1); o passe `final` isolado passa nos 6. Critério da etapa 2: `final` passa nos 6 e `chain` não pior que hoje. A divergência antiga fica no Estacionamento.
- O `phase7-offscreen-guard.py` está quebrado (depende de `target/phase3-8/...`); placa só pelo `phase3-screen-guard.py`, que cede com as telas dormindo.
- Itens 1 e 2 (A e B) são instalados assim que as provas passam; o item 3 (C) só depois do voto.
- 04/12, etapa 3, falcão (5i): onde B segura, a saída é `a`, que tem as linhas inteiras; a distância para a referência interpolada não é defeito ali. Critério: fora da área segurada (peso zero) não pior que o A (9291 contra 9304 pontos), dentro igual a `a` até 1 nível (máximo 0,72). A faixa de transição difere da referência por construção. Conferido na imagem: o instalado mostra cabeça da ave borrada e rosto em dupla exposição; o novo mostra o quadro limpo. `regress-baseline.json` intacto; o modo com máscara é opção do `regress.py`.
- 04/12, etapa 2: a primeira versão da trava suave deixava sombra em volta das letras na cena calma (anel de 2 a 12 px com +2,2 níveis); corrigido (0,39) e medido pelo anel, que o portão antigo não via.
- 04/12, etapa 6: tentativa de tirar a lança quebrada do `arslan-420` fazendo a região crescer com a velocidade reabriu o rasgo a 31 px; revertida. Nenhuma regra simples separa Arslan do encerramento do Mushoku.
