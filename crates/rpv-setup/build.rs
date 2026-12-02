//! Embeds the Inno setup named by `RPV_SETUP_PAYLOAD` (empty without it) and, for Windows, the
//! icon, the version and the manifest (run as the user, per-monitor DPI).

use std::path::{Path, PathBuf};

fn main() {
    let out = PathBuf::from(std::env::var_os("OUT_DIR").unwrap());
    println!("cargo:rerun-if-env-changed=RPV_SETUP_PAYLOAD");
    let payload = out.join("payload.bin");
    match std::env::var_os("RPV_SETUP_PAYLOAD") {
        Some(path) => {
            println!("cargo:rerun-if-changed={}", Path::new(&path).display());
            std::fs::copy(&path, &payload).expect("RPV_SETUP_PAYLOAD");
        }
        None => std::fs::write(&payload, []).unwrap(),
    }
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        windows_resources(&out);
    }
}

fn windows_resources(out: &Path) {
    let icon = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets/icon/rpv.ico");
    println!("cargo:rerun-if-changed={}", icon.display());
    // The release's version (build.sh passes it), so File Properties match the setup inside.
    println!("cargo:rerun-if-env-changed=RPV_SETUP_VERSION");
    let version = std::env::var("RPV_SETUP_VERSION").unwrap_or_else(|_| env!("CARGO_PKG_VERSION").into());
    let commas = version.replace('.', ",");
    let manifest = out.join("rpv-setup.manifest");
    // "setup" in the name makes Windows ask for elevation unless the manifest says otherwise.
    std::fs::write(
        &manifest,
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0">
  <assemblyIdentity type="win32" name="rpv.setup" version="1.0.0.0"/>
  <trustInfo xmlns="urn:schemas-microsoft-com:asm.v3">
    <security><requestedPrivileges><requestedExecutionLevel level="asInvoker" uiAccess="false"/></requestedPrivileges></security>
  </trustInfo>
  <compatibility xmlns="urn:schemas-microsoft-com:compatibility.v1">
    <application><supportedOS Id="{8e0f7a12-bfb3-4fe8-b9a5-48fd50a15a9a}"/></application>
  </compatibility>
  <application xmlns="urn:schemas-microsoft-com:asm.v3">
    <windowsSettings>
      <dpiAware xmlns="http://schemas.microsoft.com/SMI/2005/WindowsSettings">true/pm</dpiAware>
      <dpiAwareness xmlns="http://schemas.microsoft.com/SMI/2016/WindowsSettings">PerMonitorV2</dpiAwareness>
    </windowsSettings>
  </application>
</assembly>
"#,
    )
    .unwrap();
    let rc = out.join("rpv-setup.rc");
    std::fs::write(
        &rc,
        format!(
            r#"1 ICON "{icon}"
1 24 "{manifest}"
1 VERSIONINFO
FILEVERSION {commas},0
PRODUCTVERSION {commas},0
BEGIN
  BLOCK "StringFileInfo"
  BEGIN
    BLOCK "040904B0"
    BEGIN
      VALUE "FileDescription", "rpv"
      VALUE "ProductName", "rpv"
      VALUE "FileVersion", "{version}"
      VALUE "ProductVersion", "{version}"
      VALUE "OriginalFilename", "rpv-setup.exe"
    END
  END
  BLOCK "VarFileInfo"
  BEGIN
    VALUE "Translation", 0x409, 1200
  END
END
"#,
            icon = icon.display().to_string().replace('\\', "/"),
            manifest = manifest.display().to_string().replace('\\', "/"),
        ),
    )
    .unwrap();
    let object = out.join("rpv-setup-resources.o");
    let windres = std::env::var("WINDRES").unwrap_or_else(|_| "x86_64-w64-mingw32-windres".into());
    let status = std::process::Command::new(&windres)
        .args(["-O", "coff", "-i"])
        .arg(&rc)
        .arg("-o")
        .arg(&object)
        .status()
        .unwrap_or_else(|e| panic!("{windres}: {e}"));
    assert!(status.success(), "{windres} failed on {}", rc.display());
    println!("cargo:rustc-link-arg-bins={}", object.display());
}
