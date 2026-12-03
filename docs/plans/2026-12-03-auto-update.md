# Auto-update (Linux AppImage + Windows Setup)

## Objetivo
Permitir que instalações oficiais do `rpv` (Linux via `rpv-x86_64.AppImage` e Windows via `rpv-setup.exe`) verifiquem automaticamente lançamentos *stable* no GitHub (`pedronalis/rpv`) e apliquem a atualização mediante clique discreto do usuário, com verificação obrigatória de integridade SHA-256.

## Contratos
- **Canal:** `GET https://api.github.com/repos/pedronalis/rpv/releases/latest` (o GitHub devolve apenas releases *stable*, excluindo drafts e pre-releases). Host validado contra allowlist GitHub HTTPS (com override `RPV_UPDATE_URL` para testes locais).
- **Versão embutida:** definida em tempo de compilação via `RPV_VERSION` (`RPV_RELEASE_VERSION`). Builds locais sem `RPV_VERSION` não checam atualização em segundo plano (nunca sobrescrevem `~/.local/bin/rpv`).
- **Integridade:** todo release inclui `SHA256SUMS.txt`. Sem `SHA256SUMS.txt` válido ou em caso de divergência de hash, o instalador/AppImage é descartado antes de qualquer execução ou substituição.
- **Aplicação:**
  - **Linux:** em `$APPIMAGE` gravável, download em arquivo temporário na mesma pasta, `sha256sum`, `chmod 0755`, `rename` atômico, relançamento e saída; fora de AppImage, abre a página do release no navegador.
  - **Windows:** download em pasta temporária privada, verificação SHA-256 via WinHTTP + hash local, execução de `rpv-setup.exe --update --wait-pid <pid>` que aguarda o encerramento, instala silenciosamente preservando `rpv.conf` e reabre o player.
- **UI:** `auto-update=yes|no` em `rpv.conf`, aviso discreto na tela inicial e linha de versão/atualização em `Configurações -> Reprodução` em 4 idiomas (`pt`, `en`, `zh`, `ja`).

## Etapas
- [x] 1. Worktree `rpv-auto-update` (branch `feat/auto-update`) e plano em `docs/plans/2026-12-03-auto-update.md`.
- [x] 2. Carimbo `RPV_VERSION` em `crates/rpv/build.rs`, `packaging/linux/build-appimage.sh`, `packaging/windows/build.sh` e helper `scripts/release-checksums.sh`.
- [x] 3. Módulo `crates/rpv/src/update.rs` (sem novas crates: parser JSON, CalVer, allowlist de URL, SHA-256 em streaming, WinHTTP no Windows, curl/wget no Linux, throttle 12h, aplicação atômica e `Updater` assíncrono).
- [x] 4. Suporte `--update --wait-pid <pid>` em `crates/rpv-setup`.
- [x] 5. Configuração `auto-update`, mensagens nos 4 idiomas e UI discreta na tela inicial e em Configurações (`crates/rpv/src/settings.rs`, `crates/rpv/src/ui/*`, `crates/rpv/src/main.rs`).
- [x] 6. Provas CPU (`cargo test -p rpv-text -p rpv -- --test-threads=2`), checagem Windows (`cargo check --target x86_64-pc-windows-gnu -p rpv` e `cargo build --target x86_64-pc-windows-gnu -p rpv-setup`) e release build (`cargo build --release -p rpv`).
- [x] 7. Prova visual e ponta a ponta no `hypr-isolado` com servidor local simulando release `v2026.12.9` + troca atômica de AppImage + abertura de preview no Ostler Visor.
- [x] 8. Commit local em `feat/auto-update`, instalação local segura em `~/.local/bin/rpv`, aquecimento de shaders e atualização de `handoff.md`.

## Riscos e notas
- O repositório `pedronalis/rpv` está **privado**; enquanto permanecer privado, outros PCs recebem `404`. Só deve ficar público após escolha de licença e comando explícito `"publica agora"`.
- A execução real do `rpv-setup.exe --update` no Windows precisa ser validada em máquina Windows (aqui validamos compilação cruzada `x86_64-pc-windows-gnu`).
