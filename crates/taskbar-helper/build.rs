//! Linker options: the DLL must not need the Visual C++ runtime, and the test host has to be allowed to host XAML.

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=tests/taskbar/host.manifest");
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() != Ok("msvc") {
        return;
    }
    // The compiler's own support code goes into the DLL; the rest of the C runtime is part of Windows.
    for option in [
        "/NODEFAULTLIB:msvcrt",
        "/NODEFAULTLIB:vcruntime",
        "/NODEFAULTLIB:libucrt",
        "/DEFAULTLIB:libcmt",
        "/DEFAULTLIB:libvcruntime",
        "/DEFAULTLIB:ucrt",
        "/IGNORE:4104",
    ] {
        println!("cargo:rustc-link-arg-cdylib={option}");
    }
    let folder = std::env::var("CARGO_MANIFEST_DIR").unwrap_or_default();
    println!("cargo:rustc-link-arg-tests=/MANIFEST:EMBED");
    println!("cargo:rustc-link-arg-tests=/MANIFESTINPUT:{folder}\\tests\\taskbar\\host.manifest");
}
