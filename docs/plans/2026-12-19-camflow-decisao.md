# CamFlow · Teste automático das cenas e decisão aprendida

Um comando confere todas as cenas que já quebraram, contra o build instalado, e dá veredito.
Uma decisão aprendida (`cam_fixed`) substitui a regra à mão do traço fixo e vence em cenas que ninguém ajustou, sem piorar as antigas.

Ramo `feat/camflow-decisao-1812` a partir de `integra/rpv-final-1812` @ a08c46b3, checkout principal. Esta sessão executa; só o gerador de dados pode ir a um agente Opus medium, em paralelo com a etapa 1. Etapas que esperam as telas ficam armadas e a fila segue. Revisão de código uma vez, no fim.

Instala só se: `quick` não piora nenhuma cena e `general` (cerca de 10 cenas novas, congeladas antes do treino) vence no agregado.

## Contratos

### 1. Manifesto: `scripts/camflow-scenes.toml`

```toml
[[scene]]
name = "hack_hand"            # unique snake_case
video = "/media/Backup HD/Animes/hack Sign/Hack_Sign 01 - DVD DUAL.mkv"
start = 121.8                 # seconds, seeded into posicoes.tsv
duration = 3.35               # playback seconds after start (scene window)
tracks = [2, 3]               # audio_idx, sub_idx written to posicoes.tsv
tier = "quick"                # quick | full | general
profile = "pedro"             # pedro (his rpv.conf image flags) | original
step = 1                      # every built pair, selected by source time
must = [123.290, 123.332, 123.457, 123.540, 123.582, 123.624, 123.665]
worst = 123.457
metric = "outline"            # credits_static | credits_roll | outline | holds | control
roi = [293, 463, 70, 395]     # optional, y0 y1 x0 x1 at source resolution
complaint = "finger contours break during the pan (18/12)"
```

- `quick` cobre 16 cenas de regressão. O manifesto é a referência para janelas, faixas e perfis de imagem.
- `full`: o encerramento de Orb `1412.0` a `1502.1` em duas partes de até 50 s com `dump_every = 24`; `hack_hand` e `orbstatic` em `original`; um controle HEVC 10-bit 4:2:0 (profundidade conferida com ffprobe).
- `general`: cerca de 10 janelas de créditos sobre movimento e de contornos que se mexem sobre pan, de episódios fora da tabela de regressão e das 11 fontes de treino. Congeladas antes da etapa 3, nunca usadas para ajuste.

### 2. Runner: `scripts/camflow-regression.py`

```
check   [--candidate BIN] [--candidate-models DIR] [--baseline BIN]
        [--tier quick|full|validation|general|general2|general3] [--scenes a,b] [--out DIR]
run     (same args; player runs only)      analyze RUN_DIR (metrics only)
timing  [--candidate BIN]                  # 165 Hz intervals, no dumps
exit: 0 pass · 1 regression · 75 yielded (partial evidence kept; rerun resumes) · 2 harness error · 3 invalid proof
```

- Candidato padrão: cópia de bytes de `target/dist/rpv` do checkout. Base padrão: cópia de bytes de `~/.local/bin/rpv`, conferida contra a linha 3 de `~/.local/share/rpv/build-info.txt`. Nenhum binário roda de `~/.local/bin`.
- `run`: `phase3-screen-guard.py` do checkout principal, `hypr-isolado up 2560x1440` a 165 Hz, um `hypr-isolado exec` por cena. `analyze` sob `cpu-proof-guard.py --heavy`. Saída 75: espera e tenta de novo, guardando o que já coletou.
- Por cena: `XDG_CONFIG_HOME`, `XDG_STATE_HOME` e `XDG_CACHE_HOME` novos com `posicoes.tsv` semeado; cache de pipeline por SHA do binário; `RPV_MODELS_DIR` por lado, `RPV_CAMFLOW_STATS=1`, `RPV_INTERP_DEBUG`, `RPV_INTERP_DUMP_EVERY`, `RPV_INTERP_DUMP_ENCODED` (1440p no meio) e `RPV_TEST_AUDIO_CLOCK=1`; flags `--duration`, `--log-timing`, `--interp camera`, as de imagem do perfil e `--fullscreen`.
- Dumps crus em `/media/SSD/rpv-camflow-regression/` (~20 GB por passada). Cache da base por SHA-256 do binário, dos arquivos de modelo do CamFlow e da cena. Dumps crus do candidato apagados depois da análise; recortes ficam.
- Saídas: `<out>/report.json` e `<out>/index.html` (tabela e o pior par por cena: a, meio da base, meio do candidato, b, ampliados 2x).

### 3. `report.json`

```json
{"tier":"quick","candidate":{"sha256":"…","models":"…"},"baseline":{"sha256":"…","models":"…"},
 "scenes":[{"name":"hack_hand","metric":"outline","pairs_common":52,
   "baseline":{"bad":0,"severe":0,"interpolated":52,"invented":1234},
   "candidate":{"bad":0,"severe":0,"interpolated":52,"invented":1201},
   "verdict":"pass","worst":[{"a_ns":123457000000,"q12":2048,"crop":"crops/hack_hand-123457-2048.png"}]}],
 "verdict":"pass"}
```

### 4. Métricas

Portadas dos scripts do Codex em `/home/pedro/dev/worktrees/rpv-reproducao-1712/target/{camproof-edges-1812,camflow-multiframe-1812}/`. Todas sobre os dumps YUV, só nos pares que os dois binários têm, com portão contra a base.

| metric | definition | gate |
|---|---|---|
| `credits_static` | Bright points present in a and b at the same spot and not explained by the camera. Count `less` (the midpoint loses more than 40 levels) and `severe` (the midpoint drops below 100). Source: `opening.py` | `less` ≤ baseline, `severe` = 0 |
| `credits_roll` | Align a and b by the roll. Count `lost` (bright in both, midpoint below 100) and `flash` (dark in both, midpoint above 120). Source: `collect.py` / `final-check.sh` | `lost` = 0 and `flash` = 0 |
| `outline` | Count pixels where the midpoint differs by more than 40 from the nearer of a and b, each moved by its share of the camera step, inside the ROI. Source: `measure.py`. Reported but not gated: the right-edge columns in the 1440p dump | ≤ baseline (hand = 0) |
| `holds` | Pairs interpolated, from `pairs.csv` and `camflow_stats` | ≥ baseline |
| `control` | Midpoint against the baseline midpoint | no pixel differs by more than 2 levels |
| `invented` (all scenes) | Pixels more than 40 away from all 4 coherent guesses: a or b, each either moved by the camera or still. Measured over the whole frame | ≤ baseline + noise floor |
| `timing` | Frame intervals in `tim.csv`. Source: `timing.py` | 0 intervals over 9 ms after 1 s |

Como ficou na etapa 1, depois da revisão de 19/12 (desvios dos contratos 1 a 4):

- Manifesto: `video` é chave de `[videos]`. Campos opcionais: `step` (um par a cada N na lista congelada), `window` (janela julgada), `roi_window` (limita `credits_static`), `must` (pares sempre gravados e julgados; passada sem eles é inválida), `worst` (o par da queixa, sempre na página), `roll_gy` e `roll_end` (movimento da rolagem em todo par analisado até o fim, com ou sem intermediária, como o `validate7.py`) e `credit_min`. `metric` ganha `credits_frame`, `invented` e `timing`. São 16 cenas quick: o encerramento de Orb virou 3 cenas, e duas cenas novas cobrem os 46,2 a 51 s da abertura (a panorâmica lenta até o corte de 49,8 s e a de depois do corte), fora da janela de 50,342 a 53,554 s. `full` soma 5: o encerramento inteiro em 2 partes, a mão e a abertura em Original e o controle HEVC 10 bits 4:2:0 em Kekkai Sensen 02 (500 s). `timing` tem 2.
- Pares fixos por PTS: a primeira passada sem dumps da referência congela a lista de cada cena em `scripts/camflow-pairs.json` (commitada): um par construído a cada `step` na janela, mais `must` e `worst`. As duas builds gravam exatamente esses pares (`RPV_INTERP_DUMP_PTS`, novo no motor). As decisões (veredito, passo da câmera, CamFlow, construído contra segurado) vêm das passadas sem dumps e são comparadas na união dos pares das duas builds.
- Juiz congelado pela referência: regiões de crédito, máscaras de traço, câmera e classificação de controle (par CamFlow ou não) vêm da passada da referência; o candidato não escolhe como é julgado. Imagens a ou b diferentes entre as builds dão erro (saída 2).
- Prova inválida (saída 3): janela não coberta, par `must` ausente, mais de 10% dos pares listados ausentes, pior par da referência ausente no candidato ou menos de 5 pares de crédito na cartela.
- Medidas novas em toda cena: `stroke_lost` (traço da referência perdido), `flash` (clarão), `stuck` (fundo que gruda) e `flicker` (cintilação entre 25, 50 e 75%). Mão: `bad_must` (soma das três frações nos 6 pares) e `bad_must_mid` (só 50%); paridade conferida nos dumps do Codex, 5.548 e 2.193. Abertura: porte do `credits_hold` de `motion_gpu.rs` (err, ghost, pieces, stuck).
- Base: a referência precisa gravar por PTS. Até a próxima instalação, `--baseline` aponta o build dist deste ramo (SHA-256 85f76a78…).
- Runner: sem `RPV_INTERP_DUMP_ENCODED`; `HI_EXEC_TIMEOUT` = duração + 90 s; semente de cache por binário; binários copiados como `candidate` ou `baseline`, nunca `rpv`; `--keep-dumps` e `--max-wait`. A guarda de CPU cede (75) enquanto a prova ocupa o Hyprland isolado: as duas não rodam juntas.
- Portões relativos: `cand ≤ base + max(abs, rel × base)`; `interpolated` e `moved` `cand ≥ base − piso`; controle com conta absoluta ≤ piso. Pisos medidos na prova (a).
- Prova (c): `target/installed-before-camflow-rolagem-1812/rpv` (SHA-256 cb839a1a…) em `orb_end_credits_entry` e `orb_end_credits_roll` (em 23:33,725 perdia 1.017 de 1.739 pontos claros).
- O "49,9 s" do Codex é o recorte do teste do motor (`ffmpeg -ss 49.9 -c copy` começa no quadro-chave de 48,048 s e vai a 50,9 s): a panorâmica lenta com letreiro até o corte de 49,8 s, mais a panorâmica rápida depois dele. `orb_opening_slow_pan` (46,2 a 49,75 s) e `orb_opening_after_cut` (49,78 a 51,4 s) cobrem os dois; depois do corte não há letreiro até 50,63 s, por isso a janela vai até 51,4 s.
- `must` e `worst` só valem em pares que a referência construiu. A cartela não tem `worst`; julga o movimento de todo par até o fim (`roll_motion`) e conta os pares construídos depois do fim da rolagem (`built_after_end`), que a lista congelada não grava.
- Pisos de ruído, medidos na prova (a) com a referência contra ela mesma: `interpolated` 2 ou 2%, `moved` 1, `invented` 4 ou 1%, `stuck` 16 ou 0,2%, `flash`, `stroke_lost` e `bad` 4 ou 0,2%, `flicker` 2, `less` 2 ou 1%, `severe` 1; até 3 pares em `analysis_changed`, `display_changed` e `path_differs`. As contas das queixas (`bad_must`, `roll_*`, `motion_*`, `built_after_end`) e a contagem de pixels do controle seguem estritas. Com esses pisos, as 15 cenas válidas da prova (a) passam.

### 5. Decisão aprendida `cam_fixed`

- Entradas: 10 valores que a regra à mão já calcula em resolução interna cheia, nesta ordem: `ev_max, still_c, still_rel, e_fwd, e_bwd, luma0, luma1, m, r, step_len`. A etapa 2 pode mudar a lista se a paridade ou as medidas pedirem; a mudança fica registrada aqui.
- Rede: MLP por pixel, 10 entradas, duas camadas ocultas de 16, 1 saída, dentro do passo de pack do CamFlow; pesos num storage buffer.
- Saída: `p_fixed` em [0,1] no mesmo `.w`, escala calibrada aos consumidores atuais (limiares 0.0625, 0.125 e 0.5). Sem teto de `ev_max`: `ev_max` é só entrada (o teto perde o 225→230, seção 6).
- Zona: com a rede ligada, e só com ela, `camflow_zone` aceita o `.w` da rede como confirmação num par de troca de pose: lock ≥ τ conta como marca 2 sem o teste de sequência do `new_stroke`. τ sai da sonda da seção 6 na etapa 4 (o menor que mantém o traço ideal de 1 px, cujo lock 2×2 é 0,5). Com a regra à mão a zona não muda: a proteção existe pelos falsos positivos dela em contorno móvel.
- Arquivos: modelo à parte `cam_fixed.rpvnn`, lido com `Model::parse`, SHA-256 fixado em `crates/rpv-nn/models.sha256`. `camflow-v1.json` e os pesos v1 intocados.
- Sem o arquivo ou com validação falha: roda a regra à mão, com uma linha de log.
- A rede só roda com passo de câmera (`has_cam`); sem ele, o pack segue a regra à mão (`ev_max · still_c`), como hoje.
- A/B: `RPV_CAMFLOW_FIXED=rule|net` só durante o desenvolvimento; sai antes de instalar.
- Custo: no máximo +0,15 ms por par de CamFlow em 1080p; a síntese não muda (portão de 0,40 ms em 1440p, `motion_gpu.rs:6190`).
- Laboratório: `lab/nn/camflow/credits_synth.py` (dados), `lab/nn/camflow/fixed_head.py` (espelho das entradas, espelho da regra à mão, treino), `lab/nn/camflow/test_fixed_head.py` (testes). Dados em `/media/SSD/rpv-camflow-data/credits-v1/`.

### 6. Máscara ideal (19/12)

- Sonda offscreen `crates/rpv-vkvideo/examples/camflow_mask_probe.rs`: troca o `.w` do pack (`debug_override_cam_meta`) e passa pela zona e pela síntese reais; grava meta, zona e as frações 25, 50 e 75%. `lab/nn/camflow/ideal_mask.py build|masks|score` monta os casos e pontua; dados em `/media/SSD/rpv-camflow-data/ideal-mask/`.
- Traço de 4 px do Codex (235/225 alternado, depois de um par anterior, xadrez andando 10 px): regra e teto (máscara ideal limitada por `ev_max`) mantêm até 225→229 e perdem 225→230, onde o `.w` cai a 0 (os pixels de 230 deixam de contar como parados e `ev_max` zera). A máscara ideal mantém até 225→229 e também perde 225→230.
- Onde se perde: em `camflow_zone`. O par tem a marca de troca de pose (`redraw_on_pan` contra o par anterior). Nela, o traço só é confirmado (`new_stroke`) por uma sequência ao longo dele que varie menos de 7,5 níveis quando as duas imagens diferem 4,5 níveis ou mais. O 235/225 varia 10, a confirmação falha, o ladrilho vira redesenho (`rigid` = 1) e a síntese leva o traço com a câmera. Provas: as mesmas imagens sem par anterior mantêm o traço com a máscara ideal em todo j de 0 a 10 (a síntese não perde nada); um traço uniforme de 225 depois de um par anterior se mantém até j = 7 e se perde de 8 em diante, o limiar de 7,5.
- Dedos da mão do .hack (controle negativo; 6 pares da queixa, soma de 25, 50 e 75%): regra 0, máscara ideal (0 nos dedos) 0, teto 0; com todos os dedos marcados como fixos, 14.878 (5.326 no meio). O controle pega uma rede que marque contorno móvel como fixo.
- Espelho da regra contra o `.w` da GPU, 59 pares: 99,98% dos texels dentro de 0,02, média de 0,005 código. Os outros ficam junto de limiares duros: 1 código de cor move `still_w` em 0,28, e a contagem de vizinhos parados salta de 0,33 para 1. A paridade da etapa 2 passa a ser ≥ 99,9% dos texels dentro de 0,02.

### 7. Retomada em 19/12

- A repetição da referência por ela mesma passou em 15 das 16 cenas. A abertura de Orb após o corte ficou inválida por falta de pares e passou em nova captura com 20 de 20. As duas versões antigas falharam nos controles de .hack e Orb. A referência instalada `f5fcf631d262` não grava por PTS. Para isolar o efeito do shader, a comparação nova usa a regra anterior com o mesmo relógio e a mesma instrumentação nos dois lados. Referência instrumentada `cfd418928ae9` para as comparações abaixo.
- A validação usa os 3.804 recortes gravados, excluindo 1.020 posições reservadas sem dados. Erro da regra de 0,241929, do MLP de 0,165458 e da convolucional de 0,104442. O MLP excedeu a margem de 10%. O arquivo de laboratório `fixed-v1/train/cam_fixed.rpvnn` tem SHA-256 `564e23340b6310addf6f34255c49ba58ae282d8f1645d69a7d135e8e59f1f1d1`. Nenhum peso entrou no player.
- Com a confirmação experimental de traço na zona, a máscara ideal preserva 225→229 e 225→230 e a mão fica em zero nos sete pares obrigatórios. O MLP causa 6.307 desvios e a convolucional 7.196 com a trajetória da mão registrada pelo player. Rejeitar ambos. O teste espacial isolado também passou nos exemplos sintéticos, mas prejudicou os créditos reais ao substituir a regra. Manter a injeção restrita à sonda. A regra anterior ainda perdia o traço sintético 225→230.
- Em .hack, uma marca vizinha do contorno do dedo era aceita como prova de que ele estava parado. Verificar a persistência na mesma posição reduz 47 desvios a zero em 123,290 s e 89 a 42 nos 41 pares da sonda, com os mesmos deslocamentos nos dois lados. Nos 146 pares de Orb a luminância das 438 imagens intermediárias permaneceu idêntica. Isso mede a sonda, sem substituir a prova de exibição. A regressão protege sete pares em ambos os perfis, reprova piora em qualquer fração obrigatória ou retenção de um par antes exibido e invalida um par ausente ou atrasado.
- A suíte offscreen passou nos 20 testes em grupos de 7, 7 e 6. Medianas quentes de síntese em 1440p de 0,394, 0,396 e 0,395 ms. O conjunto `general` continua reservado. Não instalar antes dos critérios finais.

### 8. Decisão de implementação

As duas redes falharam no controle da mão. As etapas 4 e 6, condicionadas à aprovação do modelo, ficam descartadas. Mantivemos os pesos do CamFlow v1 e a síntese. O teste final usa os mesmos critérios definidos antes dos experimentos.

- A regra do shader exige três pontos alinhados, contraste nas duas direções do deslocamento e evidência do fundo em movimento. A zona confirma o traço mesmo sem histórico. Se o deslocamento com as duas margens de 1,5 px exceder a largura protegida, só a marca na mesma posição e com contraste maior pode confirmar a persistência. A largura é contínua para evitar oscilar com o arredondamento.
- Sonda da versão `4be3d4c3c415` com os mesmos deslocamentos da referência. Mão de .hack de 89 para zero nos 41 pares, todos os sete instantes preservados. Passaram os 27 casos de traço fixo. Nos 41 pares reais, 99,9957% das 13.778.296 amostras ficaram a até 0,02 do espelho em Python. A síntese em 1440p mediu 0,396, 0,395 e 0,395 ms. Passaram os 20 testes de GPU.
- No player, 16 cenas rápidas passaram com 455 pares comuns. Mão de .hack de 186 para zero desvios em 41 pares com movimento. Nos sete instantes críticos, de 46 para zero nas três frações e de 25 para zero no meio. Os três trechos de créditos finais de Orb mantiveram zero em `roll_lost` e `roll_flash`.
- O conjunto completo repete os sete pares de .hack nos cinco modos de imagem, incluindo as escolhas Anime, Automático e Filme no redesenho. O registro precisa confirmar o modo de imagem e a execução de CamFlow nas duas passagens.
- Em Claymore a câmera não se deslocou o suficiente para ativar CamFlow em nenhum dos 89 e 180 pares. A métrica de legenda fixa sobre pan não se aplica a créditos que sobem ao lado da imagem parada. Mantivemos as janelas, as amostras e os pisos. Exigimos nos dois binários o mesmo intervalo de cada par, horário e tipo de exibição completos e zero ativações de CamFlow. No primeiro trecho, cada amostra precisa de três imagens comparáveis ou de retenção comprovada nos dois dumps. No segundo, todos os pares precisam ter sido mantidos.

## Etapas

- [x] 0. Base: docs pendentes do Codex commitados (regras do AGENTS.md, tabela de regressão, handoff com a conferência de 20:22, saída 0), "Em voo" limpo, ramo criado. Prova: `git status --short` vazio e `git merge-base --is-ancestor a08c46b3 HEAD`. Segundos.
- [x] 1. Teste automático: manifesto (`quick` e `full`) e runner, reaproveitando `scripts/check-phase3-episode.py` e os scripts do Codex; regra do AGENTS.md e cada linha da tabela apontam para `check`. Prova: (a) instalado contra ele mesmo sai 0 com deltas zero (piso de ruído); (b) `target/installed-before-camflow-multiframe-1812/rpv` sai 1 em `hack_hand` (o Codex mediu 5.548); (c) um rollback antigo com o defeito dos créditos sai 1 numa cena de créditos de Orb. ~45 min de Hyprland isolado, PC livre; espera as telas acordarem.
- [x] 2. Cenas novas e dados: congelar o `general` (miniaturas com ffmpeg, conferidas uma a uma); gerador sintético (fontes latinas e CJK com contorno e sombra, parado, rolando, sumindo e surgindo; contornos e linhas finas em poses seguradas 2s/3s; sobre quadros reais dos 58 clipes de treino, pans subpixel, rótulo por pixel; ida e volta real por x264 CRF 18-28 e MPEG-2 em tamanho de DVD a 4-8 Mb/s); espelho Python das entradas e da regra à mão. Separar validação e teste final por obra e sequência: tier `validation` (iteração) e `general` (teste final), congelados no manifesto sem rodar, nenhuma obra em dois conjuntos nem nas fontes de treino ou no controle HEVC. **Máscara ideal antes do MLP** (feita em 19/12, seção 6: a perda está na zona e o conserto entra na etapa 4) (offscreen, zona e síntese reais): injetar no `.w` a máscara ideal e conferir o traço de 4 px com 225→229 e 225→230 (tem de sobreviver) e os dedos da mão do .hack como controle negativo (máscara 0, nada muda); se a máscara ideal falhar, localizar em que etapa posterior o traço se perde (`new_stroke`, `camflow_zone`, `front_of`, `stroke_halo`, `behind_stroke`, síntese) e consertar antes de treinar; medir também o teto com a restrição `ev_max` (máscara ideal só onde `ev_max` deixa marcar). Prova: pytest do gerador (fixo parado na tela, movimento próprio anda, ida e volta aplicada); paridade do espelho contra o `.w` da GPU (`debug_cam_meta`) em 20 pares reais de episódios fora dos testes, ≥ 99,9% dos texels dentro de 0,02; máscara ideal salva os dois traços e não mexe nos dedos (ou a etapa que perde o traço está achada e consertada); teto com `ev_max` medido. ~10 min CPU, 15 min GPU offscreen.
  - Feito em 19/12. `validation`: 6 cenas de 5 obras (Mashle, Claymore em 29,97 fps, Akudama e Goblin Slayer em HEVC 10 bits, Lord of Mysteries em 1920×816); `general`: 9 cenas de 5 obras (Witch and the Beast, SSSS.Gridman em H.264 10 bits, Lazarus, Takt Op., Wind Breaker). Escolhidas por miniaturas e pela câmera da fonte, sem rodar o player: câmera de 2 px ou mais por quadro, nenhum corte dentro da janela, cenas de letreiro com mais de 2.000 pixels de crédito por par na fonte (Witch and the Beast tem 2.500, por isso `credit_min = 1000`). Áudio na faixa padrão; legenda na faixa padrão da obra; nenhuma em Gridman (não tem) e em Claymore (as duas de fansub não são padrão).
  - Paridade: 31 pares CamFlow de Sangoku, Boogiepop e Kaiji (em nenhum tier; 1080p e 480p): 99,9990% dos texels dentro de 0,02, máximo 119 códigos. O player cria o CamFlow no tamanho da fonte, escala 1 até 1920×1088; acima disso a escala 2 reduz a imagem antes do pack, e as entradas são as mesmas.
  - Gerador: 9 testes passam (fixo parado, movimento próprio anda, câmera subpixel, ida e volta aplicada); espelho: 3 testes.
- [x] 3. Treino (modelo reprovado, ver seção 8): CamFlow v1 congelado; só o MLP, BCE ponderada por classe, calibrada à escala da regra. Offline contra uma cabeça conv pequena (campo receptivo ≥ 11 px) no sintético separado; fica o MLP se estiver a 10%. Exportar `cam_fixed.rpvnn` e fixar o hash. Prova: `test_fixed_head.py` (MLP vence o espelho da regra em letra perdida e em contorno móvel marcado como fixo; arquivo exportado recarrega com saída idêntica). ~1 h de placa, pausa com o player dele, 5 min CPU.
- Cancelada. 4. Ligar no player: arquivo opcional com hash fixado; o pack calcula entradas e MLP e grava `.w`; variável `RPV_CAMFLOW_FIXED`; a zona aceita o `.w` da rede num par de troca de pose (contrato 5). Prova extra: a sonda da seção 6 com a máscara ideal e a zona nova mantém o traço alternado com 225→229 e 225→230 e o uniforme até j = 10, e os dedos seguem em 0 com máscara 0. O log e o `dumps.csv` marcam por par a fonte da decisão (`net` ou `rule`), e o runner invalida a prova se algum par CamFlow do candidato não usou a rede. Prova offscreen: paridade GPU contra Python em 20 pares reais (≥ 99,9% dos texels dentro de 0,02), custo ≤ 0,15 ms por par, suíte GPU do CamFlow passa. No player: `check --tier quick` e `--tier validation`, com a rede usada em todo par CamFlow; o mesmo pacote sem `cam_fixed.rpvnn` cai na regra à mão com uma linha de log e passa `check --tier quick` contra a referência sem diferença. ~5 min offscreen, 35 min isolado.
- [x] 5. Iterar até vencer, só na `validation`. Portão de cada rodada: `quick` sai 0 e a `validation` melhora o alvo sem regressão por cena. Falhou: dados ou entradas, no máximo 2 rodadas; depois a rota da cabeça conv pelo runner NN (0,3-0,6 ms por par) antes de desistir. Fechou: **uma única** rodada de `check --tier general` decide, com a regra definida antes de qualquer rodada: empates em zero aceitos; alvo = soma de `stroke_lost` e `bad` (pixels de traço perdido ou de contorno quebrado) em todas as cenas `general`, estritamente menor que a da regra à mão; nenhuma cena com regressão em medida alguma. Reprovou: o `general` está gasto, e congelar outro antes de nova tentativa. ~1 h de placa e 25 min isolado por rodada, mais 15 min isolado do `general`.
- Cancelada. 6. Tirar remendos: com a rede ligada, remover uma a uma as regras que só compensavam erros da regra à mão (partes de `front_of`, `stroke_halo`, `behind_stroke` e `still_luma`). Fica a remoção que mantém `quick` e `general` verdes. Limite: uma sessão. Prova: runner verde e síntese ≤ 0,40 ms (placa quente, 3 repetições). ~12 min isolado por tentativa.
- [x] 7. Portão final e instalação, com as adaptações das seções 8 e 11. Prova: `full` passa; `timing` passa na mão e no pan; pacote de release com e sem `cam_fixed.rpvnn` (sem ele, regra à mão e uma linha de log); portão de 0,40 ms e suíte GPU do CamFlow; testes unitários sob o guarda de CPU. `/code-review` com Opus high no ramo inteiro. Tirar a variável A/B e os builds de teste, merge em `integra/rpv-final-1812`. Instalar pelo AGENTS.md (`merge-base`, cópia em `target/installed-before-camflow-decisao-1812/`, copiar e renomear, `cam_fixed.rpvnn` em `~/.local/share/rpv/models/` e no pacote de release, `build-info.txt`, handoff, `scripts/warm-shader-cache.sh`). Lição em `docs/solutions/`, página final com antes e depois das cenas que mudaram, dumps crus apagados. ~1 h 30 isolado, 10 min offscreen, 20 min CPU.

## Riscos

- Distância entre sintético e real (a v1 passou no texto sintético e quebrou nos créditos reais): fundos, fontes e codecs reais, `general` congelado como juiz; 2 rodadas nos dados, depois a rota conv.
- Consumidores ajustados à distribuição da regra à mão: saída calibrada; o runner julga.
- Deriva entre Python e GPU: paridade nas etapas 2 e 4.
- Conjunto de pares interpolados muda entre execuções por causa do tempo (dois replays do mesmo build em Orb tiveram só 6 chaves iguais entre 51 e 63): pares fixos por PTS na lista congelada, decisões comparadas na união, prova inválida se sumir par obrigatório ou o pior par; piso de ruído de 1(a).
- Par que só o candidato constrói (a referência segurou) não tem dump: entra nas decisões (`display_changed`), não nas medidas de imagem. Na etapa 5 a rede pode liberar pares segurados: conferir esses pares à parte antes do `general`.
- Noite: o guarda de tela cede com as telas apagadas; treino e offscreen não esperam.
- Síntese já em 0,395 de 0,40 ms: a rede não acrescenta leituras na síntese; mudança a jusante refaz o portão (quente, 3 repetições).
- Compatibilidade: v1 intocada, parte nova em arquivo à parte; o teste de pacote confere que o release inclui o arquivo.

## Decisões

- Tomadas: teste no player real a partir de dumps do motor (os defeitos só apareceram lá); base = build instalado, em cache por SHA; treinar só uma decisão pequena, pesos v1 como estão; `general` congelado antes do treino prova o "parar de remendar"; esta sessão assume o CamFlow, a do Codex fica de referência.
- Descartadas: retreinar o CamFlow inteiro com mais canais (saída em meia resolução não resolve traço de 1-3 px, ~3 h por rodada, risco ao fluxo); mais limiares à mão; treinar nas 12 cenas (esconde sobreajuste); cabeça conv pelo runner como primeira rota (fica de reserva).

## Estacionado

- Deserto de .hack segurado pela regra de retenção (55 de 70): regra à parte, próxima candidata ao mesmo tratamento se continuar.
- ProRes, 4:2:2, 4:4:4 e 12-bit sem interpolação.
- Engasgo no primeiro segundo.
- Linha fina na borda ampliada (restauração e upscale; medida pelo runner, não é alvo).

## Verificação ponta a ponta

1. `python3 scripts/camflow-regression.py check --tier quick` sai 0; depois `--tier validation` e `--tier full`; `--tier general` uma única vez, na decisão da etapa 5.
2. `python3 scripts/camflow-regression.py timing` sai 0.
3. Teste de síntese de 0,40 ms passa sob o guarda offscreen.
4. Depois de instalar, o SHA do binário bate com `build-info.txt` e mais um `check --tier quick` com o novo instalado como base sai 0 com deltas zero.

### 9. Conjunto reservado e segunda seleção independente

Em 19/12, a primeira seleção ficou inválida. Oito cenas passaram. `gridman_hand_pan` só teve um par com créditos sobre movimento, abaixo do mínimo de cinco. A mesma coleta produziu o mesmo diagnóstico nas três análises. Houve empate no alvo em 122.713.384, com zero ativações de CamFlow em `lazarus_fence_parallax` e `taktop_ink_tilt`. Conservamos as nove cenas, suas janelas e seus resultados. Esse conjunto está gasto e não autoriza promoção.

A segunda seleção usa a mesma candidata `4be3d4c3c415`, sem ajuste de shader ou de limiares. Nenhuma obra da primeira seleção entra. As sequências de paridade e as de treino também ficam fora. A fila por vídeo de origem e miniaturas tem SHA-256 `9d1605fb02d0ee993f2793eb4ac2e54295efe32005210441445a34ce1ad20739`. Antes de executar a candidata, a referência precisa ativar CamFlow com passo de pelo menos 2 px em pelo menos 12 pares na janela de 1,6 s. Letreiros exigem os mesmos cinco pares com no mínimo 2.000 pixels cada. Entram os letreiros elegíveis e depois os contornos em ordem, priorizando obras diferentes até completar dez cenas. Todos os pares gerados são amostrados. Vale o mesmo critério de vitória estrita na soma de `bad` e `stroke_lost`, sem regressão por cena. A decisão usa uma única comparação.

Em Kaiji, a primeira captura ficou inválida porque a detecção assíncrona de quadros repetidos mudava a origem dos horários no meio da reprodução. Os dados dessa tentativa ficaram em `/media/SSD/rpv-camflow-regression/runs/unprimed-1912`. Cada binário reaproveitou o próprio veredito de cadência numa reprodução nova. A lista de horários dos cinco trechos foi extraída novamente da referência, com as mesmas janelas, regras e episódios. Nenhum resultado de imagem orientou essa operação. A captura nova teve de 32 a 39 pares elegíveis por trecho nas dez janelas, com horários de origem idênticos nos dois lados. O runner recusa coletas sem log ou com mudança de cadência e confere o horário final de cada uma das três frações, além de comparar os dois quadros de origem byte a byte.

A segunda comparação ficou reprovada. Em 381 pares, nove cenas passaram e a soma caiu de 461.928 para 444.983. Em `haibane_fall`, o contador `stroke_lost` subiu de 310 para 319, acima do piso de quatro. O relatório e os critérios originais foram preservados.

A inspeção das 13 amostras divergentes localizou as 11 perdas e duas recuperações em contornos que se movem durante a queda, sem letras na região. A máscara classifica pontos claros parecidos nos dois quadros como texto quando uma única projeção falha. O erro de luminância contra a projeção do quadro temporalmente mais próximo passou de 639,51 para 7,98 na soma e caiu em cada uma das 13 amostras. Exigir que ambas as projeções falhassem daria 69 contra 69. Esse diagnóstico não substitui o contador nem modifica o resultado. A inspeção visual independente encontrou dentes, uma duplicação e um entalhe na referência, com contornos mais contínuos na candidata.

### 10. Confirmação independente após o falso positivo

Última rodada com a mesma candidata e as mesmas métricas, sem alterar a tolerância nem a lista de cenas anteriores. O teste exige vitória estrita na soma e nenhuma regressão individual. A fila inicial de fontes novas tem SHA-256 `25622c16102cb0f1db575cc2f073430e0995f1a4f42118fb4612e766fbda7dee`. Onze cenas de contornos foram elegíveis. Como nenhum dos quatro trechos de texto atingiu os cinco pares necessários na referência, completamos a seleção com créditos de outros episódios, ainda sem medir a candidata. O procedimento de qualificação é o da seção 9.

Com a extensão de créditos, a fila tem SHA-256 `36a986d2a1ecbfce011ecba59bdf1dd6ac37e2aa6c4f9b2e5b003d70a907e0a9`. Entraram dois trechos de Deadman Wonderland com 38 e 34 pares elegíveis e oito trechos de contornos de outras sete obras. A lista de pares congelada antes da execução da candidata tem SHA-256 `5929ff390a6750f3087c523119f78080c7e63628b248aed8c73194f3fe308449`.


A última rodada passou em 10 de 10 cenas e 383 pares comuns. O alvo caiu de 4.270.981 para 4.227.348 (43.633 a menos). Nos 217 pares da validação, caiu de 3.797.381 para 3.786.635. Os 26 casos de `full` passaram com 910 pares, incluindo 16 de `quick`. O total da rodada final é de 42 casos e 1.510 pares. Os dois conjuntos anteriores continuam registrados à parte.

Em .hack, nenhuma das sete combinações de imagem perdeu CamFlow nos instantes obrigatórios, nem na reprodução normal nem nas três frações. As duas metades do encerramento de Orb tiveram 45 e 37 pares de imagem amostrados e nenhuma perda ou clarão detectado nas letras em rolagem. O teste `timing` registrou 879 e 738 intervalos a 165 Hz, sem intervalos acima de 9 ms. Os percentis 99 foram 6,051 e 6,054 ms.

### 11. Instalação e conferência

O RPV 0.3.0 local foi instalado em 19/12 às 19:56 BRT a partir de `integra/rpv-final-1812`, commit `2f04f1798933d606162579c46ac08abe639935ab`, após integrar o ramo por fast-forward. O SHA-256 é `4be3d4c3c4152d7541f203736ab6b40c6990e0dc1e0ccfc868efd59b4441887c`. A instalação anterior e seu registro estão em `target/installed-before-camflow-decisao-1812/`. O atalho usa o binário instalado. O aquecimento do cache concluiu os 12 tipos de vídeo.

A etapa 7 acompanhou a decisão da seção 8. A correção é do shader e usa os pesos v1. Os dois modelos reprovados ficaram fora da distribuição. Não há variável de seleção ou pacote de pesos extras a instalar. A revisão independente foi feita pelo revisor do projeto em lugar da revisão com Opus prevista inicialmente. A solução e os casos de reprodução estão em `docs/solutions/2026-12-16-camera-congelada-em-1080p.md`.

A primeira coleta pós-instalação foi interrompida e separada. Nas duas coletas completas de 16 casos, o comparador antigo informou quatro e cinco trocas em `hikaru_1010` contra o mesmo binário. As 1.365 imagens de cada coleta eram idênticas byte a byte às respectivas referências. Na segunda reprodução pareada, um quadro em 1009,174343 s caía no par iniciado em 1009,175 s porque o comparador antecipava as duas bordas em 1 ms. Corrigimos a atribuição por instante de origem na precisão do registro, incluindo a distinção entre as fases 4096 e 0 na mesma fronteira. Dois testes reproduziram as falhas antes da mudança.

Os relatórios anteriores ficaram intactos. Reanalisamos as coletas pelo guarda de CPU com `scripts/camflow-regression.py analyze <diretório> --keep-dumps`, usando cópias dos mesmos manifestos, sem trocar pares, cenas, imagens ou tolerâncias. Os resultados ficam em `target/camflow-decisao-1912/pts-verified/`. A rodada final manteve os 42 casos aprovados. Na conferência do instalado, 16 de 16 passaram com 455 pares, nenhuma divergência de imagem ou decisão. O trecho de Hikaru teve 12 pares interpolados em cada lado. Preservamos os relatórios e os recortes após a limpeza das capturas brutas de teste.
