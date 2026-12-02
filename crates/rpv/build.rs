fn main() {
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        windows_resources();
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
            std::fs::write(
                std::path::PathBuf::from(std::env::var_os("OUT_DIR").unwrap())
                    .join(format!("{name}.spv")),
                bytes,
            )
            .unwrap();
        }
    }
}

/// Icon and file details for the Windows executable, compiled by the mingw toolchain that links it.
fn windows_resources() {
    let icon = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets/icon/rpv.ico");
    println!("cargo:rerun-if-changed={}", icon.display());
    let out = std::path::PathBuf::from(std::env::var_os("OUT_DIR").unwrap());
    let version = env!("CARGO_PKG_VERSION");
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
