import AppKit
import MacSettingsUI
import SwiftUI
import VoiceScreenAgentCore

/// 起動時に各部品を組み立てる。メニューバーのアイコン、パネル、設定の画面、サーバーを持つ。
@MainActor
final class AppDelegate: NSObject, NSApplicationDelegate {
    private let controller = AgentController()
    private let panelModel = PanelModel()
    private lazy var handsFree = HandsFreeController(agent: controller)
    private let listeningPill = ListeningPillController()
    private lazy var handsFreeKey = GlobalHotKey { [weak self] in self?.handsFree.toggle() }
    private var statusItem: NSStatusItem?
    private var panel: MenuPanelController?
    private lazy var settingsWindow = SettingsWindow(
        title: "Voice Screen Agent の設定", size: NSSize(width: 600, height: 680)
    ) { [controller, handsFree] in SettingsView(controller: controller, handsFree: handsFree) }
    /// ポインタの横のラベル
    private var activityOverlay: ActivityOverlayController?
    private var confirmPanel: ConfirmPanelController?
    /// パネルを開いたときに前面にあったアプリ。指示を送る前に前面へ戻す
    private var targetApp: NSRunningApplication?

    func applicationDidFinishLaunching(_ notification: Notification) {
        let item = NSStatusBar.system.statusItem(withLength: NSStatusItem.squareLength)
        // ⌘ドラッグで動かした位置を、次の起動に引き継ぐ
        item.autosaveName = "VoiceScreenAgent.status"
        if let button = item.button {
            button.target = self
            button.action = #selector(togglePanel(_:))
        }
        statusItem = item

        let view = PanelView(
            controller: controller,
            model: panelModel,
            handsFree: handsFree,
            onSubmit: { [weak self] text in self?.submitFromPanel(text) },
            onOpenSettings: { [weak self] in self?.openSettings() },
            onToggleHandsFree: { [weak self] in self?.toggleHandsFreeFromPanel() },
            onQuit: { NSApp.terminate(nil) }
        )
        let panel = MenuPanelController(content: view)
        // エージェントのスクリーンショットに写さないよう求める（macOS 15.4 以降は、サーバーの
        // content filter が `--protect-pid` のこのアプリの窓を除くことで外す）
        panel.panel.sharingType = .none
        // エージェント（サーバー）が送った入力は、パネルで受けない
        panel.panel.shouldDropEvent = { [weak self] in $0.isSentByAgent(blockedPID: self?.controller.serverPID) }
        self.panel = panel

        let overlay = ActivityOverlayController(settings: controller.activityDisplay)
        activityOverlay = overlay
        controller.onStateChange = { [weak self] state in
            self?.updateIcon(state.phase)
            self?.activityOverlay?.update(state.activity)
        }
        controller.onActivityDisplayChange = { [weak self] settings in
            self?.activityOverlay?.apply(settings)
        }
        let confirm = ConfirmPanelController()
        confirm.blockedSourcePID = { [weak self] in self?.controller.serverPID }
        confirm.onAnswer = { [weak self] id, approve in
            self?.controller.answerConfirm(id: id, approve: approve)
        }
        confirmPanel = confirm
        controller.onConfirm = { [weak self] id, line, reason, seconds in
            self?.confirmPanel?.show(id: id, line: line, reason: reason, seconds: seconds)
        }
        controller.onConfirmClosed = { [weak self] id in
            self?.confirmPanel?.close(id: id)
        }
        handsFree.onPhaseChange = { [weak self] phase in
            guard let self else { return }
            self.listeningPill.update(phase)
            self.updateIcon(self.controller.state.phase)
        }
        // パネルがキーウィンドウのままだと、エージェントのキー入力が届かない
        handsFree.onAccepted = { [weak self] in self?.panel?.close() }
        handsFree.hotKeyWorks = handsFreeKey.register()
        updateIcon(controller.state.phase)
        overlay.update(controller.state.activity)
        controller.launch()
    }

    /// サーバーを止め、後始末を終えるまで待ってから終わる（最大8秒）
    func applicationWillTerminate(_ notification: Notification) {
        handsFree.turnOff()
        controller.shutdown()
    }

    // MARK: - パネル

    @objc private func togglePanel(_ sender: NSStatusBarButton) {
        guard let panel else { return }
        if !panel.isShown {
            // パネルは前面のアプリを切り替えないので、ここで見えるのは操作したいアプリ
            let front = NSWorkspace.shared.frontmostApplication
            targetApp = front?.bundleIdentifier == Bundle.main.bundleIdentifier ? nil : front
            // 実行中に開いたときは、入力欄を閉じたまま出す
            panelModel.followUp = false
            panelModel.openCount += 1
            controller.refreshStatusIfRunning()
            controller.prepare()
        }
        panel.toggle(from: sender)
    }

    /// パネルを閉じ、元のアプリを前面に戻し、戻ったのを見てから指示を送る（エージェントは前面のアプリを操作する）。
    ///
    /// パネルがキーウィンドウでなくなったことを確かめてから送る。エージェントのキー入力がパネルの入力欄に入らないようにする
    private func submitFromPanel(_ text: String) {
        panel?.close()
        panelModel.followUp = false
        let target = targetApp.flatMap { $0.isTerminated ? nil : $0 }
        _ = target?.activate(options: [])
        let panelIsKey: @MainActor () -> Bool = { [weak self] in self?.panel?.panel.isKeyWindow ?? false }
        let panelIsVisible: @MainActor () -> Bool = { [weak self] in self?.panel?.panel.isVisible ?? false }
        controller.submit(text, settleSeconds: 0.3, isSettled: {
            let front = NSWorkspace.shared.frontmostApplication?.processIdentifier
            return !panelIsVisible() && !panelIsKey() && (target == nil || front == target?.processIdentifier)
        }, isSafeToSend: { [weak self] in
            self != nil && !panelIsKey()
        })
    }

    private func toggleHandsFreeFromPanel() {
        panel?.close()
        handsFree.toggle()
    }

    private func openSettings() {
        panel?.close()
        settingsWindow.show()
    }

    // MARK: - アイコン

    private func updateIcon(_ phase: AgentPhase) {
        guard let button = statusItem?.button else { return }
        let symbol: String
        let description: String
        switch phase {
        case .starting, .queued, .running:
            symbol = "cursorarrow.motionlines"
            description = "Voice Screen Agent：実行中"
        case .serverDown, .notReady:
            symbol = "exclamationmark.circle"
            description = "Voice Screen Agent：準備ができていません"
        case .idle where handsFree.phase.isOn, .finished where handsFree.phase.isOn:
            symbol = "mic.fill"
            description = "Voice Screen Agent：聞いています"
        case .idle, .finished:
            symbol = "cursorarrow.rays"
            description = "Voice Screen Agent"
        }
        let image = NSImage(systemSymbolName: symbol, accessibilityDescription: description)
        image?.isTemplate = true
        button.image = image
        button.toolTip = description
    }
}
