import Foundation

/// 「作業中」の表示（画面上部のピルとポインタの横のラベル）の種類
public enum ActivityKind: String, Equatable, Sendable {
    /// 動いている（考え中…、クリック中…）
    case working
    /// 待っている（前の操作の区切りを待機中…、操作が終わるのを待機中…）
    case waiting
    /// 破壊的な操作の前の秒読み（3秒後に⌘Deleteを入力…）
    case countdown
    /// 完了を確かめた
    case done
    /// `done` を書いたが確かめられなかった、または知らない終わり方
    case unverified
    /// エージェントが利用者に尋ねて終わった
    case asked
    /// 利用者が止めた
    case stopped
    /// うまくいかなかった（上限、時間切れ、エラー、送れなかった）
    case failed

    /// 終わったことを知らせる表示。しばらく見せてから畳む
    public var isResult: Bool {
        switch self {
        case .working, .waiting, .countdown: return false
        case .done, .unverified, .asked, .stopped, .failed: return true
        }
    }
}

/// いまの動き。サーバーのイベントから `AgentReducer` が作り、ピルとポインタのラベルの両方が同じものを出す
public struct Activity: Equatable, Sendable {
    public var kind: ActivityKind
    /// ピルの1行目。秒読みでは秒を含まない語幹（「⌘Deleteを入力」）で、表示のときに秒を足す
    public var text: String
    /// ポインタのラベルに出す短い形（「入力中…」「クリック中…」）。引用した文字やキーの名前を含めない
    public var short: String
    /// ピルの2行目（エージェントの一言、結末の要約、失敗の理由、止め方。なければ利用者の指示）
    public var detail: String?
    /// 秒読みの長さ（秒）。秒読みのときだけ使う
    public var seconds: Double?

    /// `short` を省くと、決まった文の短い形（`ActivityPhrase.shortText(for:)`）にする
    public init(kind: ActivityKind, text: String, short: String? = nil, detail: String? = nil, seconds: Double? = nil) {
        self.kind = kind
        self.text = text
        self.short = short ?? ActivityPhrase.shortText(for: text)
        self.detail = detail
        self.seconds = seconds
    }

    public static func working(_ text: String, short: String? = nil, detail: String? = nil) -> Activity {
        Activity(kind: .working, text: text, short: short, detail: detail)
    }

    public static func waiting(_ text: String, short: String? = nil, detail: String? = nil) -> Activity {
        Activity(kind: .waiting, text: text, short: short, detail: detail)
    }

    /// 破壊的な操作の前の秒読み。`stem` はコマンドの語幹（`ActivityPhrase.stem(forCommand:)`）。
    /// 短い形は表示のときに秒から作る（3秒後に実行…）
    public static func countdown(_ stem: String, seconds: Double) -> Activity {
        let safe = seconds.isFinite ? min(max(seconds, 0), 600) : 0
        return Activity(kind: .countdown, text: stem, short: "", detail: ActivityPhrase.Text.stopHint, seconds: safe)
    }

    public static func result(_ kind: ActivityKind, _ text: String, detail: String? = nil) -> Activity {
        Activity(kind: kind, text: text, detail: detail)
    }
}

/// 画面に出す形。ピルの2行と、ポインタのラベルの短い形。どれも表示の桁数に収めてある
/// （`ActivitySchedule.display(now:)`。秒読みの秒は表示する時刻で決める）
public struct ActivityDisplay: Equatable, Sendable {
    public var kind: ActivityKind
    /// ピルの1行目
    public var text: String
    /// ピルの2行目。いつも出す（空のこともある）ので、ピルの高さは変わらない
    public var detail: String
    /// ポインタのラベル
    public var short: String

    public init(kind: ActivityKind, text: String, detail: String = "", short: String) {
        self.kind = kind
        self.text = text
        self.detail = detail
        self.short = short
    }
}
