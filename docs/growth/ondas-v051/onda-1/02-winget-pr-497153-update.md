# Onda 1 (02): Atualização do PR `microsoft/winget-pkgs#497153` para `v1.0.2`

Janela: `04/01/2027` a `06/01/2027` · Prioridade: `P0` · Só atualizar após a release pública `v1.0.2` e a sessão Windows 11 real (`Discussion #42`).

## Contexto atual (medido em `25/12/2026`)

- PR `microsoft/winget-pkgs#497153` aberto e bloqueado (`Validation-Executable-Error`, `Validation-Guide`, `New-Package`), ainda com título `v0.4.0`.
- A validação `05. Manifest Policy Validation` já passou após trocar `ASS/SSA` por `SubStation Alpha` em `packaging/windows/winget/pedronalis.rpv/pedronalis.rpv.locale.en-US.yaml`.
- O bloqueio restante vem de `08. Installation Validation` na VM sem driver Vulkan (`rpv: Unable to find a Vulkan driver`).
- A partir da `v1.0.0`, `rpv.exe --version` e `rpv.exe --help` saem `0` antes de inicializar Vulkan, e sem Vulkan 1.3 a abertura gráfica exibe `MessageBoxW`.

## Checklist local antes do push no fork

- [ ] Atualizar os manifestos do PR para `1.0.2` com o SHA-256 real de `rpv-setup.exe` (ou `rpv-inno.exe`, manter consistente com o manifesto).
- [ ] Confirmar que `pedronalis.rpv.locale.en-US.yaml` mantém `SubStation Alpha` e descrição de player local geral (43 extensões, zero anime-only).
- [ ] Confirmar que a URL do instalador aponta para `releases/download/v1.0.2/...` e que o arquivo já está público.
- [ ] Testar localmente no Windows 11 real (ou Sandbox) com `winget validate --manifest ...` e `rpv.exe --version` retornando `0`.

## Comentário pronto para o PR `#497153` (EN, `[Aguarda OK]`)

```text
Updated the manifest to v1.0.2 and refreshed the installer SHA-256.

Regarding the `Validation-Executable-Error` label on the headless VM: rpv is a Vulkan 1.3 desktop video player (43 local video and audio formats, GPL-3.0-or-later), and the automated validation VM has no Vulkan driver. Starting in v1.0.0, two changes address headless and missing-driver environments:
1. `rpv.exe --version` and `rpv.exe --help` exit 0 before initializing Vulkan.
2. Launching the GUI without a Vulkan 1.3 driver opens a `MessageBoxW` dialog explaining the requirement instead of exiting silently.

The locale manifest uses `SubStation Alpha` and policy validation already passed on the previous run. Real Windows 11 install and playback validation are documented in https://github.com/pedronalis/rpv/discussions/42. Could a maintainer re-check or clear `Validation-Executable-Error` based on this hardware requirement (or Windows Sandbox run)?
```
