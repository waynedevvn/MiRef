//! Windows targets embed a manifest with `asInvoker`, so the helper starts without admin rights.
fn main() {
    // TARGET, not cfg(windows): the build script runs on the macOS host when cross-compiling.
    if !std::env::var("TARGET").unwrap_or_default().contains("windows") {
        return;
    }
    println!("cargo:rerun-if-changed=windows/updater.rc");
    println!("cargo:rerun-if-changed=windows/updater.manifest");
    embed_resource::compile("windows/updater.rc", embed_resource::NONE)
        .manifest_optional()
        .expect("embed the updater manifest");
}
