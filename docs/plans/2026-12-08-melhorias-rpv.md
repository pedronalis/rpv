# Plano Mestre de Melhorias do RPV (6 Partes)

**Base verificada:** `main` em `5cfad12` (`origin/main` igual; release publicada `v2026.12.5` em `9b0e9a6`; binário instalado em `~/.local/bin/rpv` da linha `b7e2612`, sempre conferido via `sha256sum ~/.local/bin/rpv` antes de qualquer instalação).  
**Política de execução:** aprovado pelo Pedro em 08/12 ("tome as melhores decisões por mim"). Decisões fechadas: (1) aprovar plano inteiro em 6 partes começando pela **Parte 1** em `/home/pedro/dev/worktrees/rpv-p0-cirurgico`; (2) `interp=camera` como padrão em `packaging/rpv.conf` (suaviza panorâmicas sem deformar traços nem ocupar 170+ MiB de RIFE no arranque); (3) na Etapa 6.1, gerar a chave Ed25519 em `~/.config/rpv-release/signing.pem` (`chmod 600`, fora do repo) para pinar a chave pública real no binário.

> [!IMPORTANT]
> **Regras fechadas respeitadas nas 6 partes:** redesenho/upscale sem nitidez/sharpening; grão nativo preservado (`image-denoise` desligado por padrão e fora de `auto`); ponto branco/gamut do monitor intocados; 100% Rust/WGSL próprio no runtime (zero terceiros na restauração); restauração vence interpolação quando não cabem juntas; zero `gamescope`; toda UI/aviso/painel `I` localizada nos 4 idiomas (`pt`, `en`, `zh`, `ja`); build/teste CPU via `python3 scripts/cpu-proof-guard.py --heavy -- <cmd>`, GPU offscreen via `scripts/phase7-offscreen-guard.py`, provas de tela/ritmo via `hypr-isolado` + `/home/pedro/dev/active/rpv/scripts/phase3-screen-guard.py` (sem `--`, sobre cópia fora de `~/.local/bin/rpv`); nenhum push/PR/release sem `"publica agora"`; trabalho da **Etapa 7b** em `/home/pedro/dev/worktrees/rpv-restauro2-lab` permanece intocado.

---

## Mapa de execução, dependências e paralelismo

```mermaid
flowchart LR
  P1["Parte 1: P0 Cirúrgico (~6 h)"] --> P2["Parte 2: Cor/HDR, Modo Instantâneo, PipelineCache & VRAM (~28-34 h)"]
  P1 --> P4["Parte 4: Áudio, Busca, Pools CPU, MKV/MP4 & Surround (~29-37 h)"]
  P1 --> P5["Parte 5: Legendas, UI/UX, Ergonomia & i18n (~5-7 dias)"]
  P2 --> P3["Parte 3: Determinismo, Estados GPU/PlanCost & Restaurada (~19 h)"]
  P1 --> P6["Parte 6: Updater Ed25519, rpv-setup, Paridade Windows & CI (~18-24 h)"]
  P5 -. "chaves Msg / UpdateErrorKind" .-> P6
```

| Parte | Foco principal | Worktree / Branch sugeridos | Etapas | Estimativa | Pode rodar em paralelo com |
|---|---|---|---:|---|---|
| **Parte 1** | Lote cirúrgico P0 (grão/`rpv.conf`, panic UTF-8, HDR10, legendas no fallback, Sync2/swapchain/`DEVICE_LOST`, TS/PS/AC-3/AAC, AUR, pin `ash`, site) | `rpv-p0-cirurgico` (`fix/p0-cirurgico`) | 6 | ~6 h | Base imediata (fazer primeiro) |
| **Parte 2** | Cor/HDR nos decodificadores e RIFE, troca de modo sem congelar, `VkPipelineCache`, economia >1 GiB VRAM, OOM gracioso, `FRAMES_IN_FLIGHT=2` e resize sem piscar | `rpv-parte2-gpu` (`feat/parte2-cor-vram-gpu`) | 6 | ~28–34 h | Partes 4, 5 e 6 (após Parte 1) |
| **Parte 3** | Determinismo de Câmera/Completa, máquina de estados `gpu_quality`/`plan_cost`, 64ch não-coop, evolução da **Restaurada** + voto em 2 portões | `rpv-parte3-det-restaurada` (`feat/parte3-det-restaurada`) | 6 | ~19 h | Partes 4, 5 e 6 (ideal após Parte 2.1–2.3) |
| **Parte 4** | Confiabilidade de áudio, fim das corridas na busca, `stall_tests`, pools persistentes SW, busca rápida AV1/VP9/HEVC, MKV/MP4 completos e surround 5.1/7.1 | `rpv-playback-seek` + `rpv-containers` | 6 | ~29–37 h | Partes 2, 3, 5 e 6 (após Parte 1) |
| **Parte 5** | Motor próprio de legendas (ASS/VobSub/DVBSub/PGS/WebVTT/SRT), catálogo de fontes, i18n 100%, seletor nativo, UI a 165 Hz sem alocações e ergonomia | `rpv-parte5-legendas-ui` (`feat/parte5-legendas-ui`) | 7 | ~5–7 dias | Partes 2, 3 e 4 (após Parte 1) |
| **Parte 6** | Auto-updater com Ed25519 + proteção portátil, `rpv-setup`/Inno/Winget, paridade Windows (threads, HDR DXGI, QPC), scripts de release e GitHub Actions CI | `rpv-parte6-release-windows` (`feat/parte6-updater-windows-ci`) | 6 | ~18–24 h | Partes 2, 3 e 4 (sincronizar `ui/text.rs` com Parte 5) |

### Costuras entre partes (já harmonizadas)

1. **`packaging/rpv.conf`:** criado e ligado em `packaging/windows/build.sh` e `packaging/linux/build-appimage.sh` na **Parte 1 (1.1)**; reutilizado pelo novo `scripts/build-windows-zip.sh` e pelo bump atômico na **Parte 6 (6.5)**.
2. **`site/index.html`:** correções imediatas (`v2026.12.5`, overflow `<340px`, `<main>`, `:focus-visible`, slider, `favicon.svg`) na **Parte 1 (1.6)**; automação de versão e documentação `winget`/AUR na **Parte 6 (6.5–6.6)**.
3. **Textos localizados (`crates/rpv/src/ui/text.rs`):** única fonte de tradução em `pt`/`en`/`zh`/`ja` para o aviso de Dolby Vision Profile 5 (**Parte 2.2**), `EngineReason` do painel `I` e avisos de ergonomia (**Parte 5.4/5.7**) e `UpdateErrorKind` (**Parte 6.2**).
4. **Rotação `tkhd` do MP4:** **Parte 4 (4.6)** extrai `Demuxer::rotation_degrees` → `VideoMetadata::rotation` e ajusta `display_shape.rs`; a rotação UV de 90°/180°/270° no shader de apresentação integra-se ao caminho de apresentação da **Parte 2 (2.2/2.6)**.
5. **Prioridade do worker de legendas (`crates/rpv/src/rich_subtitle.rs`):** **Parte 5 (5.1)** torna a falha de `setpriority` no Linux não-fatal (aviso em stderr); **Parte 6 (6.4)** acrescenta `SetThreadPriority` equivalente no Windows com o mesmo comportamento tolerante.
6. **Etapa 7b (`rpv-restauro2-lab`):** a **Parte 3 (3.2–3.3)** corrige `co_net` (`gpu_quality.rs:993-998`), adiciona guarda de 60 Hz/60 fps e acelera `64×64×3` não-coop sem tocar no treino em andamento nem alterar o formato `.rpvnn`.

---

# Parte 1 — Lote cirúrgico P0 (correções imediatas, zero risco visual)

**Objetivo prático:** eliminar hoje os bugs de maior impacto imediato sem alterar a aparência da restauração ou da interpolação — preservar grão nativo fora de `image-denoise`, corrigir pânico UTF-8 na UI, destravar saída HDR10 de 10 bits, impedir sumiço de legendas após fallback/redimensionamento, fechar violações de especificação Vulkan/drop em `DEVICE_LOST`, corrigir defeitos críticos em `rpv-ts`/`rpv-ps`/`rpv-ac3`/`rpv-aac` e limpar empacotamento/AUR/`Cargo.toml`/site.

**Worktree sugerido:** `/home/pedro/dev/worktrees/rpv-p0-cirurgico` (ramo `fix/p0-cirurgico`, com `ln -s /home/pedro/dev/active/rpv/test-data test-data`).

## Contratos (Parte 1)

- **K1 (Grão protegido e `image-denoise` opt-in):** escolher `Restaurada` (`ImageQuality(3)`), `Redesenhada` (`ImageQuality(4)`) ou `ImageDeband(0)` em `Settings::choose` nunca liga `image_denoise`; `restore_extras()` e `Settings::written(Key::ImageDeband)` deixam de exigir/gravar `Key::ImageDenoise`. Em `rpv-image-vk`, `Pipeline::denoise_active()` nunca ativa NLM sem guarda quando `plan.settings.guard == true && !self.guard_floor`.
- **K2 (Configuração empacotada limpa e reproduzível):** `packaging/rpv.conf` é a única fonte versionada para Windows e AppImage (`image-denoise=no`, `interp=camera`, `image-neural=auto`, `auto-update=yes`, sem `audio-lang` fixando `pt` e sem `image-edge-upscale=yes`). Nenhum pacote recicla `rpv.conf`, `LEIA.txt` ou `abrir.bat` de zips antigos.
- **K3 (Sem pânico UTF-8 em nomes de faixa):** `track_names::read` nunca fatia `&str` por offset de byte sem fronteira UTF-8 garantida; títulos de comentário com caracteres multibyte retornam `Reading` válido sem pânico.
- **K4 (HDR10 10-bit coerente ponta a ponta):** `Gpu::new` habilita `PhysicalDeviceFeatures::shader_storage_image_extended_formats` quando a placa suporta; `Owner::storage16_enabled()` reflete esse bit real; `hdr::support()` só marca `float_pipeline = true` quando `quality && storage16 && R16G16B16A16_UNORM(STORAGE_IMAGE | BLIT_SRC)`. Sem suporte da placa, o player permanece em SDR sem disparar `quality_fallback()`.
- **K5 (Legendas sobrevivem a fallback e mudança de formato):** `Gpu::quality_fallback()` recria `self.subtitles = self.create_subtitles().ok()` e marca `self.subtitle_dirty = true`. `Gpu::ensure_subtitle_format()` tenta recriar o store quando `self.subtitles.is_none()` e não descarta o store permanentemente em falha transitória.
- **K6 (Conformidade Vulkan Sync2, swapchain e vida útil em `DEVICE_LOST`):** transição `UNDEFINED -> TRANSFER_DST_OPTIMAL` sincronizada por `acquired[f]` em `TRANSFER` usa `src_stage_mask = TRANSFER`; `Gpu::recreate` escolhe `composite_alpha` a partir de `caps.supported_composite_alpha`, passa `old_swapchain` e nunca reutiliza handle aposentado em erro; `restore_saved_sync` preserva `Error::Vulkan(vk::Result)`; recursos já submetidos cuja espera falha não são destruídos em uso.
- **K7 (Correção determinística em demuxers e áudio):** `rpv-ts` sem `/ 300` no PCR 90 kHz, PES 14 bytes aceito, `last_pts` zerado no `seek()`, splitter resistente a fronteira PES/falso sync/LATM taxa explícita, `au::Splitter` com teto de 32 MiB; `rpv-ps` com `parse_psm` alinhado, `keyframe_before` no último quadro I, reset no `seek()`, guardas de overread PES/LPCM e falso sync; `rpv-ac3` com 7.1 preservando `SL/SR` sem duplo `dep_order` e PTS em `i128` com `time_base.num`; `rpv-aac` blindado contra divisão por zero.
- **K8 (Supply-chain, AUR e site):** `ash` fixado por `rev` exato do `Cargo.lock`; `rust-version = "1.98"` no workspace; AUR instala arquivos extraídos sem FUSE com `libxkbcommon`, `metainfo`, licença `d29e1be` e `auto-update=no`; `site/index.html` em `v2026.12.5`, sem overflow `<340px` e com acessibilidade básica + favicon.

## Etapas (Parte 1)

- [x] **1.1. Preservação de grão (`settings` + `rpv-image-vk`), `packaging/rpv.conf` limpo e pânico UTF-8 em `track_names`** *(~40 min — fechado 08/12: `rpv-image-vk` 23/23, `rpv` 29/29, `bash -n` OK)*
  - `crates/rpv/src/settings.rs` (`:488-496, 529-554`): remover `self.image_denoise = index == 0` de `Key::ImageDeband`, remover `&& self.image_denoise` de `restore_extras()` e remover `Key::ImageDenoise` de `Settings::written(Key::ImageDeband)`; atualizar testes `settings.rs:940-1018`.
  - `crates/rpv-image-vk/src/production.rs` (`:1199-1201`): adicionar `&& (!self.plan.settings.guard || self.guard_floor)` em `Pipeline::denoise_active()`; atualizar teste em `:2831-2939`.
  - Novo `packaging/rpv.conf` (LF): `image-quality=yes`, `image-deband=yes`, `image-clean=yes`, `image-grain=yes`, `image-chroma-guided=yes`, `image-dering=yes`, `image-denoise=no`, `image-grain-guard=yes`, `image-neural=auto`, `interp=camera`, `cadence-dedup=auto`, `sub-style=Crunchyroll`, `sub-style-ass=off`, `auto-update=yes` (sem `audio-lang` fixando `pt` nem `image-edge-upscale=yes`).
  - `packaging/windows/build.sh` (`:15-17`) e `packaging/linux/build-appimage.sh` (`:55-59`): copiar `packaging/rpv.conf` do repositório (CRLF no Windows, LF no AppImage) em vez de reciclar `rpv.conf` do zip antigo.
  - `crates/rpv/src/ui/track_names.rs` (`:301-307`): trocar fatiamento `tail[..lead.len()]` por `tail.as_bytes().get(..lead.len()).is_some_and(|h| h.eq_ignore_ascii_case(lead.as_bytes()))`.
  - **Prova:** testes novos (vermelhos antes) em `settings.rs`, `production.rs` e `track_names.rs` (títulos multibyte como `"Comentário: Ação"` e `"Commentary: 監督 山田"`); `python3 scripts/cpu-proof-guard.py --heavy -- cargo test -p rpv settings:: track_names::` e `cargo test -p rpv-image-vk --lib production::tests::guard_follows` + `bash -n packaging/windows/build.sh packaging/linux/build-appimage.sh`.

- [x] **1.2. HDR10 10-bit efetivo (`storage16`) e recuperação de legendas** *(~60 min — fechado 08/12: `gpu::hdr::` 3/3, `hdr_output::` 14/14)*
  - `crates/rpv/src/gpu.rs` (`:104, 313-328, 404-435, 674-676, 755`): adicionar `quality_storage16: bool`; habilitar `PhysicalDeviceFeatures::shader_storage_image_extended_formats` via `.enabled_features(&enabled_features)` quando suportado; passar `quality_storage16` para `hdr::support(...)`; não zerar `self.subtitles = None` permanentemente em `resize()`.
  - `crates/rpv/src/gpu_quality.rs` (`:18-63, 624, 878-902, 2074, 2877-2882, 3236-3259`): `Owner` com `storage16: bool` sobrescrevendo `storage16_enabled()`; recriar `self.subtitles = self.create_subtitles().ok()` em `quality_fallback()`; remover wipe permanente de `self.subtitles` em `:3257-3259`.
  - `crates/rpv/src/gpu_hdr.rs` (`:39-61, 114`): exigir `quality && storage16` em `float_pipeline`.
  - `crates/rpv/src/gpu_subtitle.rs` (`:232-250`): se `self.subtitles.is_none()` em `ensure_subtitle_format()`, recriar automaticamente via `create_subtitles()`.
  - **Prova:** testes unitários em `gpu_hdr.rs`, `gpu_quality.rs` e `production.rs` (10-bit gate + `Owner::storage16_enabled`); `python3 scripts/cpu-proof-guard.py --heavy -- cargo test -p rpv gpu::hdr:: hdr_output::`, `cargo test -p rpv-image-vk --lib production::`, `cargo check --target x86_64-pc-windows-gnu -p rpv`, e teste GPU offscreen de `gpu::subtitle::tests::` sob `phase7-offscreen-guard.py`.

- [x] **1.3. Segurança Vulkan: Sync2, `recreate()` da swapchain, `DEVICE_LOST` e guards de drop** *(~90 min — fechado 08/12: `rpv` 3/3, `rpv-nn` 46/46, `rpv-vkvideo` 46/46)*
  - `crates/rpv/src/gpu_video.rs:952` e `crates/rpv/src/gpu_quality.rs:4538`: `src_stage_mask = vk::PipelineStageFlags2::TRANSFER`.
  - `crates/rpv/src/gpu.rs` (`:794-829`): extrair `pick_composite_alpha(caps.supported_composite_alpha)`; passar `old_swapchain(self.sc.handle)`; destruir `self.sc` somente após `create_swapchain` e avançar `surface_state.generation` em qualquer caminho de aposentadoria/falha.
  - `crates/rpv/src/gpu_quality.rs`: `restore_saved_sync` (`:3519-3580`) preservando `rpv_image_vk::Error::Vulkan`; `paired_dump_copy` (`:2390-2395, 2481-2495`) retendo fence/cmd/staging se `wait_for_fences` falhar após submit.
  - `crates/rpv-vkvideo/src/video_session.rs` (`:244, 479-489`), `crates/rpv-vkvideo/src/lib.rs` (`:531-541`) e `crates/rpv-nn/src/exec.rs` (`:974-994, 1012-1055, 1088-1129, 1231-1245`): propagar `reclaim_completed()?`; em falha de wait/idle, marcar `uncertain = true` / `in_flight = true` e não destruir recursos ainda potencialmente em uso pela GPU.
  - **Prova:** novos testes para `pick_composite_alpha`, mock de `recreate` (`old_swapchain` e erro), `quality_fallback` com `ERROR_DEVICE_LOST` e `Scratch::drop` com `in_flight: true`; `python3 scripts/cpu-proof-guard.py --heavy -- cargo test -p rpv gpu::swapchain:: gpu::tests::`, `cargo test -p rpv-nn --lib`, `cargo test -p rpv-vkvideo --lib`, mais testes GPU isolados sob `phase7-offscreen-guard.py` (validação Vulkan com 0 erros Sync2/lifetime).

- [x] **1.4. Demuxers `rpv-ts` e `rpv-ps`: PCR 90 kHz, PES, PSM, busca, ressincronização e limite AU** *(~90 min — fechado 08/12: `rpv-ts` 34+1, `rpv-ps` 11+1+3 verdes; extra `payload[7] & 0x80` em `refine`/`find_keyframe` corrigido)*
  - `crates/rpv-ts/src/lib.rs`: remover `/ 300` (`:727, 1477, 1514`) e corrigir o mock `crates/rpv-ts/src/tests.rs:139` que mascarava o bug; corrigir os 5 testes off-by-one de PES 14 bytes (`:741, 927, 1481, 1517, 1573`); resetar `track.last_pts = None` em `seek()` (`:1654-1665`).
  - `crates/rpv-ts/src/split.rs` (`:149-153, 172-178, 439-453`) e `au.rs` (`:34-49`): preservar 1–3 bytes na fronteira PES (`buf.len() >= min_sync`); consumir 1 byte em falso sync (sem travar nem vazar RAM); ler taxa explícita 24-bit no LATM (`index == 15`); limitar `au::Splitter` a `MAX_AU_BUF = 32 MiB`.
  - `crates/rpv-ps/src/lib.rs` (`:580-590, 617-626, 723-772, 804-833, 909-926, 1098-1104`) e `parse.rs` (`:305-311`): corrigir off-by-2 em `parse_psm`; varrer de trás para frente em `keyframe_before` (último quadro I); resetar `timing` e estado de áudio em `seek()`; validar `header_len`/`left` antes de ler PES/LPCM; descartar 1 byte em falso sync.
  - **Prova:** testes de regressão para cada item acima; `python3 scripts/cpu-proof-guard.py --heavy -- cargo test -p rpv-ts -p rpv-ps`.

- [x] **1.5. Decodificadores de áudio `rpv-ac3` e `rpv-aac`: E-AC-3 7.1, `time_base.num` e divisão por zero** *(~60 min — fechado 08/12: `rpv-ac3` + `rpv-aac` suítes inteiras verdes em 7,1 s)*
  - `crates/rpv-ac3/src/decode.rs` (`:376, 395, 1824-1872`): em `merge_dependent`, posicionar canais independentes pelo bit-rank em `layout` (mantendo `SL/SR` em `6/7` quando `BL/BR` entram em `4/5`) e ler canais dependentes direto em `dep.channels.get(extend)` (removendo duplo indexamento `dep_order[dep_order[extend]]`); extrair `scale_pts` em `i128` usando `time_base.num`.
  - `crates/rpv-aac/src/lib.rs` (`:909-947, 1070-1082, 1105-1121, 1345-1360, 1638-1640, 1727-1742`): rejeitar `time_base.num <= 0` / `den <= 0` e taxa `0` em ASC/PCE; atualizar `sample_rate` em `adts_configure` mesmo quando `channel_config == 0`; usar `scale_pts` em `i128` sem divisão por zero.
  - **Prova:** testes unitários 7.1 + permutação não-involutiva + `time_base = 1001/90000` + ADTS taxa 0; `python3 scripts/cpu-proof-guard.py --heavy -- cargo test -p rpv-ac3 -p rpv-aac` (e `eac3_fate_matches_reference` se `target/fate/` existir).

- [x] **1.6. Higiene de empacotamento, supply-chain e site (`AUR`, `Cargo.toml`, `site/index.html`)** *(~50 min — fechado 08/12: `settings::` 26/26, `--locked --workspace` OK, cross-check Windows OK, `site` 1280px/320px verificado visualmente sem overflow/sobreposição)*
  - `crates/rpv/src/settings.rs` (+ `main.rs:4311`): carregar `<prefix>/share/rpv/rpv.conf` como camada-base opcional sob `~/.config/rpv/rpv.conf`.
  - `packaging/linux/aur/PKGBUILD` e `.SRCINFO`: instalar arquivos extraídos de `squashfs-root/` (`/usr/bin/rpv`, `/usr/share/rpv/*` com `auto-update=no`, `/usr/share/metainfo/rpv.appdata.xml`, `.desktop`, ícones) eliminando FUSE; atualizar `depends=('alsa-lib' 'vulkan-icd-loader' 'glibc' 'zlib' 'libxkbcommon')`; atualizar `_license_commit="d29e1be36f2e6e2889b1dff329fe19919881bcdb"` (`sha256` `b343e5...`).
  - `Cargo.toml` (`:5-11`): fixar `ash` em `rev = "8844f6b4eefb16d08cd73c8f3d340e1ac12deb16"` e declarar `rust-version = "1.98"`.
  - `site/index.html` + `site/assets/favicon.svg`: atualizar 4 referências `2026.12.4` → `2026.12.5`; corrigir overflow `<340px` em `.specs-grid`/`.cards`; adicionar `<main>`, `:focus-visible`, teclado completo (`Home`/`End`/`PageUp`/`PageDown`) + checagem `e.button !== 0` no slider e `<link rel="icon">`.
  - **Prova:** `python3 scripts/cpu-proof-guard.py --heavy -- cargo test --locked -p rpv settings::` + `cargo check --locked --workspace` + `bash -n packaging/linux/aur/PKGBUILD` + checagem headless 1280 px / 320 px da `site/index.html` (com captura aberta via `ostler open .preview/...`). Fechamento do lote: bateria completa dos crates tocados + smoke no `hypr-isolado` (`phase3-screen-guard.py`) + instalação atômica opcional com backup `target/installed-before-p0-cirurgico/rpv` e `scripts/warm-shader-cache.sh`.

## Riscos (Parte 1)
- Testes antigos que assumiam `image-denoise=yes` ou `pcr * 300` (`settings.rs:940-1018`, `production.rs:2831-2939`, `rpv-ts/src/tests.rs:139`) precisam ser atualizados no mesmo commit.
- Em Vulkan, `create_swapchain` aposentando `old_swapchain` mesmo quando falha exige avançar `surface_state.generation` nos dois caminhos de falha.

---

# Parte 2 — Cor/HDR corretos, troca de modo instantânea, `VkPipelineCache` e eficiência de VRAM/GPU

**Objetivo prático:** corrigir cores e metadados HDR em todos os decodificadores, no renderer de compatibilidade e no RIFE (sem mexer em cor do monitor); acabar com o congelamento de 1,6–1,9 s ao trocar opções de imagem e acelerar a abertura com `VkPipelineCache` persistente e compilação mínima; recuperar >1 GiB de VRAM em 4K 10-bit com degradação graciosa em OOM; e entregar paralelismo real de GPU (`FRAMES_IN_FLIGHT = 2`) com redimensionamento sem piscar preto.

**Worktree sugerido:** `/home/pedro/dev/worktrees/rpv-parte2-gpu` (ramo `feat/parte2-cor-vram-gpu`, sobre Parte 1).

## Contratos (Parte 2)

- **K1 (Fidelidade de cor e decisões fechadas):** grão nativo preservado, zero nitidez, ponto branco/gamut do M32Q intocados; toda matemática nova bate com o oráculo FP64 de `rpv-image` e mantém paridade bit a bit nos casos BT.709/BT.2020 válidos.
- **K2 (100% runtime próprio e i18n):** zero dependências externas; aviso de Dolby Vision Profile 5 localizado nos 4 idiomas via `crates/rpv/src/ui/text.rs`.
- **K3 (Escada de recuo em OOM):** `ERROR_OUT_OF_DEVICE_MEMORY` nunca fecha o player — recua `RIFE Completa → Câmera → restauro clássico sem rede → renderer de compatibilidade` (restauração vence interpolação). `ERROR_DEVICE_LOST` segue fatal.
- **K4 (Segurança de fila e `VkPipelineCache`):** `VkPipelineCache` compartilhado protegido por `RwLock`; `FRAMES_IN_FLIGHT = 2` tem 0 erros sob `VK_LAYER_KHRONOS_validation`.

## Etapas (Parte 2)

- [x] **2.1. Metadados de cor/HDR corretos nos decodificadores e suporte H.273 completo em `rpv-image`** *(~4–5 h — fechado 08/12: `rpv-core`/`rpv-image`/`rpv-vp9sw`/`rpv-av1sw`/`rpv-hevcsw`/`rpv-vkvideo`/`rpv-image-vk`/`rpv` verdes; GPU offscreen `extended_h273_matrices_and_primaries_match_cpu_reference` verde em 2,0 s com 0 erros de validação)*
  - `crates/rpv-core/src/video_metadata.rs` e `crates/rpv-image/src/metadata.rs`: adicionar `resolve_for(depth, height)` e `sdr_preset_for(depth, height)` devolvendo BT.601 `(6, 6, 6)` para SD não marcado (`height <= 576`) e BT.709 `(1, 1, 1)` acima disso, preservando streams explicitamente marcados.
  - `crates/rpv-vkvideo/src/vp9_session.rs` (`:179-195`) e `crates/rpv-vp9sw/src/{decoder.rs:725-739, frame.rs:374}`: `CS_BT_2020 (5)` emite `transfer = 2` para o contêiner PQ (`16`)/HLG (`18`) vencer; `rpv-vp9sw` mapeia `CS_UNKNOWN -> (2, 2, 2)` em vez de `5`; não marcar `presence.range = true` sem sinalização explícita.
  - `crates/rpv-av1sw/src/decoder.rs` (`:22-26, 290-332, 360-400`) e `crates/rpv-vkvideo/src/av1_session.rs` (`:238-266`): propagar `hdr` (`OBU_METADATA`) e `chroma_location` em `rpv-av1sw`; respeitar `color_description_present_flag == 0` em ambos.
  - `crates/rpv-hevcsw/src/lib.rs:703-718`: sem VUI retornar `(2, 2, 2)`.
  - `crates/rpv-image/src/color.rs` (`:28-37, 59-64, 168-179, 343-364`) + `rpv-image-vk/src/{graph.rs, jobs.rs, kernels.wgsl, production.wgsl}`: suportar `primaries` `4/7/8/11/22` (com adaptação Bradford D65 onde aplicável), `matrix` `4` (FCC), `8` (YCgCo) e `10` (BT.2020 CL); normalizar `Gbrp10/12` com `matrix == 2` para `0`.
  - **Prova:** `python3 scripts/cpu-proof-guard.py --heavy -- cargo test -p rpv-core -p rpv-image -p rpv-vp9sw -p rpv-av1sw -p rpv-hevcsw -p rpv-vkvideo --lib` + GPU offscreen `phase7-offscreen-guard.py -- cargo test -p rpv-image-vk --test jobs --test restore_gpu`.

- [x] **2.2. Renderer de compatibilidade fiel, detecção de Dolby Vision Profile 5 e cor/limites no RIFE** *(~4–5 h — fechado 08/12: `rpv-mp4` 22, `rpv-mkv` 5, `rpv-nn` 47, `rpv` planar+ui 81 verdes; GPU offscreen `rife_color_matrix_range_and_hold_bounds_4320p_and_8x8` verde em 4,99 s sob `RPV_NN_VALIDATE=1`)*
  - `crates/rpv/src/{gpu_video.rs:590-632, video.wgsl:1-34, planar.rs:11-76}`: consumir `frame.metadata().resolve_for(depth, height)`; suportar `matrix == 0` (RGB/GBR), `4` (FCC), `7` (SMPTE 240M), `8` (YCgCo) e planos `Nv12`/`P010`/`Gbrp10`/`Gbrp12` (e preparar gancho para `VideoMetadata::rotation` da Parte 4.6).
  - `crates/rpv-core/src/lib.rs`, `rpv-mp4`, `rpv-mkv`, `crates/rpv/src/ui/{data.rs, text.rs}`: detectar `dolby_vision_profile: Option<u8>` via `dvcC`/`dvvC`/`dvwC` e `BlockAdditionMapping`; para Profile 5 (`IPT-PQ-C2`), exibir `Notice` localizado nos 4 idiomas em `ui/text.rs` em vez de imagem roxa/verde silenciosa.
  - `crates/rpv-nn/src/{rife_wgsl.rs:39-45,175-196,467-525,658-665, rife.rs:32-34,429-525}`: passar matriz e `full_range` reais no push constant do RIFE (preservando paridade bit a bit em BT.709 limitado); trocar `mean_rows[128]` por redução `array<vec4<f32>, 64>` (elimina OOB acima de 4096p) e guardar `mw == 0 || mh == 0` (`<= 16px`).
  - **Prova:** `python3 scripts/cpu-proof-guard.py --heavy -- cargo test -p rpv-mp4 -p rpv-mkv -p rpv-nn -p rpv --lib` + GPU offscreen com `RPV_NN_VALIDATE=1` (BT.601/full-range roundtrip + `hold_wgsl` 4320p).

- [x] **2.3. Troca de modo instantânea, `VkPipelineCache` persistente e compilação preguiçosa** *(~6–7 h — fechado 08/12: 761 lib + 55 bin + Windows OK; GPU offscreen validação limpa com 23 pipelines únicos no RIFE; `hypr-isolado`: trocas ao vivo 0,7–20,0 ms fria / 1,8–5,5 ms quente [antes 1,6–1,9 s], 0 reaberturas, `vk-pipeline-cache.bin` 718 KiB persistido e rollback `RPV_TEST_FAIL_APPLY` em 3,0 ms)*
  - `crates/rpv/src/{main.rs:1625-1740, gpu.rs:91-175,479-555, gpu_quality.rs}`: implementar `Gpu::apply_image_options(enabled, opts)` drenando fatias/fences e reconstruindo apenas `Pipeline`/estado neural sob demanda; remover `reopen(true)` de `main.rs:1705-1711` quando `gpu.quality_supported()`.
  - `VkPipelineCache` persistente (`~/.cache/rpv/vk-pipeline-cache.bin` com cabeçalho `vendor_id`/`device_id`/`driver_version`/`pipeline_cache_uuid` e escrita atômica `.tmp.<pid>` + `rename`), exposto via `DeviceOwner::pipeline_cache()` e `DeviceContext` para todos os 9 pontos de criação (`gpu_video`, `gpu_osd`, `gpu_subtitle`, `production.rs`, `rpv-nn/{exec,rife,frame}`, `rpv-vkvideo/{motion,grain}`); atualizar `scripts/warm-shader-cache.sh`.
  - Compilação mínima: `rpv-nn/src/exec.rs:674-730` compila só shaders base efetivamente despachados e compartilha pipelines entre os 6 `Plan`s de `Rife::new_with_hold`; `production.rs:367-436` pula `pass-5`, `pass-6/7` (`!measure_peak`), `pass-3` (clamp) e `pass-8..12` inativos.
  - **Prova:** CPU guard + GPU offscreen sob validação Vulkan + medição no `hypr-isolado` (`phase3-screen-guard.py`, cópia fora de `~/.local/bin/rpv`): troca ao vivo `< 150 ms` fria / `< 30 ms` quente (antes: 1,6–1,9 s), zero reopen de áudio/demuxer.

- [x] **2.4. Recuperação de VRAM (>1 GiB) e contabilidade fiel de orçamento** *(~4–5 h — fechado 08/12: 819 CPU + 8 GPU offscreen sob validação; `hypr-isolado` com 0 pacotes descartados: 1080p 543→283 MiB [−260 MiB] e 4K 10-bit 2.123→969 MiB [−1.154 MiB / −1,13 GiB])*
  - `crates/rpv-vkvideo/src/{video_session.rs:243-286, hevc_session.rs, session.rs, av1_session.rs, vp9_session.rs}`: dimensionar camadas do DPB por necessidade real (`(sps_dpb + 6).clamp(16, 24)` em H.264/HEVC; `16` em AV1/VP9 — cai de ~1,6 GiB para ~400–500 MiB em 4K 10-bit).
  - `crates/rpv/src/{gpu_subtitle.rs:316-361, gpu_osd.rs:243-325}`: alocação preguiçosa/geométrica de legendas (0 B sem legenda → 4–8 MiB crescendo até 128 MiB, em vez de 256 MiB fixos) e OSD (4 MiB → 32 MiB).
  - `crates/rpv-nn/src/{exec.rs:580-625, rife.rs:459-560}`: subir pesos e `PRM` para `DEVICE_LOCAL` puro via staging temporário (sem spillover PCIe em GPUs sem ReBAR); somar os 12 buffers do RIFE em `used` contra `budget` e expor `Rife::allocated_bytes()`.
  - **Prova:** CPU guard + GPU offscreen (`hevc_gpu`, `h264_gpu`, `av1_gpu`, `vp9_gpu`, `recovery_gpu`, `rpv-nn-check` paridade bit a bit) + medição de VRAM em `hypr-isolado` (meta: ≥ 250 MiB economizados em 1080p e > 1,0 GiB em 4K 10-bit).

- [x] **2.5. Degradação graciosa em OOM (`ERROR_OUT_OF_DEVICE_MEMORY`) e rollback sem vazamento** *(~3–4 h — fechado 08/12: 59/59 bin tests incl. 3 degraus OOM, `DEVICE_LOST` fatal, rollback `replace_completed` e 9 pontos de falha em `create_video_on` com 0 vazamentos + offscreen GPU verde com 0 erros de validação)*
  - `crates/rpv/src/gpu_quality.rs` (`:2856-2884, 3228-3270, 4654-4662`): tratar `Error::Vulkan(ERROR_OUT_OF_DEVICE_MEMORY)` em escada de 3 degraus (soltar `paired`/RIFE → soltar `plans`/rede → `quality_fallback()` limpando `plans`/`paired`/`prepared`); em `replace_completed`, construir `create()?` antes de descartar `self.quality` válido.
  - `crates/rpv/src/gpu_video.rs:269-390`: guarda RAII em `create_video` eliminando vazamento de handles em erro parcial.
  - **Prova:** testes unitários injetando OOM nos 3 degraus + rollback de `create_video`; GPU offscreen sob `VK_LAYER_KHRONOS_validation` com 0 objetos Vulkan vazados na destruição do device.

- [x] **2.6. Eficiência de barreiras/mapeamento/descritores, `FRAMES_IN_FLIGHT = 2` real e resize sem piscar preto** *(~6–8 h — fechado 08/12: CPU + bin + Windows OK; 8 GPU offscreen sob validação limpa; `hypr-isolado` 2560×1440: `--dump-frame` `max_abs_diff = 0` sob `VK_LAYER_VALIDATE_SYNC=true` [0 erros], `pace_late = 0` em 1080p/720p, 4 passos de resize flutuante sem quadro preto em `.preview/parte2-resize/index.html`)*
  - `crates/rpv-image-vk/src/production.rs` (`:983-996, 1341-1427, 2163-2228`): trocar barreiras duplas `ALL_COMMANDS | HOST` por barreiras `COMPUTE_SHADER` justas; manter `params`/staging/bitstream (`rpv-vkvideo/src/resource.rs`) mapeados persistentemente sem zero-fill de buffer inteiro; eliminar `Vec<u8>` extra via `planar::write_into` e `canonical_into`; cachear descritores imutáveis.
  - Double-buffer por slot `f ∈ {0, 1}` de `params`, `upload`, descritores e `in_flight_gpu`, trocando `wait_for_fences(&self.fences, ...)` por `wait_for_fences(&[self.fences[f]], ...)` em `gpu_quality.rs:3698` e `gpu_video.rs:496`.
  - `crates/rpv/src/{gpu.rs:669-686,941-978, main.rs:3810-3820,4023-4038}`: tratar `SUBOPTIMAL_KHR` e `target_extent` quando Wayland devolve `u32::MAX`; manter `present_black()` só no bootstrap Hyprland e reapresentar o último canvas válido durante `resize()`.
  - **Prova:** CPU guard + GPU offscreen com validação estrita (`0` hazards) + `hypr-isolado` 2560×1440@165 Hz (`phase3-screen-guard.py`, descartando 0,45 s de GPU fria): paridade `--dump-frame`, `pace_late = 0` em 1080p/720p, e captura de redimensionamento flutuante sem quadro preto.

## Riscos (Parte 2)
- Hazards de sincronização em `FRAMES_IN_FLIGHT = 2` e barreiras enxutas → mitigados por `VK_LAYER_KHRONOS_validation` em todos os testes offscreen e num run no `hypr-isolado`.
- Esgotamento de leases do DPB com `chain_ahead` + RIFE → mitigado pelo piso `16..=24` e espera limpa na timeline.

---

# Parte 3 — Determinismo de Câmera/Completa, máquina de estados `gpu_quality`/`plan_cost` e evolução da "Restaurada"

**Objetivo prático:** tornar quadros inventados de Câmera e Completa 100% reproduzíveis entre rodadas (`handoff.md:20(g)`); fechar todos os bugs de estado/cache/memória em `gpu_quality.rs`, `plan_cost.rs` e `rpv-nn` (inclusive preparando o terreno da Etapa 7b); e evoluir a opção **Restaurada** (`handoff.md:22`) em Rust/WGSL 100% próprio, sem nitidez e preservando grão nativo.

**Worktree sugerido:** `/home/pedro/dev/worktrees/rpv-parte3-det-restaurada` (ramo `feat/parte3-det-restaurada`, sobre Parte 2 para que os dumps de voto já usem cor SD correta e troca rápida).

## Contratos (Parte 3)

- **K1 (Determinismo de Câmera):** `warp_ramp()` é função pura do par (`warp_ramp_for(0.0)`, sem `pc.shift_x/y`); `classify` + `HOLD_CARRY` rodam uma vez por par `PairVerdict::Motion` na ordem estrita de `Motion::finish`; `Interp::blends()` aguarda lookahead simétrico antes de fixar `tried = true`.
- **K2 (Determinismo de Completa):** `PairedScheduler::wants()` bloqueia enquanto `ahead_kind == None`; todo descarte de `PairedRun` incompleto sinaliza `Pick::abandoned = true` para `Paired::pick` chamar `self.rife.abandon()`.
- **K3 (Estado `gpu_quality` consistente):** `co_net`, `co_fits_from_state`, `sync_unified_cuts`, `memory_ok` e `paired_poll_job` só usam `n.plans` quando casam com `n.decided`; falha do motor de movimento libera `Paired` imediatamente (`neural_idle() == true` na pausa); `paired_mode(..., interp_available)` nunca registra modo ativo sem motor; `inspect_quality_key(&self)` é imutável; `slices.pending` guarda também RIFE solo; `NoRoom` é indexada por `(Net, source.extent, canvas)` e limpa em `neural_new_file()` ou após encolher janela + 250 ms.
- **K4 (Cache `plan_cost` e `rpv-nn`):** `rpv-nn/build.rs` troca `DefaultHasher` por SHA-256 separado (`RESTORE_SHADERS_DIGEST` / `RIFE_SHADERS_DIGEST`); `plan_cost::Key` (`MAGIC = b"RPVN\x02"`, `.cost2`) inclui `RPV_NN_GENERIC` e hash estrutural do plano (`plan_layout`) e limpa `.cost1`/órfãos; `Restore2xAnimeSd` bloqueado antes de compilar/medir quando `draws <= 2`; `64×64×3` usa tiling K-channel em shared memory (18 KiB ≤ 32 KiB) sem cooperative matrix; pesos FP32 `Model::consts` não ficam residentes na RAM.
- **K5 (Restaurada fiel e validada em 2 portões):** zero nitidez, `image-denoise` off por padrão, todo estágio com referência CPU em `rpv-image` (paridade GPU ≤ 0,1 código em 8/10 bits), teto ≤ 13,0 ms em 1080p→1440p aquecido e sem regressão em 4K; promoção de EDI 2× no preset exige aprovação nos dois portões do voto às cegas.

## Etapas (Parte 3)

- [x] **3.1. Determinismo de quadros inventados em Câmera e Completa** *(~3 h — fechado 08/12 em `cc5c127`: CPU/Windows + `motion_gpu` 6/6 [custo 1080p 0,69 ms, pior diff `2,98e-7`] + 2 rodadas idênticas no `hypr-isolado` 2560×1440@165 Hz: **Completa/RIFE 720p 89/89 [100%] bit-exato SHA-256** e **Câmera 1080p 183/183 pares sem divergência de veredito [`max_dg = 0,0010 px`] com 3/3 dumps 1440p sem stall de disco 100% bit-exatos**)*
  - `crates/rpv-vkvideo/src/motion.wgsl` (`:338-344, 475-497`) e `motion.rs` (`:239-246, 1207-1219, 1345-1371, 1488-1503, 1605-1639, 1779-1845`): `warp_ramp() -> warp_ramp_for(0.0)`; guardar `a, b: GpuFrame` em `Analysis` e executar `classify` + `warp_*` deterministicamente em `Motion::finish()` encadeando `HOLD_CARRY` em ordem de análise.
  - `crates/rpv/src/interp.rs` (`:1007-1084, 1386-1393`): retirar atalho incondicional `j == 1` enquanto há análise em voo; fixar `tried = true` apenas com lookahead simétrico completo ou no deadline real de apresentação.
  - `crates/rpv/src/neural_slices.rs` (`:937-941, 1116-1247`) e `gpu_quality.rs` (`:346-371, 2544-2564`): travar `wants()` quando `ahead_kind.is_none()`; adicionar `Pick::abandoned` disparando `self.rife.abandon()` ao descartar `PairedRun` incompleto.
  - **Prova:** `python3 scripts/cpu-proof-guard.py --heavy -- cargo test --release -p rpv interp:: neural_slices::` + `motion_gpu` (1 teste/processo via `phase7-offscreen-guard.py`) + 2 rodadas idênticas no `hypr-isolado` (`RPV_INTERP_DUMP_EVERY` e `RPV_RIFE2X_DUMP`) com **100% de quadros inventados idênticos**.

- [x] **3.2. Hardening da máquina de estados `gpu_quality.rs` e `main.rs`** *(~2,5 h — fechado 08/12: 65/65 bin tests incl. 6 novos testes das 7 transições + cross-check Windows verde)*
  - `crates/rpv/src/gpu_quality.rs`: helper `plan_matches_decided(n)` em `co_net` (`:993`), `co_fits_from_state` (`:1012`), `sync_unified_cuts` (`:1067`), `memory_ok` (`:1384`) e `paired_poll_job` (`:2120`); liberar `Paired` em `paired_submit()` quando `motion_failed` (`:2620`); receber `interp_available` em `paired_mode` (`main.rs:2446`, `gpu_quality.rs:1857`); `no_room: Vec<(Net, [u32; 2], [u32; 2])>` com limpeza em `neural_new_file()` e debounce de 250 ms ao encolher janela (`gpu.rs:669`); `inspect_quality_key(&self)` puro (`:3095`); guarda `slices.pending` antes do branch de co-execução (`:2586`); remover `.take(3)` em `paired_start_at()` (`:2527`).
  - **Prova:** novos testes unitários para cada uma das 7 transições sob `python3 scripts/cpu-proof-guard.py --heavy -- cargo test --release -p rpv`.

- [x] **3.3. Cache `plan_cost.rs`, SHA-256 em `rpv-nn/build.rs`, corte SD 60 Hz/60 fps, tiling 64ch e fim de pesos FP32 na RAM** *(~3 h — fechado 08/12 em `cc5c127`: CPU/Windows + `.cost2` gravado ao vivo em `hypr-isolado` + `rpv-nn-check` sob `RPV_NN_VALIDATE=1` [sync validation, 0 erros]: `restore2x` [0,186 ms coop vs 0,319 ms sem coop], `restore1x` [0,125 vs 0,152 ms] e `rife426` [162 passos, 64–256ch int8] **100% bit-exatos `max_abs = 0,0` entre `coop` e `RPV_NN_NO_COOP=1`**; `coop vs generic` `mean_abs = 8,84e-5`)*
  - `crates/rpv-nn/build.rs` + `lib.rs`: trocar `DefaultHasher` por `sha256.rs` com `RESTORE_SHADERS_DIGEST` e `RIFE_SHADERS_DIGEST` + `shaders_digest(coop, generic, paired)`.
  - `crates/rpv/src/plan_cost.rs`: `MAGIC = b"RPVN\x02"`, `.cost2`, `plan_layout: [u8; 32]` e `Cache::prune_stale()` limpando `.cost1` e órfãos.
  - `crates/rpv/src/neural_slices.rs` (`:124-144, 324-370`): bloquear `Restore2xAnimeSd` antes de compilar/medir quando `draws.is_none() || draws <= 2` (sem `RPV_NN_SLICE_MS`).
  - `crates/rpv-nn/{variants.txt:49-51, src/variant.rs:150-228}`: `p2` em `3 64 3 f prelu n` e tiling K-channel (`cq_tile = 8`, 18 KiB) para `64 64 3 prelu n` sem cooperative matrix.
  - `crates/rpv/src/{neural.rs:665-732, gpu_quality.rs:1236-1277}`: manter `ValidatedNet` leve no boot e descartar `Model::consts` FP32 após subir `weight_blob` na GPU.
  - **Prova:** `python3 scripts/cpu-proof-guard.py --heavy -- cargo test --release -p rpv-nn` e `-p rpv plan_cost:: neural:: neural_slices::` + GPU offscreen com `RPV_NN_NO_COOP=1` validando paridade exata contra `RPV_NN_GENERIC=1`.

- [x] **3.4. Evolução da "Restaurada" (Parte 1) — `dering_chroma`, anel 2 px paralelo à borda, `clean_qp` por bloco e `chroma_cfl`** *(~4,5 h — fechado 08/12 em `cc5c127`: `dering` otimizado com tiles em shared memory nos passes 10/12 [45× mais rápido]; toda a suíte `restore_gpu` sob `VK_LAYER_KHRONOS_validation` verde [0 erros, 64/64 combinações, `worst <= 0,049 codes10 <= 0,1`, `guided_chroma max RGBA = 1`]; RTX 3080 Ti: 1080p `contour = 0,156 ms`, **`all_contour = 1,281 ms <= 3,0 ms`** [pipeline `1,848 ms`], `all_denoise_guard = 1,791 ms` [pipeline `2,359 ms`]; 4K `all_contour = 5,087 ms` [pipeline `7,298 ms`])*
  - `rpv-image/src/restore/dering.rs` + `production.wgsl` + `denoise.wgsl`: ligar `dering_chroma` nos modos 10/12 e estender o deringing de luma para anel ponderado de 2 px ao longo da tangente da borda (grão longe de bordas permanece bit-exato).
  - `rpv-core/src/video_metadata.rs`, `rpv-h264sw/src/picture.rs`, `rpv-hevcsw/src/decode.rs`, `production.rs`, `production.wgsl`: propagar `BlockQpMap` 16×16 onde já é gratuito (decode SW) e interpolar bilinearmente em `restore_clean` (blocos finos/granulados passam intocados; fallback transparente para QP escalar no decode HW).
  - **Escolha única de croma 4:2:0 — `chroma_cfl` (descartado `chroma_krig`):** `chroma_krig` exige Cholesky 16×16 (~1.500+ FLOPs/thread, estoura orçamento de 13,0 ms); `chroma_cfl` custa ~0,2 ms em 1080p com redução 2:1 separável + regressão local 16 taps limitada ao `[min, max]` 4×4 (zero overshoot). Ligar em `production.wgsl` e `edge.wgsl`.
  - **Prova:** CPU guard (`rpv-image`, `rpv-h264sw`, `rpv-hevcsw`) + GPU offscreen (`restore_gpu`, paridade ≤ 0,1 código 8/10 bits, custo 1080p→1440p aquecido ≤ 13,0 ms).

- [x] **3.5. Evolução da "Restaurada" (Parte 2) — `restore_deband` sem QP, 2.º passe protegido por grão e `restore_guard` > 1080p** *(~2,5 h — fechado 08/12 em `cc5c127`: CPU/Windows + `restore_gpu` 100% verde sob validação + 4K 2160p ao vivo no `hypr-isolado` com cadeia Restaurada completa [646 quadros]: **`selection_reanchors=0 pace_reanchors=0 pace_late=0`**)*
  - `crates/rpv-image-vk/src/production.rs` (`:1190-1192, 1228-1244, 1519`): criar `deband_active()` independente de `compression.strength() > 0`.
  - `crates/rpv-image/src/restore.rs` + `production.wgsl` (`:238-267`): 2.ª iteração de deband cobrindo degraus de 1–3 códigos, modulada pela variância 5×5 contra `guard_level()` (`grain_floor`) para preservar 100% do grão nativo.
  - `crates/rpv/src/image_quality.rs:331`: `guard: options.grain_guard` (desacoplado do teto 1080p de `denoise`, que permanece `options.denoise && full_hd` e off por padrão).
  - **Prova:** CPU guard (`rpv-image`, `rpv image_quality::`) + GPU offscreen + medição 4K SDR no `hypr-isolado` confirmando 0 regressão de cadência.

- [x] **3.6. EDI 2× (`edge.wgsl`) com portão de coerência + voto às cegas em 2 portões + fechamento** *(~3,5 h — fechado 09/12 em `7d5a782`: rodada 1 julgada pelo Pedro [EDI reprovado 6×3 para o padrão, fica opt-in `--image-edge-upscale`; `novo` corrigido de confete de croma com saltos > 4 caindo 141×–1.240× e custo 1080p `1,102 ms` / 4K `4,499 ms`]; rodada 2 [12 linhas, `.preview/voto-restaurada-0912/index.html`] julgada às cegas por `gemini-4-carbon-high` a pedido do Pedro [`votes-carbon.txt`]: `novo2` 4×3 `base` + 5 `I` [quadro inteiro 2×1 + 3 `I`; 480p 5/5 `I` consistente em `r01`/`r11`; 0 regressões de grão/pintura a óleo/croma]; instalado atomicamente em `~/.local/bin/rpv` [`d578b993…`] com volta em `target/installed-before-plano-0912/rpv` [`0b9cc54c…`] e cache de shaders aquecido)*
  - `crates/rpv-image/src/edi.rs` + `crates/rpv-image-vk/src/edge.wgsl`: portão contínuo `w_edge = smoothstep(st) * smoothstep(mu)` (tensor de estrutura + coerência direcional, modulado por `grain_floor`) para preservar grão isotrópico/áreas planas sem efeito "pintura a óleo".
  - **Voto às cegas (`scripts/image-vote.py`, dumps do motor, nunca pausado):** comparar Restaurada atual × Restaurada 3.4+3.5 × Restaurada 3.4+3.5+EDI em cenas 480p e 720p (limpas e granuladas) nos **2 portões** (recortes 3× lado a lado + quadro inteiro 1440p). EDI só entra no preset `Restaurada` se vencer ambos; senão segue opt-in (`image-edge-upscale`).
  - Prova final de ritmo no `hypr-isolado` (480p, 720p, 1080p, 4K aquecido e pós-idle 2 s) + instalação atômica após aprovação.

## Riscos (Parte 3)
- `classify` em `Motion::finish` adiciona ~0,15–0,25 ms/par em 1080p (restringir a `Mode::Camera` / `!rife2x`).
- Rodar >13 testes GPU no mesmo processo derruba a placa (`handoff.md:4`): fatiar 1 teste por processo sob `phase7-offscreen-guard.py`.

---

# Parte 4 — Reprodução, áudio, busca instantânea, pools de decodificação e contêineres/surround

**Objetivo prático:** eliminar cortes/repetições de som e deriva de relógio em pulos e trocas de dispositivo, preservar áudio multicanal (5.1/7.1) sem clipagem no downmix estéreo, trocar spawns de threads por quadro/linha nos 4 decodificadores SW por pools persistentes, fechar lacunas da busca instantânea (AV1, VP9, HEVC SW) e corrigir/evoluir `rpv-mkv` e `rpv-mp4` (incluindo capítulos ordenados de anime, >2 M amostras, fMP4, rotação e `tx3g`/`wvtt`).

**Worktrees sugeridos (2 trilhas paralelas):** Trilha A (4.1–4.4) em `/home/pedro/dev/worktrees/rpv-playback-seek` (`feat/playback-audio-seek`) e Trilha B (4.5–4.6) em `/home/pedro/dev/worktrees/rpv-containers` (`feat/containers-mkv-mp4`).

## Contratos (Parte 4)

- **K1 (100% nativo em Rust, `#![forbid(unsafe_code)]`, zero deps novas):** `WorkerPool` próprio em `rpv-core/src/pool.rs` (teto ≤ 8 threads) sem vincular FFmpeg por padrão (`rpv-bridge` apenas oráculo de teste).
- **K2 (Busca sem som velho e sem corrida com Espaço):** `Playback::command_async()` chama `hold_for_seek()` antes de `demux.seek()`; worker encerra busca com áudio pausado (`seek_end_held()`); `main.rs` retoma via `resume_after(until)` no pouso real do quadro (nunca se `self.paused || self.preroll`); `held` inclui `media.seeking().is_some()`.
- **K3 (Troca de dispositivo e segurança de áudio):** `reopen_stream()` reconsulta `default_output_config()`, reamostra/remixa fila pendente e atualiza `output_epoch`; `fill()` usa aritmética sem overflow; teto de 8 s em `s.samples`/`s.blocks`.
- **K4 (Surround 5.1/7.1 + downmix sem clipagem):** passthrough nativo 5.1/7.1 quando o dispositivo bate com o layout; downmix normalizado para pico ≤ 1,0 incluindo canais de altura (`0x00800..=0x20000`); mono unificado em `FRAC_1_SQRT_2` (−3 dB).
- **K5 (Paridade bit a bit nos pools e no descarte da busca):** saída dos 4 decodificadores SW e quadro de pouso em AV1/VP9/HEVC/H.264 0/255 idênticos à decodificação completa; zero `resume_unwind` em erro de worker.

## Etapas (Parte 4)

- [x] **4.1. Confiabilidade de áudio, eliminação de corridas no pulo e `stall_tests` determinísticos** *(~3–4 h — fechado 08/12: `audio::` 19/19, `stall_tests::` 32/32 × 5 seguidas com 0 falhas, `rpv --bin rpv` 65/65 e cross-check Windows verde)*
  - `crates/rpv/src/audio.rs`: `rate`/`channels`/`output_epoch` em `State`; `reopen_stream()` reconsultando `default_output_config()` e adaptando amostras já enfileiradas; zerar `s.played = 0` no 1.º `enqueue()` (`:483-488`); aritmética saturante em `fill()` (`:666-703`); teto `MAX_QUEUED_SECONDS = 8` em `push()` + guarda `queued_duration() > 2.0` em `playback.rs:519-520`.
  - `crates/rpv/src/{playback.rs, playback_buffered.rs, main.rs}`: `AudioControl::hold_for_seek()` no início de `command_async()`/`command()`; `seek_end_held()` no caminho assíncrono (`:920`); `held` incluindo `media.seeking().is_some()` (`main.rs:2326`); `seek_resume_pending` retomando via `resume_after(until)` após o pouso real do quadro.
  - `crates/rpv/src/playback_stall_tests.rs` (`:656-721`): substituir sleeps fixos de 40 ms por sinalização determinística de repouso (`sleeping: AtomicBool` + `rest_duration = 2s` em `#[cfg(test)]`), provando despertar `< 500 ms` imune à carga do `cpu-proof-guard`.
  - **Prova:** 7 novos testes unitários + `python3 scripts/cpu-proof-guard.py --heavy -- cargo test --release -p rpv --lib audio::` + `stall_tests` 5× seguidas com 0 falhas + `cargo check --target x86_64-pc-windows-gnu -p rpv`.

- [x] **4.2. Áudio multicanal nativo (5.1/7.1), downmix normalizado, mono unificado e canais de altura** *(~3 h — fechado 08/12: `rpv-resample` 26/26, `playback_audio + audio` 89/89 incl. `center51.mka`/`center30.mka`/`mov-aac51.mov` e hot-swap 6ch↔2ch, cross-check Windows verde)*
  - `crates/rpv-resample/src/remix.rs`: `Remix::from_mask(in_mask, out_channels, normalize)` cobrindo 18 canais `WAVE_FORMAT_EXTENSIBLE` (inclusive altura `0x00800..=0x20000`), passthrough 5.1/7.1 1:1, downmix ITU-R BS.775 normalizado para pico ≤ 1,0 e mono unificado em `FRAC_1_SQRT_2`.
  - `crates/rpv/src/{playback_audio.rs, audio.rs, playback.rs}`: remover `stereo()` forçado em `playback_audio.rs:468-473,537-572`, preservando `(AudioFrame, channel_mask)` até `Audio::enqueue_with_mask` (sem alterar `rpv_core::AudioFrame` nas 22 crates de codec).
  - **Prova:** testes de passthrough 5.1/7.1, pico ≤ 1,0 em 5.1/7.1/7.1.4 e troca 6 ch ↔ 2 ch; `python3 scripts/cpu-proof-guard.py --heavy -- cargo test --release -p rpv-resample -p rpv --lib playback_audio audio` + oráculo offline em amostras multicanal (`center51.mka`, `truehd.mka`, `dts.mka`, `wma 5.1/7.1`).

- [x] **4.3. Pools persistentes nos 4 decodificadores em CPU e blindagem de erro/fallback** *(~6–8 h — fechado 08/12 em `cc5c127`: CPU/Windows + `opening_policy_gpu` 4/4 [`av1`, `h264`, `hevc`, `vp9`] verdes sob validação Vulkan com 0 erros)*
  - Novo `crates/rpv-core/src/pool.rs` (`WorkerPool` `#![forbid(unsafe_code)]`, `resize(1..=8)`, `catch_unwind`, `Drop` com `join()`).
  - Adotar `WorkerPool` em `rpv-h264sw/src/lib.rs`, `rpv-hevcsw/src/lib.rs` (com `set_threads(1..=8)`), `rpv-av1sw/src/decoder.rs` (convertendo pânico em `Err(Error::Invalid)` em `join_oldest()` sem `resume_unwind`) e `rpv-vp9sw/src/{decoder.rs, loopfilter.rs}` (eliminando 2 spawns por linha de superbloco).
  - `crates/rpv/src/playback_video_cpu.rs`: implementar `Native::error_delay()` em `rpv_av1sw::Decoder`.
  - `crates/rpv-vkvideo/src/decoder.rs` (`:380-390, 408-411`): propagar `Error::Unsupported` após `self.opened == true` para acionar `Video::fallback()` em CPU (mantendo ocultação apenas para `Error::Invalid`).
  - **Prova:** `python3 scripts/cpu-proof-guard.py --heavy -- cargo test --release -p rpv-core -p rpv-h264sw -p rpv-hevcsw -p rpv-av1sw -p rpv-vp9sw` + `-p rpv --lib playback::video` + contagem de threads constante em `/proc/self/status` + `opening_policy_gpu.rs` isolado.

- [x] **4.4. Busca instantânea completa: AV1/VP9 descartáveis, `HevcBatch` rápido no pulo e fim do clone de `Preview` síncrono** *(~4–5 h — fechado 08/12 em `cc5c127`: CPU/Windows paridade 0/255 + prova ao vivo no `hypr-isolado` em Hi10 10-bit [`Bokurano 18`, 6 pulos rápidos / 11 transições]: prévia em **16,0 ms** [≤ 100 ms], `selection_reanchors=0 pace_reanchors=0 pace_late=0`)*
  - `crates/rpv/src/playback_video.rs` (`:748-794`): pular pacotes descartáveis em AV1 (`inter`, `refresh_frame_flags == 0`, sem `SEQUENCE_HEADER`/`METADATA`/`frame_id`) e em VP9 (estritamente `show_existing_frame == 1` para nunca corromper `self.previous`).
  - `crates/rpv/src/playback_video_cpu.rs` (`:67-165`): `set_seeking(true)` em `HevcBatch` submete o 1.º quadro-chave com lote `1` (prévia `< 100 ms`) e usa lote `6..=8` com 8 threads durante a busca.
  - `crates/rpv/src/playback_buffered.rs` (`:907-915`): `Command::Seek { time, preview: bool }` evitando clone de 6–12 MB de `Output::Preview` no `seek()` síncrono.
  - **Prova:** paridade pixel-a-pixel 0/255 em AV1/VP9/HEVC/Hi10 (`seek_parity_tests`) + prova de pulo no `hypr-isolado` (`phase3-screen-guard.py`: prévia ≤ 100 ms, 0 áudio antigo repetido, `--dump-frame` idêntico).

- [x] **4.5. `rpv-mkv`: `first_ticks` com B-frames, `duration_is_end_time`, `SeekPreRoll`, E-AC-3 variável, `CueRelativePosition` e capítulos ordenados** *(~6–8 h — fechado 08/12: 29 unit + oracle + mutation + `rpv-pktcmp` 8/8 + cross-check Windows verde, 0 avisos)*
  - `crates/rpv-mkv/src/lib.rs`: `first_ticks()` lendo até `reorder + 1` (teto 16) com `checked_add`; `duration_is_end_time()` medindo o último cluster; `SeekPreRoll` (80 ms Opus) pré-enfileirando apenas áudio `[target - pre_roll, cue_time)` sem recuar o GOP de vídeo; duração de lacing E-AC-3 de 256/512/768/1536 amostras; salto via `CueRelativePosition`/`CueBlockNumber`.
  - Novo `crates/rpv-mkv/src/linked.rs` (`LinkedMkvDemuxer`): suporte a `EditionFlagOrdered`, `ChapterSegmentUID`, `SegmentUID`/`PrevUID`/`NextUID` (varrendo até 64 irmãos `*.mkv`/`*.mka` na pasta, mesclando anexos/fontes ASS e degradando com aviso se segmento externo faltar).
  - **Prova:** testes sintéticos (B-frames, split MKV, Opus `SeekPreRoll`, E-AC-3 variável, `CueRelativePosition`, 3 MKVs ligados OP+EP+ED) + oráculo FFmpeg `cargo test --release -p rpv-mkv` + `rpv-pktcmp`.

- [x] **4.6. `rpv-mp4`: taxa >65 kHz, edit lists multi-segmento, merge preguiçoso sem teto de 2 M, `pasp`/`tkhd`/`chpl`/`sidx`+`mfra` e `tx3g`/`wvtt`** *(~7–9 h — fechado 08/12: 12 unit + 11 resilience + oracle + mutation + `subtitle` 35/35 + `display_shape` 4/4 + `video.wgsl` + `rpv-pktcmp` 8/8 + cross-check Windows verde)*
  - `crates/rpv-mp4/src/lib.rs`: ler `srat`/`esds`/`mdhd` para 96/192 kHz no `stsd` v0; `edits: Vec<EditSegment>` multi-segmento; merge preguiçoso por faixa `O(num_tracks)` + seek `O(log N)` removendo `interleave()` e trocando `MAX_SAMPLES = 2_000_000` por teto de memória (256 MiB / 16 M amostras); `pasp` (`display_shape`), rotação `tkhd` (0/90/180/270 via `Demuxer::rotation_degrees` → `VideoMetadata::rotation` + `display_shape.rs`), capítulos `chpl`, busca fMP4 via `sidx`/`mfra`/`mfro`, e legendas `tx3g`/`wvtt` decodificadas em `subtitle_decode.rs`.
  - **Prova:** fixtures sintéticos + FFmpeg (`oracle.rs`, `resilience.rs`, `mutation.rs`) sob `python3 scripts/cpu-proof-guard.py --heavy -- cargo test --release -p rpv-mp4 -p rpv --lib subtitle` + `rpv-pktcmp`.

## Riscos (Parte 4)
- Oráculos de áudio contra `ffmpeg -ac 2` sem normalização → separar flag `normalize: bool` em `Remix::from_mask` (player sempre `true`).
- Deadlock em `WorkerPool` sob cancelamento/erro → drenagem obrigatória e teste de `Drop` sob erro/pânico.
- Anexos/fontes ASS em OP externo no `LinkedMkvDemuxer` → mesclar `attachments()` deduplicados de todos os segmentos ligados na abertura.

---

# Parte 5 — Legendas completas (ASS/Bitmap/WebVTT/SRT), UI/UX, ergonomia e i18n 100% conforme

**Objetivo prático:** levar o motor próprio de legendas em Rust à paridade prática em anime, Blu-ray, DVD, DVB e WebVTT; eliminar 100% das strings inglesas cruas e bugs de idioma; remover alocações/bloqueios na thread de janela a 165 Hz; entregar seletor de arquivos nativo e correções de UI; e acrescentar ergonomia essencial de reprodução sem poluir a tela com texto.

**Worktree sugerido:** `/home/pedro/dev/worktrees/rpv-parte5-legendas-ui` (ramo `feat/parte5-legendas-ui`, sobre Parte 1).

## Contratos (Parte 5)

- **K1 (100% próprio, zero deps novas):** nenhuma crate nova de legendas, fontes, diálogo ou D-Bus; SO via Win32 FFI (`kernel32`/`advapi32`/`comdlg32`/`ole32`) no Windows e XDG Desktop Portal D-Bus (fallback `kdialog`/`zenity`) no Linux.
- **K2 (Paridade ASS):** matriz 3D escala todas as 3 linhas homogêneas; `GlyphKey` inclui `bold_weight`/`italic`; GPOS `offset_y` preservado; `\u1`/`\s1` e `@Font` vertical renderizados; `\org` fixo durante `\move` e pivô `center_y` acompanha colisão.
- **K3 (Legendas resilientes sem lixo binário):** falha de `setpriority` no worker nunca desativa legendas (aviso em stderr); `SubtitleDecoder` usa `State::Unsupported` para `dvb_teletext`/`arib_caption`/`hdmv_text_subtitle`; VobSub sem `size:` nunca gera `canvas [0, 0]`.
- **K4 (i18n 100% conforme em `pt`/`en`/`zh`/`ja`):** nenhuma string crua do motor vai ao painel `I` ou a avisos (`EngineReason` tipado + `Msg` nos 4 idiomas; técnico só no `stderr`).
- **K5 (Texto mínimo + thread de janela livre a 165 Hz):** novidades de ergonomia usam só ícone/valor numérico (`+100 ms`, `1,2×`); zero varredura de fontes/pasta ou `format!("{:?}", UiData)` na thread de janela; erro recuperável ao abrir arquivo/trocar faixa nunca fecha o vídeo atual.

## Etapas (Parte 5)

- [x] **5.1. Correções e recursos faltantes no motor ASS/SSA e shaping** *(~1,5–2 dias — fechado 08/12: `rpv-ass` 27/27, `rpv-text` 51/51, `rpv-assrender` 78/78 + `fuzz_raster` + `karaoke` + `layout_libass` + `raster_libass` 10/10, `subtitle_priority_denied` 1/1)*
  - `rpv-ass`: parsear `Collisions: Normal|Reverse`.
  - `rpv-text/src/shape.rs`: cachear `Arc<harfrust::ShaperData>` em `FaceShaper` (fim da reconstrução por cache miss).
  - `rpv-assrender`: `geometry.rs:90-94` (`for row in 0..3`); `state.rs:489-508` (fim do lerp duplo de `AlphaTarget::All`); `layout.rs` (lookup compartilhado case-insensitive + `*Default` + última ocorrência; `ScaledBorderAndShadow: no` sem `LayoutRes`; `offset_y` de GPOS; quebra de linha CJK/Thai + `WrapStyle: 3`; BiDi autodireção UAX #9 + nível `2` para LTR em RTL + controles/espelhamento + `script_of` ampliado; `Collisions: Reverse` + `center_y`; `has_origin` preservando `\org` em `\move`; `@Font` vertical; `\u1`/`\s1`); `render.rs`/`raster.rs` (`GlyphKey` com `bold_weight`/`italic`; `MAX_AREA` 16 MP; `\blur` até `100.0` e `\be` 9..127 estilo libass; `BorderStyle=3` rotacionado).
  - `crates/rpv/src/rich_subtitle.rs:288-294`: falha de `setpriority` registra aviso e mantém legendas funcionando (atualizar `subtitle_priority_denied.rs`).
  - **Prova:** novos testes unitários para cada correção + `python3 scripts/cpu-proof-guard.py --heavy -- cargo test --release -p rpv-ass -p rpv-text -p rpv-assrender` e `-p rpv --test subtitle_priority_denied`.

- [x] **5.2. Catálogo de fontes multiplataforma e estilos de legenda** *(~0,5–1 dia — fechado 08/12: `rpv-text` 53/53, `sub_style::` 26/26, cross-check Windows com FFI `advapi32` UTF-16 verde e 0 avisos)*
  - `crates/rpv-text/src/catalog.rs`: ranquear cmap fallback por `(similarity, face.score, script_region_rank, face.order)` em vez de ordem alfabética; seguir symlinks em `discover()` com guarda de ciclo; adicionar `/run/host/fonts`, `/run/host/user-fonts` e `XDG_DATA_DIRS`; aliases `"noto sans"`, fontes CJK Windows e monospace Windows; coletar Name ID 16 (`TYPOGRAPHIC_FAMILY_NAME`); ler registro de fontes no Windows via `advapi32` UTF-16 (`RegOpenKeyExW`/`RegEnumValueW`).
  - `crates/rpv/src/sub_style.rs:678-709`: preservar `\i1`/`\i0` e `\b1`/`\b0` em `strip()`.
  - **Prova:** `python3 scripts/cpu-proof-guard.py --heavy -- cargo test --release -p rpv-text` + `cargo check --target x86_64-pc-windows-gnu -p rpv-text -p rpv`.

- [x] **5.3. Legendas bitmap, WebVTT, SRT, sidecars ampliados e drag-and-drop de legenda** *(~1,5 dias — fechado 08/12: `rpv-vobsub`, `rpv-dvbsub`, `rpv-pgs`, `rpv-webvtt` 100% verdes incl. oráculos/mutação, `rpv --lib` 45/45, `subtitle_formats` 39/39, cross-check Windows 0 avisos)*
  - `rpv-vobsub/src/spu.rs`: `split_once(['x', 'X'])`, fallback `720×480`/`720×576` sem `size:`, pular `CHG_COLCON` (`0x07`) pelo comprimento em vez de abortar bloco.
  - `rpv-dvbsub/src/lib.rs`: avançar `destination` em `non_modifying_colour_flag` (2/4/8-bit), 3 `if` independentes em `parse_clut`, expor `page_time_out` em `DisplaySet` → `subtitle_decode.rs`.
  - `rpv-pgs/src/lib.rs`: remover `+ crop.x/y` da posição de tela (`:390-396`) e avançar `pixel` ao fim da linha em RLE `run == 0` (`:469-475`).
  - `rpv-webvtt/src/text.rs` + `subtitle_vtt.rs`: exigir `;` em entidades + adicionar `&quot;`/`&apos;`/`&mdash;`/`&ndash;`; evitar `\pos` fixo sem `line`/`position` explícitos e empilhar regiões `scroll: up`.
  - `subtitle.rs` + `subtitle_decode.rs` + `playback.rs` + `main.rs`: SRT tolerando linha vazia com espaços, ms 1–2 dígitos e UTF-16/codepages; `State::Unsupported` para `dvb_teletext`/`arib_caption`; descoberta multi-sidecar (`.ass`/`.ssa`/`.srt`/`.vtt`/`.idx+.sub`, sufixos de idioma, pasta `Subs/`) e drag-and-drop de legenda em cima do vídeo ativo.
  - **Prova:** `python3 scripts/cpu-proof-guard.py --heavy -- cargo test --release -p rpv-vobsub -p rpv-dvbsub -p rpv-pgs -p rpv-webvtt -p rpv --lib --test subtitle_formats`.

- [x] **5.4. i18n 100% conforme e seleção de faixas** *(~1 dia — fechado 08/12: `stats`/`neural`/`tracks`/`settings`/`ui` 138/138 + `--bin rpv` 65/65 + cross-check Windows com 0 avisos; 0 strings inglesas no painel `I` em `Pt`/`Zh`/`Ja`)*
  - `crates/rpv/src/{stats.rs, neural.rs, interp.rs, gpu_quality.rs, ui/data.rs:1148-1208, ui/text.rs}`: trocar `String` crua em `QualityOff::Failed`/`NetOff::Failed`/`InterpOff::Engine`/`FullOff::{Refused,Missing}` por `EngineReason` tipado + `Msg` nos 4 idiomas; adicionar `Msg::NoAudio`, `Msg::CouldNotKeepUpPlain` (corrige `"は追いつけず"` em japonês) e `Msg::CannotOpen`; corrigir `Msg::Track` em chinês (`"轨道 {}"`); adicionar fontes CJK Windows em `UiLang::cjk_families()`; detectar locale do Windows via `GetUserDefaultLocaleName`/`GetUserDefaultUILanguage` para UI e `tracks::Preferences`.
  - `crates/rpv/src/ui/layout.rs`: `Msg::NoAudio` em `Notice::Audio`; `Key::AutoUpdate` com `&[OnFem, OffFem]`; `第` consistente em `next_up` (`Zh`/`Ja`).
  - `crates/rpv/src/tracks.rs:87-119` + `ui/data.rs:793`: normalizar BCP 47 + minúsculas + tabela ISO completa (`pob`, `es`, `zh`, `ko`, `it`, `ru`); só preferir legenda `forced` sobre diálogo completo quando o idioma do áudio coincidir com o da legenda; corrigir rótulo `"und"` + `forced`.
  - **Prova:** testes unitários em `tracks.rs`, `ui/text.rs`, `ui/data.rs` (0 strings inglesas no painel `I` em `Pt`/`Zh`/`Ja`) e `ui/layout.rs`; `python3 scripts/cpu-proof-guard.py --heavy -- cargo test --release -p rpv --lib` + cross-check Windows.

- [x] **5.5. Correções de UI/UX, seletor nativo, resiliência e parser de episódios** *(~1,5 dias — fechado 08/12: seletor XDG Portal + `kdialog`/`zenity` + Win32 `GetOpenFileNameW`, hover rolado, `update_toast`, `lift_above` preservando placas no topo, abertura resiliente, Caps Lock, BOM + `.rpv-settings.lock`, EOF sem duração, `episode.rs`; 134 lib + 65 bin + Windows cross-check com 0 avisos)*
  - `crates/rpv/src/main.rs:567-596`: seletor de arquivos nativo via XDG Desktop Portal (`org.freedesktop.portal.FileChooser`, fallback `kdialog`/`zenity`) no Linux e `IFileOpenDialog`/`GetOpenFileNameW` no Windows.
  - Corrigir hover em painéis rolados (`ui/panels.rs:703`, `looks.rs`, `layout.rs:2183`), `Action::Sidecar` no hover, `Action::ClosePanel` chamando `close_looks()`, `update_toast` não sobrepondo `Panel::Info` nem ignorando clique após ociosidade, `fit()` em `Notice::NotSaved`/`NotApplied`/`CannotOpen`, `* p.density()` em `looks.rs:415-418`, `Notice::Volume` no `MouseWheel`, `lift_above` para todos os formatos de legenda (sem empurrar placas no topo) e título dinâmico da janela.
  - Abrir mídia nova **antes** de `close_media()`; erro recuperável exibe `Notice::CannotOpen`/`NotApplied` preservando reprodução atual.
  - Caps Lock nos atalhos (`to_ascii_lowercase()`), `DroppedFile` sem `HoveredFile`, remoção de BOM UTF-8 + file lock portátil `.rpv-settings.lock` em `settings.rs`/`sub_style.rs`, EOF sem duração de contêiner e melhorias em `ui/episode.rs` (`S01E18v2`, títulos pontuados, `folder_series`, `strip_tags`).
  - **Prova:** `python3 scripts/cpu-proof-guard.py --heavy -- cargo test --release -p rpv --lib --bins` + cross-check Windows.

- [x] **5.6. Eliminação da tempestade de alocações a 165 Hz** *(~0,5–1 dia — fechado 08/12: `OnceLock<HashSet>` em `language_words`, `TrackCache` memoizado em `UiFile`, `OverlayKey` estrutural sem `format!("{:?}")`, varredura de fontes e pastas em thread de fundo; testes de 165 iterações com 0 reconstruções + 66 bin + Windows cross-check com 0 avisos)*
  - `ui/text.rs:494-498` + `track_names.rs:218`: `OnceLock<HashSet<String>>` estático para `language_words`.
  - `main.rs` (`:660-690, 2850-2925, 3580-3595`) + `overlay.rs`: memoizar `track_items()` em `UiFile`; trocar `format!("{:?}", UiData)` por `OverlayKey` estrutural `Eq` sem alocação em heap; mover varredura de fontes (`Action::Fonts`) e de pastas (`HoveredFile`) para thread de fundo.
  - **Prova:** teste de contagem/alocação provando 0 reconstruções em 165 iterações estáveis + `python3 scripts/cpu-proof-guard.py --heavy -- cargo test --release -p rpv`.

- [x] **5.7. Ergonomia essencial de reprodução e Configurações na tela inicial** *(~1,5–2 dias — fechado 08/12 em `cc5c127`: 164 lib + 66 bin + cross-check Windows + 16 capturas `--ui-test` reais no `hypr-isolado` [`inicio`, `config`, `faixas`, `leg`, `pausa`, `info` 4 idiomas, `proximo` 4 idiomas + `1280×720`], todas inspecionadas sem sobreposição/corte/vazamento inglês e abertas no Visor em `.preview/parte5/index.html`)*
  - Arraste na barra de tempo e volume (`seek_drag`/`volume_drag`); atraso de legenda (`z`/`x`/`Shift+Z`, ±100 ms) e áudio (`Ctrl+-`/`Ctrl+=`/`Ctrl+0`, ±50 ms) com aviso numérico breve; passo de quadro pausado (`.`/`,`); velocidade `0,25×..=4,0×` (`[`/`]`/`Backspace`, via `rpv-resample`, suspendendo pacing exato/interpolação fora de `1,0×`); salto de capítulo (`PageUp`/`PageDown`); clique esquerdo para pausar / duplo clique para tela cheia; ícone `GEAR` discreto + atalho `s`/`,` para abrir Configurações na Home.
  - **Prova:** testes unitários sob `cpu-proof-guard.py` + **prova visual obrigatória** via `--ui-test` + `hypr-isolado` (Home com engrenagem + painel, listas roladas, `I` nos 4 idiomas, `lift_above`, `proximo` em `zh`/`ja`) com PNGs em `.preview/parte5/` abertos no Visor (`ostler open`).

## Riscos (Parte 5)
- Mudanças em ASS (matriz 3D, BiDi, CJK, `ScaledBorderAndShadow`) podem tocar expectativas antigas de `layout_libass`/`raster_libass`: validar toda a suíte `rpv-assrender` a cada sub-passo.
- Velocidade de reprodução via `rpv-resample` altera o pitch (sem WSOLA): documentar claramente e evoluir para WSOLA em Rust puro só se desejado.

---

# Parte 6 — Auto-updater seguro, `rpv-setup`, paridade/empacotamento Windows & Linux e CI/Release

**Objetivo prático:** fechar a superfície de segurança e o ciclo de vida do auto-updater (com assinatura Ed25519 verificada offline), eliminar erros opacos e regressões do `rpv-setup`/Inno/Winget, entregar paridade real no Windows (prioridades de thread, HDR via DXGI e `present_timing` calibrado via QPC) e substituir o processo manual de release por scripts versionados e verificados por GitHub Actions CI.

**Worktree sugerido:** `/home/pedro/dev/worktrees/rpv-parte6-release-windows` (ramo `feat/parte6-updater-windows-ci`, após Parte 1 e coordenando `ui/text.rs` com Parte 5).

## Contratos (Parte 6)

- **K1 (Confiança criptográfica e rede sem novas crates):** `RPV_UPDATE_URL`/`RPV_UPDATE_PUBKEY`/`RPV_UPDATE_CURRENT` só existem sob `#[cfg(any(test, debug_assertions))]`; redirecionamento automático desligado em `curl`/`wget`/WinHTTP com laço manual (máx. 5 saltos) validando cada `Location` com `validate_url()` + TLS ≥ 1.2 + `--tries=1` no `wget`; `http_get_bytes` limitado a 2 MiB (JSON) / 64 KiB (`SHA256SUMS.txt` e `.sig`); verificador Ed25519 RFC 8032 puro em Rust (`crates/rpv/src/ed25519.rs`, ~260 linhas, zero deps novas) validando `SHA256SUMS.txt.sig` contra chave pública fixa `RELEASE_SIGNING_PUBKEY` antes de aceitar qualquer hash (chave privada fora do repo).
- **K2 (Ciclo de vida e UX do updater):** parser JSON valida surrogate pairs (`0xDC00..=0xDFFF`) em tempo `O(N)`; `ETag`/`If-None-Match` (`304 Not Modified`) + proteção contra clock rollback; `UpdateErrorKind` localizado nos 4 idiomas em `ui/text.rs`; Windows detecta instalação Inno via registro (portátil `.zip` abre navegador em vez de instalar Inno) e limpa `%TEMP%\rpv-update-*` no arranque; Linux salva posição **antes** do relançamento, mata `curl`/`wget` e apaga `.part` ao sair, e limpa `APPDIR`/`APPIMAGE`/`ARGV0`/`OWD` em `open_browser()`.
- **K3 (`rpv-setup`, Inno e Winget):** `v`-prefix normalizado + `--locked` + erro se `RPV_SETUP_PAYLOAD` vazio (exceto `RPV_SETUP_ALLOW_EMPTY=1` em CI); códigos internos `100..=104` sem colisão com Inno (`1..=8`) mapeados nos 4 idiomas em `scene.rs` com `%TEMP%\rpv-setup.log`; `rpv.iss` não recria atalho Desktop no `--update`, limpa `.rpvnn` aposentados em `[InstallDelete]` e alinha `AppPublisher=Pedro Guina Saltareli` com Winget; `controls.rs::PLAYABLE` inclui `asf`, `mts`, `vob`.
- **K4 (Paridade Windows sem novas crates):** `SetThreadPriority` em `grain_scan`, miniaturas e `rich_subtitle`; `hdr_win32.rs` via `dxgi.dll` (`IDXGIOutput6::GetDesc1`) ligado ao `hdr_output::Controller`; `QueryPerformanceCounter` em `rpv-core/src/clock.rs` e `QUERY_PERFORMANCE_COUNTER` em `gpu.rs`.
- **K5 (Release reproduzível e CI):** `scripts/build-windows-zip.sh` (usando `packaging/rpv.conf` da Parte 1.1 + `models.sha256` + `rife426.json`), `build-appimage.sh` exigindo versão e verificando SHA-256 do `rustup-init`, `release-checksums.sh --sign`, `release-bump.py`, `check-release-metadata.py` e `.github/workflows/ci.yml`.

## Etapas (Parte 6)

- [x] **6.1. Blindagem de segurança e assinatura Ed25519 do auto-updater** *(~3–4 h — fechado 08/12: `ed25519::` + `update::` 19/19 incl. RFC 8032 §7.1, assinaturas maleáveis, OpenSSL e servidor HTTP local `curl`/`wget2`; `release_signing` 2/2 com chave real `~/.config/rpv-release/signing.pem`; cross-check Windows verde)*
  - Novo `crates/rpv/src/ed25519.rs` (RFC 8032 verify-only com SHA-512 próprio e checagens estritas `S < L`, `y < p`, ponto na curva).
  - `crates/rpv/src/update.rs`: `#[cfg(any(test, debug_assertions))]` nos overrides; redirecionamento manual (máx. 5) com `validate_url()` em `curl`/`wget`/WinHTTP; limite `max_bytes` em `http_get_bytes`; exigir `SHA256SUMS.txt.sig` verificado por `ed25519::verify()` antes de validar o hash do binário.
  - **Prova:** vetores RFC 8032 §7.1, assinaturas maleáveis, teste cruzado com `openssl pkeyutl -sign -rawin`, servidor HTTP local de redirect não autorizado/limite de bytes; `python3 scripts/cpu-proof-guard.py --heavy -- cargo test --locked -p rpv --lib ed25519:: update::` + cross-check Windows.

- [x] **6.2. Parser JSON, `ETag`, relógio, ciclo de vida e erro localizado na UI** *(~3–4 h — fechado 08/12: 96 `update`/`ui`/`ed25519` + 66 bin + cross-check Windows com 0 avisos; surrogate pairs, JSON O(N), clock rollback, ETag/304 curl+wget, cancelamento limpando `.part`, `is_inno_install`, `cleanup_stale_temp`, `ReadyToRelaunch` salvando posição e 4 idiomas)*
  - `crates/rpv/src/update.rs`: validar `low` em `0xDC00..=0xDFFF` e percorrer `&str` em `O(N)`; `now_secs < last` em `should_auto_check`; `ETag`/`If-None-Match` + `304`; `Status::Failed(UpdateErrorKind)`; `is_inno_install()` no Windows (`RegGetValueW`) + `cleanup_stale_temp()`; Linux `Event::ReadyToRelaunch(PathBuf)` (para `main.rs` rodar `save_position()` antes do spawn), `cancel: Arc<AtomicBool>` matando `curl`/`wget` e removendo `.part`, e limpeza de env do AppImage em `open_browser()`.
  - `crates/rpv/src/{main.rs, ui/{data.rs, text.rs, layout.rs, panels.rs}}`: integrar `ReadyToRelaunch`, `cleanup_stale_temp()` e textos curtos de `UpdateErrorKind` nos 4 idiomas.
  - **Prova:** `python3 scripts/cpu-proof-guard.py --heavy -- cargo test --locked -p rpv --lib update:: ui::` (surrogate malformado, JSON linear, clock rollback, 304, cancelamento limpando `.part`, 4 idiomas) + cross-check Windows.

- [ ] **6.3. Polimento do `rpv-setup`, Inno Setup (`rpv.iss`), Winget e `PLAYABLE`** *(~2,5–3,5 h — código + testes locais/cross-check provados 08/12: `rpv-setup` 10/10, `--frames` 11 PAMs, `winedump` com `FILEVERSION`/`CompanyName`/0 FFmpeg, `clippy -D warnings` Linux+Windows; falta só ciclo `sealed-wine.sh` porque `wine` não está instalado nesta máquina)*
  - `crates/rpv-setup/{build.rs, src/win.rs, src/scene.rs}`: normalizar `v`/`V`, rejeitar payload vazio no Windows sem `RPV_SETUP_ALLOW_EMPTY=1`, códigos `100..=104` com subtítulos localizados + `%TEMP%\rpv-setup.log` e `/RPVUPDATE=1`.
  - `packaging/windows/{rpv.iss, build.sh, winget/pedronalis.rpv/pedronalis.rpv.installer.yaml}` + `crates/rpv/src/controls.rs`: `AppPublisher=Pedro Guina Saltareli` + `AppsAndFeaturesEntries`; não recriar atalho Desktop no `--update`; `[InstallDelete]` para modelos aposentados; `--locked` + checagem FFmpeg-free em `build.sh`; `"asf"`, `"mts"`, `"vob"` em `PLAYABLE`.
  - **Prova:** `cargo test --locked -p rpv-setup -p rpv --lib controls::`, `rpv-setup --frames` e ciclo completo em `packaging/windows/sealed-wine.sh` (instala → apaga atalho → planta modelo velho → `--update` → confere tudo).

- [x] **6.4. Paridade Windows (threads, HDR via DXGI, timing QPC e roteiro de validação real)** *(~4–5 h — fechado 08/12: `clock::` 3/3 + `hdr_output::`/`hdr_win32::` 17/17 + `gpu::tests::` 2/2 + build release `rpv.exe` `x86_64-pc-windows-gnu` limpo e 0 DLLs FFmpeg + `docs/windows-validation.md`)*
  - `SetThreadPriority` em `grain_scan.rs` (`THREAD_MODE_BACKGROUND_BEGIN`/`IDLE`), `main.rs` miniaturas (`BELOW_NORMAL`) e `rich_subtitle.rs` (`LOWEST`, tolerante a erro).
  - Novo `crates/rpv/src/hdr_win32.rs` (`dxgi.dll` → `IDXGIOutput6::GetDesc1`, `desc1_to_output` puro testável no Linux) ligado em `main.rs` via `MonitorHandleExtWindows::hmonitor()`.
  - `crates/rpv-core/src/clock.rs` (`QueryPerformanceCounter` em `u128`) + `crates/rpv/src/gpu.rs` (`vk::TimeDomainKHR::QUERY_PERFORMANCE_COUNTER` no Windows com conversão QPC ↔ ns).
  - Novo `docs/windows-validation.md`: roteiro objetivo para o testador Windows (WASAPI, HDR10, DPI fracionário, player padrão, portátil vs Inno, GPU sem RTX, assinatura Authenticode).
  - **Prova:** `python3 scripts/cpu-proof-guard.py --heavy -- cargo test --locked -p rpv-core -p rpv --lib clock:: hdr_output:: hdr_win32::` + `cargo build --release --locked --target x86_64-pc-windows-gnu -p rpv --bin rpv`.

- [ ] **6.5. Pipeline reproduzível de empacotamento, assinatura e bump atômico** *(~3–4 h — scripts + zip portátil `2026.12.99` E2E + `release-checksums.sh --version --sign` + `sha256sum -c` + `release_signing` + `release-bump.py` + `check-release-metadata.py` provados em `09d64d7`; falta só gerar e testar o AppImage local porque `podman` não está instalado nesta máquina)*
  - Novo `scripts/build-windows-zip.sh` (usa `packaging/rpv.conf` criado na Parte 1.1 + `models.sha256` + `rife426.json`, zero `abrir.bat`/`LEIA.txt`, verifica versão e ausência de FFmpeg); atualizar `packaging/linux/build-appimage.sh` (versão obrigatória + `sha256sum -c` no `rustup-init` + `readelf -d` sem FFmpeg); promover `scripts/smoke-appimage.py` sem caminhos hardcoded.
  - `scripts/release-checksums.sh --sign` (gera e verifica `SHA256SUMS.txt.sig`); novos `scripts/release-bump.py` (atualiza AUR, `rpv.appdata.xml`, Winget e `site/index.html` atomicamente) e `scripts/check-release-metadata.py`.
  - **Prova:** dry-run + assinatura Ed25519 verificada por `rpv::ed25519::verify` + build de teste `2026.12.99` (zip, setup, AppImage) + smoke no `hypr-isolado` (`phase3-screen-guard.py`).

- [x] **6.6. GitHub Actions CI e sincronia de documentação/templates** *(~2–3 h — fechado e reprovado nos 4 jobs completos de `.github/workflows/ci.yml` em `09d64d7`: `fmt`, `clippy -D warnings` Linux+Windows, `check --all-targets`, pure tests + `rpv-setup --frames` 11 PAMs + `readelf`/`objdump` 0 FFmpeg, `workspace-tests`, `appstreamcli`, `desktop-file-validate`, `check-release-metadata.py` e PNGs desktop 1440px + mobile 390px conferidos em `.preview/parte6-site/` e abertos no Visor)*
  - Novo `.github/workflows/ci.yml` com 4 jobs: `lint-and-pure-tests` (`ubuntu-24.04`, `fmt`, `clippy -D warnings`, testes sem `rpv-bridge`, `rpv-setup --frames`, `readelf` FFmpeg-free), `workspace-tests` (container `fedora:latest` com FFmpeg 8), `windows-cross-check` (`x86_64-pc-windows-gnu` + `objdump` FFmpeg-free) e `packaging-and-metadata` (`appstreamcli`, `desktop-file-validate`, `check-release-metadata.py`).
  - Atualizar `.github/ISSUE_TEMPLATE/bug_report.yml`, `PULL_REQUEST_TEMPLATE.md`, `CONTRIBUTING.md`, os 4 `README*.md` e `site/index.html` documentando `winget install pedronalis.rpv`, AUR `rpv-bin` e verificação `SHA256SUMS.txt.sig`.
  - **Prova:** `appstreamcli validate --no-net packaging/linux/rpv.appdata.xml`, `desktop-file-validate packaging/linux/rpv.desktop`, `python3 scripts/check-release-metadata.py`, reprodução local dos jobs do CI via `cpu-proof-guard.py`, e revisão visual da `site/index.html` no Visor (`ostler open`).

## Riscos (Parte 6)
- Transição para `SHA256SUMS.txt.sig`: gerar o par de chaves Ed25519 do Pedro (guardado fora do repo em `~/.config/rpv-release/signing.pem`, `chmod 600`) **antes** de fechar o commit da 6.1, evitando placeholder na chave pública pinada.
- Validação em Windows real (WASAPI, DXGI HDR, SmartScreen): Wine lacrado valida `rpv-setup`/Inno/registro, mas `docs/windows-validation.md` continua como portão final em máquina Windows real.
