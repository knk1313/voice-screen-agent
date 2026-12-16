import AppKit

// メニューバーに常駐するアプリの入口。Dock には出さない（.app では Info.plist の LSUIElement、swift run ではここで決める）。

// サーバーの標準入力に書くとき、サーバーが先に終わっていてもアプリが落ちないようにする
signal(SIGPIPE, SIG_IGN)

MainActor.assumeIsolated {
    let delegate = AppDelegate()
    let app = NSApplication.shared
    app.delegate = delegate
    app.setActivationPolicy(.accessory)
    // NSApplication は delegate を弱く持つため、終了まで delegate を生かしておく
    withExtendedLifetime(delegate) {
        app.run()
    }
}
