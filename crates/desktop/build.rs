//! Gives this crate's tests a manifest like the app's: what Windows allows a program depends on it.

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=test.manifest");
    let msvc = std::env::var("CARGO_CFG_TARGET_ENV").is_ok_and(|env| env == "msvc");
    if let (true, Ok(folder)) = (msvc, std::env::var("CARGO_MANIFEST_DIR")) {
        println!("cargo:rustc-link-arg=/MANIFEST:EMBED");
        println!("cargo:rustc-link-arg=/MANIFESTINPUT:{folder}\\test.manifest");
    }
}
