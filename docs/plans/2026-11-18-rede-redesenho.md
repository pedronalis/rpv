# Rede do player que imita o redesenho

Objetivo: a rede pequena do player passa a treinar para ficar igual ao **redesenho do Blu-ray limpo** (Real-ESRGAN de anime como professor de laboratório), partindo do arquivo comprimido. Piloto de três redes, voto às cegas do Pedro, e só então treino longo e player.

Aprovado pelo Pedro em 18/11: ~4 h de placa para as etapas 1 e 2 (telas apagadas, cedendo ao uso do PC), professor público só no laboratório, teto de agentes US$ 25 para este plano, Opus executa o código e uma revisão do Opus confere a geração do alvo. Treino longo (etapa 4) e player (etapa 5) pedem novo sim.

Código do laboratório na `feat/restauro2-lab` (`~/dev/worktrees/rpv-restauro2-lab`, ponta 1ce6bed no início). Regras de `AGENTS.md` valem inteiras. Estado anterior: `handoff.md`, seção "Restauração nível 2" (notas de 18/11).

## Contratos

- **Professor:** `realesr-animevideov3.pth` (SRVGGNetCompact, 64 canais, 16 blocos, 4×, BSD-3). Copiar de `~/dev/worktrees/rpv-imagem3/target/imagem3/redesenho/models/resr/` para `/media/SSD/IA/rpv-nn/teacher/` com SHA-256 registrado no manifesto. Definição da rede já escrita em `target/phase9/lab/vote2.py` (classe `SRVGG`). Só laboratório; nunca exportado para `.rpvnn`.
- **Alvo:** `/media/SSD/IA/rpv-nn/anime/hr-redraw/<mesmo nome>.png` = professor aplicado ao recorte limpo de `anime/hr` (512×512; o PNG guarda Y'CbCr codificado, R=Y', G=Cb, B=Cr; vira RGB pela matriz BT.709 limitada de `eval.py::ycc_to_rgb`), saída 2048×2048 reduzida 4× por área para 512×512, convertida de volta por `eval.py::rgb_to_ycc` e gravada em 8 bits **no mesmo formato de `anime/hr`** (mesma ordem de canais). As entradas continuam `anime/lq1x` e `anime/lq2x`. Um alvo serve às redes 1× e 2×.
- **Redes do piloto** (todas com a simulação de 8 bits de `lab/nn/qat.py` desde o início, 100 mil iterações, mesmas perdas de hoje: Charbonnier 1,0 + MS-SSIM 0,1, sem GAN):

| Rede | Arquitetura | Parte de | Tempo no motor em 8 bits |
|---|---|---|---|
| R2 | `compact_qat`, 2×, 32 canais, 8 convoluções | Dq 300 mil | 9,6 ms em 720p (medido) |
| R1a | `compact_qat`, 1×, 16 canais, 6 convoluções | C 100 mil | 4,4 ms em 1080p (medido) |
| R1b | `compact_qat`, 1×, 24 canais, 6 convoluções | F 100 mil | 9,6 a 10,1 ms em 1080p (medido 18/11 com três formas rápidas a mais em `variants.txt`; sem elas, 250 ms) |

- **Reaproveitar:** `scripts/phase9-lab.py` (guarda: telas apagadas, pedaços com checkpoint, latch de Xid), `target/phase9/lab/night.sh` (fila), `lab/nn/eval.py` e os arneses `target/phase9/lab/eval_panels.py` e `vote2.py`, `build_page.py` da `rpv-imagem3` (formato de voto aprovado: dois recortes por linha em 3×).
- **Régua do piloto:** o voto do Pedro. Número de apoio: PSNR-Y da rede em 8 bits contra a saída do professor nos episódios de fora, e o tremor em 120 quadros.

## Etapas

- [x] 1. 🔍 **Alvo do redesenho.** `lab/nn/teacher.py`: gera `hr-redraw` pela guarda do laboratório, em pedaços, pulando o que já existe; grava contagem e hash do professor no manifesto; `--verify` recalcula 10 recortes sorteados. Teste sem placa com pesos aleatórios pequenos. Prova: 10.803 arquivos, `--verify` igual, teste verde, teto de 25 GB respeitado (hoje 7,1 GB; o alvo soma ~2 GB). Custo: ~30 min de placa (medir no primeiro pedaço e avisar se passar de 1 h), sem PC parado. **Fechada 18/11 12:38.** `feat/restauro2-lab` 48a994c, 077f249 (revisão Opus: 0 byte passava como pronto, corrigido). 10.803 recortes em 7 min de placa (25 recortes/s), `--verify` com 10 recortes e diferença 0, base em 9,2 GB de 25, fumaça da R1a verde.
- [x] 2. **Piloto.** Configs `R2.yml`, `R1a.yml`, `R1b.yml` (cópias de `Dq.yml`, `C.yml`, `F.yml` com `dataroot_gt` no alvo novo). Fumaça de 500 iterações da R1a. Fila pela `night.sh` com `R2 R1a R1b`. Prova: três `*-last.json` com `done iteration 100000`, sem linha `FAIL`. Custo: ~3 h 20 de placa com telas apagadas. **Fechada 19/11 03:49.** R2 em 18/11 17:46, R1a em 19/11 02:30, R1b em 19/11 03:49; os três `net_g_ema_100000.safetensors` existem e os três `*-last.json` dizem `done` (o da R1a diz `all iterations saved`, porque a última chamada a encontrou pronta). `redraw.log` guarda duas linhas `FAIL` antigas, nenhuma de treino: R1a em 18/11 19:40 (memória da placa ocupada pelo uso do PC) e R1b em 19/11 01:10 (alarme falso de Xid, ver `handoff.md`); as linhas `retry 1 exit 0` das 03:49 fecham as duas.
- [x] 3. **Avaliação e voto** (sessão principal, CPU, sem agente). Arnês com o painel do professor nos episódios de fora; página com linhas "rede × hoje" e "rede × redesenho" em meio tamanho (2×) e em 1080p (1×), x264 CRF 28 e 32. Tempo da R1b no motor (`rpv-nn-check model`, ~10 min de placa com tela acesa, pela guarda). Prova: relatório, captura da página conferida, voto do Pedro guardado. Custo: ~2 h de CPU. **Página publicada 19/11 05:30, falta só o voto.** Relatórios em `target/phase9/eval/redraw-x264/` e `redraw-flicker/` do laboratório; recortes em `target/phase9/vote3/{render,own}`; página `target/phase9/vote3/voto/page` (semente 1911, 26 linhas em 6 grupos, chave em `vote3/voto/key.json`, fora da página), artifact `https://claude.ai/artifact/VHMFmPZ1AvXZHj7R6Zeo56`. Conferido: captura em 2560×1440 e em 1440×900, e as 26 linhas em folha de contato (52 recortes de 480×320, nenhum par idêntico). Número de apoio, PSNR-Y contra o professor no quadro limpo, média de 6 casos: 2× hoje 35,43, R2 38,74, redesenho direto 39,24; 1× hoje 38,17, R1a 42,02, R1b 42,56, redesenho direto 44,49. Tremor em 120 quadros (um episódio, CRF 28, em 8 bits): 1× hoje 0,210, R1a 0,267, R1b 0,252, C 0,250; 2× clássico 0,239, Dq 0,251, R2 0,285. A regra de fidelidade do relatório reprova as redes novas por construção (o alvo deixou de ser o quadro limpo). Grupos da página: 1 R2 × hoje; 2 R2 × redesenho; 3 R1a × hoje nos arquivos dele; 4 R1a × redesenho nos arquivos dele; 5 R1b × R1a nos arquivos dele; 6 R1a × hoje no 1080p comprimido. **Voto do Pedro, 19/11** (`1B 2A 3B 4A 5A 6B 7A 8B 9B 10B 11B 12= 13A 14A 15A 16B 17B 18B 19B 20A 21= 22= 23B 24A 25A 26A`, guardado com a chave em `target/phase9/vote3/voto/vote-pedro-2026-11-19.json` do laboratório): grupo 1 R2 3, hoje 0; grupo 2 R2 2 (as duas do Ashita no Joe), redesenho 4; grupo 3 R1a 3, igual 1 (Turn A), hoje 1 (Solo Leveling BD); grupo 4 R1a 2, redesenho 3; grupo 5 R1b 2, igual 2, R1a 0; grupo 6 R1a 2, hoje 1 (Ashita no Joe). Rede contra hoje: 8 de 11, 1 igual, 2 derrotas. Rede contra o redesenho direto: 4 de 11.
- [ ] 4. **Treino longo.** Só as redes que o voto aprovar, pelas horas que o Pedro aprovar (medido: 100 mil ≈ 1 h 10 a 1 h 25; 1 milhão ≈ 12 a 14 h por rede). Prova: avaliação final e nova página. **Aprovado pelo Pedro em 19/11 ("Sim"):** R2 por 12 a 14 h com as telas apagadas; ritmo da R1b no player de teste; depois o segundo treino longo (R1b se o ritmo fechar, R1a se não). **R2L armada 19/11 10:08:** config `R2L` (`feat/restauro2-lab` 980020a + a14b580), parte da R2 de 100 mil, 800 mil iterações (16,8 it/s medidos = 13,2 h), marcos 400, 600 e 720 mil; fila `target/phase9/lab/long.sh R2L` do laboratório, registro `long.log`. **Ritmo da R1b:** build de prova em `~/dev/worktrees/rpv-restauro2-r1b` (b065a69 + formas de 24 canais + R1b listada, nada commitado), fila `target/restauro2-ritmo/fila-r1b.sh` do checkout principal, resultados em `target/restauro2-ritmo/r1b/`.
- [ ] 5. **Player.** Pesos exportados em 8 bits e as etapas 9 a 11 do plano `2026-11-15-restauro-nivel-2.md` (rede ligada no player de uso diário, grão medido depois da rede num título granulado, ritmo de 120 s no Hyprland isolado, teste final com o Pedro). Fora do teto deste plano; orçar depois do voto.

Portão de cada etapa de código: árvore commitada, `cargo`/`uv` pela `scripts/cpu-proof-guard.py --heavy`, testes do laboratório verdes.

## Riscos

- A rede 1× de 16 canais pode não ter capacidade para o redesenho. O voto da etapa 3 decide antes do treino longo.
- O professor redesenha quadro a quadro e pode tremer; o aluno herda. Medir o tremor em 120 quadros e olhar 10 s no player antes de instalar.
- A borda de cada recorte (uns 17 px) sai do professor com preenchimento artificial. Aceito no piloto; se aparecer costura, o treino longo corta a borda do alvo.
- O professor apaga grão e textura fina própria da animação. A proteção de grão vem depois da rede; conferir num título granulado antes de instalar.
- Disco `/media/SSD` com 71 GB livres: o alvo soma ~2 GB.

## Decisões

Tomadas: professor = Real-ESRGAN de anime (10 de 10 no voto do redesenho, 6 de 6 em 18/11); alvo = redesenho do recorte limpo, não do comprimido; arquiteturas planas `compact` (as SPANF3 perdem mais da metade do ganho em 8 bits); piloto curto e voto antes do treino longo; uma página de voto cobrindo 720p e 1080p.

Descartadas: rodar o professor no player (10 a 20 vezes o tempo do quadro); treino longo com o alvo de fidelidade (perdeu do redesenho em 6 de 6); AnimeJaNai como professor (licença não comercial, e perdeu para o Real-ESRGAN no primeiro voto do redesenho); devolver grão como frente própria (voto do grão sem preferência clara).
