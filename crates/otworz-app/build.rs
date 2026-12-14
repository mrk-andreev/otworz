//! Sets `OTWORZ_VERSION` (from the release tag when built by CI, otherwise `CARGO_PKG_VERSION`)
//! and puts the icon into the executable on Windows, where the system and GPUI's windows take
//! it from: resource 1 (ADR-0023).

fn main() {
    println!("cargo::rerun-if-env-changed=OTWORZ_VERSION");
    let version = std::env::var("OTWORZ_VERSION")
        .ok()
        .map(|v| v.trim().trim_start_matches('v').to_owned())
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| env!("CARGO_PKG_VERSION").to_owned());
    println!("cargo::rustc-env=OTWORZ_VERSION={version}");

    println!("cargo::rerun-if-changed=icons/otworz.rc");
    println!("cargo::rerun-if-changed=icons/otworz.ico");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let compiled = embed_resource::compile("icons/otworz.rc", embed_resource::NONE);
        if let Err(e) = compiled.manifest_optional() {
            panic!("cannot put the icon into the executable: {e}");
        }
    }
}
