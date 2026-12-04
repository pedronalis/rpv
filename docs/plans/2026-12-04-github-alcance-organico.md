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
- [ ] **1.2 Provas visuais reais (1440p + 60 fps + Social Preview) — peças prontas localmente em `.preview/github-showcase/` e `docs/readme/`; falta upload do Social Preview e do MP4 na UI do GitHub ao publicar:**
  - `docs/readme/before-after.png` (`1920×1260`, `574,1 KB` PNG — recortes 6× pixel-exatos `Original` vs `Redrawn` em `Kaiji 480p` e `Bokurano 720p` com grão preservado).
  - `.preview/github-showcase/camera-demo.mp4` (`1280×720 @ 60 fps`, `1,4 MB` H.264 — split-screen sincronizado `Original 26,3 quadros únicos/s` vs `rpv Camera 57,4 quadros únicos/s` medidos em `hypr-isolado`).
  - `.preview/github-showcase/social-preview-1280x640.png` (`1280×640`, `174,0 KB` PNG, fundo sólido `#0b0b0c`).
  - `site/assets/{480p,720p}-{orig,rpv}.webp` (`2560×1440`, `540 KB` no total).
  - *Prova:* inspeção visual via `read_file` e preview em `.preview/github-showcase/index.html` no Visor do Ostler.
- [ ] **1.3 Atualizar os 4 READMEs (`README.md`, `README.pt-BR.md`, `README.zh-CN.md`, `README.ja.md`) — prontos localmente; falta inserir a URL `user-attachments/assets/...` do MP4 ao publicar:** vitrine `docs/readme/before-after.png` acima da dobra, link para o slider 1440p, marcador `TODO(publish)` para o MP4 nativo do modo `Câmera`, seção técnica "Built from scratch, no FFmpeg" e bloco explícito Source-Available + SmartScreen / `SHA256SUMS.txt`.
  - *Prova:* auditoria de texto nos 4 arquivos confirmando ausência do termo "open source" aplicado ao `rpv` e todos os caminhos válidos.
- [ ] **1.4 GitHub Pages (`site/index.html` + `.github/workflows/pages.yml`) — arquivos prontos localmente; falta habilitar Pages no GitHub + `homepage` após merge na `main`:** slider interativo antes×depois 1440p com zoom `2,4×`, links diretos para releases e SEO orgânico limpo (`mpv Anime4K alternative`, `anime upscaler player`).
  - *Prova:* slider conferido no preview local do Ostler; após publicar na `main`, validar HTTP 200 em `https://pedronalis.github.io/rpv/` e preencher `--homepage`.
- [ ] **1.5 Templates `.github/` e scan Windows — templates prontos localmente; falta scan `rpv-setup.exe` no VirusTotal e envio ao Microsoft WDSI:** `.github/ISSUE_TEMPLATE/{bug_report.yml,config.yml}` e `.github/PULL_REQUEST_TEMPLATE.md` criados.
  - *Prova:* templates válidos no repositório; scan/envio WDSI pendente antes da Fase 2.

---

## Fase 2 — Janela coordenada de lançamento (24–48h · terça ou quarta, 10h–13h BRT)

- [ ] **2.1 Publicação da Fase 1 na `main` + uploads manuais no GitHub:** mergear PR da Fase 1 (após "publica agora"), subir `camera-demo.mp4` via rascunho de issue (`user-attachments/assets/...`) nos 4 READMEs, subir `social-preview-1280x640.png` em `Settings -> General -> Social preview` e confirmar GitHub Pages no ar + `homepage`.
  - *Prova:* `curl -sI https://pedronalis.github.io/rpv/ | head -n1` retorna `200`, e `gh api repos/pedronalis/rpv --jq '{homepage, open_graph_image_url}'` preenchidos.
- [ ] **2.2 Disparo coordenado em 24–48h (textos autorais revisados pelo Pedro):**
  - `T+0h`: **Show HN** + 1º comentário técnico transparente.
  - `T+1h`: **`r/rust`** (post técnico substantivo — habilita curadoria no *This Week in Rust*).
  - `T+6h..18h`: **V2EX** (`分享创造`), **`ruanyf/weekly`** (`【软件自荐】`), **Zenn/Qiita** (`ソースコード公開（個人利用無料）`) e **X JP**.
  - `T+24h`: **`r/htpc`** (comparativo visual + slider 1440p, após conferir regras da barra lateral).
  - *Prova:* links publicados e monitoramento ativo das respostas nas primeiras 4h de cada canal.

---

## Fase 3 — Motores perenes (semanas 2 a 6)

- [ ] **3.1 Winget (`microsoft/winget-pkgs`):** gerar `rpv-inno.exe` com `packaging/windows/build.sh <zip> <ver> inno` sob `cpu-proof-guard.py --heavy`, testar `/VERYSILENT` no Wine lacrado, anexar ao Release com `SHA256SUMS.txt` atualizado, validar VirusTotal/WDSI e abrir PR no `winget-pkgs` (`License: Proprietary`).
  - *Prova:* `winget validate` e pipeline de validação do `winget-pkgs` verdes.
- [ ] **3.2 Linux (`AUR` + `AppImageHub`):** publicar `rpv-bin` no AUR (`LicenseRef-custom`); adicionar `usr/share/metainfo/rpv.appdata.xml` e validar abertura do AppImage em Xvfb + `lavapipe` antes de submeter ao AppImageHub.
  - *Prova:* `makepkg --printsrcinfo` limpo no AUR e execução bem-sucedida sob Xvfb + `lavapipe`.
- [ ] **3.3 Scoop & Chocolatey:** criar bucket próprio `pedronalis/scoop-rpv` (com `.zip` portátil); submeter `ScoopInstaller/Extras` após ≥100★; avaliar pacote Chocolatey baixando `rpv-inno.exe` em runtime.
  - *Prova:* `scoop install` funcionando no bucket próprio.
- [ ] **3.4 Pós-tração e canais condicionais:** PR em `awesome-rust` após >50★; artigo técnico escrito por humano para PR no *This Week in Rust*; avaliar **Flathub** (após histórico de releases, build com `auto-update=no`) e **Microsoft Store** (após confirmar elegibilidade do Brasil em `storedeveloper.microsoft.com`, avaliando build MSIX separada com `auto-update=no` e Política de Privacidade).

---

## Medição contínua (D+0, D+1, D+3, D+7 e semanal)

- [ ] **4.1 Acompanhamento via `gh api` (janela de 14 dias):** registrar snapshots diários de `traffic/views`, `traffic/clones`, `traffic/popular/referrers`, `stargazers` (`star+json` em 14d excluindo `pedronalis`) e downloads de release.
  - *Portões de decisão:* `search_anime_hit == 1` após Fase 1; meta de `>= 30` estrelas novas em 24h na Fase 2 e `>= 50` em 7 dias; revisar vitrine/licença se conversão ficar abaixo de `~1,5%` com `> 300` visitantes únicos.

## Riscos e mitigações

- **Backlash por licença:** nunca escrever "open source"; deixar explícito logo no topo que é source-available gratuito para uso pessoal.
- **Desconfiança por `.exe` não assinado:** explicar o aviso do SmartScreen, publicar `SHA256SUMS.txt` e submeter ao VirusTotal/WDSI antes do anúncio.
- **Vídeos ou capturas enganosas / telas pausadas:** todas as capturas `Original` vs `Redrawn` vêm de `--dump-frame` do motor no `hypr-isolado`, e o vídeo `Câmera` vem de gravação real 60 fps em reprodução contínua.
