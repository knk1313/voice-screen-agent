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

    public init(id: String, state: String? = "finished", status: String?, summary: String? = nil,
                error: String? = nil, turns: Int? = nil, commands: Int? = nil, finishedAt: String? = nil) {
        self.id = id
        self.state = state
        self.status = status
        self.summary = summary
        self.error = error
        self.turns = turns
        self.commands = commands
        self.finishedAt = finishedAt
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
    }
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

    public var isRunning: Bool { state == "running" }

    enum CodingKeys: String, CodingKey {
        case state, task, last, model, mode, live, autonomy, ready, problems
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
    }
}

/// `POST /v1/tasks` の本文
public struct StartTaskRequest: Encodable, Equatable, Sendable {
    public let text: String
    public let wait: Bool
    /// `reject`、`steer`、`replace`
    public let ifBusy: String

    public init(text: String, wait: Bool = false, ifBusy: String) {
        self.text = text
        self.wait = wait
        self.ifBusy = ifBusy
    }

    enum CodingKeys: String, CodingKey {
        case text
        case wait
        case ifBusy = "if_busy"
    }
}

/// `POST /v1/tasks` の応答（`wait` が false のとき）
public struct StartTaskResponse: Decodable, Equatable, Sendable {
    public let id: String
    public let state: String?
}

/// `POST /v1/stop`
public struct StopResponse: Decodable, Equatable, Sendable {
    public let stopped: Bool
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
