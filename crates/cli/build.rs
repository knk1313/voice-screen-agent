//! Embeds `Info.plist` (bundle identifier, microphone usage text) into the
//! `vsa` binary on macOS, so the system can show the microphone prompt even
//! when no terminal app is the responsible process.
//!
//! The linker argument is passed as separate words (`-Xlinker` before
//! each): `-Wl,` would split the path at every comma. `-Xlinker` is a
//! compiler-driver flag, so this needs the default linker (`cc`, which is
//! clang on macOS); with `-C linker=ld` or `rust-lld` the link fails on an
//! unknown argument. Nothing is
//! weak-linked: ScreenCaptureKit is linked normally, so the binary needs
//! macOS 14 or later (see `vsa-macos`).

include!("src/link_args.rs");

fn main() {
    println!("cargo:rerun-if-changed=Info.plist");
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=src/link_args.rs");
    let macos = std::env::var("CARGO_CFG_TARGET_OS").is_ok_and(|os| os == "macos");
    if !macos {
        return;
    }
    let Ok(dir) = std::env::var("CARGO_MANIFEST_DIR") else {
        return;
    };
    let plist = std::path::Path::new(&dir).join("Info.plist");
    for arg in sectcreate_args(&plist.to_string_lossy()) {
        println!("cargo:rustc-link-arg-bins={arg}");
    }
}
