//! macOS で、`Info.plist`(bundle identifier、マイクの使用目的の文言)を `vsa` の
//! バイナリに埋め込む。これにより、責任のあるプロセスが端末アプリでなくても、
//! システムがマイクの許可ダイアログを表示できる。
//!
//! リンカの引数は、各語の前に `-Xlinker` を付けて別々の語として渡す。`-Wl,` だと、
//! パスがカンマのたびに分割されてしまう。`-Xlinker` はコンパイラドライバのフラグ
//! なので、デフォルトのリンカ(`cc`。macOS では clang)が必要である。`-C linker=ld`
//! や `rust-lld` では、未知の引数でリンクに失敗する。weak link は一切しない。
//! ScreenCaptureKit は通常どおりリンクするので、このバイナリには macOS 14 以降が
//! 必要になる(`vsa-macos` を参照)。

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
