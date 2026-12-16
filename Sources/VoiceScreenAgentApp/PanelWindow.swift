import AppKit
import SwiftUI
import VoiceScreenAgentCore

/// メニューバーのアイコンの真下に出すパネル（memory-pressure-dock のパネルと同じ作り）。
///
/// 前面のアプリを切り替えない（nonactivating）パネルにする。指示を打っている間も、操作したいアプリが前面のまま残る。
/// 上端をメニューバーの直下に固定し、中身の大きさに合わせる。
@MainActor
final class PanelController: NSObject, NSWindowDelegate {
    var onClose: (() -> Void)?
    private let panel: KeyablePanel
    private let hostingView: SizeReportingHostingView<AnyView>
    private weak var anchor: NSStatusBarButton?
    private var eventMonitor: Any?
    private var lastClosedAt = Date.distantPast
    private let margin: CGFloat = 6

    var isShown: Bool { panel.isVisible }
    /// パネルがキーウィンドウか（キー入力を受ける状態か）
    var isKey: Bool { panel.isKeyWindow }

    /// エージェントが送った入力をパネルで受けない。印で見分け、このプロセスIDも予備に見る
    var blockedSourcePID: (() -> Int32?)? {
        get { panel.blockedSourcePID }
        set { panel.blockedSourcePID = newValue }
    }

    init(content: some View) {
        let root = AnyView(
            content
                .background(VisualEffectBackground())
                .clipShape(RoundedRectangle(cornerRadius: 12, style: .continuous))
        )
        hostingView = SizeReportingHostingView(rootView: root)
        panel = KeyablePanel(contentRect: .zero, styleMask: [.borderless, .nonactivatingPanel],
                             backing: .buffered, defer: true)
        super.init()
        hostingView.sizingOptions = [.intrinsicContentSize]
        hostingView.onSizeChange = { [weak self] in
            self?.layout()
        }
        panel.contentView = hostingView
        panel.isOpaque = false
        panel.backgroundColor = .clear
        panel.hasShadow = true
        panel.level = .statusBar
        panel.collectionBehavior = [.canJoinAllSpaces, .fullScreenAuxiliary, .transient]
        // エージェントのスクリーンショットに写さないよう求める（macOS 15.4 以降は、サーバーの
        // content filter が `--protect-pid` のこのアプリの窓を除くことで外す）
        panel.sharingType = .none
        panel.isReleasedWhenClosed = false
        panel.hidesOnDeactivate = false
        panel.becomesKeyOnlyIfNeeded = false
        panel.delegate = self
        panel.onCancel = { [weak self] in
            self?.close()
        }
    }

    /// 開いていれば閉じ、閉じていれば開く。開いたら true
    @discardableResult
    func toggle(from button: NSStatusBarButton) -> Bool {
        if isShown {
            close()
            return false
        }
        // アイコンのクリックでパネルが閉じた直後の同じクリックで、開き直さない
        if Date().timeIntervalSince(lastClosedAt) < 0.25 { return false }
        show(from: button)
        return true
    }

    func show(from button: NSStatusBarButton) {
        anchor = button
        layout()
        panel.makeKeyAndOrderFront(nil)
        if eventMonitor == nil {
            // パネルの外（ほかのアプリ）を押したら閉じる
            eventMonitor = NSEvent.addGlobalMonitorForEvents(matching: [.leftMouseDown, .rightMouseDown]) { [weak self] _ in
                MainActor.assumeIsolated {
                    self?.close()
                }
            }
        }
    }

    func close() {
        guard isShown else { return }
        if let eventMonitor {
            NSEvent.removeMonitor(eventMonitor)
        }
        eventMonitor = nil
        // 入力欄の編集を終えてから隠す。隠したウィンドウはキーウィンドウでなくなる
        _ = panel.makeFirstResponder(nil)
        panel.orderOut(nil)
        lastClosedAt = Date()
        onClose?()
    }

    nonisolated func windowDidResignKey(_ notification: Notification) {
        MainActor.assumeIsolated {
            close()
        }
    }

    /// 上端をメニューバーの直下に固定して、中身の大きさに合わせる。左右は画面からはみ出さないようにずらす
    private func layout() {
        guard let button = anchor, let buttonWindow = button.window else { return }
        let itemFrame = buttonWindow.convertToScreen(button.convert(button.bounds, to: nil))
        let screen = buttonWindow.screen ?? NSScreen.main
        guard let visible = screen?.visibleFrame else { return }

        let ideal = hostingView.fittingSize
        let width = ideal.width
        let height = min(ideal.height, visible.height - margin)
        var x = itemFrame.minX
        x = max(visible.minX + margin, min(x, visible.maxX - width - margin))
        let top = min(itemFrame.minY, visible.maxY)
        panel.setFrame(NSRect(x: x, y: top - height, width: width, height: height), display: true)
    }
}

/// 枠のないパネルは既定ではキーウィンドウになれないため、文字を打てるようにする
final class KeyablePanel: NSPanel {
    var onCancel: (() -> Void)?
    /// サーバーのプロセスID。印（`AgentInputFilter.agentTag`）に加えて、このプロセスが送った入力も捨てる
    var blockedSourcePID: (() -> Int32?)?

    override var canBecomeKey: Bool { true }
    /// Esc でパネルを閉じる（実行中の指示を止める Esc は、サーバーが別に受ける）
    override func cancelOperation(_ sender: Any?) { onCancel?() }

    /// エージェントが付けた印（`kCGEventSourceUserData`）のある入力を捨てる。送り元のプロセスIDも予備に見る
    override func sendEvent(_ event: NSEvent) {
        if let cgEvent = event.cgEvent {
            let userData = cgEvent.getIntegerValueField(.eventSourceUserData)
            let sourcePID = cgEvent.getIntegerValueField(.eventSourceUnixProcessID)
            let blockedPID: Int32? = blockedSourcePID?()
            if AgentInputFilter.shouldDrop(userData: userData, sourcePID: sourcePID, blockedPID: blockedPID) {
                return
            }
        }
        super.sendEvent(event)
    }
}

/// 中身の大きさが変わったことを知らせる NSHostingView
final class SizeReportingHostingView<Content: View>: NSHostingView<Content> {
    var onSizeChange: (() -> Void)?
    override func invalidateIntrinsicContentSize() {
        super.invalidateIntrinsicContentSize()
        DispatchQueue.main.async { [weak self] in
            self?.onSizeChange?()
        }
    }
}

struct VisualEffectBackground: NSViewRepresentable {
    func makeNSView(context: Context) -> NSVisualEffectView {
        let v = NSVisualEffectView()
        v.material = .popover
        v.blendingMode = .behindWindow
        v.state = .active
        return v
    }

    func updateNSView(_ nsView: NSVisualEffectView, context: Context) {}
}
