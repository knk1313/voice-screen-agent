import Foundation

// ローカルAPI（docs/API.md）の応答の型。知らない項目は読み飛ばし、なくてもよい項目は省略できるようにする。

/// `GET /v1/health`
public struct HealthResponse: Decodable, Equatable, Sendable {
    public let ok: Bool
    public let version: String?
}

/// 指示を受けられない理由（APIキーがない、許可がないなど）
public struct Problem: Decodable, Equatable, Sendable {
    public let code: String
    public let message: String
    public let fix: String?

    public init(code: String, message: String, fix: String? = nil) {
        self.code = code
        self.message = message
        self.fix = fix
    }
}

/// 実行中の指示
public struct RunningTask: Decodable, Equatable, Sendable {
    public let id: String
    public let text: String?
    public let startedAt: String?
    public let detail: String?

    enum CodingKeys: String, CodingKey {
        case id
        case text
        case startedAt = "started_at"
        case detail
    }
}

/// 指示の状態か結果。`GET /v1/tasks/{id}`、`result` のイベント、`/v1/status` の `last` で使う
public struct TaskResult: Decodable, Equatable, Sendable {
    public let id: String
    /// `running` か `finished`
    public let state: String?
    /// `done`、`asked`、`unverified`、`max_turns`、`timeout`、`stopped`、`error`
    public let status: String?
    public let summary: String?
    public let error: String?
    public let turns: Int?
    public let commands: Int?
    public let finishedAt: String?
    /// 次の指示に置き換えられたとき、その指示のID
    public let replacedBy: String?
    /// 止めたのは誰か（`user` か `next`）。サーバーが送らなければ nil。
    ///
    /// 新しい項目なので、`stop_cause` と `stopped_by` のどちらでも読み、形が違えばないものとみなす
    public let stopCause: String?

    public init(id: String, state: String? = "finished", status: String?, summary: String? = nil,
                error: String? = nil, turns: Int? = nil, commands: Int? = nil, finishedAt: String? = nil,
                replacedBy: String? = nil, stopCause: String? = nil) {
        self.id = id
        self.state = state
        self.status = status
        self.summary = summary
        self.error = error
        self.turns = turns
        self.commands = commands
        self.finishedAt = finishedAt
        self.replacedBy = replacedBy
        self.stopCause = stopCause
    }

    /// 利用者が止めた（停止ボタン、Esc、停止の言葉）とサーバーが知らせた
    public var stoppedByUser: Bool {
        guard let cause = stopCause?.lowercased() else { return false }
        return cause == "user"
    }

    enum CodingKeys: String, CodingKey {
        case id
        case state
        case status
        case summary
        case error
        case turns
        case commands
        case finishedAt = "finished_at"
        case replacedBy = "replaced_by"
        case stopCause = "stop_cause"
        case stoppedBy = "stopped_by"
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        id = try c.decode(String.self, forKey: .id)
        state = try c.decodeIfPresent(String.self, forKey: .state)
        status = try c.decodeIfPresent(String.self, forKey: .status)
        summary = try c.decodeIfPresent(String.self, forKey: .summary)
        error = try c.decodeIfPresent(String.self, forKey: .error)
        turns = try c.decodeIfPresent(Int.self, forKey: .turns)
        commands = try c.decodeIfPresent(Int.self, forKey: .commands)
        finishedAt = try c.decodeIfPresent(String.self, forKey: .finishedAt)
        replacedBy = try c.decodeIfPresent(String.self, forKey: .replacedBy)
        let cause = try? c.decodeIfPresent(String.self, forKey: .stopCause)
        let by = try? c.decodeIfPresent(String.self, forKey: .stoppedBy)
        stopCause = cause ?? by
    }
}

/// 順番を待っている次の指示（`/v1/status` の `next`）
public struct QueuedTask: Decodable, Equatable, Sendable {
    public let id: String
    public let text: String?
}

/// `GET /v1/status`
public struct StatusResponse: Decodable, Equatable, Sendable {
    /// `idle` か `running`
    public let state: String
    public let task: RunningTask?
    public let last: TaskResult?
    public let model: String?
    public let mode: String?
    public let live: Bool?
    public let autonomy: String?
    public let ready: Bool
    public let problems: [Problem]
    /// 前の指示が終わるのを待っている次の指示
    public let next: QueuedTask?
    /// 答えを待っている、取り消せない操作の確認（つなぎ直したときに出し直す）
    public let confirm: PendingConfirm?

    /// 実行中か。知らない `state` でも、実行中の指示があれば実行中とみなす（停止ボタンを残すため）
    public var isRunning: Bool {
        state == "running" || (state != "idle" && task != nil)
    }

    enum CodingKeys: String, CodingKey {
        case state, task, last, model, mode, live, autonomy, ready, problems, next, confirm
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        state = try c.decodeIfPresent(String.self, forKey: .state) ?? "idle"
        task = try c.decodeIfPresent(RunningTask.self, forKey: .task)
        last = try c.decodeIfPresent(TaskResult.self, forKey: .last)
        model = try c.decodeIfPresent(String.self, forKey: .model)
        mode = try c.decodeIfPresent(String.self, forKey: .mode)
        live = try c.decodeIfPresent(Bool.self, forKey: .live)
        autonomy = try c.decodeIfPresent(String.self, forKey: .autonomy)
        let problems = try c.decodeIfPresent([Problem].self, forKey: .problems) ?? []
        self.problems = problems
        ready = try c.decodeIfPresent(Bool.self, forKey: .ready) ?? problems.isEmpty
        // 新しい項目なので、形が違っても状態全体は読めるようにする
        next = try? c.decodeIfPresent(QueuedTask.self, forKey: .next)
        confirm = try? c.decodeIfPresent(PendingConfirm.self, forKey: .confirm)
    }
}

/// `/v1/status` の `confirm`。答えを待っている確認
public struct PendingConfirm: Decodable, Equatable, Sendable {
    public let id: Int
    public let line: String
    public let reason: String?
    /// 残りの秒数
    public let seconds: Double?
}

/// `POST /v1/tasks` の本文。
///
/// `if_busy` は送らない（サーバーの既定の `follow` に任せる）。`request_id` は Return の1回ごとに作り、
/// 通信の失敗で送り直すときは同じ値を使う。サーバーは同じ値を1回の指示として扱う。
public struct StartTaskRequest: Encodable, Equatable, Sendable {
    public let text: String
    public let requestID: String
    /// つけっぱなしのマイクが拾った文なら true。指示かどうかを、サーバーが確かめる。ふつうの指示では送らない
    public let heard: Bool?

    public init(text: String, requestID: String, heard: Bool = false) {
        self.text = text
        self.requestID = requestID
        self.heard = heard ? true : nil
    }

    /// 新しい `request_id`（UUID の小文字。英数字と `-` だけで36文字）
    public static func makeRequestID() -> String {
        UUID().uuidString.lowercased()
    }

    enum CodingKeys: String, CodingKey {
        case text
        case requestID = "request_id"
        case heard
    }
}

/// `POST /v1/tasks` を受けたサーバーがしたこと
public enum TaskDisposition: Equatable, Sendable {
    /// すぐ始めた
    case started
    /// 前の指示（`replaces`）が終わりしだい始める
    case queued
    /// 同じ指示がすでにある。新しい指示は作っていない
    case duplicate
    /// 停止の言葉だった。指示にせず止めた
    case stopped
    /// 聞こえた文（`heard`）が、指示ではなかった
    case ignored
    /// 知らない値か、値がない
    case unknown(String)

    public init(rawValue: String) {
        switch rawValue {
        case "started": self = .started
        case "ignored": self = .ignored
        case "queued": self = .queued
        case "duplicate": self = .duplicate
        case "stopped": self = .stopped
        default: self = .unknown(rawValue)
        }
    }
}

/// `POST /v1/tasks` の応答（`wait` が false のとき）。知らない項目は読み飛ばし、形の違う項目はないものとみなす
public struct StartTaskResponse: Decodable, Equatable, Sendable {
    /// 指示のID。停止の言葉で止める指示がなかったときは nil
    public let id: String?
    /// `running`、`queued`、`finished` など
    public let state: String?
    public let disposition: TaskDisposition
    /// `queued` のとき、終わるのを待っている前の指示のID
    public let replaces: String?
    /// `stopped` のとき、止めた指示があったか
    public let stopped: Bool?
    /// `duplicate` で、当たった指示が終わっていたとき（`200` の結果の形）の結末
    public let status: String?
    public let summary: String?
    public let error: String?

    public init(id: String?, state: String? = nil, disposition: TaskDisposition,
                replaces: String? = nil, stopped: Bool? = nil, status: String? = nil,
                summary: String? = nil, error: String? = nil) {
        self.id = id
        self.state = state
        self.disposition = disposition
        self.replaces = replaces
        self.stopped = stopped
        self.status = status
        self.summary = summary
        self.error = error
    }

    enum CodingKeys: String, CodingKey {
        case id, state, disposition, replaces, stopped, status, summary, error
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        id = try? c.decodeIfPresent(String.self, forKey: .id)
        state = try? c.decodeIfPresent(String.self, forKey: .state)
        let raw = try? c.decodeIfPresent(String.self, forKey: .disposition)
        disposition = TaskDisposition(rawValue: raw ?? "")
        replaces = try? c.decodeIfPresent(String.self, forKey: .replaces)
        stopped = try? c.decodeIfPresent(Bool.self, forKey: .stopped)
        status = try? c.decodeIfPresent(String.self, forKey: .status)
        summary = try? c.decodeIfPresent(String.self, forKey: .summary)
        error = try? c.decodeIfPresent(String.self, forKey: .error)
    }
}

/// `POST /v1/confirm` の本文
public struct ConfirmRequest: Encodable, Equatable, Sendable {
    public let id: Int
    public let approve: Bool

    public init(id: Int, approve: Bool) {
        self.id = id
        self.approve = approve
    }
}

/// `POST /v1/confirm`。待っている確認がなければ（時間切れのあとなど）`answered` は false
public struct ConfirmResponse: Decodable, Equatable, Sendable {
    public let answered: Bool

    enum CodingKeys: String, CodingKey {
        case answered
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        answered = (try? c.decodeIfPresent(Bool.self, forKey: .answered)) ?? false
    }
}

/// `POST /v1/prepare`。足りないもの（キー、許可）があって始めなかったときは `preparing` が false
public struct PrepareResponse: Decodable, Equatable, Sendable {
    public let preparing: Bool

    enum CodingKeys: String, CodingKey {
        case preparing
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        preparing = (try? c.decodeIfPresent(Bool.self, forKey: .preparing)) ?? false
    }
}

/// `POST /v1/stop`
public struct StopResponse: Decodable, Equatable, Sendable {
    public let stopped: Bool

    enum CodingKeys: String, CodingKey {
        case stopped
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        stopped = (try? c.decodeIfPresent(Bool.self, forKey: .stopped)) ?? false
    }
}

/// エラーの応答（`{ "error": { "code", "message" } }`）。503 のときは `problems` が付く
public struct APIErrorBody: Decodable, Equatable, Sendable {
    public struct Detail: Decodable, Equatable, Sendable {
        public let code: String?
        public let message: String?
        public let problems: [Problem]?
    }

    public let error: Detail?
    public let problems: [Problem]?

    /// `problems` は `error` の中か外のどちらかにある。両方を見る
    public var allProblems: [Problem] {
        (error?.problems ?? []) + (problems ?? [])
    }
}
