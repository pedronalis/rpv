# Microsoft Store MSIX Packaging

This folder holds the MSIX manifest, Store visual assets, and staging script for publishing `rpv` on the Microsoft Store.

## Why Microsoft Store

- **Free individual registration:** Microsoft offers free individual developer accounts (no registration fee, Brazil eligible). Start specifically at **https://storedeveloper.microsoft.com/** (the older Partner Center entry may still show a legacy fee). Individual verification requires a government ID and selfie, and individual accounts cannot convert to a Company account later.
- **Zero SmartScreen warning:** Microsoft signs submitted MSIX packages directly, removing the unsigned-installer warning users hit with standalone `rpv-setup.exe`.
- **Automatic `winget` distribution:** Store apps are discoverable via `winget install --source msstore` without waiting on manual community PR merges.

## Required Partner Center setup

1. Create an individual account at **https://storedeveloper.microsoft.com/** and reserve the app name `rpv`.
2. Copy your exact **Package/Identity/Name** and **Package/Identity/Publisher** (`CN=...`) from *Product management → Product identity*.
3. Set the Store **Privacy policy URL** to: `https://pedronalis.github.io/rpv/privacy.html`.
4. Include these policy notes in *Notes for Certification*:
   - **Policy 10.2.2 (no dynamic remote code/self-updater):** `build-msix.sh` rewrites `rpv.conf` to `auto-update=no` and writes `share/rpv/managed-package` (`msix`), so updates come exclusively from Microsoft Store.
   - **Policy 10.4.1 (unsupported-device launch message):** On Windows, if no hardware Vulkan 1.3 GPU/driver is present, `rpv.exe` displays a native `MessageBoxW` error explaining the Vulkan 1.3 requirement instead of exiting silently.
   - **Policy 10.2.4 (external dependency disclosure):** Declare the Vulkan 1.3 GPU driver requirement at the top of the Store listing description.
   - **Policy 11.16 (generative AI clarification):** Restoration and frame interpolation run fixed, offline-trained neural weights over local video frames; there is no prompt-based content generation.
   - **`runFullTrust` restricted capability justification:** `rpv` is a native desktop Rust + Vulkan 1.3 local video player packaged from an existing Win32 binary.
   - **License clarity:** Engine code and shaders are `GPL-3.0-or-later`; `RIFE 4.26` weights are MIT; `rpv-restore2x-anime-v3` was trained offline with `Real-ESRGAN` (`BSD-3-Clause`) teacher outputs and synthetic degradations (no `CC BY-NC-SA 4.0`, teacher not shipped). See `THIRD_PARTY_NOTICES.md`.

## Building the package

```bash
MSIX_NAME="your-identity-name" \
MSIX_PUBLISHER="CN=your-partner-center-cn" \
MSIX_VERSION="1.0.2.0" \
./build-msix.sh /path/to/rpv.exe rpv-1.0.2.msix
```

- On Windows, install the Windows SDK (`makeappx.exe` is included).
- On Linux, use `makemsix` from Microsoft's `msix-packaging` toolset.
- `build-msix.sh` automatically rewrites `rpv.conf` to `auto-update=no` and writes `share/rpv/managed-package` so updates come exclusively from Microsoft Store (Policy 10.2.2).

## Assets

All Store icons in `Assets/` are generated on `#0b0b0c` from `assets/icon/rpv-512.png`:

- `Square44x44Logo.png` (44×44)
- `StoreLogo.png` (50×50)
- `Square150x150Logo.png` (150×150)
- `Wide310x150Logo.png` (310×150)
- `SplashScreen.png` (620×300)
