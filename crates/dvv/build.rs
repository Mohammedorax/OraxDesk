use std::path::{Path, PathBuf};

// A standalone Cargo invocation may have MSVC available without a developer
// shell. Use the newest installed SDK for the build host in that case.
fn sdk_compiler() -> Option<PathBuf> {
    let arch = match std::env::consts::ARCH {
        "x86_64" => "x64",
        "aarch64" => "arm64",
        "x86" => "x86",
        _ => return None,
    };
    let bin = PathBuf::from(std::env::var_os("ProgramFiles(x86)")?).join("Windows Kits/10/bin");
    std::fs::read_dir(bin)
        .ok()?
        .flatten()
        .filter_map(|entry| {
            let version = entry
                .file_name()
                .to_str()?
                .split('.')
                .map(str::parse::<u32>)
                .collect::<Result<Vec<_>, _>>()
                .ok()?;
            let path = entry.path().join(arch).join("rc.exe");
            path.is_file().then_some((version, path))
        })
        .max_by_key(|(version, _)| version.clone())
        .map(|(_, path)| path)
}

fn main() {
    println!("cargo:rerun-if-changed=Cargo.toml");
    println!("cargo:rerun-if-changed=build.rs");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows")
        || std::env::var("CARGO_CFG_TARGET_ENV").as_deref() != Ok("msvc")
    {
        return;
    }
    let out = std::path::PathBuf::from(std::env::var_os("OUT_DIR").unwrap());
    let version = env!("CARGO_PKG_VERSION");
    let numeric = format!(
        "{},{},{},0",
        env!("CARGO_PKG_VERSION_MAJOR"),
        env!("CARGO_PKG_VERSION_MINOR"),
        env!("CARGO_PKG_VERSION_PATCH")
    );
    let resource = format!(
        r#"1 VERSIONINFO
 FILEVERSION {numeric}
 PRODUCTVERSION {numeric}
 FILEOS 0x40004
 FILETYPE 1
BEGIN
 BLOCK "StringFileInfo"
 BEGIN
  BLOCK "040904B0"
  BEGIN
   VALUE "FileDescription", "OraxDesk dvv\0"
   VALUE "OriginalFilename", "dvv.exe\0"
   VALUE "ProductName", "OraxDesk\0"
   VALUE "FileVersion", "{version}\0"
   VALUE "ProductVersion", "{version}\0"
  END
 END
 BLOCK "VarFileInfo"
 BEGIN
  VALUE "Translation", 0x409, 1200
 END
END
"#
    );
    std::fs::write(out.join("version.rc"), resource).unwrap();
    let compile = |compiler: &Path| {
        std::process::Command::new(compiler)
            .current_dir(&out)
            .args(["/nologo", "/fo", "version.res", "version.rc"])
            .status()
    };
    let status = compile(Path::new("rc.exe"))
        .or_else(|err| match err.kind() {
            std::io::ErrorKind::NotFound => sdk_compiler().ok_or(err).and_then(|p| compile(&p)),
            _ => Err(err),
        })
        .expect("Install the Windows SDK or add its resource compiler (rc.exe) to PATH");
    assert!(status.success(), "dvv VERSIONINFO compilation failed");
    println!(
        "cargo:rustc-link-arg-bin=dvv={}",
        out.join("version.res").display()
    );
}
