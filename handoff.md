## Estado
Atualizado: 2026-11-25 11:45
- Instalado em `~/.local/bin/rpv` (26/11 09:10): binário `592b379d…` da branch `espreme2/2026-11-25` commit `0641029`
  (sobre `espreme/2026-11-25` `e3a2f14` e `main` `6008790`). Redes de restauração com metade do custo, saída idêntica
  (2x 720p 8,73 → 4,00 ms; 1x 1080p 6,90 → 3,69 ms); pausado não redesenha (62 → 0 quadros/s); primeira abertura fria
  4,9 → 2,6 s. Branches não juntadas na `main`. A revisão cruzada dos dois despachos não rodou (cota do Codex); revisão
  por sessão Opus (26/11): sem crash nem perda; um defeito menor, no Estacionamento.
  Relatórios: `~/.cache/espreme/rpv/20261125{,-r2}/relatorio.md`. Retorno: `target/installed-before-espreme2-20261125/`
  (binário `d69c42f7…` de `e3a2f14`, e os custos de rede antigos em `rede/`, que estavam em `~/.cache/rpv/rede`).
  Pacote do Windows novo: `~/dev/worktrees/rpv-espreme2-20261125/target/windows-espreme2/rpv-windows.zip`
  (`11d9c664…`); só abriu no Wine. No PC do testador, apagar `%LOCALAPPDATA%\rpv\rede` antes.
- Limpeza final de 25/11: na `main` só ficam `main` e `feat/restauro2-lab` (worktree `~/dev/worktrees/rpv-restauro2-lab`,
  único com o treinador e os dados de treino). Todos os outros worktrees e ramos foram removidos.
  - Ramos fora da `main` e clones soltos: guardados como etiquetas `git tag -l 'archive/*'` (pilotos r2e/r2f/r2g, R1b,
    wma-voice, guin14, diag, startup-context, interface, H.264 do local-glm, trials ass/pgs, dsh2, review).
    Voltar: `git switch -c <nome> archive/<nome>`.
  - Mudanças não salvas dos worktrees: `target/arquivo-worktrees/<worktree>.patch` (1ª e 2ª linhas dizem a base;
    aplicar com `git apply --binary` sobre ela).
  - Provas do fechamento e binários de comparação movidos de `rpv-dobro` para `target/dobro/` da `main`.
- Entrou na `main`: 5 arquivos de teste do WMA Voice (11 e 19 kbit/s, corte de 2 s, wmav_8) com teste contra o FFmpeg;
  os testes do laboratório rodam na `main` sem o treinador.
- O teste `inflated_open_measurement_keeps_up_on_a_normal_card` (simulador de interpolação) falha desde 21/11 com um
  par atrasado (11,06 ms, fase 5); agora está marcado como ignorado com o motivo. A instalação atual já tinha sido
  provada pulando ele.
- Windows (etapa 8 do plano mestre), 25/11: o workspace compila para `x86_64-pc-windows-gnu`; `rpv.exe` de `a2751ea` (pacote atual: commit seguinte, com relógio local e frequência do monitor)
  linkado com o mingw64 (instalado hoje) toca no Wine dentro do Hyprland isolado: janela, decodificação Vulkan Video,
  present_wait2 e interface. Som não provado (o isolado não tem saída de áudio). Pacote para testador:
  `target/windows/rpv-windows.zip` (sha256 `ad489fa7…`): `bin/rpv.exe` sem símbolos, `share/rpv/models`,
  `abrir.bat` (copia o `rpv.conf` do Pedro para `%APPDATA%\rpv` na primeira vez e grava `log.txt`).
  Os caches de análise e de custo da rede caíam sem `HOME` no Windows: agora usam `LOCALAPPDATA`; no Wine a
  rede de anime liga igual ao Linux no mesmo trecho de Bokurano (2x não acompanha no isolado, fica a 1x).
  Pacote refeito às 15:02 (sha256 `5d61cec8…`): `rpv.conf` em Completa (`interp=all`) e a rede de movimento sem o
  limite de 1080p. No Wine a 165 Hz, restauração desligada: 480p 683, 720p 675 e 1080p 747 pares em 35 s; borda
  direita do 480p (854, não múltiplo de 64) conferida num dump do motor; 4K recusado na abertura (32 ms por par).
  Com restauração ligada a rede de movimento fica de lado (regra "qualidade vence"). A 60 Hz ela sempre desliga.
  Testador (João) relatou 25/11: nenhuma interpolação funciona no Windows dele. Suspeita: placa sem decodificação
  Vulkan Video, que desliga imagem e interpolação juntas (`image-quality=compatibility`). Falta o `log.txt` dele.
- Sem remoto configurado: nada foi enviado.
- Histórico até 25/11: `docs/history/handoff-ate-2026-11-25.md`.

## Próximo
Esperar o Pedro usar o player; se ele disser "mede", medir 576p e 4K no Hyprland isolado numa cópia do binário `aa4a802c…`.
Trabalho novo sai da `main`.

## Verificação
- `sha256sum ~/.local/bin/rpv` deve dar `592b379da728134461dbebf4d5a87a85d7e940e9484e831990fc4e187cdcad05`.
- Fechamento corrigido: `PKG=bin-fix python3 target/dobro/merged/repro-edge.py 6 no` (na `main`) →
  "round 0..5: alive". Com `PKG=bin-merged` (versão antiga) cai no round 0. Não rodado de novo depois da mudança
  de pasta (os caminhos que ele usa existem).
- Pode morder: outro dono novo de `DeviceContext` fora de `Gpu` reabre o mesmo crash
  (`docs/solutions/vulkan-device-replaced-crash.md`). No isolado, a 1ª abertura de 1080p às vezes desliga a rede
  por "could not keep up" (placa fria); não conferido se acontece na tela do Pedro.
- Retornos: `target/installed-before-fix-reopen.otaqSRf0/`, `installed-before-final-ui.qYfDzwgk/`,
  `installed-before-final-r2g.8sPfRMJZ/` (este tem a R2F como rede alternativa).

## Estacionamento
- Painel de informação: depois de pausar e voltar em menos de 1 s, a contagem de "atualizações perdidas" pula
  (~71 numa pausa de 0,5 s a 144 Hz), porque o pausado não apresenta mais nada (branch `espreme2`, `6f39efe`).
  Só o número do painel; nada decide por ele. Conserto: zerar `last` de `MissedRefreshes` ao segurar a imagem parada.
- `crates/rpv-vkvideo/tests/motion_gpu.rs:1655` lê `~/dev/worktrees/rpv-ritmo/target/motion-f3` por caminho fixo
  (teste ignorado; os dados não existem desde 18/11).
- Os vetores de teste da rede (`target/phase9/vectors`) estavam no `rpv-restauro2-nn`, removido. As provas de placa
  da rede em `crates/rpv-image-vk/tests/restore/neural.rs` pulam caladas sem eles: regenerar com
  `lab/nn/vectors.py <pasta>` no worktree do lab e passar `RPV_NN_VECTORS=<pasta>` antes de rodá-las.
- Simulador de interpolação: o teste ignorado acima pede uma decisão (ajustar o simulador ou o limite).
- O worktree do lab segue no commit antigo (handoff e regras velhos); antes de treinar de novo: `git -C ~/dev/worktrees/rpv-restauro2-lab merge --ff-only main`.
- `scripts/blend-proto.py` tem `--data` padrão em `rpv-ritmo/target` (protótipo; dados apagados em 18/11).
- O roteiro de medição de ritmo no isolado (`target/f5-isolado/`, citado nos planos até 22/11) não existe mais: estava
  no `target/` de algum worktree removido (nesta limpeza ou na de 18/11). O método vigente é a skill
  `hyprland-isolado`; medir 576p/4K vai precisar remontar o roteiro.
- Sem medir: 576p/540p (DVD) e 4K.
- Windows, buracos sem equivalente: prioridade das threads de fundo não baixa; HDR automático só no Hyprland;
  som (WASAPI) e ritmo nunca provados numa máquina Windows real (o testador do Pedro tem placa sem RTX).
