# Handoff — rpv

## Estado
Branch `main`. Fase 1 implementada; faltam só as medições reais nos dois monitores e a instalação (1.12). Nenhum push, nada instalado.

- 1.10 (MKV) fechada com a revisão incorporada: abertura sem ler o arquivo inteiro, resiliência por faixa e por pacote, CodecIDs legados.
- 1.11 (MP4) com os 10 achados da revisão corrigidos e cobertos por teste.
- 1.4: o áudio agora espera os quadros já enfileirados ao sair do preroll; desvio no isolado caiu de 19,9 para 9,3 ms. Prova com som real fica para a 1.12.
- Lint da toolchain nova (clippy 1.98) e `cargo fmt` aplicados no workspace.

## Próximo
0. Fase 2 (Vulkan Video) em execução pelo Codex: plano `docs/plans/2026-11-05-fase2-vulkan-video.md`, pedido `docs/plans/2026-11-05-fase2-codex.md`. Etapa atual: 2.2 em validação. `rpv-h264` implementado; 191/195 streams com 19.234 saídas iguais; quatro FMO sem oráculo confiável. Fuzz: 78.203 mutações / 600,034 s / 0 pânicos em `target/h264-fuzz-final.log`; rodada com últimos guards em `target/h264-fuzz-final-v3.log` (início ~22:12). Nenhum bitstream enviado à GPU. A 2.3 começa pelo caminho progressivo suportado, independente da pendência FMO; as demais etapas ainda não foram implementadas.
1. Com Pedro presente e avisado (abre tela e som): comandos da seção final, M32Q e depois XG32V.
2. Instalar só depois das duas medições verdes.

## Verificação
- 2.2 parcial: todos os 195 vídeos H.264 do manifesto (197 arquivos incluindo dois `md5sum`), inclusive FRext; 191 iguais / 19.234 saídas em ordem idêntica a `ffprobe -show_frames`, usando posição do pacote como PTS sintético porque os elementares não têm PTS. `target/h264-order-v3.log` e log completo `/tmp/quiet-run-39vvdpsw.log`. Slots e fronteiras de fatia conferidos em todos os 195; testes de POC 0/1/2, wrap, MMCO5, fragmentação de fatias, estado após pacote rejeitado, flags de campo e weighted_bipred reservado.
- 2.1: 6 testes core + 1 teste de escolha de saída; 1.232 hashes SHA-256 conferidos; probe com 4 codecs/11 perfis, fila 3, DPB 17/16, alinhamento 256, status query sim; zero Xid desde 21:47:40. `target/vkprobe-full.log`.
- 1.2: 48 quadros de cada H.264/HEVC10/AV1, total 144 hashes iguais ao FFmpeg. Cinco codecs de áudio e downmix 5.1 com canal central preservado: 3 testes da ponte verdes.
- 1.3: PSNR 48,713/49,040/48,684 dB; três capturas inspecionadas.
- 1.4 parcial: isolado 60 s, relógio de teste, `--fps 23.976`: 3.736 apresentações a 62,391 Hz, 0 perdas, 0 sem relatório, cadência incorreta 0, desvio máximo 9,290 ms (antes 19,944).
- 1.5: ordenação natural e posição atômica testadas; quatro buscas ±5/60 s, duas alternâncias de fullscreen, pausa/retomada, navegação Ep 2/Ep 10 e três posições preservadas no isolado.
- 1.6: dois testes de seleção com seis assertivas; faixas restauradas também ao trocar arquivo.
- 1.7: MAE latim/japonês/árabe 2,012/6,237/1,623 de 255, todos abaixo de 12. Capturas e duas diferenças inspecionadas.
- 1.8: 388 faces descobertas por cmap; fallback japonês e árabe conferidos em captura.
- 1.9: texto de 45 px composto depois da escala; contorno 3,15 px (7%) e sombra deslocada 4,15 px conferidos sobre amarelo.
- 1.10: 27 fixtures iguais à ponte; pktcmp GNOSIA 195.770 e remux de 27 GB 1.174.513 pacotes idênticos; abertura a frio 194,4 s → 7,4 ms (remux) e 158 → 2,0 ms (GNOSIA); fuzz 3.203.113 mutações / 600 s / 0 pânicos.
- 1.11: 19 arquivos / 2.681 pacotes idênticos (inclui ALAC e .mov com som QuickTime v2); 11 testes de resiliência + 1 de validação de NAL; os 4 novos que dependem da correção falham no código antigo. Fuzz depois das correções: semente `0x5250564d50343031`, 5.093.995 mutações em 600 s, 0 pânicos (`target/mp4-fuzz-fix.log`).
- Workspace: `cargo clippy --workspace --all-targets -D warnings` e `cargo test --workspace` verdes.
- 1.12 preparada: staging em `target/install-stage/usr`, três binários idênticos por cmp, desktop validado, scripts passam `bash -n`.

## Estacionamento
- 2.2: prova integral ainda não verde. Duas rotas para os quatro FMO: `ffprobe -show_frames` e `BridgeVideoDecoder`. FM1_BT_B: parser 400, oráculo 0 (530 erros na ponte); FM1_FT_E: parser 300, oráculo 305 (FFmpeg avisa FMO não implementado); FM2_SVA_B/C: parser 17/17, oráculo 0/0 (31/48 erros). Evidências `target/h264-order-v3.log`, `target/h264-fmo-bridge.log`. Não ajustar o parser para imitar saída sem FMO da FFmpeg. Esses parâmetros não são representáveis nas StdVideo H.264 e terão de retornar Unsupported no backend.
- 2.1: `distinct` não anunciado pela RTX, confirmado por flags diretos e consultas separadas de formatos (`target/vkprobe-debug.log`). Orquestrador decidiu: implementar só `coincide`; AV1 sem grão na placa e grão em compute shader próprio. Plano atualizado; sem pendência de `distinct`.
- Parada de **3,5 s aos 15,85 s da primeira rodada no M32Q**, sem explicação provada; vigiar na 1.12.
- Travada de 71 ms aos 38,69 s numa rodada isolada; não repetiu. Vigiar na 1.12.
- O isolado anuncia 165 Hz, mas entrega cerca de 62,4 Hz e não tem som (ALSA Host is down).
- MKV: duração de lace E-AC-3 sem duração explícita usa 1536 amostras fixas; ler `numblkscod` do cabeçalho quando aparecer arquivo assim.
- MP4: amostras parciais de um traf truncado e `sample_depends_on` ainda não usados.
- Chroma por vizinho mais próximo no gabarito da 1.3; filtro de verdade na fase 7.
- Gamescope headless proibido. Testes gráficos só por `hypr-isolado`, um por vez; XID-ALERT exige parar. Arquivos em /media/SSD são somente leitura.

## Comandos exatos da 1.12 — somente com Pedro presente
A tela real abre com som; estes comandos NÃO foram executados nesta sessão. O seletor `HDMI` usa a saída HDMI do XG32V; o script exige frequência medida a 1% do alvo, áudio real e checker verde.

```bash
cd /home/pedro/dev/active/rpv
quiet-run nice -n 10 cargo build --release -p rpv --bins -j 8
episode='/media/SSD/Animes/GNOSIA.S01.1080p.CR.WEB-DL.AAC2.0.H.264.DUAL-Lucano22/GNOSIA.S01E01.Starting.Point.1080p.CR.WEB-DL.AAC2.0.H.264.DUAL-Lucano22.mkv'
scripts/verify-monitor.sh DP-4 165 "$episode" && \
scripts/verify-monitor.sh HDMI 144 "$episode" && \
scripts/install.sh
desktop-file-validate "$HOME/.local/share/applications/rpv.desktop"
```

Os scripts criam uma pasta única em target para cada monitor e estado de retomada vazio, rodam o episódio inteiro sem relógio de teste, recusam erro de áudio, verificam `--fps 23.976` e a frequência medida. Não tirar capturas durante a medição. Vigiar a parada de 3,5 s no M32Q; guardar CSV e log do player mesmo se falhar. Instalação grava origem/branch/hashes em `~/.local/share/rpv/build-info.txt` e cria a entrada “Abrir com”, sem alterar o player padrão.
