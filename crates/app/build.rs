fn main() {
    println!("cargo:rerun-if-changed=assets/Soltex.ico");
    println!("cargo:rerun-if-changed=assets/Soltex.manifest");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    // Only Windows' own DLLs from its own folder, never one that was put next to the program.
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        println!("cargo:rustc-link-arg-bins=/DEPENDENTLOADFLAG:0x800");
    }
    let mut resource = winresource::WindowsResource::new();
    resource.set_icon("assets/Soltex.ico");
    resource.set_manifest_file("assets/Soltex.manifest");
    resource.set("ProductName", "Soltex");
    resource.set("FileDescription", "Soltex");
    resource.set("CompanyName", "Soltex");
    resource.set("LegalCopyright", "Copyright (C) 2026 Soltex contributors. GPL-3.0-or-later.");
    if let Err(error) = resource.compile() {
        panic!("The icon and version information could not be added: {error}");
    }
}
