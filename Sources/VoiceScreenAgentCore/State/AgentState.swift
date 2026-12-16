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
    /// 前の指示が区切りで終わるのを待っている（サーバーの `queued`）
    case queued
    /// 実行中
    case running
    /// 直前の指示が終わった
    case finished
}

/// メニューバーのパネルに出す状態
public struct AgentState: Equatable, Sendable {
    public var phase: AgentPhase = .serverDown
    /// パネルの1行の表示
    public var statusLine: String = AgentReducer.Text.serverStarting
    /// 追っている指示のID（実行中、順番待ち、直前に終わったもの）。送って返事を待つ間は nil
    public var taskID: String?
    /// 指示を受けられない理由
    public var problems: [Problem] = []
    /// 停止を押した（停止の言葉を含む）。止めたあとに届く `replaced_by` 付きの結果では、次の指示を追わない。
    /// 利用者が止めると、サーバーは順番待ちの指示も始めずに終えるため
    public var stopPending = false
    /// 「作業中」の表示（画面上部のピルとポインタの横のラベル）に出す、いまの動き。出さないときは nil。
    /// 出す速さ（文ごとに少なくとも0.4秒、結果を見せる時間）は `ActivitySchedule` が決める
    public var activity: Activity?
    /// エージェントの直近の一言（`say`。1行40文字まで）。「作業中」の表示の2行目に出す。指示が変わると消す
    public var said: String?
    /// いまの指示の文（1行）。ピルの2行目に、ほかに出すものがないときに出す。ほかのアプリが送った指示で、
    /// 文がわからなければ nil
    public var instruction: String?

    public init() {}

    /// 実行中か、始めようとしているか、順番を待っているか（停止ボタンを出し、入力欄を閉じる）
    public var isBusy: Bool { phase == .starting || phase == .queued || phase == .running }
}

/// 状態を変えるできごと
public enum AgentAction: Equatable, Sendable {
    case serverStarting
    case serverFailed(String)
    case statusLoaded(StatusResponse)
    /// Return を押した。まだ送っていない
    case taskRequested(String)
    /// `POST /v1/tasks` の返事が来た
    case taskAccepted(StartTaskResponse)
    case taskFailed(String)
    /// 送る前に停止を押したので、送らなかった
    case taskCancelled
    case stopRequested
    case event(ServerEvent)
}

/// 状態の移り変わり。UIに依存しない純粋な関数にして、テストで確かめる
public enum AgentReducer {
    /// 1行の表示の文字数の上限
    public static let maxLineLength = 80

    /// 決まった表示の文
    public enum Text {
        public static let serverStarting = "サーバーを起動しています"
        public static let idle = "待機中"
        public static let queued = "前の指示の区切りを待っています"
        public static let started = "始めました"
        public static let duplicate = "同じ指示なので送り直しません"
        public static let stopped = "停止しました"
        public static let nothingToStop = "実行中の指示はありません"
        public static let stopping = "止めています"
        public static let dropped = "新しい指示に置き換えました"
        public static let handedOver = "次の指示に引き継ぎます"
        public static let cancelled = "送る前に止めました"
        public static let running = "実行中"
    }

    public static func reduce(_ state: AgentState, _ action: AgentAction) -> AgentState {
        var s = reduceLine(state, action)
        // 「作業中」の表示が、状態の区分と食い違わないようにする。動いているのに何も出ていない（結果のまま）なら
        // 「操作中…」を出し、動いていないのに「〜中…」が残っていたら消す（ピルが出たままにならないように）
        if s.isBusy {
            if s.activity == nil || s.activity?.kind.isResult == true {
                s.activity = Activity.working(ActivityPhrase.Text.working, detail: s.said)
            }
        } else if let activity = s.activity, !activity.kind.isResult {
            s.activity = nil
        }
        // ピルの2行目は、ほかに出すもの（一言、止め方、結末）がなければ利用者の指示にする
        if var activity = s.activity, activity.detail == nil, let instruction = s.instruction {
            activity.detail = instruction
            s.activity = activity
        }
        return s
    }

    private static func reduceLine(_ state: AgentState, _ action: AgentAction) -> AgentState {
        var s = state
        switch action {
        case .serverStarting:
            s.phase = .serverDown
            s.statusLine = Text.serverStarting
            s.taskID = nil
            s.problems = []
            s.stopPending = false
            s.activity = nil
            s.said = nil
            s.instruction = nil

        case let .serverFailed(message):
            // 指示の途中でサーバーが終わったら、うまくいかなかったと出す
            s.activity = s.isBusy
                ? Activity.result(.failed, ActivityPhrase.Text.failed, detail: ActivityPhrase.Text.serverExited)
                : nil
            s.phase = .serverDown
            s.statusLine = cap(message)
            s.taskID = nil
            s.problems = []
            s.stopPending = false

        case let .statusLoaded(status):
            s = applyStatus(s, status)

        case let .taskRequested(text):
            // 前の指示のIDは捨てる。返事が来るまで、前の指示の動きと結果では表示を変えない
            s.phase = .starting
            s.taskID = nil
            s.stopPending = false
            s.statusLine = cap("始めています：\(text)")
            s.said = nil
            s.instruction = ActivityPhrase.sanitizedLine(text, max: 200)
            s.activity = Activity.working(ActivityPhrase.Text.sending)

        case let .taskAccepted(response):
            s = applyAccepted(s, response)

        case let .taskFailed(message):
            s.phase = s.problems.isEmpty ? .idle : .notReady
            s.statusLine = cap("始められませんでした：\(message)")
            s.activity = Activity.result(.failed, ActivityPhrase.Text.failed, detail: ActivityPhrase.sanitizedLine(message))

        case .taskCancelled:
            s.phase = s.problems.isEmpty ? .idle : .notReady
            s.stopPending = false
            s.statusLine = Text.cancelled
            s.activity = Activity.result(.stopped, ActivityPhrase.Text.stopped)

        case .stopRequested:
            if s.isBusy {
                s.statusLine = Text.stopping
                s.stopPending = true
                s.activity = Activity.working(ActivityPhrase.Text.stopping)
            }

        case let .event(event):
            s = applyEvent(s, event)
        }
        return s
    }

    // MARK: - 状態の読み直し

    private static func applyStatus(_ state: AgentState, _ status: StatusResponse) -> AgentState {
        var s = state
        s.problems = status.problems
        // 送った指示の返事を待つ間は、表示を変えない（前の指示が実行中と出てしまうため）
        if s.phase == .starting {
            return s
        }
        if status.isRunning {
            if let next = status.next, let mine = s.taskID, next.id == mine {
                // 追っている指示が、前の指示の区切りを待っている
                if s.phase != .queued {
                    s.statusLine = Text.queued
                    s.activity = Activity.waiting(ActivityPhrase.Text.queued)
                }
                s.phase = .queued
                return s
            }
            let runningID = status.task?.id
            if s.phase != .running || s.taskID != runningID {
                let text = status.task?.detail ?? status.task?.text ?? ""
                s.statusLine = cap(text.isEmpty ? Text.running : "実行中：\(text)")
                // `detail` は直近のコマンドの行か「turn 3」などの名前。コマンドとして読めたものだけ文にする
                let detail = status.task?.detail
                let stem = detail.flatMap { ActivityPhrase.stem(forCommand: $0) }
                if let stem, stem != "操作", let detail {
                    s.activity = Activity.working(ActivityPhrase.progressive(stem),
                                                  short: ActivityPhrase.shortPhrase(forCommand: detail))
                } else {
                    s.activity = Activity.working(ActivityPhrase.Text.working)
                }
                if s.taskID != runningID {
                    s.instruction = status.task?.text.flatMap { ActivityPhrase.sanitizedLine($0, max: 200) }
                }
            }
            s.phase = .running
            s.taskID = runningID
        } else if !status.ready {
            s.phase = .notReady
            s.statusLine = cap(status.problems.first?.message ?? "指示を受けられません")
        } else {
            switch s.phase {
            case .starting, .finished:
                // 終わった結果の表示は残す
                break
            case .running, .queued:
                // 結果のイベントを取り逃した。直前の結果があれば出す
                if let last = status.last {
                    s.phase = .finished
                    s.taskID = last.id
                    s.statusLine = line(for: last)
                    s.activity = ActivityPhrase.result(last, said: s.said)
                } else {
                    s.phase = .idle
                    s.taskID = nil
                    s.statusLine = Text.idle
                }
            case .serverDown, .notReady, .idle:
                s.phase = .idle
                s.statusLine = Text.idle
            }
        }
        return s
    }

    // MARK: - 指示の返事

    private static func applyAccepted(_ state: AgentState, _ response: StartTaskResponse) -> AgentState {
        var s = state
        switch response.disposition {
        case .started:
            guard let id = response.id else { return neutral(s, response) }
            // 返事より先に、始まりや結果のイベントが届いていたら、そちらを残す
            if s.taskID == id && (s.phase == .running || s.phase == .finished) {
                return s
            }
            s.phase = .running
            s.taskID = id
            s.activity = Activity.working(ActivityPhrase.Text.preparing)

        case .queued:
            guard let id = response.id else { return neutral(s, response) }
            if s.taskID == id && (s.phase == .running || s.phase == .finished) {
                return s
            }
            s.phase = .queued
            s.taskID = id
            s.statusLine = Text.queued
            s.activity = Activity.waiting(ActivityPhrase.Text.queued)

        case .duplicate:
            s.statusLine = Text.duplicate
            if let id = response.id {
                s.taskID = id
                switch response.state ?? "" {
                case "queued":
                    s.phase = .queued
                    s.activity = Activity.waiting(ActivityPhrase.Text.queued)
                case "finished":
                    s.phase = .finished
                    // 当たった指示が終わっていれば（`200`）、その結末を出す
                    if response.status != nil {
                        let result = TaskResult(id: id, status: response.status, summary: response.summary,
                                                error: response.error)
                        s.statusLine = line(for: result)
                        s.activity = ActivityPhrase.result(result, said: nil)
                    }
                default:
                    s.phase = .running
                    s.activity = Activity.working(ActivityPhrase.Text.working)
                }
            } else {
                s.phase = s.problems.isEmpty ? .idle : .notReady
            }

        case .stopped:
            let stoppedSomething = response.stopped ?? (response.id != nil)
            if stoppedSomething {
                s.phase = .finished
                s.taskID = response.id
                s.statusLine = Text.stopped
                s.activity = Activity.result(.stopped, ActivityPhrase.Text.stopped)
                // 止めた指示の結果に replaced_by が付いていても、順番待ちの指示は始まらない
                s.stopPending = true
            } else {
                s.phase = s.problems.isEmpty ? .idle : .notReady
                s.taskID = nil
                s.statusLine = Text.nothingToStop
            }

        case .unknown:
            return neutral(s, response)
        }
        return s
    }

    /// 知らない返事。IDがあれば、`state` から近い区分を選ぶ（停止ボタンが残る側に倒す）。なければ待機中にする
    private static func neutral(_ state: AgentState, _ response: StartTaskResponse) -> AgentState {
        var s = state
        guard let id = response.id else {
            s.phase = s.problems.isEmpty ? .idle : .notReady
            s.taskID = nil
            s.statusLine = Text.idle
            return s
        }
        s.taskID = id
        switch response.state ?? "" {
        case "queued":
            s.phase = .queued
            s.statusLine = Text.queued
            s.activity = Activity.waiting(ActivityPhrase.Text.queued)
        case "finished":
            s.phase = .finished
        default:
            s.phase = .running
        }
        return s
    }

    // MARK: - イベント

    private static func applyEvent(_ state: AgentState, _ event: ServerEvent) -> AgentState {
        switch event {
        case let .task(id, phase, replaces):
            return applyTaskEvent(state, id: id, phase: phase, replaces: replaces)
        case let .result(result):
            return applyResult(state, result)
        default:
            break
        }
        var s = state
        let text = line(for: event)
        let update = ActivityPhrase.update(for: event)
        if text == nil && update == .keep { return s }
        let id = event.taskID
        switch s.phase {
        case .starting:
            // 返事を待つ間に届くのは、たいてい前の指示の動き
            return s
        case .queued:
            // 前の指示の区切りを待つ間は、待っていると出し続ける
            guard let id, id == s.taskID else { return s }
        case .running:
            if let id, let mine = s.taskID, id != mine { return s }
        case .finished:
            // 終わった指示の、遅れて届いた動き
            if let id, id == s.taskID { return s }
        case .serverDown, .notReady, .idle:
            break
        }
        s.phase = .running
        if let id {
            if s.taskID != id {
                // ほかのアプリが送った指示の動き。その指示の文はわからない
                s.said = nil
                s.instruction = nil
            }
            s.taskID = id
        }
        if let text {
            s.statusLine = text
        }
        // 停止を押したあとは「停止中…」のまま結果を待つ（止まるまでに届く動きで文を戻さない）
        let effective: ActivityPhrase.Update = s.stopPending ? .keep : update
        switch effective {
        case .keep:
            break
        case var .show(activity):
            // 動いている間の文には、エージェントの直近の一言を2行目に添える
            if activity.detail == nil && (activity.kind == .working || activity.kind == .waiting) {
                activity.detail = s.said
            }
            s.activity = activity
        case let .said(line):
            s.said = line
            if var activity = s.activity, activity.kind == .working || activity.kind == .waiting {
                activity.detail = line
                s.activity = activity
            }
        }
        return s
    }

    private static func applyTaskEvent(_ state: AgentState, id: String?, phase: TaskPhase,
                                       replaces: String?) -> AgentState {
        var s = state
        guard let id else { return s }
        let mine = s.taskID
        // 追っている指示が置き換えられる（ほかのアプリが指示を送った）
        let replacesMine = replaces != nil && replaces == mine
        let waitingForReply = s.phase == .starting && mine == nil
        switch phase {
        case .queued:
            guard id == mine || replacesMine || waitingForReply else { return s }
            if id == mine && (s.phase == .running || s.phase == .finished) { return s }
            s.phase = .queued
            s.taskID = id
            s.statusLine = Text.queued
            s.activity = Activity.waiting(ActivityPhrase.Text.queued)

        case .started:
            // 順番を待っている指示とは別の指示が始まった。置き換えか結果を待つ
            if s.phase == .queued && id != mine { return s }
            if s.phase == .running && id == mine { return s }
            let keepLine = s.phase == .starting
            s.phase = .running
            if id != mine {
                s.said = nil
                // 返事を待っている自分の指示でなければ、ほかのアプリの指示
                if !keepLine {
                    s.instruction = nil
                }
            }
            s.taskID = id
            if !keepLine {
                s.statusLine = Text.started
            }
            s.activity = Activity.working(ActivityPhrase.Text.preparing)

        case .duplicate:
            if id == mine || waitingForReply {
                s.statusLine = Text.duplicate
            }

        case .dropped:
            guard id == mine else { return s }
            if let newer = replaces {
                s.phase = .queued
                s.taskID = newer
                s.statusLine = Text.dropped
                s.activity = Activity.waiting(ActivityPhrase.Text.handingOver)
            } else {
                // 置き換えた指示がない。利用者が止めたので、始まらずに終わった
                s = stoppedBeforeStart(s, id: id)
            }

        case .stopped:
            guard id == mine else { return s }
            s = stoppedBeforeStart(s, id: id)

        case .unknown:
            return s
        }
        return s
    }

    /// 順番待ちの指示を、利用者が止めた。結果の行（停止しました）で終える
    private static func stoppedBeforeStart(_ state: AgentState, id: String) -> AgentState {
        var s = state
        s.phase = .finished
        s.taskID = id
        s.statusLine = Text.stopped
        s.stopPending = false
        s.activity = Activity.result(.stopped, ActivityPhrase.Text.stopped)
        return s
    }

    private static func applyResult(_ state: AgentState, _ result: TaskResult) -> AgentState {
        var s = state
        // 利用者が止めたときは、replaced_by が付いていても次の指示は始まらない（順番待ちも止まる）
        let userStopped = result.stoppedByUser || (s.stopPending && isStopped(result.status))
        if let next = result.replacedBy, !userStopped {
            // 置き換えられた指示の結果。追っていた指示なら、次の指示を追う
            if result.id == s.taskID && s.phase != .starting {
                s.phase = .queued
                s.taskID = next
                s.statusLine = Text.handedOver
                s.activity = Activity.waiting(ActivityPhrase.Text.handingOver)
            }
            return s
        }
        // 利用者が止めた、置き換えられていた指示の結果。追っている指示のものでなければ、表示を変えない
        if result.replacedBy != nil && (result.id != s.taskID || s.phase == .starting) {
            return s
        }
        // 実行中や順番待ちの間に届いた、ほかの指示の結果は無視する
        if s.isBusy, let mine = s.taskID, result.id != mine {
            return s
        }
        s.phase = .finished
        s.taskID = result.id
        s.statusLine = line(for: result)
        s.stopPending = false
        s.activity = ActivityPhrase.result(result, said: s.said)
        return s
    }

    /// 止めて終わった結末か
    private static func isStopped(_ status: String?) -> Bool {
        status == "stopped" || status == "cancelled"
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
            // done と error は終わったあとに届く。結末は result の行に任せる
            case "done", "error": return nil
            default: base = Text.running
            }
            if let detail, !detail.isEmpty {
                return cap("\(base)：\(detail)")
            }
            return cap(base)
        case let .say(_, text):
            return cap("「\(text)」")
        case let .acting(_, line):
            // 実行が終わると同じ行の `command` が届く。1行の表示は同じにする
            return cap("実行：\(line)")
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
        case .task, .unknown:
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
        case "stopped", "cancelled":
            text = Text.stopped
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
