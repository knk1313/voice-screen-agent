import MacSettingsUI
import SwiftUI
import VoiceScreenAgentCore

/// パネルの入力欄の文字と、開いた回数（開くたびに入力欄へ焦点を移すため）
@MainActor
final class PanelModel: ObservableObject {
    @Published var text = ""
    @Published var openCount = 0
    /// 実行中に「続けて指示する」を押した。押すまでは、実行中の入力欄を閉じておく
    @Published var followUp = false
}

/// メニューバーのアイコンを押すと出るパネル。指示の入力欄と、いまの状態の1行
struct PanelView: View {
    @ObservedObject var controller: AgentController
    @ObservedObject var model: PanelModel
    @ObservedObject var handsFree: HandsFreeController
    let onSubmit: (String) -> Void
    let onOpenSettings: () -> Void
    let onToggleHandsFree: () -> Void
    let onQuit: () -> Void

    @FocusState private var isFocused: Bool

    /// 入力欄を使えるか。実行中は、利用者が「続けて指示する」を押すまで使えない
    /// （エージェントのキー入力が入力欄に入り、Return で新しい指示として送られるのを防ぐ）
    private var canType: Bool { !controller.state.isBusy || model.followUp }

    private var placeholder: String {
        if !controller.state.isBusy { return "何をしますか？" }
        return model.followUp ? "続けて何をしますか？" : "実行中は入力できません"
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            TextField(placeholder, text: $model.text)
                .textFieldStyle(.plain)
                .font(.title3)
                .focused($isFocused)
                .disabled(!canType)
                .onSubmit { submit() }
                .padding(.horizontal, 10)
                .padding(.vertical, 8)
                .background(Color.primary.opacity(0.07), in: RoundedRectangle(cornerRadius: 8))

            HStack(spacing: 6) {
                Image(systemName: symbol)
                    .foregroundStyle(symbolColor)
                Text(controller.state.statusLine)
                    .font(.callout)
                    .foregroundStyle(.secondary)
                    .lineLimit(1)
                    .truncationMode(.tail)
                    .help(controller.state.statusLine)
            }

            if !controller.state.problems.isEmpty {
                VStack(alignment: .leading, spacing: 4) {
                    ForEach(Array(controller.state.problems.enumerated()), id: \.offset) { item in
                        Text(item.element.message)
                            .font(.callout)
                            .foregroundStyle(.red)
                            .fixedSize(horizontal: false, vertical: true)
                    }
                    Button("設定を開いて直す…", action: onOpenSettings)
                        .buttonStyle(.settings)
                }
            }

            if controller.state.isBusy {
                HStack(spacing: 8) {
                    Button("停止") { controller.stopTask() }
                        .buttonStyle(.settingsDestructive)
                    KeyHint(key: "esc", label: "でも止まる")
                    Spacer()
                    if !model.followUp {
                        Button("続けて指示する") { model.followUp = true }
                            .buttonStyle(.settings)
                    }
                }
            }

            if case let .failed(message) = handsFree.phase {
                Text(message)
                    .font(.callout)
                    .foregroundStyle(.red)
                    .fixedSize(horizontal: false, vertical: true)
            }

            HStack(spacing: 8) {
                Button(handsFree.phase.isOn ? "聞くのをやめる" : "聞きっぱなしにする", action: onToggleHandsFree)
                    .buttonStyle(.settings)
                Text(handsFree.hotKeyWorks ? GlobalHotKey.display : "")
                    .font(.caption)
                    .foregroundStyle(.secondary)
                Spacer()
                Button("設定…", action: onOpenSettings)
                    .buttonStyle(.settings)
                Button("終了", action: onQuit)
                    .buttonStyle(.settings)
            }
        }
        .padding(14)
        .frame(width: 380)
        .onAppear { isFocused = canType }
        .onChange(of: model.openCount) { isFocused = canType }
        .onChange(of: model.followUp) { isFocused = canType }
        .onChange(of: controller.state.isBusy) {
            // 終わったら「続けて指示する」を戻す。始まったら入力欄から焦点を外す
            if !controller.state.isBusy {
                model.followUp = false
            }
            isFocused = canType
        }
    }

    private func submit() {
        guard canType else { return }
        let text = model.text.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !text.isEmpty else { return }
        model.text = ""
        onSubmit(text)
    }

    private var symbol: String {
        switch controller.state.phase {
        case .serverDown, .notReady: return "exclamationmark.circle"
        case .starting, .queued, .running: return "cursorarrow.motionlines"
        case .idle, .finished: return "cursorarrow.rays"
        }
    }

    private var symbolColor: Color {
        switch controller.state.phase {
        case .serverDown, .notReady: return .orange
        case .starting, .queued, .running: return .accentColor
        case .idle, .finished: return .secondary
        }
    }
}
