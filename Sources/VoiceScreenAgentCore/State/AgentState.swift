import Foundation

/// アプリから見たエージェントの状態の大きな区分
public enum AgentPhase: String, Equatable, Sendable {
    /// サーバーが動いていない（起動中を含む）
    case serverDown
    /// サーバーは動いているが、APIキーや許可がなく指示を受けられない
    case notReady
    /// 待機中
    case idle
    /// 指示を送った。サーバーの返事を待っている
    case starting
    /// 実行中
    case running
    /// 直前の指示が終わった
    case finished
}

/// メニューバーのパネルに出す状態
public struct AgentState: Equatable, Sendable {
    public var phase: AgentPhase = .serverDown
    /// パネルの1行の表示
    public var statusLine: String = "サーバーを起動しています"
    /// 実行中か直前の指示のID
    public var taskID: String?
    /// 指示を受けられない理由
    public var problems: [Problem] = []

    public init() {}

    /// 実行中か、始めようとしているか（停止ボタンを出す）
    public var isBusy: Bool { phase == .starting || phase == .running }
}

/// 状態を変えるできごと
public enum AgentAction: Equatable, Sendable {
    case serverStarting
    case serverFailed(String)
    case statusLoaded(StatusResponse)
    case taskRequested(String)
    case taskAccepted(id: String)
    case taskFailed(String)
    case stopRequested
    case event(ServerEvent)
}

/// 状態の移り変わり。UIに依存しない純粋な関数にして、テストで確かめる
public enum AgentReducer {
    /// 1行の表示の文字数の上限
    public static let maxLineLength = 80

    public static func reduce(_ state: AgentState, _ action: AgentAction) -> AgentState {
        var s = state
        switch action {
        case .serverStarting:
            s.phase = .serverDown
            s.statusLine = "サーバーを起動しています"
            s.problems = []

        case let .serverFailed(message):
            s.phase = .serverDown
            s.statusLine = cap(message)
            s.problems = []

        case let .statusLoaded(status):
            s.problems = status.problems
            if status.isRunning {
                if s.phase != .running || s.taskID != status.task?.id {
                    let text = status.task?.detail ?? status.task?.text ?? ""
                    s.statusLine = cap(text.isEmpty ? "実行中" : "実行中：\(text)")
                }
                s.phase = .running
                s.taskID = status.task?.id
            } else if !status.ready {
                s.phase = .notReady
                s.statusLine = cap(status.problems.first?.message ?? "指示を受けられません")
            } else {
                switch s.phase {
                case .starting, .finished:
                    // 送ったばかりの指示と、終わった結果の表示は残す
                    break
                case .running:
                    // 結果のイベントを取り逃した。直前の結果があれば出す
                    if let last = status.last {
                        s.phase = .finished
                        s.taskID = last.id
                        s.statusLine = line(for: last)
                    } else {
                        s.phase = .idle
                        s.statusLine = "待機中"
                    }
                case .serverDown, .notReady, .idle:
                    s.phase = .idle
                    s.statusLine = "待機中"
                }
            }

        case let .taskRequested(text):
            s.phase = .starting
            s.statusLine = cap("始めています：\(text)")

        case let .taskAccepted(id):
            // 返事より先に結果のイベントが届いていたら、そちらを残す
            if s.phase == .finished && s.taskID == id {
                break
            }
            s.phase = .running
            s.taskID = id

        case let .taskFailed(message):
            s.phase = s.problems.isEmpty ? .idle : .notReady
            s.statusLine = cap("始められませんでした：\(message)")

        case .stopRequested:
            if s.isBusy {
                s.statusLine = "止めています"
            }

        case let .event(event):
            if case let .result(result) = event {
                s.phase = .finished
                s.taskID = result.id
                s.statusLine = line(for: result)
            } else if let text = line(for: event) {
                s.phase = .running
                if let id = event.taskID {
                    s.taskID = id
                }
                s.statusLine = text
            }
        }
        return s
    }

    /// イベントの1行の表示。表示しないイベントは nil
    public static func line(for event: ServerEvent) -> String? {
        switch event {
        case let .state(_, state, detail):
            let base: String
            switch state {
            case "thinking": base = "考えています"
            case "working": base = "操作しています"
            case "paused": base = "一時停止中"
            case "done": base = "終わりを確かめています"
            case "error": base = "エラー"
            default: base = state
            }
            if let detail, !detail.isEmpty {
                return cap("\(base)：\(detail)")
            }
            return cap(base)
        case let .say(_, text):
            return cap("「\(text)」")
        case let .command(_, line, verdict, error):
            if let error, !error.isEmpty {
                return cap("失敗：\(line)（\(error)）")
            }
            if let verdict, verdict != "allow" {
                return cap("止めた操作：\(line)")
            }
            return cap("実行：\(line)")
        case let .refused(_, line, reason):
            if let reason, !reason.isEmpty {
                return cap("断った操作：\(line)（\(reason)）")
            }
            return cap("断った操作：\(line)")
        case let .pausing(_, line, seconds):
            let wait = seconds.map { "\(formatSeconds($0))秒後に" } ?? "まもなく"
            return cap("\(wait)実行：\(line)（停止できます）")
        case let .result(result):
            return line(for: result)
        case .unknown:
            return nil
        }
    }

    /// 結果の1行の表示
    public static func line(for result: TaskResult) -> String {
        let summary = result.summary.flatMap { $0.isEmpty ? nil : $0 }
        let text: String
        switch result.status ?? "" {
        case "done":
            text = summary.map { "完了：\($0)" } ?? "完了"
        case "asked":
            text = summary.map { "質問：\($0)" } ?? "質問を返して終わりました"
        case "unverified":
            text = summary.map { "完了を確かめられませんでした：\($0)" } ?? "完了を確かめられませんでした"
        case "max_turns":
            text = "ターン数の上限で止まりました"
        case "timeout":
            text = "制限時間で止まりました"
        case "stopped":
            text = "止めました"
        case "error":
            let detail = result.error ?? summary
            text = detail.map { "エラー：\($0)" } ?? "エラーで終わりました"
        default:
            text = summary.map { "終わりました：\($0)" } ?? "終わりました"
        }
        return cap(text)
    }

    /// 改行を空白にし、前後の空白を除き、上限を超えたら「…」で切る
    public static func cap(_ text: String, max: Int = maxLineLength) -> String {
        let oneLine = text
            .replacingOccurrences(of: "\r\n", with: " ")
            .replacingOccurrences(of: "\n", with: " ")
            .replacingOccurrences(of: "\r", with: " ")
            .trimmingCharacters(in: .whitespaces)
        guard oneLine.count > max, max > 1 else { return oneLine }
        return String(oneLine.prefix(max - 1)) + "…"
    }

    /// 3.0 は「3」、2.5 は「2.5」にする
    static func formatSeconds(_ seconds: Double) -> String {
        guard seconds.isFinite, abs(seconds) < 1_000_000 else { return "?" }
        if seconds == seconds.rounded() {
            return String(Int(seconds))
        }
        return String(format: "%.1f", seconds)
    }
}
