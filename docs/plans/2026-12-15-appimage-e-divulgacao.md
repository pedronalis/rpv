# Plano: Correção do AppImage (`v0.2.1`) e Divulgação GPL-3.0 (`15/12`–`21/12`)

## Objetivo e contratos

Corrigir a ausência de `libxkbcommon-x11` no AppImage para destravar o AppImageHub (`#13057`), adicionar seção de transparência de IA no `README.md`, e executar o calendário orgânico de divulgação da semana sem violar portões de conta, licença ou hardware.

- **Contrato de empacotamento Linux:** o AppImage inclui `libxkbcommon-x11.so.0`, `libxkbcommon.so.0`, `libxcb-xkb.so.1` e `libXcursor.so.1` em `usr/lib/` com fallback via `LD_LIBRARY_PATH` no `AppRun`, preservando prioridade das libs nativas do sistema e sem embutir `glibc`, `libX11`, `libxcb`, `libvulkan` ou `libasound`.
- **Contrato de publicação:** nenhum push, PR, release, `/retest`, remoção de fork remoto ou comentário inédito no Reddit sem autorização explícita do Pedro.

## Etapas

- [x] 1. **Respostas humanas e medição D+1 (`15/12`):** responder `@TiagoCardoso` no Diolinux Plus (`https://plus.diolinux.com.br/t/85541/3`) e `@marcothecool_lol_` no `r/foss` (`19u5tw2rwc5sy`), e salvar snapshot D+1 (`ext_stars=20`, `bin_downloads=338`) em `.preview/divulgacao-gpl3/pedronalis-rpv.jsonl`.
- [x] 2. **Kit orgânico de quarta `16/12` + lote de karma (`15/12`):** atualizar `proximos-posts.md` e `.preview/divulgacao-gpl3/kit-organico/` com `v0.2.1`, validar 5/5 no `preflight_check.py --license osi`, e salvar 5 rascunhos de karma em `.preview/divulgacao-gpl3/karma-lote-1512.md` para aprovação.
- [ ] 3. **Search Console sitemap (`15/12`):** corrigido envio no formulário (`sitemap.xml` via `pressSequentially` e `sitemap.xml?v=1`); Google Search Console manteve a linha consolidada `/sitemap.xml` (`info-drilldown` resolve para `https://pedronalis.github.io/rpv/sitemap.xml`) aguardando próxima leitura do Googlebot (`1` página indexada até `10/12`, `0` não indexadas).
- [x] 4. **Correção local do AppImage, AUR `epoch=1` e `README.md` (`v0.2.1`):** `build-appimage.sh` + `AppRun` + `smoke-appimage.py` embutindo `libxkbcommon-x11.so.0`, `libxkbcommon.so.0`, `libxcb-xkb.so.1` e `libXcursor.so.1` com `LD_LIBRARY_PATH` no fim; `epoch=1` e `libxkbcommon-x11` em `PKGBUILD`/`.SRCINFO`; seção `## AI-assisted development` no `README.md`. Provado no ramo `fix/appimage-xkb-v0.2.1` (`49411c33`): `check-release-metadata.py`, `release-bump.py 0.2.1 --dry-run`, `appstreamcli validate --no-net`, `desktop-file-validate`, `smoke-appimage.py --expect-version 0.2.1 --require-zsync --extract-only` e container `ubuntu:22.04` com `Xvfb` + `mesa-vulkan-drivers` (`--network none`, sem `libxkbcommon-x11-0` e sem `libxcursor1` no sistema: `ALIVE=yes`, `_NET_WM_NAME="rpv"`).
- [ ] 5. **Publicação `v0.2.1` (após `"publica agora"`):** gerar/assinar artefatos, mergear PR e publicar `v0.2.1`, atualizar `pedronalis/scoop-bucket`, comentar `/retest` no AppImageHub `#13057` e remover `pedronalis/Awesome-Linux-Software`.
- [ ] 6. **Onda orgânica quarta `16/12` (10h–12h BRT):** postar `r/software`, DEV.to, Hashnode, Hacker News e abrir PR no *This Week in Rust*, com checagem `reddit-status` aos 5 e 30 min e janela de respostas de 90 min.
- [ ] 7. **Nicho, Ásia e medição D+3/D+7 (`17/12`–`21/12`):** Modmail `r/animepiracy`, OpenModelDB/FMHY Discord, V2EX, `r/vulkan`, LinuxLinks, Doom9 (`19/12`), `r/rust`, Peerlist (`21/12`) e relatório `github_reach_audit.py report` em D+3 e D+7.

## Decisões tomadas

- **Não interromper `v0.2.0` em voo:** deixar a sessão paralela concluir a `v0.2.0` (ou seu CI) e publicar a correção do AppImage em `v0.2.1` a partir de `origin/main` sem conflito.
- **Fallback em `LD_LIBRARY_PATH` no fim da lista:** mantém compatibilidade nativa em distros completas e resolve distros mínimas como o runner Ubuntu 22.04 do AppImageHub.
