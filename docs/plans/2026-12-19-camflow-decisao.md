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
dump_every = 1                # RPV_INTERP_DUMP_EVERY
metric = "outline"            # credits_static | credits_roll | outline | holds | control
roi = [293, 463, 70, 395]     # optional, y0 y1 x0 x1 at source resolution
complaint = "finger contours break during the pan (18/12)"
```

- `quick`: as 15 linhas de "Regression scenes". Orb: `orbstatic 48.9 7.9`, `orbwall 110.4 3.4`, `orbentry 1412 3`, `orbroll 1436.7 2.5`, `orbcard 1492.9 9.2`. .hack: `fall 84 3.65`, `dunes 101.65 4.6`, `hand 121.8 3.35`. GNOSIA: `675.5`, `1134.5`, controle `918.5`. Hikaru: `1008.5`, `1269.5`. Solo Leveling: `171.5`.
- `full`: o encerramento de Orb `1412.0` a `1502.1` em duas partes de até 50 s com `dump_every = 24`; `hack_hand` e `orbstatic` em `original`; um controle HEVC 10-bit 4:2:0 (profundidade conferida com ffprobe).
- `general`: cerca de 10 janelas de créditos sobre movimento e de contornos que se mexem sobre pan, de episódios fora da tabela de regressão e das 11 fontes de treino. Congeladas antes da etapa 3, nunca usadas para ajuste.

### 2. Runner: `scripts/camflow-regression.py`

```
check   [--candidate BIN] [--candidate-models DIR] [--baseline BIN]
        [--tier quick|full|general] [--scenes a,b] [--out DIR]
run     (same args; player runs only)      analyze RUN_DIR (metrics only)
timing  [--candidate BIN]                  # 165 Hz intervals, no dumps
exit: 0 pass · 1 regression · 75 yielded (partial evidence kept; rerun resumes) · 2 harness error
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

### 5. Decisão aprendida `cam_fixed`

- Entradas: 10 valores que a regra à mão já calcula em resolução interna cheia, nesta ordem: `ev_max, still_c, still_rel, e_fwd, e_bwd, luma0, luma1, m, r, step_len`. A etapa 2 pode mudar a lista se a paridade ou as medidas pedirem; a mudança fica registrada aqui.
- Rede: MLP por pixel, 10 entradas, duas camadas ocultas de 16, 1 saída, dentro do passo de pack do CamFlow; pesos num storage buffer.
- Saída: `p_fixed` em [0,1] no mesmo `.w`, escala calibrada aos consumidores atuais (limiares 0.0625, 0.125 e 0.5).
- Arquivos: modelo à parte `cam_fixed.rpvnn`, lido com `Model::parse`, SHA-256 fixado em `crates/rpv-nn/models.sha256`. `camflow-v1.json` e os pesos v1 intocados.
- Sem o arquivo ou com validação falha: roda a regra à mão, com uma linha de log.
- A/B: `RPV_CAMFLOW_FIXED=rule|net` só durante o desenvolvimento; sai antes de instalar.
- Custo: no máximo +0,15 ms por par de CamFlow em 1080p; a síntese não muda (portão de 0,40 ms em 1440p, `motion_gpu.rs:6190`).
- Laboratório: `lab/nn/camflow/credits_synth.py` (dados), `lab/nn/camflow/fixed_head.py` (espelho das entradas, espelho da regra à mão, treino), `lab/nn/camflow/test_fixed_head.py` (testes). Dados em `/media/SSD/rpv-camflow-data/credits-v1/`.

## Etapas

- [x] 0. Base: docs pendentes do Codex commitados (regras do AGENTS.md, tabela de regressão, handoff com a conferência de 20:22, saída 0), "Em voo" limpo, ramo criado. Prova: `git status --short` vazio e `git merge-base --is-ancestor a08c46b3 HEAD`. Segundos.
- [ ] 1. Teste automático: manifesto (`quick` e `full`) e runner, reaproveitando `scripts/check-phase3-episode.py` e os scripts do Codex; regra do AGENTS.md e cada linha da tabela apontam para `check`. Prova: (a) instalado contra ele mesmo sai 0 com deltas zero (piso de ruído); (b) `target/installed-before-camflow-multiframe-1812/rpv` sai 1 em `hack_hand` (o Codex mediu 5.548); (c) um rollback antigo com o defeito dos créditos sai 1 numa cena de créditos de Orb. ~45 min de Hyprland isolado, PC livre; espera as telas acordarem.
- [ ] 2. Cenas novas e dados: congelar o `general` (miniaturas com ffmpeg, conferidas uma a uma); gerador sintético (fontes latinas e CJK com contorno e sombra, parado, rolando, sumindo e surgindo; contornos e linhas finas em poses seguradas 2s/3s; sobre quadros reais dos 58 clipes de treino, pans subpixel, rótulo por pixel; ida e volta real por x264 CRF 18-28 e MPEG-2 em tamanho de DVD a 4-8 Mb/s); espelho Python das entradas e da regra à mão. Prova: pytest do gerador (fixo parado na tela, movimento próprio anda, ida e volta aplicada); paridade do espelho contra o `.w` da GPU (`debug_cam_meta`) em 20 pares reais de episódios fora dos testes, dentro de 0,02; `check --tier general` com o instalado (base). ~10 min CPU, 2 min GPU offscreen, 10 min isolado.
- [ ] 3. Treino: CamFlow v1 congelado; só o MLP, BCE ponderada por classe, calibrada à escala da regra. Offline contra uma cabeça conv pequena (campo receptivo ≥ 11 px) no sintético separado; fica o MLP se estiver a 10%. Exportar `cam_fixed.rpvnn` e fixar o hash. Prova: `test_fixed_head.py` (MLP vence o espelho da regra em letra perdida e em contorno móvel marcado como fixo; arquivo exportado recarrega com saída idêntica). ~1 h de placa, pausa com o player dele, 5 min CPU.
- [ ] 4. Ligar no player: arquivo opcional com hash fixado; o pack calcula entradas e MLP e grava `.w`; variável `RPV_CAMFLOW_FIXED`. Prova offscreen: paridade GPU contra Python em 20 pares reais (0,02), custo ≤ 0,15 ms por par, suíte GPU do CamFlow passa. No player: `check --tier quick` e `--tier general`. ~5 min offscreen, 25 min isolado.
- [ ] 5. Iterar até vencer. Portão: `quick` sai 0; em `general`, `less`, `lost` e `invented` menores no agregado que os da regra à mão; nenhuma cena pior que o piso de ruído. Falhou: dados ou entradas, no máximo 2 rodadas; depois a rota da cabeça conv pelo runner NN (0,3-0,6 ms por par) antes de desistir. ~1 h de placa e 25 min isolado por rodada.
- [ ] 6. Tirar remendos: com a rede ligada, remover uma a uma as regras que só compensavam erros da regra à mão (partes de `front_of`, `stroke_halo`, `behind_stroke` e `still_luma`). Fica a remoção que mantém `quick` e `general` verdes. Limite: uma sessão. Prova: runner verde e síntese ≤ 0,40 ms (placa quente, 3 repetições). ~12 min isolado por tentativa.
- [ ] 7. Portão final e instalação 🔍. Prova: `full` passa; `timing` passa na mão e no pan; portão de 0,40 ms e suíte GPU do CamFlow; testes unitários sob o guarda de CPU. `/code-review` com Opus high no ramo inteiro. Tirar a variável A/B e os builds de teste, merge em `integra/rpv-final-1812`. Instalar pelo AGENTS.md (`merge-base`, cópia em `target/installed-before-camflow-decisao-1812/`, copiar e renomear, `cam_fixed.rpvnn` em `~/.local/share/rpv/models/` e no pacote de release, `build-info.txt`, handoff, `scripts/warm-shader-cache.sh`). Lição em `docs/solutions/`, página final com antes e depois das cenas que mudaram, dumps crus apagados. ~1 h 30 isolado, 10 min offscreen, 20 min CPU.

## Riscos

- Distância entre sintético e real (a v1 passou no texto sintético e quebrou nos créditos reais): fundos, fontes e codecs reais, `general` congelado como juiz; 2 rodadas nos dados, depois a rota conv.
- Consumidores ajustados à distribuição da regra à mão: saída calibrada; o runner julga.
- Deriva entre Python e GPU: paridade nas etapas 2 e 4.
- Conjunto de pares interpolados muda entre execuções por causa do tempo: só pares comuns, piso de ruído de 1(a).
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

1. `python3 scripts/camflow-regression.py check --tier quick` sai 0; depois `--tier general` e `--tier full`.
2. `python3 scripts/camflow-regression.py timing` sai 0.
3. Teste de síntese de 0,40 ms passa sob o guarda offscreen.
4. Depois de instalar, o SHA do binário bate com `build-info.txt` e mais um `check --tier quick` com o novo instalado como base sai 0 com deltas zero.
