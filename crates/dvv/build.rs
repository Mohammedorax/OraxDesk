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
    let status = std::process::Command::new("rc.exe")
        .current_dir(&out)
        .args(["/nologo", "/fo", "version.res", "version.rc"])
        .status()
        .expect("Windows SDK resource compiler");
    assert!(status.success(), "dvv VERSIONINFO compilation failed");
    println!(
        "cargo:rustc-link-arg-bin=dvv={}",
        out.join("version.res").display()
    );
}
