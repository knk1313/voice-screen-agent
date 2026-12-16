import AppKit
import SwiftUI

/// 設定画面のウィンドウ。
///
/// メニューバー常駐アプリでは SwiftUI の Settings シーンを開く方法が限られるため、
/// SwiftUI のビューを NSWindow に入れて自分で開く（mac-command-palette と同じ作り）。
@MainActor
final class SettingsWindowController {
    private let controller: AgentController
    private var window: NSWindow?

    init(controller: AgentController) {
        self.controller = controller
    }

    func show() {
        let window = self.window ?? makeWindow()
        if self.window == nil {
            window.center()
            self.window = window
        }
        // メニューバーのアプリは前面に出ないため、先に前面に出してから画面を開く
        NSApp.activate()
        window.makeKeyAndOrderFront(nil)
    }

    private func makeWindow() -> NSWindow {
        let hosting = NSHostingController(rootView: SettingsView(controller: controller))
        // ビューの中身に合わせてウィンドウが伸びないよう、最小の大きさだけをビューから受け取る
        hosting.sizingOptions = [.minSize]
        let window = NSWindow(contentViewController: hosting)
        window.title = "Voice Screen Agent の設定"
        window.styleMask = [.titled, .closable, .resizable]
        window.setContentSize(NSSize(width: 600, height: 680))
        window.isReleasedWhenClosed = false
        return window
    }
}
