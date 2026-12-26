fn main() {
    println!("cargo:rerun-if-changed=assets/Soltex.ico");
    println!("cargo:rerun-if-changed=assets/Soltex.manifest");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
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
