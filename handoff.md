# Handoff — rpv

## Estado
Branch `main`. Execução local de `docs/plans/2026-11-05-fase1-codex.md` salva; nenhum push, instalação real ou janela na sessão do Pedro.

Commits desta sequência:
- `21d1c35`: contorno de 7% e sombra deslocada.
- `20c7715`: áudio, busca, retomada, EOF e worker de legenda com regressões.
- `c6a1fd7`: implementação e provas MKV. A revisão do orquestrador reabriu resiliência; correções na worktree dele. Não editar `crates/rpv-mkv`.
- `904cf13`: MP4 próprio, fragmentos sob demanda, recuperação de pacotes e provas completas da 1.11. Revisão final pertence ao orquestrador.
- Preparação da 1.12: scripts de instalação/staging e medição real, desktop validado; conferir o commit seguinte no histórico.

Fuzz MP4 final encerrado: **4.662.196 mutações em 600,000 s, zero pânicos**, semente `0x5250564d50343031`, `target/mp4-fuzz-final-v3.log`. As campanhas anteriores foram interrompidas para incorporar requisitos novos e não contam como prova final. Sem jobs em voo e sem código deixado sem commit ao encerrar. Logs e capturas ficam nos diretórios ignorados `target/` e `test-data/`.

## Próximo
1. Orquestrador incorpora suas correções MKV e conclui a revisão MP4. O plano mantém a 1.10 reaberta; a 1.11 tem provas executadas, aguardando a revisão dele.
2. Com Pedro presente, executar os comandos abaixo para episódio inteiro com som nos dois monitores. A 1.4 ainda não atende o desvio de 10 ms no isolado.
3. Instalar somente depois das duas medições verdes. Nada foi instalado na sessão atual.

## Verificação
- 1.2: 48 quadros de cada H.264/HEVC10/AV1, total 144 hashes iguais ao FFmpeg. Cinco codecs de áudio e downmix 5.1 com canal central preservado: 3 testes da ponte verdes.
- 1.3: PSNR 48,713/49,040/48,684 dB; três capturas inspecionadas.
- 1.4 parcial: 3.727 apresentações a 62,301 Hz, zero perdas/relatórios ausentes, pior intervalo 17,350 ms; uma cadência incorreta, desvio 19,944 ms. NÃO atende ao limite de 10 ms. `target/cadence-warm.csv`, 60 s, relógio de teste, `--fps 23.976`.
- 1.5: ordenação natural e posição atômica testadas; quatro buscas ±5/60 s, duas alternâncias de fullscreen, pausa/retomada, navegação Ep 2/Ep 10 e três posições preservadas no isolado.
- 1.6: dois testes de seleção com seis assertivas; faixas restauradas também ao trocar arquivo.
- 1.7: MAE latim/japonês/árabe 2,012/6,237/1,623 de 255, todos abaixo de 12. Face 0 e wght padrão 100 iguais nos motores. Stem darkening CFF do gabarito causava 13,505 no japonês; só desligá-lo levou a 6,237. Capturas e duas diferenças inspecionadas.
- 1.8: 388 faces descobertas por cmap. Japonês: Noto Sans CJK JP, face 0, wght 650. Árabe: Noto Sans Arabic Regular, face 0, wght 650. Capturas inspecionadas e fallback misto testado.
- 1.9: vídeo 320×180 em tela 1920×1080, texto de 45 px composto depois da escala. Capturas visível/oculta e texto nítido conferidas. Contorno 3,15 px (7%) e sombra deslocada 4,15 px conferidos sobre amarelo.
- 1.10: 23 fixtures e 195.770 pacotes reais iguais. Fuzz final 600,002 s / 1.872.067 mutações / zero pânicos; mais 256.623 casos / 60 s após idioma und. Revisão de resiliência reaberta, correções com o orquestrador.
- 1.11: 17 MP4s / 2.362 pacotes idênticos no pktcmp; teste também compara metadata, extradata, duração e keyframe. Truncados faststart/fragmentado entregam 67/25 pacotes exatos até o corte. Seis testes de resiliência verdes. Regressão de AAC corrompido preserva os quadros seguintes.
- Integração final: 25 testes do player e 8 testes MP4 verdes, um fuzz longo ignorado no comando normal. Logs: `target/mp4-integration-final.log`, `target/mp4-pktcmp.log`. Release compilado por `quiet-run nice -n 10 cargo build --release -p rpv --bins -j 8`.
- 1.12 preparada: staging em `target/install-stage/usr`, três binários idênticos por cmp, desktop validado por `desktop-file-validate`, dois scripts passam `bash -n`. Instalação real não executada.

## Estacionamento
- Parada de **3,5 s aos 15,85 s da primeira rodada no M32Q**, sem explicação provada; vigiar na 1.12. Suspeita antiga de reconexão de monitor, ainda não confirmada.
- 1.4 ainda reprova o limite de 10 ms no isolado. Prova integral com som a 165/144 Hz e instalação pertencem ao orquestrador com Pedro na 1.12.
- O isolado anuncia 165 Hz, mas entrega cerca de 62,4 Hz; áudio indisponível (ALSA Host is down). Relógio de teste não prova som real.
- A revisão MKV encontrou requisitos de resiliência não atendidos; não vender a 1.10 como fechada até incorporar a worktree do orquestrador. Não abrir novos revisores: a revisão 1.10/1.11 fica com ele.
- Limites do MP4 estão em Decisões: sem moov disponível não há configuração/tabela recuperável; não segue crescimento do arquivo sem reabrir; DRM, ALAC, timed text e edit lists complexas são ignorados por faixa. Busca distante em fragmentado indexa cabeçalhos até o alvo.
- Gamescope headless proibido. Testes gráficos só por `hypr-isolado`, um por vez, down ao acabar; XID-ALERT exige parar e registrar. Arquivos em /media/SSD são somente leitura.

## Comandos exatos da 1.12 — somente com Pedro presente
Executar depois de incorporar as correções MKV e concluir a revisão MP4. A tela real abre com som; estes comandos NÃO foram executados nesta sessão. O seletor `HDMI` usa a saída HDMI do XG32V; o script exige frequência medida a1% do alvo, áudio real e checker verde.

```bash
cd /home/pedro/dev/active/rpv
quiet-run nice -n 10 cargo build --release -p rpv --bins -j 8
episode='/media/SSD/Animes/GNOSIA.S01.1080p.CR.WEB-DL.AAC2.0.H.264.DUAL-Lucano22/GNOSIA.S01E01.Starting.Point.1080p.CR.WEB-DL.AAC2.0.H.264.DUAL-Lucano22.mkv'
scripts/verify-monitor.sh DP-4 165 "$episode" && \
scripts/verify-monitor.sh HDMI 144 "$episode" && \
scripts/install.sh
desktop-file-validate "$HOME/.local/share/applications/rpv.desktop"
```

Os scripts criam uma pasta única emtarget para cada monitor e estado de retomada vazio, rodam o episódio inteiro sem relógio de teste, recusam erro de áudio, verificam `--fps 23.976` e a frequência medida. Não tirar capturas durante a medição. Vigiar a parada de3,5s no M32Q; guardar CSV e log do player mesmo se falhar. Instalação grava origem/branch/hashes em`~/.local/share/rpv/build-info.txt` e cria a entrada “Abrir com”, sem alterar o player padrão.
