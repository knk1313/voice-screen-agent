import AppKit
import MacSettingsUI
import SwiftUI
import VoiceScreenAgentCore

/// 取り消せない操作（送信、投稿、削除、支払い）の前の確認。
///
/// サーバーの `confirm` のイベントで出し、「実行する」か「やめる」で `POST /v1/confirm` に答える。
/// 答えないまま時間が過ぎたら、サーバーが「いいえ」として扱う（Freefall と同じく、時間切れは実行しない）。
/// 窓は前面のアプリを切り替えず（エージェントが操作しているアプリが前に残る）、画面の取得から外す。
/// キーは窓が受ける：⌥⏎で実行、escでやめる（⏎だけでは実行しない。打ちかけの⏎で実行させない）
@MainActor
final class ConfirmPanelController {
    private var panel: ConfirmWindow?
    private var shownID: Int?
    private var timer: Timer?
    /// 窓の中身。ビューは1度だけ作り、中身だけを変える（ボタンを押している間に作り直すと、押下が失われる）
    private let model = ConfirmModel()

    /// 答えを送る。`approve` が true のときだけ実行される
    var onAnswer: ((Int, Bool) -> Void)?
    /// サーバーのプロセスID。エージェントが送った入力では答えない
    var blockedSourcePID: (() -> Int32?)?

    /// 確認を出す。同じ確認がもう出ていれば何もしない（つなぎ直して状態を読み直したとき）
    func show(id: Int, line: String, reason: String?, seconds: Double?) {
        if shownID == id, panel?.isVisible == true { return }
        let wait = max(1, seconds ?? 30)
        model.action = Self.describe(line: line)
        model.reason = reason ?? ""
        model.deadline = Date().addingTimeInterval(wait)
        shownID = id
        let panel = self.panel ?? makePanel()
        self.panel = panel
        panel.setContentSize(panel.contentView?.fittingSize ?? NSSize(width: 380, height: 160))
        place(panel)
        panel.orderFrontRegardless()
        // キーを受けるため、窓だけを入力の先にする。アプリは前に出さない（非アクティブの窓）
        panel.makeKey()
        startTimer()
    }

    /// 確認が終わった（答えた、時間切れ、停止）。`id` が nil ならどれでも閉じる
    func close(id: Int? = nil) {
        if let id, id != shownID { return }
        timer?.invalidate()
        timer = nil
        shownID = nil
        panel?.orderOut(nil)
    }

    private func answer(_ approve: Bool) {
        guard let id = shownID else { return }
        close(id: id)
        onAnswer?(id, approve)
    }

    /// 期限を過ぎたら閉じる。サーバーも同じころに「いいえ」で閉じる。こちらから実行を頼むことはない
    private func startTimer() {
        timer?.invalidate()
        let delay = max(0.05, model.deadline.timeIntervalSinceNow)
        let next = Timer(timeInterval: delay, repeats: false) { [weak self] _ in
            MainActor.assumeIsolated {
                self?.close()
            }
        }
        RunLoop.main.add(next, forMode: .common)
        timer = next
    }

    private func makePanel() -> ConfirmWindow {
        let panel = ConfirmWindow(
            contentRect: NSRect(x: 0, y: 0, width: 380, height: 160),
            styleMask: [.nonactivatingPanel, .borderless],
            backing: .buffered,
            defer: false
        )
        panel.isOpaque = false
        panel.backgroundColor = .clear
        panel.hasShadow = true
        panel.isFloatingPanel = true
        panel.level = .statusBar
        panel.hidesOnDeactivate = false
        panel.becomesKeyOnlyIfNeeded = false
        panel.collectionBehavior = [.canJoinAllSpaces, .fullScreenAuxiliary]
        // エージェントのスクリーンショットに写さない
        panel.sharingType = .none
        panel.isMovableByWindowBackground = true
        panel.blockedSourcePID = { [weak self] in self?.blockedSourcePID?() }
        panel.onAnswerKey = { [weak self] approve in self?.answer(approve) }
        panel.contentView = NSHostingView(rootView: ConfirmView(model: model) { [weak self] approve in
            self?.answer(approve)
        })
        return panel
    }

    /// ポインタのある画面の上の中央
    private func place(_ panel: NSPanel) {
        let mouse = NSEvent.mouseLocation
        let screen = NSScreen.screens.first { $0.frame.contains(mouse) } ?? NSScreen.main
        guard let visible = screen?.visibleFrame else { return }
        let size = panel.frame.size
        panel.setFrameOrigin(NSPoint(x: visible.midX - size.width / 2, y: visible.maxY - size.height - 24))
    }

    /// 「クリック：click 920 590」のような1行
    static func describe(line: String) -> String {
        let stem = ActivityPhrase.stem(forCommand: line) ?? "操作"
        return "\(stem)：\(line)"
    }
}

/// エージェントが送った入力を捨てる窓。エージェントが自分で「実行する」を押せないようにする。
/// 利用者のキーのうち、⌥⏎とescだけを答えにする
final class ConfirmWindow: NSPanel {
    var blockedSourcePID: (() -> Int32?)?
    /// ⌥⏎（true）かesc（false）を押したとき
    var onAnswerKey: ((Bool) -> Void)?

    override var canBecomeKey: Bool { true }

    override func sendEvent(_ event: NSEvent) {
        if event.isSentByAgent(blockedPID: blockedSourcePID?()) { return }
        if event.type == .keyDown, !event.isARepeat, let approve = Self.answer(for: event) {
            onAnswerKey?(approve)
            return
        }
        super.sendEvent(event)
    }

    /// ⌥⏎は実行、escはやめる。ほかのキーは答えにしない
    static func answer(for event: NSEvent) -> Bool? {
        let mods = event.modifierFlags.intersection([.command, .option, .control, .shift])
        switch event.keyCode {
        case 36, 76: return mods == .option ? true : nil  // Return、テンキーのEnter
        case 53: return mods.isEmpty ? false : nil  // esc
        default: return nil
        }
    }
}

extension NSEvent {
    /// エージェントが送った入力か。付けた印（`kCGEventSourceUserData`）で見分け、送り元のプロセスIDも予備に見る
    func isSentByAgent(blockedPID: Int32?) -> Bool {
        guard let cgEvent else { return false }
        return AgentInputFilter.shouldDrop(
            userData: cgEvent.getIntegerValueField(.eventSourceUserData),
            sourcePID: cgEvent.getIntegerValueField(.eventSourceUnixProcessID),
            blockedPID: blockedPID
        )
    }
}

/// 確認の中身
@MainActor
final class ConfirmModel: ObservableObject {
    @Published var action = ""
    @Published var reason = ""
    @Published var deadline = Date()
}

private struct ConfirmView: View {
    @ObservedObject var model: ConfirmModel
    let answer: (Bool) -> Void

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            Text("取り消せない操作の前に確認します")
                .font(.headline)
            SettingsCard {
                SettingsRow(icon: "exclamationmark.triangle", title: model.action,
                            subtitle: model.reason.isEmpty ? nil : model.reason, truncation: .middle)
            }
            HStack(spacing: 8) {
                KeyHint(key: "esc", label: "やめる")
                KeyHint(key: "⌥⏎", label: "実行する")
                Spacer()
                Button("やめる") { answer(false) }
                    .buttonStyle(.settings)
                Button("実行する") { answer(true) }
                    .buttonStyle(.settingsDestructive)
            }
            // 秒読みは文字だけを描き直す（ボタンは作り直さない）
            TimelineView(.periodic(from: .now, by: 1)) { context in
                Text("答えないと\(max(0, Int(model.deadline.timeIntervalSince(context.date).rounded(.up))))秒で取りやめます")
                    .font(.caption)
                    .foregroundStyle(.secondary)
            }
        }
        .padding(14)
        .frame(width: 380)
        .floatingPanelBackground()
    }
}
