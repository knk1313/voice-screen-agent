import Foundation

/// バイト列を行に分ける。改行は `\n`、`\r\n`、`\r` のどれでもよい。空の行も返す（SSEでは区切りに使うため）。
///
/// `URLSession.AsyncBytes.lines` は空の行を返さないことがあるため、SSEの読み取りではこちらを使う。
/// サーバーのログ（標準エラー）の行分けにも使う。
public struct LineSplitter: Sendable {
    /// 1行の長さの上限（バイト）。超えた分は捨てる
    public let maxLineBytes: Int
    private var buffer: [UInt8] = []
    private var lastWasCR = false

    public init(maxLineBytes: Int = 256 * 1024) {
        self.maxLineBytes = maxLineBytes
    }

    /// 1バイト渡す。行が終わったら、その行（改行を含まない）を返す
    public mutating func push(_ byte: UInt8) -> String? {
        if byte == 0x0A {
            if lastWasCR {
                // \r\n の \n。行は \r のときに返した
                lastWasCR = false
                return nil
            }
            return flush()
        }
        if byte == 0x0D {
            lastWasCR = true
            return flush()
        }
        lastWasCR = false
        if buffer.count < maxLineBytes {
            buffer.append(byte)
        }
        return nil
    }

    /// まとめて渡す。終わった行を順に返す
    public mutating func push(_ data: Data) -> [String] {
        var lines: [String] = []
        for byte in data {
            if let line = push(byte) {
                lines.append(line)
            }
        }
        return lines
    }

    private mutating func flush() -> String {
        let line = String(decoding: buffer, as: UTF8.self)
        buffer.removeAll(keepingCapacity: true)
        return line
    }
}

/// Server-Sent Events の1件
public struct SSEMessage: Equatable, Sendable {
    /// `event:` の値。なければ `message`
    public let event: String
    /// `data:` の行を改行でつないだもの
    public let data: String
    public let id: String?

    public init(event: String, data: String, id: String? = nil) {
        self.event = event
        self.data = data
        self.id = id
    }
}

/// Server-Sent Events の行を読み、空の行でまとまりを1件にする
public struct SSEParser: Sendable {
    private var eventName = ""
    private var dataLines: [String] = []
    private var lastID: String?

    public init() {}

    /// 1行（改行を含まない）を渡す。空の行でまとまりが終わり、`data` があれば1件を返す
    public mutating func feed(line: String) -> SSEMessage? {
        if line.isEmpty {
            return dispatch()
        }
        // コメント行（`: ping`）は読み飛ばす
        if line.hasPrefix(":") {
            return nil
        }
        let field: String
        var value: Substring
        if let colon = line.firstIndex(of: ":") {
            field = String(line[..<colon])
            value = line[line.index(after: colon)...]
            if value.hasPrefix(" ") {
                value = value.dropFirst()
            }
        } else {
            field = line
            value = ""
        }
        switch field {
        case "event": eventName = String(value)
        case "data": dataLines.append(String(value))
        case "id": lastID = String(value)
        default: break
        }
        return nil
    }

    private mutating func dispatch() -> SSEMessage? {
        let name = eventName
        let lines = dataLines
        eventName = ""
        dataLines = []
        guard !lines.isEmpty else { return nil }
        return SSEMessage(event: name.isEmpty ? "message" : name, data: lines.joined(separator: "\n"), id: lastID)
    }
}

/// `task` のイベントの `phase`
public enum TaskPhase: Equatable, Sendable {
    /// 前の指示（`replaces`）が終わるのを待っている
    case queued
    /// 始まった。`replaces` は前の指示（ないこともある）
    case started
    /// 同じ指示が届いた。新しい指示は作っていない
    case duplicate
    /// 始まる前に、次の指示（`replaces`）に置き換えられた。`replaces` がなければ、利用者が止めた
    case dropped
    /// 始まる前に、利用者が止めた（`stopped`、`cancelled`）
    case stopped
    /// 知らない値
    case unknown(String)

    public init(rawValue: String) {
        switch rawValue {
        case "queued": self = .queued
        case "started": self = .started
        case "duplicate": self = .duplicate
        case "dropped": self = .dropped
        case "stopped", "cancelled": self = .stopped
        default: self = .unknown(rawValue)
        }
    }
}

/// `/v1/events` で届くイベント
public enum ServerEvent: Equatable, Sendable {
    /// `thinking`、`working`、`paused`、`done`、`error`
    case state(task: String?, state: String, detail: String?)
    case say(task: String?, text: String)
    /// 判定を通ったコマンドを、いまから実行する（実行が終わると `command` が続く）。古いサーバーは送らない
    case acting(task: String?, line: String)
    case command(task: String?, line: String, verdict: String?, error: String?)
    case refused(task: String?, line: String, reason: String?)
    /// 破壊的な操作の前の待ち
    case pausing(task: String?, line: String, seconds: Double?)
    /// 取り消せない操作の前の確認。`POST /v1/confirm` で `id` に答えるまで、操作は実行しない。
    /// 時間切れは「いいえ」
    case confirm(task: String?, id: Int, line: String, reason: String?, seconds: Double?)
    /// 確認が終わった（答えた、時間切れ、停止）
    case confirmed(task: String?, id: Int, approved: Bool)
    case result(TaskResult)
    /// 指示の順番待ち、始まり、重複、置き換え
    case task(id: String?, phase: TaskPhase, replaces: String?)
    /// 知らない種類のイベント
    case unknown(name: String)

    /// SSEの1件を読む。`data` がJSONとして読めなければ nil
    public static func decode(_ message: SSEMessage) -> ServerEvent? {
        let data = Data(message.data.utf8)
        let decoder = JSONDecoder()
        switch message.event {
        case "state":
            guard let p = try? decoder.decode(StatePayload.self, from: data) else { return nil }
            return .state(task: p.task, state: p.state, detail: p.detail)
        case "say":
            guard let p = try? decoder.decode(SayPayload.self, from: data) else { return nil }
            return .say(task: p.task, text: p.text)
        case "acting":
            guard let p = try? decoder.decode(ActingPayload.self, from: data) else { return nil }
            return .acting(task: p.task, line: p.line)
        case "command":
            guard let p = try? decoder.decode(CommandPayload.self, from: data) else { return nil }
            return .command(task: p.task, line: p.line, verdict: p.verdict, error: p.error)
        case "refused":
            guard let p = try? decoder.decode(RefusedPayload.self, from: data) else { return nil }
            return .refused(task: p.task, line: p.line, reason: p.reason)
        case "pausing":
            guard let p = try? decoder.decode(PausingPayload.self, from: data) else { return nil }
            return .pausing(task: p.task, line: p.line, seconds: p.seconds)
        case "confirm":
            guard let p = try? decoder.decode(ConfirmPayload.self, from: data) else { return nil }
            return .confirm(task: p.task, id: p.id, line: p.line, reason: p.reason, seconds: p.seconds)
        case "confirmed":
            guard let p = try? decoder.decode(ConfirmedPayload.self, from: data) else { return nil }
            return .confirmed(task: p.task, id: p.id, approved: p.approved)
        case "result":
            guard let r = try? decoder.decode(TaskResult.self, from: data) else { return nil }
            return .result(r)
        case "task":
            guard let p = try? decoder.decode(TaskPayload.self, from: data) else { return nil }
            return .task(id: p.task, phase: TaskPhase(rawValue: p.phase ?? ""), replaces: p.replaces)
        default:
            return .unknown(name: message.event)
        }
    }

    /// イベントが属する指示のID
    public var taskID: String? {
        switch self {
        case let .state(task, _, _): return task
        case let .say(task, _): return task
        case let .acting(task, _): return task
        case let .command(task, _, _, _): return task
        case let .refused(task, _, _): return task
        case let .pausing(task, _, _): return task
        case let .confirm(task, _, _, _, _): return task
        case let .confirmed(task, _, _): return task
        case let .result(result): return result.id
        case let .task(id, _, _): return id
        case .unknown: return nil
        }
    }
}

private struct StatePayload: Decodable {
    let task: String?
    let state: String
    let detail: String?
}

private struct SayPayload: Decodable {
    let task: String?
    let text: String
}

private struct ActingPayload: Decodable {
    let task: String?
    let line: String
}

private struct CommandPayload: Decodable {
    let task: String?
    let line: String
    let verdict: String?
    let error: String?
}

private struct RefusedPayload: Decodable {
    let task: String?
    let line: String
    let reason: String?
}

private struct PausingPayload: Decodable {
    let task: String?
    let line: String
    let seconds: Double?
}

private struct ConfirmPayload: Decodable {
    let task: String?
    let id: Int
    let line: String
    let reason: String?
    let seconds: Double?
}

private struct ConfirmedPayload: Decodable {
    let task: String?
    let id: Int
    let approved: Bool
}

private struct TaskPayload: Decodable {
    let task: String?
    let phase: String?
    let replaces: String?
}
