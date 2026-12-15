fn main() {
    println!("cargo:rerun-if-changed=src/gpu.cpp");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows")
        && std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc")
    {
        let mut build = cc::Build::new();
        if cfg!(feature = "experimental-avc") {
            println!("cargo:rerun-if-changed=src/avc.hpp");
            build.define("OD_AVC", None);
            for name in ["mfplat", "mf", "mfuuid", "ole32", "oleaut32", "strmiids"] {
                println!("cargo:rustc-link-lib={name}");
            }
        }
        build
            .cpp(true)
            .flag("/std:c++20")
            .flag("/EHsc")
            .flag("/permissive-")
            .file("src/gpu.cpp")
            .compile("boundary_capture");
        for lib in [
            "d3d11",
            "dxgi",
            "d3dcompiler",
            "windowsapp",
            "user32",
            "gdi32",
        ] {
            println!("cargo:rustc-link-lib={lib}");
        }
    }
}
