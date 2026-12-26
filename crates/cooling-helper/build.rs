fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=SoltexCoolingHelper.manifest");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        // The service runs alone from Program Files, so the compiler's own support code goes into it. The rest of the C
        // runtime is part of Windows.
        for option in [
            "/NODEFAULTLIB:msvcrt",
            "/NODEFAULTLIB:vcruntime",
            "/NODEFAULTLIB:libucrt",
            "/DEFAULTLIB:libcmt",
            "/DEFAULTLIB:libvcruntime",
            "/DEFAULTLIB:ucrt",
        ] {
            println!("cargo:rustc-link-arg-bins={option}");
        }
    }
    let mut resource = winresource::WindowsResource::new();
    resource.set_manifest_file("SoltexCoolingHelper.manifest");
    resource.set("ProductName", "Soltex");
    resource.set("FileDescription", "Soltex cooling helper");
    resource.set("CompanyName", "Soltex");
    resource.set("LegalCopyright", "Copyright (C) 2026 Soltex contributors. GPL-3.0-or-later.");
    if let Err(error) = resource.compile() {
        panic!("The version information could not be added: {error}");
    }
}
