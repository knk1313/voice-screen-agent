import Foundation

/// 「聞きっぱなしモード」の設定。サーバーの引数ではないので、変えても起動し直さない
public struct ListeningSettings: Equatable, Sendable {
    public static let idleMinutesChoices = [5, 15, 30, 60]

    /// 指示がないまま、この時間（分）がたったらマイクを切る
    public var idleMinutes = 5

    public init(idleMinutes: Int = 5) {
        self.idleMinutes = idleMinutes
    }

    enum Key {
        static let idleMinutes = "listeningIdleMinutes"
    }

    public static func load(from defaults: UserDefaults) -> ListeningSettings {
        var s = ListeningSettings()
        if let value = defaults.object(forKey: Key.idleMinutes) as? Int, idleMinutesChoices.contains(value) {
            s.idleMinutes = value
        }
        return s
    }

    public func save(to defaults: UserDefaults) {
        defaults.set(idleMinutes, forKey: Key.idleMinutes)
    }
}

/// 指示がないまま時間がたったかを数える。聞き流した会話は数えない（部屋で話しているだけなら、マイクは切れる）
public struct IdleLimit: Equatable, Sendable {
    private var last: TimeInterval

    public init(now: TimeInterval) {
        last = now
    }

    /// 指示を受けたか、エージェントが動いている
    public mutating func touch(now: TimeInterval) {
        last = max(last, now)
    }

    public func isOver(now: TimeInterval, minutes: Int) -> Bool {
        now - last >= Double(minutes) * 60
    }
}

/// ほかのアプリがマイクを使っているかを見る。通話や音声入力の言葉を、エージェントへの指示と取り違えないため、
/// その間に聞こえたことは捨てる
public struct MicrophoneUsage: Equatable, Sendable {
    private var lastUse: TimeInterval?

    public init() {}

    /// ほかのアプリがいまマイクを使っているか（確かめられなければ、使っているとみなす）を受ける
    public mutating func update(inUse: Bool, now: TimeInterval) {
        if inUse {
            lastUse = now
        }
    }

    /// `start` に始まった発話の間に、ほかのアプリがマイクを使っていたか
    public func overlapped(utteranceStartedAt start: TimeInterval) -> Bool {
        guard let lastUse else { return false }
        return lastUse >= start
    }

    /// 「Hey Siri」を待つためにマイクを開き続ける macOS のプロセスか。数えると、ずっと聞けなくなる
    public static func isAlwaysListening(bundleID: String) -> Bool {
        let id = bundleID.lowercased()
        return id.hasPrefix("com.apple.")
            && ["corespeech", "siri", "assistant", "voicetrigger"].contains { id.contains($0) }
    }
}

/// 聞こえた文を、サーバーがどう扱ったか
public enum HeardOutcome: Equatable, Sendable {
    case accepted
    /// 指示ではないとみなした
    case ignored
    case stopped
    case failed(String)

    public init(_ response: StartTaskResponse) {
        switch response.disposition {
        case .ignored: self = response.error.map(HeardOutcome.failed) ?? .ignored
        // 止めるものがないときの「やめて」は、たいてい会話である
        case .stopped: self = response.stopped == true ? .stopped : .ignored
        case .started, .queued, .duplicate, .unknown: self = .accepted
        }
    }
}

/// 「聞きっぱなしモード」の状態
public enum ListeningPhase: Equatable, Sendable {
    case off
    case preparing
    case listening
    /// 話している。途中までの文（まだなければ空）
    case hearing(String)
    /// 聞こえた文と、その扱い（しばらく出す）
    case heard(String, HeardOutcome)
    /// ほかのアプリがマイクを使っている
    case paused(String)
    case failed(String)

    public var isOn: Bool {
        switch self {
        case .off, .failed: return false
        case .preparing, .listening, .hearing, .heard, .paused: return true
        }
    }

    /// 画面に出す1行。`off` は nil
    public var line: String? {
        switch self {
        case .off: return nil
        case .preparing: return "聞く準備をしています"
        case .listening: return "聞いています"
        case let .hearing(text): return text.isEmpty ? "聞いています…" : Self.tail(text)
        case let .heard(text, outcome):
            switch outcome {
            case .accepted: return "実行：\(Self.head(text))"
            case .ignored: return "聞き流しました：\(Self.head(text))"
            case .stopped: return "止めました"
            case let .failed(message): return "受け取れませんでした：\(Self.head(message))"
            }
        case let .paused(app): return "\(app)がマイクを使っている間は聞きません"
        case let .failed(message): return message
        }
    }

    private static let maxLength = 40

    private static func head(_ text: String) -> String {
        text.count <= maxLength ? text : String(text.prefix(maxLength - 1)) + "…"
    }

    /// 話している途中は、いま言ったところを見せる
    private static func tail(_ text: String) -> String {
        text.count <= maxLength ? text : "…" + String(text.suffix(maxLength - 1))
    }
}
