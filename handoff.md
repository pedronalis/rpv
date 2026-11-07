# Handoff — rpv

## Estado
Branch `main`. Fase 1 implementada; faltam só as medições reais nos dois monitores e a instalação (1.12). Nenhum push, nada instalado.

- 1.10 (MKV) fechada com a revisão incorporada: abertura sem ler o arquivo inteiro, resiliência por faixa e por pacote, CodecIDs legados.
- 1.11 (MP4) com os 10 achados da revisão corrigidos e cobertos por teste.
- 1.4: o áudio agora espera os quadros já enfileirados ao sair do preroll; desvio no isolado caiu de 19,9 para 9,3 ms. Prova com som real fica para a 1.12.
- Lint da toolchain nova (clippy 1.98) e `cargo fmt` aplicados no workspace.

## Próximo
2.1–2.10 e todas as revisões fechadas. **2.11 continua aberta.** Branch main; candidato após abadb9d remove PredictionBias e agora preserva a swapchain em resize sem mudança. Nenhum push ou instalação.

1. Repetir controles/capturas e amostras de60s (`target/verify-final-controls.py`), com cage protegido em mapeamentos atuais E futuros, player/worker/cage em niceness0. Abrir e conferir as seis capturas.
2. Repetir episódio H.264 inteiro e depois filme4K HEVC inteiro (`target/verify-phase2-pinned.py`, wrapper target/phase2-player-pinned.*), seguidos das amostras antes/depois. Cerca de135min, custo zero. Registrar carga, pressãoCPU/memória, prioridades e VmLck/VmSwap/faltas por minuto. Um isolado/loteGPU; no primeiroXid parar tudo, sem nova tentativa. Não compilar durante timing. Só fechar2.11 se checker passar integralmente, sem relatórios ausentes/upload nativo/Xid.
3. Instalação e medições com áudio nos dois monitores ficam com Pedro na1.12, conforme pedido original.

**Execução final 06/11,22h47:** candidato2547f0c. Controles16buscas/quatro trocas e extras2+2 passaram; seis capturas inspecionadas. H26460s3745/zero perdas/relatórios/cadência/8,082ms. HEVC60s reprovou3730/15perdas/zero relatórios/3cadência/77,885ms; não é aceitação. Diagnóstico independente120s com previsão original passou7487/zero perdas/relatórios/cadência/8,021ms, sem reproduzir bloqueio; Hyprland tinha25MiBswap, cage0. Dois processos próprios do compositor serão NI0; cage CURRENT|FUTURE, memória/pressão por minuto. Nova prova NÃO aborta no primeiro checker negativo: conclui ambos os arquivos e recursos, salva cada resultado, e reprova o lote se qualquer prova nativa falhar. Critérios intactos. Wrapper target/phase2-player-pinned.*, execução a registrar.

**Correção atual (06/11,22h37):** resize1440×900 repetido em seq2 destruía a swapchain/relatórios pendentes. Regressão nativa compara handles: vermelho com recriação antiga, verde com handle preservado nos dois eventos;250 apresentações/zero perdas/relatórios/cadência/desvio7,944ms. Logs target/phase2-resize-{red,green}.*; roteiro target/verify-unchanged-resize.py. Inicialização/OUT_OF_DATE/SUBOPTIMAL continuam forçando recriação. Diagnóstico só --log-timing. 168 testes workspace/fmt/clippy/release verdes (`target/2.11-resize-{workspace,clippy,release}-final.log`). Próximo: controles e integrais, sem GPUjob ativo neste registro.

**Revisão214073f:** PredictionBias RETIRADO em abadb9d. Fórmula original oscilava/absorvia metade do offset; variante correta passou constante±0,8ms/cap±1ms, mas não resolveu jitter capturado; segunda rota integral por geração também falhou no replay. Médias0,008436/0,014078ms e desvios0,818434/0,647729ms não justificam offset fixo. Experimentos em target/prediction-rejected; previsão original restaurada, checker intacto. trace_latency/frame_gap/limiar22ms removidos; aviso50ms só --log-timing.

**Ambiente da prova:** bloqueioHEVC287ms correlacionado com22/30 amostras cage esperando folio,72MiBswap; rpv29/30poll/Hyprland30/30ocioso. Helper privado target/libphase2-cage-pin.so aplica mlockall(CURRENT|FUTURE) somente ao cage em wl_display_run, limite1GiB (inicial~438MiB, VmPeak observado452MiB). Proteção CURRENT sozinha deixou1,4MiB de novas alocações em swap. Fixture16MiB futuro: vermelho2.472KiB, verde18.992KiB, nome estrangeiro0KiB. Não altera sistema/outrosapps. Script exige VmSwap0 inicial e mede por minuto.

**Buffer (a8c0708/2e7761f):** worker único é dono de demux/vídeo/áudio; consumidor try_recv com pending4, canal exclusivo de4quadros, avisos separados. Cues só na mudança de versão (entrada/expiração/busca); regressão5000cues recebe exatamente1Cues completo e4quadros, vermelho→verde. Geração protege busca/faixa; Drop fecha consumidor antes de join. Áudio compartilha relógio/fração. Pools HEVC/AV1: DPB16+pending4+canal4+atual1=25/64; incluindo conservadoramente todos os retentores44/64. Acquire falha se esgotado, não espera por lease. AV1grain tem pool adicional64. Sete regressões buffer/áudio; pixels/PTS48quadros preservados.

**Histórico de timing (não apagar/relaxar critérios):**
- Nice/niceness6 inicial: INVÁLIDO por decisão do orquestrador, target/phase2-player-invalid-nice. Setup herdando10 abortado antes de medir.
- NI0 antes do buffer:1621,10s/101073 apresentações/4perdas/1cadência/24,722ms, target/phase2-player-normal-before-buffered.
- Após Cues2e:1621,04s/101096/3perdas/0relatórios/cadência0/18,775ms, target/phase2-player-normal-after-cues-failed.
- Instrumentação apenas: episódio PASSOU1620,97s/101117/zero perdas/relatórios/cadência/8,361ms; HEVC parcial3899,11s já REPROVADO30perdas/1relatório/6cadência/285,777ms, encerrado por q. target/phase2-player-latency-before-pin. Candidato imutável target/fase2-2.11-latency.
- Cage CURRENT só: episódio1620,91s/101063/zero perdas/relatórios/cadência, mas10,638ms REPROVADO. target/phase2-player-pinned-before-prediction.
- PredictionBias experimental: controles passaram, HEVC60s teve1relatórioausente; sem integral. target/phase2-prediction-rejected-controls.
- Cage CURRENT|FUTURE/previsão original: controles passaram, H26460s3744/zero perdas/1relatórioausente/8,008ms; levou ao diagnóstico resize. target/phase2-final-controls.* (preservar antes de repetir).

**Conformidade final após todas as revisões:** H.264165arquivos/17863quadros iguais/30software; HEVC143/7902/45; AV1217/668/38; VP9433/396408/159. Total958arquivos/422841quadros, zero diferentes/validação limpa/zeroXid,3641,780s. target/review-conformance-four-final.*, target/review-conformance-four-results.json. Não houve mudança de backend depois dessa prova.

**Fuzz final CPU:** H264623549/600,016s/197streams; HEVC1212437/600s/189; VP963678908/600s/593; AV1nativo+coerência48499011/600s/279,24249506desde vazio; zero pânicos/falhas. Sementes e demais números de2.1–2.10 no plano. Revisões e decisões integralmente registradas. ZeroXid desde início da fase.

## Verificação
- 2.5 fechada: Frame CPU/GPU, dispositivo compartilhado, retenção de lease até fence, shader por imagens e upload R8/R16 sem expansão. 3 testes de bytes/stride e 1 de replay de GOP com drenagem e sem saídas duplicadas: vermelho→verde. Build release e clippy verdes; prova visual verde no Hyprland isolado 1440×900: PSNR 48,713 / 48,713 / 49,040 / 48,684 dB, quatro PNGs inspecionados, H.264 GPU com zero upload. Validação detectou parâmetros do OSD ausentes na etapa de fragmentos: declaração/envio corrigidos nos dois call-sites e repetição sem erros. Workspace com 31 testes do player e clippy verdes. Timing: duas repetições sem rastreamento deram 3.741 e 3.742 apresentações, zero perdas/relatórios ausentes/cadência incorreta; desvio 8,683 e 8,166 ms. CPU 23,71 → 3,91/3,92 s por minuto e memória 439.808 → 340.220/339.676 KiB. Busca: quatro saltos no remux, upload zero. Troca H.264 GPU→HEVC software→H.264 GPU, validação sem erros, quatro PNGs adicionais inspecionados (`target/player-controls.log`). Hyprland isolado encerrado. Parser HEVC 2.6 com VPS/SPS/PPS, VUI/HRD, scaling lists, RExt/SCC, fatias completas, POC, RPS curto/longo e bumping. 16 testes regulares verdes; 186 arquivos com oráculo e 9.511 saídas na mesma ordem, zero diferenças (`target/hevc-order-final.log`); regressões de POC de quadro não referência e de saída em EOS comprovadas em vermelho→verde. Dois vetores sem oráculo registrados no plano; ordem final verde; fuzz final 108.087 mutações / 600,013 s / zero pânicos (`target/hevc-fuzz-final.log`), sem uso de GPU para HEVC.
- 2.4 fechada: 100 mutações de entropia no remux real, semente `0x525056564b4d3031`, 3.200 quadros pós-IDR idênticos / 91,93 s / zero Xid (`target/h264-mutations-100.log`). Troca SPS 320×180→352×288: 4 quadros iguais, lease antigo preservado. Recuperação de lote FMO recusado: 48 quadros seguintes iguais. Workspace verde após revisão (`target/fase2-post-review-workspace.log`).
- Após revisão 2.2: 191/191 arquivos e 19.234 saídas iguais; fuzz 103.686 mutações / 600,029 s / zero pânicos (`target/h264-order-post-review.log`, `target/h264-fuzz-post-review.log`).
- Amostra GPU do remux: 2.000/2.000 hashes e tamanhos iguais, release 66,61 s → 45,41 s com memória HOST_CACHED para leitura; zero Xid (`target/remux-gpu-cached-sample.*`). CPU software da mesma amostra: 10,16 s. Readback só para prova, ainda sem integração no player.
- 2.3: 98 arquivos / 13.996 quadros idênticos, 0 diferentes, 97 software (70 entrelaçados, 20 profundidade/chroma, 3 perfis, 4 FMO), em coincide (`target/h264-gpu-conformance-v2.log`). Validação Vulkan sem erros; nenhum log Xid por arquivo com conteúdo. Fixtures MP4/MKV: 48 + 48 hashes/PTS iguais; lease preservado após flush e destruição (`target/h264-gpu-lease.log`). 4 testes CPU do backend; workspace, fmt e clippy verdes. Referências ausentes: I_PCM próprio validado no oráculo e 300 quadros iguais em cada MR3/MR4/MR5.
- Remux para 2.4: `/media/SSD/Filmes/Double.Indemnity.1944.REMASTERED.70th.Anniversary.Limited.Edition.1080p.BluRay.REMUX.AVC.DTS-HD.MA.2.0-BJ/Double.Indemnity.1944.REMASTERED.70th.Anniversary.Limited.Edition.1080p.BluRay.REMUX.AVC.DTS-HD.MA.2.0-BJ.mkv`, 28.464.558.058 bytes, 6.459,936 s, H.264 High 1080p 24000/1001. Amostra software: 2.000 quadros / 10,16 s / 148.352 KB. Binário anterior preservado em `target/fase2-baseline/rpv` e hash ao lado para comparação da 2.5.
- 2.2: 191/191 vídeos no escopo, 19.234 saídas iguais ao ffprobe (`target/h264-order-approved.log`), 4 FMO excluídos por decisão explícita. 12 testes regulares verdes; slots e fronteiras de fatia conferidos nos 195 vídeos. Fuzz final após os guards: semente `0x5250564832363432`, 81.466 mutações / 600,001 s / 0 pânicos / 197 streams (`target/h264-fuzz-final-v3.log`, completo `/tmp/quiet-run-x9bpvq8t.log`). Duas rodadas anteriores de 600 s também sem pânico.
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
- 2.11: primeira prova em prioridade normal reprovou quatro perdas/desvio 24,722 ms; fila de mídia corrigida com regressão vermelho→verde. Uma amostra HEVC após fila ainda reprovou na apresentação; diagnóstico gráfico de 120 s passou, causa dos bloqueios longos não provada. Próxima prova normaliza também o cage do isolado (observado em nice 10), com carga/prioridades registradas. Critério original mantido; etapa ainda aberta.
- Prova integral 2.4 inicialmente interrompida: SIGSTOP por mais de 30 s fez a espera Vulkan expirar. Repetição sem suspensão concluída às 09:55: 154.883/154.883 hashes e tamanhos iguais, zero Xid. Não pausar processos Vulkan; 80.197 hashes parciais preservados apenas como histórico, fora do gate.
- Vigiar na 2.11: três rodadas iniciais do player GPU perderam cadência (duas com comparação GPU concorrente: 39,5 e 48,3 ms; outra sem concorrente, desde o começo do filme: 434,4 ms). Sem Xid. Rastreamento de I/O e duas repetições seguintes de 60 s desde 59,9 s passaram sem perda; a causa das paradas ainda não foi provada. O caminho `/media/SSD/Filmes/...Double.Indemnity...mkv` resolve para o HD NTFS em `/media/Backup HD`. Log de quadro agora separa media/apresentação/outros; manter a prova integral do episódio na 2.11.
- **Interrupção 05/11 22:43, retomada 06/11 07:56:** o orquestrador identificou o gnome-keyring trancado impedindo leitura de credenciais. Execução retomada; revisão `target/review-2.3.md` lida e incorporada na 2.4. Nenhum Xid desde o início da fase.
- FMO: quatro arquivos fora do escopo por decisão do orquestrador, após duas rotas sem oráculo confiável (`target/h264-order-v3.log`, `target/h264-fmo-bridge.log`). Backend recusa `num_slice_groups > 1` como Unsupported antes da placa; conformance deve listar software.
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
