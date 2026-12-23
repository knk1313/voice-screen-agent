import AppKit
import Combine
import MacSettingsUI
import SwiftUI
import VoiceScreenAgentCore

/// 設定の画面。
///
/// モデル名・動作・ポートは下書きで、「保存」を押すまで反映しない。保存するとサーバーを起動し直す。
/// APIキーは行の「保存」でキーチェーンに入れ、すぐに反映する。
struct SettingsView: View {
    @ObservedObject var controller: AgentController
    @ObservedObject var handsFree: HandsFreeController
    @State private var draft = AppSettings()
    @State private var message: String?
    @State private var keyInput = ""
    @State private var keyMessage: String?
    @State private var grants: [String: Bool] = [:]
    @State private var rulesError: String?

    private let permissionTimer = Timer.publish(every: 2, on: .main, in: .common).autoconnect()

    var body: some View {
        VStack(spacing: 0) {
            SettingsPage {
                modelSection
                behaviorSection
                listeningSection
                activitySection
                permissionSection
                apiSection
                logSection
            }
            footer
        }
        .frame(minWidth: 560, minHeight: 520)
        .onAppear {
            draft = controller.settings
            refreshGrants()
        }
        .onReceive(permissionTimer) { _ in
            refreshGrants()
        }
    }

    // MARK: - モデル

    private var modelSection: some View {
        SettingsSection("モデル", footer: "APIキーはキーチェーンに置く。ファイルにもログにも書かない") {
            SettingsTextFieldRow("モデル", text: $draft.model,
                                 caption: "「提供元:モデル名」の形で書く。例：\(AppSettings.defaultModel)",
                                 error: AppSettings.modelProblem(draft.model))
            SettingsDivider()
            keyRows
        }
    }

    @ViewBuilder
    private var keyRows: some View {
        if let name = ProviderKey.envName(for: draft.model) {
            let saved = controller.savedKeyNames.contains(name)
            SettingsRow(title: "APIキー", subtitle: name) {
                if saved {
                    Text("保存済み").foregroundStyle(.secondary)
                    Button("削除") {
                        keyMessage = controller.deleteKey(name: name)
                    }
                    .buttonStyle(.settingsDestructive)
                } else {
                    Text("未設定").foregroundStyle(.red)
                }
            }
            SettingsDivider()
            VStack(alignment: .leading, spacing: 4) {
                HStack(spacing: 8) {
                    SecureField(saved ? "新しいキーで置き換える" : "キーを貼り付ける", text: $keyInput)
                        .textFieldStyle(.roundedBorder)
                    Button("キーを保存") {
                        keyMessage = controller.saveKey(keyInput, name: name)
                        if keyMessage == nil {
                            keyInput = ""
                        }
                    }
                    .buttonStyle(.settings)
                    .disabled(keyInput.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
                }
                if let keyMessage {
                    Text(keyMessage)
                        .font(.caption)
                        .foregroundStyle(.red)
                }
            }
            .padding(.horizontal, 14).padding(.vertical, 8)
        } else {
            SettingsRow(title: "APIキー", subtitle: "このモデルはAPIキーを使わない")
        }
    }

    // MARK: - 動作

    private var behaviorSection: some View {
        SettingsSection("動作") {
            SettingsToggleRow("自律モード",
                              subtitle: "オンは、送信・投稿・削除・支払いの前だけ確かめて進む。オフは、判定できない操作の前も確かめる",
                              isOn: autonomyOn)
            SettingsDivider()
            SettingsStepperRow("最大ターン数", valueText: "\(draft.maxTurns) 回",
                       value: $draft.maxTurns, in: AppSettings.maxTurnsRange, step: 1)
            SettingsDivider()
            SettingsStepperRow("制限時間", valueText: "\(draft.maxSeconds) 秒",
                       value: $draft.maxSeconds, in: AppSettings.maxSecondsRange, step: 30)
            SettingsDivider()
            SettingsStepperRow("破壊的な操作の前の待ち", valueText: "\(draft.autoPauseSeconds) 秒",
                       value: $draft.autoPauseSeconds, in: AppSettings.autoPauseRange, step: 1)
            SettingsDivider()
            SettingsToggleRow("連続入力を速くする",
                              subtitle: "文字入力がうまくいった直後は、モデルに考えさせずに次へ進む。画面の読み違いが増えることがある",
                              isOn: $draft.quickTurns)
            SettingsDivider()
            SettingsRow(title: "決まりごと",
                        subtitle: rulesError ?? "「メールは Spark を使う」のように、1行に1つ書く。保存すると次の指示から効く") {
                Button("ファイルを開く") { openRules() }
                    .buttonStyle(.settings)
            }
        }
    }

    private func openRules() {
        do {
            try controller.paths.createRulesFileIfNeeded()
            rulesError = NSWorkspace.shared.open(controller.paths.rulesFile) ? nil : "ファイルを開けなかった"
        } catch {
            rulesError = "ファイルを作れなかった：\(error.localizedDescription)"
        }
    }

    private var autonomyOn: Binding<Bool> {
        Binding(
            get: { draft.autonomy == .auto },
            set: { draft.autonomy = $0 ? .auto : .ask }
        )
    }

    // MARK: - 聞きっぱなしモード

    private var listeningSection: some View {
        SettingsSection("聞きっぱなしモード", footer: "\(handsFree.hotKeyWorks ? "\(GlobalHotKey.display) でオンとオフを切り替える" : "\(GlobalHotKey.display) はほかのアプリが使っているため、パネルのボタンで切り替える")。音声はMacの中で文字にし、外に送らない。ただし、聞こえた文は指示かどうかを確かめるため、会話や独り言も上のモデルに送る。ほかのアプリがマイクを使っている間（通話など）は聞かない。macOS 26 以降") {
            SettingsRow(title: "自動で切るまで", subtitle: "指示がないまま、この時間がたったらマイクを切る") {
                Picker("", selection: idleMinutes) {
                    ForEach(ListeningSettings.idleMinutesChoices, id: \.self) { Text("\($0) 分").tag($0) }
                }
                .labelsHidden()
                .fixedSize()
            }
        }
    }

    private var idleMinutes: Binding<Int> {
        Binding(
            get: { handsFree.settings.idleMinutes },
            set: { handsFree.setIdleMinutes($0) }
        )
    }

    // MARK: - 作業中の表示

    private var activitySection: some View {
        SettingsSection("作業中の表示", footer: "エージェントが動いている間だけ出す。クリックを受けず、エージェントのスクリーンショットにも写らない。保存しなくてもすぐ反映する") {
            SettingsToggleRow("ポインタの横の表示",
                              subtitle: "ポインタの先に輪を重ね、右下にいまの動きを出す",
                              isOn: activityBinding(\.showsCursorLabel))
        }
    }

    private func activityBinding(_ keyPath: WritableKeyPath<ActivityDisplaySettings, Bool>) -> Binding<Bool> {
        Binding(
            get: { controller.activityDisplay[keyPath: keyPath] },
            set: { value in
                var next = controller.activityDisplay
                next[keyPath: keyPath] = value
                controller.setActivityDisplay(next)
            }
        )
    }

    // MARK: - 許可

    private var permissionSection: some View {
        SettingsSection("許可", footer: "許可したあとは、このアプリを終了して開き直す。許可はアプリ（中のサーバーを含む）に付く") {
            ForEach(Permission.allCases) { permission in
                if permission != Permission.allCases.first {
                    SettingsDivider()
                }
                let granted = grants[permission.rawValue] ?? false
                SettingsRow(title: permission.title, subtitle: permission.purpose) {
                    Text(granted ? "許可済み" : "未許可")
                        .foregroundStyle(granted ? Color.secondary : Color.red)
                    if !granted {
                        Button("許可を求める") {
                            permission.request()
                            refreshGrants()
                        }
                        .buttonStyle(.settings)
                    }
                    Button("システム設定を開く") { permission.openSystemSettings() }
                        .buttonStyle(.settings)
                }
            }
        }
    }

    private func refreshGrants() {
        var next: [String: Bool] = [:]
        for permission in Permission.allCases {
            next[permission.rawValue] = permission.isGranted
        }
        if next != grants {
            grants = next
        }
    }

    // MARK: - ローカルAPI

    private var apiSection: some View {
        SettingsSection("ローカルAPI", footer: "音声入力アプリなどから、このMacの中でだけ指示を送れる。トークンを知っているプログラムだけが使える。呼び方は docs/API.md にある") {
            SettingsRow(title: "ポート", subtitle: "\(AppSettings.portRange.lowerBound)〜\(AppSettings.portRange.upperBound)。既定は \(AppSettings.defaultPort)") {
                TextField("", value: $draft.port, format: IntegerFormatStyle<Int>().grouping(.never))
                    .textFieldStyle(.roundedBorder)
                    .multilineTextAlignment(.trailing)
                    .frame(width: 90)
            }
            SettingsDivider()
            SettingsRow(title: "トークンのファイル", subtitle: Self.tildePath(controller.paths.tokenFile.path), truncation: .middle) {
                Button("パスをコピー") { Self.copy(controller.paths.tokenFile.path) }
                    .buttonStyle(.settings)
            }
            SettingsDivider()
            SettingsRow(title: "トークン", subtitle: "作り直すと、今までのトークンは使えなくなる") {
                Button("トークンを作り直す") { controller.rotateToken() }
                    .buttonStyle(.settings)
            }
            SettingsDivider()
            SettingsRow(title: "呼び出しの例", subtitle: "ターミナルで指示を送る curl のコマンド") {
                Button("curlの例をコピー") { Self.copy(controller.curlExample) }
                    .buttonStyle(.settings)
            }
        }
    }

    // MARK: - ログ

    private var logSection: some View {
        SettingsSection("ログ", footer: "サーバーが出した直近の行。実行の記録（JSONL）はログのフォルダに残る") {
            SettingsRow(title: "サーバー", subtitle: controller.state.statusLine) {
                Button("起動し直す") { controller.restartServer() }
                    .buttonStyle(.settings)
            }
            SettingsDivider()
            ScrollView {
                Text(controller.logLines.isEmpty ? "まだ何もありません" : controller.logLines.joined(separator: "\n"))
                    .font(.system(.caption, design: .monospaced))
                    .foregroundStyle(.secondary)
                    .textSelection(.enabled)
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .padding(.horizontal, 14).padding(.vertical, 8)
            }
            .frame(height: 160)
            SettingsDivider()
            SettingsRow(title: "ログのフォルダ", subtitle: Self.tildePath(controller.paths.logsDirectory.path), truncation: .middle) {
                Button("ログのフォルダを開く") { openLogsFolder() }
                    .buttonStyle(.settings)
            }
        }
    }

    private func openLogsFolder() {
        let url = controller.paths.logsDirectory
        try? FileManager.default.createDirectory(at: url, withIntermediateDirectories: true)
        NSWorkspace.shared.open(url)
    }

    // MARK: - 保存

    private var footer: some View {
        SettingsSaveBar(
            canRevert: draft != controller.settings,
            canSave: draft != controller.settings && AppSettings.modelProblem(draft.model) == nil,
            onRevert: {
                draft = controller.settings
                message = nil
            },
            onSave: {
                controller.save(settings: draft)
                draft = controller.settings
                message = "保存しました。サーバーを起動し直します"
            }
        ) {
            if let message {
                Text(message)
                    .font(.caption)
                    .foregroundStyle(.secondary)
                    .lineLimit(2)
            }
        }
    }

    // MARK: - 補助

    private static func copy(_ text: String) {
        NSPasteboard.general.clearContents()
        NSPasteboard.general.setString(text, forType: .string)
    }

    /// ホームディレクトリの下なら「~/」で始まる形にする
    static func tildePath(_ path: String) -> String {
        let home = NSHomeDirectory()
        guard path.hasPrefix(home) else { return path }
        return "~" + path.dropFirst(home.count)
    }
}
