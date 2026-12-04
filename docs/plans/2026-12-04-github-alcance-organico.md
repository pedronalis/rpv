# Plano: Alcance orgânico no GitHub e distribuição do `rpv`

**Objetivo:** transformar a página do repositório `pedronalis/rpv` numa vitrine de alta conversão (antes×depois real, vídeo do modo Câmera, slider 1440p, metadados calibrados e transparência de licença), executar uma janela coordenada de lançamento de 24–48h para atingir o GitHub Trending Rust e implantar canais contínuos compatíveis com a licença Source-Available.

## Contratos e guardas

- **Licença (`LICENSE`):** Source-Available (`All Rights Reserved`). Nunca chamar o `rpv` de "open source" ou "FOSS"; declarar explicitamente "source-available, gratuito para uso pessoal". Excluir automaticamente canais incompatíveis (SignPath gratuita, HelloGitHub, Scoop Main, `r/selfhosted`, `r/mpv`, Lobsters em conta nova).
- **Fluxo Git:** todo trabalho local em feature branch + PR; **nunca** rodar `git push`, abrir PR ou commitar `handoff.md` sem aprovação explícita do Pedro ("publica agora").
- **Provas visuais:** nunca abrir janelas na tela real do Pedro e nunca usar `~/.local/bin/rpv` diretamente — usar cópia em `target/showcase-bin/rpv` dentro de `hypr-isolado`, conferindo os resultados em `.preview/github-showcase/` no Visor do Ostler.
- **Anti-slop visual:** não usar barras laterais coloridas grossas em cards/caixas; usar contraste tonal e borda fina `1px`.

---

## Fase 1 — Arrumar a vitrine e o repositório antes de divulgar (3–5h)

- [x] **1.1 Metadados e comunidade no GitHub:** atualizar `description` (`anime`, `no FFmpeg`, `upscaling`, `frame interpolation`), configurar 20 `topics` (mix amplos + nichos de baixa concorrência) e ativar `Discussions`.
  - *Prova:* `gh api repos/pedronalis/rpv --jq '{topics_count: (.topics|length), has_discussions}'` retornou `20` e `true`; `gh api "search/repositories?q=repo:pedronalis/rpv+anime" --jq '.total_count'` subiu de `0` para `1` em 2026-12-04.
- [x] **1.2 Provas visuais reais (1440p + 60 fps + Social Preview):**
  - `docs/readme/before-after.png` (`1920×1260`, `574,1 KB` PNG — recortes 6× pixel-exatos `Original` vs `Redrawn` em `Kaiji 480p` e `Bokurano 720p` com grão preservado).
  - `camera-demo.mp4` (`1280×720 @ 60 fps`, `1,4 MB` H.264 — split-screen sincronizado `Original 26,3 quadros únicos/s` vs `rpv Camera 57,4 quadros únicos/s` medidos em `hypr-isolado`), publicado em `https://github.com/user-attachments/assets/54205dc0-38c2-45b1-9b82-9be3327b5637` (`HTTP/2 302 -> video/mp4`).
  - `social-preview-1280x640.png` (`1280×640`, `174,0 KB` PNG, fundo sólido `#0b0b0c`), enviado e verificado via GraphQL (`usesCustomOpenGraphImage: true`, `https://repository-images.githubusercontent.com/1480850322/3742e19b-3b78-487d-958b-49700814b0c7`).
  - `site/assets/{480p,720p}-{orig,rpv}.webp` (`2560×1440`, `540 KB` no total).
- [x] **1.3 Atualizar os 4 READMEs (`README.md`, `README.pt-BR.md`, `README.zh-CN.md`, `README.ja.md`):** vitrine `docs/readme/before-after.png`, link para o slider 1440p, vídeo MP4 nativo `user-attachments/assets/54205dc0-38c2-45b1-9b82-9be3327b5637` do modo `Câmera`, seção técnica "Built from scratch, no FFmpeg" e bloco explícito Source-Available + SmartScreen / `SHA256SUMS.txt`.
- [x] **1.4 GitHub Pages (`site/index.html` + `.github/workflows/pages.yml`):** publicado na `main` (deploy `47377473237`, `HTTP/2 200` em `https://pedronalis.github.io/rpv/` e `assets/480p-rpv.webp`) e configurado em `--homepage`.
- [ ] **1.5 Templates `.github/` e scan Windows — templates versionados na `main`; falta scan manual no VirusTotal e Microsoft WDSI (exigem validação humana/CAPTCHA):** `.github/ISSUE_TEMPLATE/{bug_report.yml,config.yml}` e `.github/PULL_REQUEST_TEMPLATE.md` no ar.

---

## Fase 2 — Janela coordenada de lançamento (24–48h · terça ou quarta, 10h–13h BRT)

- [x] **2.1 Publicação da Fase 1 na `main` + uploads no GitHub:** PR #4 mergeado (`6dc1ea6`), GitHub Pages `HTTP/2 200`, `homepage`, Social Preview e MP4 nativo no ar.
- [ ] **2.2 Disparo coordenado em 24–48h (textos autorais revisados pelo Pedro):**
  - `T+0h`: **Show HN** + 1º comentário técnico transparente.
  - `T+1h`: **`r/rust`** (post técnico substantivo — habilita curadoria no *This Week in Rust*).
  - `T+6h..18h`: **V2EX** (`分享创造`), **`ruanyf/weekly`** (`【软件自荐】`), **Zenn/Qiita** (`ソースコード公開（個人利用無料）`) e **X JP**.
  - `T+24h`: **`r/htpc`** (comparativo visual + slider 1440p, após conferir regras da barra lateral).
  - *Prova:* links publicados e monitoramento ativo das respostas nas primeiras 4h de cada canal.

---

## Fase 3 — Motores perenes (semanas 2 a 6)

- [ ] **3.1 Winget (`microsoft/winget-pkgs`) — PR #497153 aberto (`https://github.com/microsoft/winget-pkgs/pull/497153`); aguarda aceite da CLA pelo Pedro (`@microsoft-github-policy-service agree`) e conclusão do pipeline:**
  - `rpv-inno.exe` (`33.223.773 B`, SHA-256 `cf97112a...`) compilado sob `cpu-proof-guard.py --heavy`, provado com `/VERYSILENT /CURRENTUSER` em `sealed-wine.sh` (`SILENT_INNO_OK`, 9 modelos + `auto-update=yes`), anexado ao Release `v2026.12.3` com `SHA256SUMS.txt` atualizado e manifestos YAML `1.28.0` em `packaging/windows/winget/pedronalis.rpv/`.
- [ ] **3.2 Linux (`AUR` + `AppImageHub`) — PR #13057 aberto no AppImageHub (`https://github.com/AppImage/appimage.github.io/pull/13057`); AUR pronto aguardando conta/chave SSH:**
  - `rpv-x86_64.AppImage` recompilado do commit `5e723c9` (SHA-256 `c62a6281...`) já com `usr/share/metainfo/rpv.appdata.xml` embutido, validado por `appstreamcli validate --no-net`, aprovado sob `xvfb-run` + `lavapipe` (`LAVAPIPE_RC=0`, `video uploaded_bytes=5961600`) e atualizado no Release `v2026.12.3`.
  - `packaging/linux/aur/{PKGBUILD,.SRCINFO}` atualizados para `c62a6281...`.
- [ ] **3.3 Scoop & Chocolatey — bucket próprio no ar; `Extras` aguarda ≥100★:**
  - `rpv-windows-x86_64.zip` (`35.554.797 B`, SHA-256 `a528f426...`, com `auto-update=yes`) publicado no Release `v2026.12.3` e bucket público `https://github.com/pedronalis/scoop-rpv` (topic `scoop-bucket`) publicado com `bucket/rpv.json`.
- [ ] **3.4 Pós-tração e canais condicionais:** PR em `awesome-rust` após >50★; artigo técnico escrito por humano para PR no *This Week in Rust*; avaliar **Flathub** (após histórico de releases, build com `auto-update=no`) e **Microsoft Store** (após confirmar elegibilidade do Brasil em `storedeveloper.microsoft.com`, avaliando build MSIX separada com `auto-update=no` e Política de Privacidade).

---

## Medição contínua (D+0, D+1, D+3, D+7 e semanal)

- [ ] **4.1 Acompanhamento via `gh api` (janela de 14 dias):** registrar snapshots diários de `traffic/views`, `traffic/clones`, `traffic/popular/referrers`, `stargazers` (`star+json` em 14d excluindo `pedronalis`) e downloads de release.
  - *Portões de decisão:* `search_anime_hit == 1` após Fase 1; meta de `>= 30` estrelas novas em 24h na Fase 2 e `>= 50` em 7 dias; revisar vitrine/licença se conversão ficar abaixo de `~1,5%` com `> 300` visitantes únicos.

## Riscos e mitigações

- **Backlash por licença:** nunca escrever "open source"; deixar explícito logo no topo que é source-available gratuito para uso pessoal.
- **Desconfiança por `.exe` não assinado:** explicar o aviso do SmartScreen, publicar `SHA256SUMS.txt` e submeter ao VirusTotal/WDSI antes do anúncio.
- **Vídeos ou capturas enganosas / telas pausadas:** todas as capturas `Original` vs `Redrawn` vêm de `--dump-frame` do motor no `hypr-isolado`, e o vídeo `Câmera` vem de gravação real 60 fps em reprodução contínua.
