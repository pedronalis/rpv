# Handoff — rpv

## Estado
Especificação aprovada em 2026-11-05 (entrevista /grill-me). Plano em `docs/plans/2026-11-05-rpv.md`. Etapa 1.1 feita: janela em tela cheia, Vulkan, padrão de teste, tempo de apresentação medido pelo `VK_EXT_present_timing` e `rpv-timing-check`. Nada commitado ainda.

## Próximo
Plano `docs/plans/2026-11-05-rpv.md`, etapa 1.2 (rpv-core + ponte FFmpeg).

## Verificação
- `quiet-run nice -n 10 cargo test -j 8 --workspace`: 4 testes verdes.
- M32Q real, 20 s: `rpv --test-pattern --monitor DP-4 --log-timing t.csv --duration 20` com 0 perdidos a 164,847 Hz, pior intervalo 6,49 ms.
- Hyprland isolado, 60 s: `rpv --test-pattern --log-timing t.csv --duration 60` e `rpv-timing-check t.csv` com 0 perdidos (62,4 Hz virtual).
- Máquina: RTX 3080 Ti, driver 615.78, Vulkan 1.4.354 com `VK_EXT_present_timing`, `present_wait2`, `hdr_metadata`, `swapchain_colorspace`, `cooperative_matrix` (KHR e NV2) e decode H.264/H.265/AV1/VP9.
- FFmpeg 8.1.3 com cabeçalhos em `/usr/include/ffmpeg`; libclang 22 presente (sem `clang-devel`).
- ash vem do git (cabeçalho 1.4.352): o 0.38 do crates.io não tem present_timing. Construtores do ash master são `::load`, não `::new`.

## Estacionamento
- XG32V (144 Hz, HDMI) ainda não medido: fica para a 1.12.
- Na 1ª rodada no M32Q a tela parou 3,5 s aos 15,85 s, sem o player travar (a sonda de bloqueio não existia ainda; na 2ª, com sonda e `udevadm monitor`, nada). Suspeita: evento de reconexão de monitor do sistema (o log do Hyprland mostra vários). Vigiar na 1.12.
- Cursor apareceu na captura do Hyprland isolado mesmo com `set_cursor_visible(false)`: conferir na 1.9 (barra e cursor ao mexer o mouse).
