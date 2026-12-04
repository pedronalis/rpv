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
- [x] 1. Linha de base com o `rpv.conf`: o harness passa as opções como flags; 1080p e 720p anime, Estável e Câmera, 40 s,
  165 Hz, no isolado. Registrar perdidas, rede caindo, custo por estágio e custo do passo final à parte.
  Lição em `docs/solutions/`. Prova: tabela abaixo. Custo: ~10 min de placa, PC usável.
- [x] 2. 🔍 Cadeia adiantada (estreitada por decisão de 26/11): duas imagens pré-OSD tamanho da tela (`SavedCanvas`) antes de OSD/legenda/dither, mais `record_dither_id`.
  Provas (27/11, `feat/cadeia-adiantada`): (1) `RPV_PROOF_DUMP` `0` bytes de diferença em 5 pares (`1080-anime-flip`, `1080-anime-clear`, `1080-off-flip`, `720-anime-flip`, `720-off-flip`) com `new_frame=0` (~0,4 ms vs ~3,8 ms) na troca de OSD; (2) Estável 1080p `mushoku02-120.mkv` 120 s a `166,4 Hz`: `0` perdidas em `19.038` presents e rede 1x ligada até o fim (`ms=3,7`); (3) todos os testes do workspace verdes sob `cpu-proof-guard.py --heavy`.
- [x] 3. 🔍 Câmera depois da cadeia (vale para Câmera e Completa; `rife2x` pareado intacto).
  Provas: (1) Câmera 1080p `mushoku-pan.mkv` 32 s: `RPV_CHAIN_AHEAD=0` (`new=1279`, `missed=0`, `nn_classic=1145`) vs `RPV_CHAIN_AHEAD=1` (`new=669` [-47,7%], `missed=2` em `4422` / `{}` no `miss.py`, `2791/3244` interp com `new_frame=0`, `final med=0,10 ms`, `nn_classic=221` total e `0` no pano contínuo, rede 1x ligada até o fim); `mushoku02-leg.mkv` 40 s (`missed=4` em `5712` / `{}` no `miss.py`, `610` redesenhos de legenda/OSD com `new_frame=0`);
  (2) dumps `2560x1440` (`alpha=0,5`) em 6 cenas (`mushoku-pan`, `arslan-420`, `bokurano-86`); Pedro aprovou em 27/11 ("mais nítido e menos artefato" na votação cega em `target/votes/cadeia-etapa3/index.html`, chave em `~/.cache/rpv-camera/votes/cadeia-etapa3/key.json` — em *Arslan* c3/c4, `Restore1xAnime` no Depois deu +63%/+59% de nitidez de borda onde o Antes tinha `neural=0`).
- [x] 4. Instalar com retorno e handoff; refazer o zip do Windows (João) no mesmo commit.
  Provas (27/11): commit `a83c71e` em `feat/cadeia-adiantada` (`~/dev/worktrees/rpv-cadeia`, sobre `295f494`); `~/.local/bin/rpv` instalado atomicamente com SHA-256 `5c104c067658883b15e6c607aa09d7e0c7000fb1eb0e3cbe1075a4419b590261` (sem `libav`/`libsw`), retorno em `target/installed-before-cadeia-adiantada/rpv` (`08a1a770…`); `rpv-windows.zip` em `target/windows/rpv-windows.zip` (SHA-256 `b5af82a11eb9a76ea0b5f1a250fcb1b974476b702745748798c76cb03418ff02`, `rpv.exe` `60ea79bb…`), retorno em `target/windows/rpv-windows-before-cadeia.zip`; abertura e `present_wait2` no Wine dentro do Hyprland isolado sem pânico (`0` `Xid`).

## Linha de base (etapa 1)
Medida em 26/11, 13h, no isolado a 2560x1440 165 Hz, binário instalado (e8e85a20), opções do `rpv.conf` como flags,
máquina carregada (load 27 a 71). Perdidas contadas depois dos 5 s iniciais. Cadeia = `yuv_ns` do perfil nos quadros novos.

| Rodada | Perdidas | Rede | Cadeia por quadro novo (mediana / p95) | Inventados |
|---|---|---|---|---|
| 1080p Estável, 40 s (legenda) | 1 | 1x ligada, 3,67 ms em 2 fatias | 6,23 / 7,31 ms | 420 |
| 1080p Câmera, 40 s (legenda, pouco movimento) | 0 | 1x ligada | 6,48 / 7,76 ms | 414 |
| 1080p Câmera, panorâmica 40 s | 834 | caiu no quadro ~810 ("não deu conta") | 22,21 / 23,54 ms | 2308 |
| 720p Estável, 40 s | 2 | 2x ligada, 4,44 ms em 3 fatias | 0,96 / 0,99 ms | — |
| 720p Câmera, 40 s | 0 | 2x ligada; interpolação desligada ao lado da 2x | 0,96 / 0,99 ms | — |
| 1080p Estável lendo o `rpv.conf` (sem flags), 30 s | — | 1x ligada | 6,74 / 7,65 ms | — |
| 1080p Estável sem a rede, 20 s | 169 | desligada | 19,23 / 19,48 ms | — |
| 1080p Estável sem a rede e sem realce, 20 s | 1 | desligada | 6,33 / 6,74 ms | — |
| **1080p Estável, 120 s (sem legenda)** | **558 no 1º minuto, 872 no total** | **caiu aos 37 s ("não deu conta"), 85 atrasos** | 6,2 até 37 s, depois 19,11 ms | — |

- Passo final (OSD, legenda, conversão): p95 0,12 ms (flags) e 0,47 ms (estilo Crunchyroll do `rpv.conf`); cópia 0,03 ms.
- Cadeia redesenhada uma vez por quadro de origem (815 quadros novos em 5567 atualizações).
- Custo por estágio com a rede ligada (cadeia sem o estágio, contra 6,23 ms): croma guiado 2,5 ms; guarda de grão 1,4 ms;
  realce de bordas 0,4 ms; redutor de ruído 0,4; limpeza, grão e dering ~0,3; deband dentro do ruído.
- Sem a rede a cadeia sobe para 19,2 ms; 12,9 ms disso é o realce de bordas rodando na origem (19,23 − 6,33).
- Conta da etapa 2: 6,23 + 3,67 + 6 × 0,15 ≈ 10,8 ms por quadro de origem contra 6 × 6,06 = 36 ms; cabe.
- Achado (corrigido às 14h40): a rede nunca foi lenta. Em movimento o Estável e a Câmera mostram quadros inventados, cada
  um com identidade própria, para os quais nenhuma corrida da rede começou; a regra de desistir contava cada um como
  atraso e, em panorâmica de mais de 48 quadros (~2 s), desligava a rede até o fim do arquivo. Rastro: 48 atrasos seguidos,
  todos não justos, nenhuma atualização perdida antes da queda. As rodadas de 40 s passaram por não terem panorâmica
  longa, não pela duração. Correção (7573886): só conta atraso o quadro cuja própria corrida estava em voo.
- Depois da correção, mesmo dia, carga 10 a 14: 1080p Estável 120 s, 8 perdidas (era 872), rede ligada até o fim, 0 atrasos,
  cadeia 6,47 / 7,49 ms; Câmera 1080p panorâmica 40 s, 41 perdidas (era 834), rede ligada, 0 atrasos, 2993 inventados
  (eram 2308), cadeia 6,44 / 12,25 ms. Na panorâmica só 292 quadros mostrados passaram pela rede contra 1059 sem ela:
  os inventados saem sem restauração; a etapa 3 resolve.
- Passo final medido; legenda desenhada não confirmada nas rodadas com legenda (nenhum redesenho fora de quadro novo).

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
- 26/11: prova de ritmo de 1080p com rede inclui panorâmica de mais de 2 s; o que derrubava a rede era a panorâmica, não a duração.
- 26/11: a etapa 2 deixa de ser o que tira as travadas (a correção da regra de desistir já tirou). Dela fica a imagem
  guardada antes do OSD, que a etapa 3 precisa; fatiar a cadeia e as faixas do realce ficam para o caminho sem rede.
- 26/11: faixas do realce de bordas (parte da etapa 2) por último: com a rede ligada o estágio custa 0,4 ms; só pesa
  (12,9 ms) quando a rede está desligada.
- 26/11: prova 1 da etapa 3 inclui a rede ligada até o fim (na panorâmica o player largou a restauração e manteve a
  interpolação, o contrário de "qualidade vence interpolação").
- 26/11 15h30, Completa com as duas redes (chave de experimento `RPV_RIFE2X_WITH_RESTORE=1`, patch em
  `~/.cache/rpv-camera/harness/with-restore.patch`, fora do instalado), carga 30 a 48: cada uma com o seu fatiador e a
  cadeia inteira em cada imagem. A restauração cai primeiro por atraso justo (3 e 5 atrasos, 4 s e 11 s depois de o par
  engatar); a cadeia vai a ~20 ms e o par cai em seguida. Perdidas: 1160 em 40 s (panorâmica), 3244 em 120 s.
  Conta com os custos de hoje, por quadro de origem (41,7 ms): RIFE 8,8 + restauração 3,7 (o inventado não passa pela
  rede: não tem corrida própria) + cadeia 6,5 × 2 + passo final ~2 ≈ 27,5 ms, 66% com a placa quente; a simulação de
  19/11 não tinha a cadeia de 6,5 ms das opções do Pedro. Só cabe com um plano único (as duas redes e a cadeia
  fatiadas juntas), e o inventado ainda sairia sem restauração. Decisão pendente com o Pedro.
