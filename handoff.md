# Handoff — rpv

## Estado
Branch `main`. Fase 1 implementada; faltam só as medições reais nos dois monitores e a instalação (1.12). Nenhum push, nada instalado.

- 1.10 (MKV) fechada com a revisão incorporada: abertura sem ler o arquivo inteiro, resiliência por faixa e por pacote, CodecIDs legados.
- 1.11 (MP4) com os 10 achados da revisão corrigidos e cobertos por teste.
- 1.4: o áudio agora espera os quadros já enfileirados ao sair do preroll; desvio no isolado caiu de 19,9 para 9,3 ms. Prova com som real fica para a 1.12.
- Lint da toolchain nova (clippy 1.98) e `cargo fmt` aplicados no workspace.

## Próximo
2.1–2.10 e TODAS as revisões fechadas. Branch main, HEAD 5e891e0; só documentação de fechamento atualizada depois desse commit.

**2.11 EM EXECUÇÃO (06/11, ~16h29):** `target/verify-phase2-player.py`, wrapper `target/phase2-player-final.*`. Somente Hyprland isolado, um lote GPU por vez, sem reinstalação. Controles/capturas dos quatro codecs + grão/fallback, amostras CPU/RSS de 60 s antes/depois, depois episódio inteiro (1.620,096 s) e filme HEVC 4K inteiro (6.173,888 s). Previsão ~2h15, custo zero. Só marcar 2.11 com timing verde, zero upload nativo, seis capturas inspecionadas, zero Xid e isolado desligado. Script/guard param no primeiro Xid. Nenhum outro job nosso ativo.

**Conformidade final após TODAS as correções:** H.264 165 arquivos / 17.863 quadros iguais / 30 software; HEVC 143 / 7.902 / 45; AV1 217 / 668 / 38; VP9 433 / 396.408 / 159. Total 958 arquivos / 422.841 quadros iguais, zero diferentes, validação limpa, zero Xid. `target/review-conformance-four-final.*`, `target/review-conformance-four-results.json`. Duração total 3.641,780 s (VP9 3.191,355 s). Kernel desde início da fase também sem Xid.

**Checks:** 161 testes regulares verdes, fmt/clippy/build release verdes. Fuzz final CPU: H.264 623.549/600,016 s/197 streams, HEVC 1.212.437/600 s/189, VP9 63.678.908/600 s/593, todos sem pânico. AV1 nativo+coerência 48.499.011/600 s/279, 24.249.506 desde vazio, zero falhas. Seeds e logs no plano. Regra única abertura/recuperação, recuperações SEI/CRA/hidden-key/intra-only, imagens pares, leases e resize nos quatro, grão 18 variantes/72 hashes, tudo registrado no plano e no commit. Casos estáticos SVC/limites mínimos/FMO também documentados. Cota lida por último: 41%.

Roteiro preparado da 2.11: `target/verify-phase2-player.py` dirige quatro codecs, 16 buscas, quatro trocas e capturas; mais duas buscas/captura em AV1 4K com grão e em H.264 High 10 Intra pela ponte; mede CPU/RSS em amostras de 60 s antes/depois; reproduz GNOSIA inteiro (1.620,096 s) e HEVC 4K inteiro (6.173,888 s), com timing, zero upload e Xid. Fixtures de 130 s em target/phase2-player-fixtures. Só iniciar após a conformidade VP9, com um único lote GPU e Hyprland isolado (TTL 10.800 s); sem instalação. Previsão de reprodução integral: 129,9 min, mais amostras e controles; custo zero.

0. Fase 2 em execução: `docs/plans/2026-11-05-fase2-vulkan-video.md`, pedido `docs/plans/2026-11-05-fase2-codex.md`. 2.1–2.10 fechadas; último commit 11893e6 (2.10). Revisão transversal 2.3/2.7/2.9 é o próximo trabalho obrigatório, antes da 2.11. 2.11 preparada, sem execução ainda. Fechamento/commits seguem a ordem do plano. Revisão 2.3 incorporada na 2.4/2.5. Nada instalado, nenhum push. Nenhum Xid desde o início da fase.

2.9 aprovada: 217 arquivos / 668 hashes iguais / zero diferentes / 38 software / validação limpa / zero Xid (`target/av1-gpu-conformance-final.*`). SVT-AV1 4K10 com grão, 60 s: 1.439/1.439 hashes e tamanhos iguais ao libdav1d em 42,19 s, 578.832 KiB; taxa sem download 100 quadros / 3,210 s / 31,157 quadros/s (`target/av1-4k-grain-{gpu-full,bench}.*`). Header nativo desliga o grão e normaliza CDEF/restauração (vermelho→verde). Fixture: 48 hashes+PTS iguais, lease preservado; busca e pacote recusado: 144 hashes+PTS iguais. Empate de OrderHint corrigido com teste vermelho→verde; ordem final 255 arquivos / 760 saídas / zero diferenças; fuzz final 14.398.866 mutações / 600,000 s / zero pânicos (`target/av1-fuzz-skip-tie-final.log`). Oito testes regulares do parser, workspace, clippy e release verdes. Regressão do recurso compartilhado: H.264 96 e HEVC 48 hashes iguais. Candidato imutável em target/fase2-2.9, base/patch/hash ao lado. Oráculo com -noautoscale preserva trocas de resolução reais; a escala automática anterior causava quatro falsos diferentes. Nenhum processo GPU em voo ao fechar a 2.9.

2.7: sessão comum H.264/HEVC, preflight transacional e ponte para formatos/perfis/níveis não anunciados. Prova final HEVC: 143 arquivos / 7.902 quadros iguais / 45 software / zero diferenças, validação limpa e zero Xid (`target/hevc-gpu-conformance-final.*`). Oito dos 151 anteriormente aceitos declaram nível acima do máximo da RTX e agora são recusados antes da placa. Probe confirma máximo StdVideo H.264 15 (5.2), HEVC 11 (6.1); Main10 8 bits e Main Still Picture também anunciados. Regressão H.264 final: 165 iguais / 17.863 quadros / zero diferentes / 30 software (`target/h264-gpu-conformance-final.*`), validação limpa e zero Xid.

HEVC: 48 hashes+PTS iguais e lease após destruição; mais 144 hashes+PTS iguais em replay, flush e pacote recusado (`target/hevc-recovery-seek.*`). PPS pré-carregado e SLNR corrigidos com testes CPU vermelho→verde; NUT: 68 hashes iguais depois da correção. Ordem repetida: 186 arquivos / 9.511 saídas iguais (`target/hevc-order-slnr.log`). Fuzz final posterior às duas correções: 82.912 mutações / 600,004 s / zero pânicos / 189 streams (`target/hevc-fuzz-slnr-final.log`). Workspace, clippy e build release finais verdes (`target/hevc-2.7-final-*.log`).

4K HDR: fonte `/media/SSD/Documentarios/The.Commandant's.Shadow.2024.2160p.WEB-DL.DD+5.1.DoVi.HDR.H.265-SHIIIT.mkv` (14.349.863.240 bytes, 6.173,888 s, Main10 3840×2160 a 24000/1001). Oráculo CPU completo concluído: 148.025 quadros / 4.693,98 s / 863.424 KiB, quatro threads (`target/hevc-4k-oracle-full.result.txt`). Taxa sem download: 1.000 quadros / 5,460 s / 183,146 quadros/s. Download de prova: amostra de 200 quadros passou em 5,92 s com quatro leitores (antes 23,39 s); resultados escritos em ordem e sem alteração do player. Comparação GPU integral concluída às 11:46:16 por `target/run-hevc-full-proof.py`: 148.025/148.025 hashes e tamanhos idênticos / 3.474,22 s / 586.912 KiB / validação limpa / zero Xid (`target/hevc-4k-gpu-full.result.txt`). Candidato imutável em `target/fase2-2.7/rpv-vkmd5`, SHA-256 `9d2ad674badb6732107ff3f8737bc625f5bd2fa98b9cdaef530a72940e4be40a`; base e patch completos ao lado. Custo financeiro zero. Não suspender processos Vulkan com SIGSTOP.

1. Com Pedro presente e avisado (abre tela e som): comandos da seção final, M32Q e depois XG32V.
2. Instalar só depois das duas medições verdes.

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
