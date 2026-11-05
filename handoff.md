# Handoff — rpv

## Estado
Execução autorizada integral de `docs/plans/2026-11-05-fase1-codex.md`, etapas 1.2–1.12, nesta sessão, sem perguntas e sem instalação/monitores reais. Branch `main`, base inicial `f54fccc`; commits locais por etapa até 1.9 (último fechamento `8e8f3b5`). Nenhum push.

Feitas: contratos e ponte FFmpeg, YUV Vulkan, controles/posição atômica, faixas, rasterizador/atlas próprios, SRT/ASS simples, barra. Texto corrigido: quads em resolução do swapchain após escala; fonte variável a650 por cmap/fallback, contorno7% e sombra deslocada. Etapa1.4 tem áudio/clock implementados; orquestrador determinou prova parcial a~62,4Hz no isolado,165Hz com som fica na1.12 com ele.

Em voo: demuxer MKV próprio já compara23fixtures e195.770pacotes do episódio real GNOSIA sem diferença. Campanha final de mutação de600s em `target/mkv-fuzz-final.log`; não marque1.10 sem ler o resultado. Revisão independente pelo agente `review_phase1` (modelo solicitado gpt-6.1-sol/xhigh; metadado efetivo não exposto). Achados de áudio/busca/retomada/EOF corrigidos com regressões; rechecagem solicitada. MP4 ainda não implementado.

Mudanças ainda sem commit incluem1.10, correções de áudio/persistência, formatação geral, worker limitado para rasterização de legendas e ajustes de contorno/sombra da1.9. Não reverta. A sessão principal implementa; subagente só revisa, conforme regra global.

## Próximo
1. Ler `target/mkv-fuzz-final.log`, revisão independente e prova de cadência `target/cadence-partial-final.csv` (player release,60s no Hyprland isolado; encerrar isolado só depois que o player sair). Fechar1.10 com commit após correções/provas.
2. Implementar1.11: MP4 próprio (stbl/fragmentado/elst), pktcmp e mutação600s.
3. Preparar1.12 (script de instalação/desktop e comandos reais) sem instalar, sem abrir janela na sessão do Pedro; revisão/checks finais e relatório completo.

## Verificação
-1.2:48quadros H.264+48HEVC10+48AV1 com hashes iguais ao framemd5; cinco codecs de áudio decodificados. A ponte agora faz downmix estéreo preservando canal central (teste5.1).
-1.3: PSNR48,713/49,040/48,684dB; capturas inspecionadas.
-1.7: erro de cobertura FreeType2,012/6,237/1,623 de255 (latim/japonês/árabe), limite12 preservado. Causa da reprovação japonesa13,505: stem darkening CFF no gabarito; só desligar essa propriedade trouxe6,237. Face0 e eixo padrão100 confirmados nos dois motores. Diferenças PNG inspecionadas.
-1.8: descoberta automática388faces, Noto Sans CJK JP e Noto Sans Arabic, peso650; capturas e fallback misto conferidos.
-1.9:320×180 em1920×1080, texto45px depois da escala; capturas de barra visível/oculta e contorno3,15px/sombra4,15px sobre amarelo inspecionadas.
-Player:23testes verdes (relógio/silêncio, PTS de áudio atrasado, fase44,1→48kHz, descarte pré-busca, posições e faixas, EOF com/sem duração e áudio mais longo, worker de legendas); ponte3testes; fontes4testes. Build release verde por `quiet-run nice -n 10 cargo build --release -p rpv --bins -j 8`.
-MKV:23fixtures (3vídeos×5áudios+8básicos), metadata/extradata/attachments e pacotes. Arquivo real GNOSIA:195.770pacotes iguais. Primeiro fuzz600s/2.298.991mutações/0pânicos (versão anterior às últimas correções); repetir/usar campanha FINAL.
-Comandos build/test sempre `quiet-run nice -n 10 cargo ... -j 8`. `cargo fmt` usa quiet-run/nice sem-j (a ferramenta não aceita).

## Estacionamento
- Parada de 3,5 s da primeira rodada no M32Q: causa ainda sem explicação; vigiar na 1.12.
- Revisões 🔍 da 1.10 e da 1.11 serão feitas pelo orquestrador do lado dele; não abrir novas revisões nesta sessão.
-Prova integral com som no M32Q165Hz e XG32V144Hz fica com o orquestrador na1.12; NÃO instalar nesta sessão.
-Isolado anuncia165Hz mas entrega~62,4Hz mesmo forçando modo; áudio indisponível (ALSA Host is down). Usar relógio de teste e registrar números reais, sem vender como som verificado.
-Primeira medição parcial anterior ao worker de legenda:3.043quadros,62,220Hz,7perdas,2cadências incorretas,desvio26,128ms (interrompida antes de60s; não é prova final). Rasterização síncrona causava pausas; worker/prefetch e nova medida em andamento.
-Gamescope headless proibido. Nunca hyprctl/grim/wtype/wl-copy diretos; só `hypr-isolado`, um por vez, down ao acabar. Se XID-ALERT aparecer, parar e registrar.
-Arquivos em /media/SSD são só leitura; fixtures/capturas/logs ficam em test-data/ e target/ (ignorados pelo git).
