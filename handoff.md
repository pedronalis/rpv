## Estado
Atualizado: 2026-11-25 11:45
- Instalado em `~/.local/bin/rpv`: binário `aa4a802c…` construído de `feat/final` `bff442d` (redes R1L 1x e R2G 2x,
  Interface nova, correção do fechamento ao mudar opção de imagem). Origem agora: `main`, que tem o mesmo código de
  `bff442d` (só testes a mais). O worktree `rpv-dobro` citado em `~/.local/share/rpv/build-info.txt` foi removido.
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
- Sem remoto configurado: nada foi enviado.
- Histórico até 25/11: `docs/history/handoff-ate-2026-11-25.md`.

## Próximo
Esperar o Pedro usar o player; se ele disser "mede", medir 576p e 4K no Hyprland isolado numa cópia do binário `aa4a802c…`.
Trabalho novo sai da `main`.

## Verificação
- `sha256sum ~/.local/bin/rpv` deve dar `aa4a802cd0e61981bf9b87b0ea41fa95caf64d24bc721f6efbdd57d791e7d177`.
- Fechamento corrigido: `PKG=bin-fix python3 target/dobro/merged/repro-edge.py 6 no` (na `main`) →
  "round 0..5: alive". Com `PKG=bin-merged` (versão antiga) cai no round 0.
- Pode morder: outro dono novo de `DeviceContext` fora de `Gpu` reabre o mesmo crash
  (`docs/solutions/vulkan-device-replaced-crash.md`). No isolado, a 1ª abertura de 1080p às vezes desliga a rede
  por "could not keep up" (placa fria); não conferido se acontece na tela do Pedro.
- Retornos: `target/installed-before-fix-reopen.otaqSRf0/`, `installed-before-final-ui.qYfDzwgk/`,
  `installed-before-final-r2g.8sPfRMJZ/` (este tem a R2F como rede alternativa).

## Estacionamento
- `crates/rpv-vkvideo/tests/motion_gpu.rs:1655` lê `~/dev/worktrees/rpv-ritmo/target/motion-f3` por caminho fixo
  (teste ignorado; os dados não existem desde 18/11).
- Sem medir: 576p/540p (DVD) e 4K.
