fn main() {
    println!("cargo:rerun-if-env-changed=RPV_VERSION");
    let release_version = std::env::var("RPV_VERSION")
        .ok()
        .map(|v| v.trim().trim_start_matches(['v', 'V']).to_owned())
        .filter(|v| !v.is_empty())
        .unwrap_or_default();
    println!("cargo:rustc-env=RPV_RELEASE_VERSION={release_version}");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        windows_resources(&release_version);
        // Match Linux's 8 MiB main-thread stack so Windows GPU driver shader compilation cannot
        // silently overflow the default 2 MiB MinGW stack.
        if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
            println!("cargo:rustc-link-arg-bins=/STACK:8388608");
        } else {
            println!("cargo:rustc-link-arg-bins=-Wl,--stack,8388608");
        }
    }
    for (file, stage, entry, name) in [
        (
            "subtitle",
            naga::ShaderStage::Vertex,
            "vertex",
            "subtitle-vertex",
        ),
        (
            "subtitle",
            naga::ShaderStage::Fragment,
            "fragment",
            "subtitle-fragment",
        ),
        ("video", naga::ShaderStage::Compute, "main", "video"),
        (
            "video",
            naga::ShaderStage::Compute,
            "scaled",
            "video-scaled",
        ),
        ("osd", naga::ShaderStage::Vertex, "vertex", "osd-vertex"),
        (
            "osd",
            naga::ShaderStage::Fragment,
            "fragment",
            "osd-fragment",
        ),
    ] {
        println!("cargo:rerun-if-changed=src/{file}.wgsl");
        let source = std::fs::read_to_string(format!("src/{file}.wgsl")).unwrap();
        for linear in [false, true] {
            if linear && file == "video" {
                continue;
            }
            let source = if linear {
                source.replace("const LINEAR:bool=false;", "const LINEAR:bool=true;")
            } else {
                source.clone()
            };
            let name = if linear {
                format!("{name}-linear")
            } else {
                name.to_owned()
            };
            let module = naga::front::wgsl::parse_str(&source).unwrap();
            let info = naga::valid::Validator::new(
                naga::valid::ValidationFlags::all(),
                naga::valid::Capabilities::all(),
            )
            .validate(&module)
            .unwrap();
            let words = naga::back::spv::write_vec(
                &module,
                &info,
                &Default::default(),
                Some(&naga::back::spv::PipelineOptions {
                    shader_stage: stage,
                    entry_point: entry.into(),
                }),
            )
            .unwrap();
            let bytes: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
            let compressed = miniz_oxide::deflate::compress_to_vec(&bytes, 7);
            std::fs::write(
                std::path::PathBuf::from(std::env::var_os("OUT_DIR").unwrap())
                    .join(format!("{name}.spv.z")),
                compressed,
            )
            .unwrap();
        }
    }
}

/// Icon and file details for the Windows executable, compiled by the mingw toolchain that links it.
fn windows_resources(release_version: &str) {
    let icon = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets/icon/rpv.ico");
    println!("cargo:rerun-if-changed={}", icon.display());
    let out = std::path::PathBuf::from(std::env::var_os("OUT_DIR").unwrap());
    let parts: Vec<&str> = release_version.split('.').collect();
    let valid_ver = parts.len() == 3 && parts.iter().all(|p| p.parse::<u16>().is_ok());
    let version = if valid_ver {
        release_version
    } else {
        env!("CARGO_PKG_VERSION")
    };
    let commas = version.replace('.', ",");
    let rc = out.join("rpv.rc");
    std::fs::write(
        &rc,
        format!(
            r#"1 ICON "{icon}"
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
      VALUE "OriginalFilename", "rpv.exe"
    END
  END
  BLOCK "VarFileInfo"
  BEGIN
    VALUE "Translation", 0x409, 1200
  END
END
"#,
            icon = icon.display().to_string().replace('\\', "/"),
        ),
    )
    .unwrap();
    let object = out.join("rpv-resources.o");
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
