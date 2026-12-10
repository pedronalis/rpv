# Windows real-hardware validation checklist

Cross-compilation (`x86_64-pc-windows-gnu`) and sealed Wine runs verify binary linking,
installer UI, registry layout, and zero-FFmpeg packaging, but hardware-coupled paths require
a real Windows 10/11 machine before cutting a stable Windows release.

## 1. WASAPI audio & synchronization
- [ ] Play stereo (48 kHz and 44.1 kHz) and multichannel 5.1 / 7.1 MKV files on default WASAPI output; confirm no clipping, crackle, or channel swap.
- [ ] Unplug / switch the Windows default audio device mid-playback; confirm audio seamlessly migrates without losing A/V sync or hanging.
- [ ] Rapidly seek (`ArrowLeft`/`ArrowRight`, drag seek bar) and adjust playback speed (`[`/`]`/`Backspace`) and audio delay (`Ctrl+-`/`Ctrl+=`/`Ctrl+0`); confirm no stale audio bursts or drift.

## 2. HDR10 via DXGI (`IDXGIOutput6::GetDesc1`)
- [ ] Enable Windows HDR on a 10-bit HDR10 monitor and play an HDR10 PQ file fullscreen with `--hdr`; confirm `I` panel reports HDR10 PQ output and peak luminance matches Windows Advanced Display settings.
- [ ] Toggle Windows HDR off or move the window to an SDR secondary monitor; confirm RPV cleanly restores SDR without washed-out colors or a stuck swapchain.
- [ ] Exit fullscreen and close RPV; confirm Windows desktop color state remains unchanged.

## 3. Fractional DPI & multi-monitor windowing
- [ ] Test at 125%, 150%, and 175% display scaling; verify crisp UI text, aligned panel hover highlights, and accurate click hitboxes (seek bar, volume slider, Home gear button, track rows, update toast).
- [ ] Drag the frameless window between monitors with different scale factors; verify smooth resize without black flashes or clipped overlays.

## 4. Default player, file associations & subtitles
- [ ] Double-click `.mkv`, `.mp4`, `.asf`, `.mts`, and `.vob` files from Windows Explorer; confirm RPV opens directly without a console window flash.
- [ ] Drag and drop a video file and a sidecar subtitle (`.ass`, `.srt`, `.vtt`, `.idx`+`.sub`) onto an active video; verify instant sidecar loading without restarting playback.
- [ ] Open the native file picker (`o` / Open button) and verify Windows Explorer dialog opens cleanly and plays the selected file.
- [ ] Verify CJK UI (`zh`, `ja`) and styled ASS subtitles load Windows registry fonts (`Microsoft YaHei UI`, `Yu Gothic UI`, user-installed `%LOCALAPPDATA%\Microsoft\Windows\Fonts`).

## 5. Portable `.zip` vs Inno Setup (`rpv-setup.exe`) & auto-updater
- [ ] Extract `rpv-windows-x86_64.zip` to a non-installed folder, run `rpv.exe`, trigger update apply: confirm it opens the GitHub release page in the default browser instead of running Inno Setup (`is_inno_install() == false`).
- [ ] Install via `rpv-setup.exe`, delete the Desktop shortcut, plant a dummy retired model file (`rpv-restore2x-anime-v1.rpvnn`) in the install folder (`share\rpv\models\`), then run an in-place update (`rpv-setup.exe --update` or in-app auto-updater):
  - Confirm the Desktop shortcut is **not** recreated.
  - Confirm `rpv-restore2x-anime-v1.rpvnn` is removed by `[InstallDelete]`.
  - Confirm `rpv.exe` relaunches cleanly and removes stale `%TEMP%\rpv-update-<pid>-<stamp>` folders older than 1 hour on startup (fresh folders stay for the 1-hour grace window so an exiting `rpv-setup.exe` is never raced).
  - Confirm playback position is saved before closing for the update.
- [ ] Verify Windows Settings → Apps & Features lists `rpv` with publisher `Pedro Guina Saltareli` and matching version.

## 6. Non-RTX / integrated GPU & QPC presentation timing
- [ ] Run on an integrated or non-RTX GPU (Intel UHD / AMD Vega / GTX): confirm restoration quality falls back gracefully without Vulkan validation/OOM errors and UI remains responsive.
- [ ] Inspect `--log-timing` output on a Vulkan driver supporting `VK_EXT_present_timing`; confirm `present_timing` calibrates against `QUERY_PERFORMANCE_COUNTER` without offset spikes or negative intervals.

## 7. Security, SmartScreen & signature verification
- [ ] Verify `rpv.exe` and `rpv-setup.exe` have zero FFmpeg runtime DLL imports (`avcodec`, `avformat`, `avutil`, `swscale`, `swresample`).
- [ ] Confirm in-app updater rejects a release with missing or tampered `SHA256SUMS.txt.sig` and displays the localized signature error ("Assinatura inválida" / "Invalid signature").
- [ ] Record Windows Defender SmartScreen reputation status (unsigned vs Authenticode-signed release binary).
