# Onda 1 (01): Submissão MSIX `v1.0.0` na Microsoft Store

Janela: `04/01/2027` a `06/01/2027` · Prioridade: `P0` · Portal: `https://storedeveloper.microsoft.com/` (conta individual gratuita, US$ 0, documento + selfie).

> Nenhuma submissão externa deve ser enviada antes da confirmação explícita (`"publica agora"`) do Pedro e da sessão Windows 11 real (`onda-0b/02-windows-11-session-e-discussion-42.md`).

## Checklist técnico de conformidade MS Store

- [ ] Referência interna: [packaging/windows/msix/README.md](../../../packaging/windows/msix/README.md) (políticas `10.2.2`, `10.4.1`, `10.2.4` e `11.16`, sem citação errada a `10.2.5`).
- [ ] **Política `10.2.2` (auto-update):** compilação MSIX usa `auto-update=no` (atualizações geridas exclusivamente pela Microsoft Store; zero updater próprio em runtime).
- [ ] **Política `10.4.1` (estabilidade e feedback):** sem driver Vulkan 1.3, o app abre diálogo `MessageBoxW` explicando o requisito antes de encerrar (nunca fecha em silêncio).
- [ ] **Política `10.2.4` (privacidade):** URL pública de privacidade `https://pedronalis.github.io/rpv/privacy.html` (zero telemetria, zero coleta de dados).
- [ ] **Política `11.16` (IA e pesos embarcados):** pesos neurais fixos e empacotados localmente, sem download oculto de modelo nem geração de conteúdo por nuvem.
- [ ] **Capacidade `runFullTrust`:** justificada no Partner Center por ser app desktop Win32 em Rust + Vulkan 1.3 que lê arquivos de vídeo locais selecionados pelo usuário.
- [ ] **Licença e créditos:** código e shaders `GPL-3.0-or-later`; `RIFE 4.26` `MIT`; pesos 2x (modelo `v3`, desde a `v1.0.1`) treinados offline com *Real-ESRGAN animevideov3* (`BSD-3`) e degradações sintéticas.
- [ ] **Versão MSIX:** `1.0.2.0` (quatro octetos numéricos; a `v1.0.0` está na loja desde 28/12/2026).
- [ ] **Listagem geral:** filmes, séries, anime e música (43 extensões locais: 19 vídeo, 24 áudio), zero posicionamento anime-only.

## Justificativa `runFullTrust` (EN, pronta para colar)

```text
rpv is a packaged Win32 desktop video player written in Rust using Vulkan 1.3. It requires runFullTrust to load local video and audio files chosen by the user, invoke the system Vulkan graphics driver for decoding and shaders, and output audio through WASAPI. It performs no network telemetry and does not self-update in the Store build.
```

## `Notes for Certification` (EN, pronta para colar)

```text
Hardware requirement: rpv requires a GPU and driver supporting Vulkan 1.3 (tested on Windows 11 with real hardware playback and WASAPI audio). If a test VM lacks a Vulkan 1.3 driver, rpv displays a MessageBoxW dialog explaining the missing Vulkan 1.3 requirement instead of failing silently (Policy 10.4.1).

CLI probe check without a GPU: running `rpv.exe --version` or `rpv.exe --help` exits with code 0 before initializing Vulkan.

Store build specifics:
- Self-updating is disabled (`auto-update=no`) so Microsoft Store handles all updates (Policy 10.2.2).
- No account login, no ads, no telemetry, and no network streaming. Privacy policy: https://pedronalis.github.io/rpv/privacy.html (Policy 10.2.4).
- Bundled neural weights are static local files used strictly for local video frame restoration and camera-pan interpolation (Policy 11.16). No remote model downloads or generative cloud APIs are used.
- Open-source license: GPL-3.0-or-later. Bundled RIFE 4.26 weights are MIT. The 2x anime restoration checkpoint was trained offline on synthetic degradations with Real-ESRGAN animevideov3 (BSD-3) as the teacher.

Quick test steps: launch rpv, open any local MKV or MP4 file (41 video/audio formats supported), press I to view the diagnostic overlay, and press Esc or Q to close.
```

## Plano B (se a certificação rejeitar)

1. Abrir recurso no Partner Center anexando vídeo curto da sessão real em Windows 11 (`OS + GPU + driver`, `MessageBoxW` e reprodução MKV/MP4 + WASAPI).
2. Se a rejeição persistir, manter distribuição Windows via **Scoop bucket próprio + `microsoft/winget-pkgs#497153` + instalador GitHub com `SHA256SUMS.txt` assinado em Ed25519** e aviso explícito sobre SmartScreen na vitrine e no README.
