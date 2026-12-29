//! Embeds the Inno setup named by `RPV_SETUP_PAYLOAD` (empty without it) and, for Windows, the
//! icon, the version and the manifest (run as the user, per-monitor DPI).

use std::path::{Path, PathBuf};

fn main() {
    let out = PathBuf::from(std::env::var_os("OUT_DIR").unwrap());
    let is_windows = std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows");
    let allow_empty = std::env::var("RPV_SETUP_ALLOW_EMPTY").as_deref() == Ok("1");
    println!("cargo:rerun-if-env-changed=RPV_SETUP_PAYLOAD");
    println!("cargo:rerun-if-env-changed=RPV_SETUP_ALLOW_EMPTY");
    let payload = out.join("payload.bin");
    let payload_env = std::env::var_os("RPV_SETUP_PAYLOAD").filter(|p| !p.is_empty());
    match payload_env {
        Some(path) => {
            let src = Path::new(&path);
            println!("cargo:rerun-if-changed={}", src.display());
            let meta = std::fs::metadata(src).unwrap_or_else(|e| {
                panic!("RPV_SETUP_PAYLOAD ({}) unreadable: {e}", src.display())
            });
            if is_windows && meta.len() == 0 && !allow_empty {
                panic!(
                    "RPV_SETUP_PAYLOAD ({}) is empty; pass a built rpv-inno.exe or set RPV_SETUP_ALLOW_EMPTY=1 for check-only builds",
                    src.display()
                );
            }
            std::fs::copy(src, &payload).expect("RPV_SETUP_PAYLOAD");
        }
        None => {
            if is_windows && !allow_empty {
                panic!(
                    "RPV_SETUP_PAYLOAD is required on Windows builds (set RPV_SETUP_ALLOW_EMPTY=1 for check-only builds)"
                );
            }
            std::fs::write(&payload, []).unwrap();
        }
    }
    if is_windows {
        windows_resources(&out);
    }
}

fn normalize_version(raw: &str) -> (String, String) {
    let trimmed = raw.trim().trim_start_matches(['v', 'V']);
    let clean = if trimmed.is_empty() {
        env!("CARGO_PKG_VERSION")
    } else {
        trimmed
    };
    let mut nums = [0u16; 4];
    let parts: Vec<&str> = clean.split('.').collect();
    assert!(
        (2..=4).contains(&parts.len())
            && parts
                .iter()
                .all(|p| !p.is_empty() && p.parse::<u16>().is_ok()),
        "RPV_SETUP_VERSION must be numeric dotted version (got `{raw}`)"
    );
    for (i, part) in parts.iter().enumerate() {
        nums[i] = part.parse::<u16>().unwrap();
    }
    let commas = format!("{},{},{},{}", nums[0], nums[1], nums[2], nums[3]);
    (clean.to_owned(), commas)
}

fn windows_resources(out: &Path) {
    let icon = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets/icon/rpv.ico");
    println!("cargo:rerun-if-changed={}", icon.display());
    // The release's version (build.sh passes it), so File Properties match the setup inside.
    println!("cargo:rerun-if-env-changed=RPV_SETUP_VERSION");
    let raw_version =
        std::env::var("RPV_SETUP_VERSION").unwrap_or_else(|_| env!("CARGO_PKG_VERSION").into());
    let (version, commas) = normalize_version(&raw_version);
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
    let is_msvc = std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc")
        && std::env::var_os("WINDRES").is_none();
    let fmt_rc_path = |p: &Path| {
        let s = p.display().to_string();
        if is_msvc {
            s.replace('/', "\\").replace('\\', "\\\\")
        } else {
            s.replace('\\', "/")
        }
    };
    let rc = out.join("rpv-setup.rc");
    std::fs::write(
        &rc,
        format!(
            r#"1 ICON "{icon}"
1 24 "{manifest}"
1 VERSIONINFO
FILEVERSION {commas}
PRODUCTVERSION {commas}
BEGIN
  BLOCK "StringFileInfo"
  BEGIN
    BLOCK "040904B0"
    BEGIN
      VALUE "CompanyName", "Pedro Guina Saltareli"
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
            icon = fmt_rc_path(&icon),
            manifest = fmt_rc_path(&manifest),
        ),
    )
    .unwrap();
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc")
        && std::env::var_os("WINDRES").is_none()
    {
        let res = out.join("rpv-setup-resources.res");
        let rc_tool = find_msvc_rc();
        let status = std::process::Command::new(&rc_tool)
            .args(["/nologo", "/fo"])
            .arg(&res)
            .arg(&rc)
            .status()
            .unwrap_or_else(|e| panic!("{}: {e}", rc_tool.display()));
        assert!(
            status.success(),
            "{} failed on {}",
            rc_tool.display(),
            rc.display()
        );
        println!("cargo:rustc-link-arg-bins={}", res.display());
    } else {
        let object = out.join("rpv-setup-resources.o");
        let windres =
            std::env::var("WINDRES").unwrap_or_else(|_| "x86_64-w64-mingw32-windres".into());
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
}

fn find_msvc_rc() -> PathBuf {
    if let Some(rc) = std::env::var_os("RC").filter(|v| !v.is_empty()) {
        return PathBuf::from(rc);
    }
    let kits = std::env::var_os("ProgramFiles(x86)")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\Program Files (x86)"))
        .join(r"Windows Kits\10\bin");
    if let Ok(entries) = std::fs::read_dir(&kits) {
        let mut versions: Vec<PathBuf> = entries
            .filter_map(Result::ok)
            .map(|e| e.path().join(r"x64\rc.exe"))
            .filter(|p| p.is_file())
            .collect();
        versions.sort();
        if let Some(newest) = versions.pop() {
            return newest;
        }
    }
    PathBuf::from("rc.exe")
}
