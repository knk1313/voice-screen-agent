import Foundation

/// 確認なしで進むか（auto）、危ない操作の前に確かめるか（ask）
public enum Autonomy: String, Equatable, Sendable, CaseIterable {
    case auto
    case ask
}

/// 秘密ではない設定。`UserDefaults`に保存する。APIキーはここに入れない（キーチェーンに置く）。
///
/// 値の範囲は `vsa serve` のコマンドライン引数の範囲に合わせる。範囲外の値は `validated()` で範囲に収める。
public struct AppSettings: Equatable, Sendable {
    public static let defaultModel = "anthropic:claude-haiku-5-5"
    public static let defaultPort = 47821
    public static let defaultMaxTurns = 30
    public static let defaultMaxSeconds = 300
    public static let defaultAutoPauseSeconds = 3

    public static let maxTurnsRange: ClosedRange<Int> = 1...200
    public static let maxSecondsRange: ClosedRange<Int> = 10...3600
    public static let autoPauseRange: ClosedRange<Int> = 0...60
    public static let portRange: ClosedRange<Int> = 1024...65535

    /// プランナーに使えるモデルの提供元（crates/models の `provider` が作れるもの）。
    ///
    /// `fake` はテスト用で、アプリはいつも `--live` を付けるためサーバーが起動を断る。`structured` と `local` は
    /// 判定役の指定で、プランナーには使えない。`groq` は文字起こしにだけ使える
    public static let knownVendors = ["anthropic", "openai", "openrouter", "ollama", "lmstudio", "openai-compatible"]

    /// `vendor:model` の形のモデルの指定
    public var model: String = AppSettings.defaultModel
    public var autonomy: Autonomy = .auto
    /// 1つの指示で、モデルに尋ねる回数の上限
    public var maxTurns: Int = AppSettings.defaultMaxTurns
    /// 1つの指示の制限時間（秒）
    public var maxSeconds: Int = AppSettings.defaultMaxSeconds
    /// 破壊的な操作の前に待つ秒数（auto のとき）。0 で待たない
    public var autoPauseSeconds: Int = AppSettings.defaultAutoPauseSeconds
    /// 文字入力がうまくいった直後のターンだけ、モデルに考えさせない
    public var quickTurns: Bool = false
    /// ローカルAPIのポート
    public var port: Int = AppSettings.defaultPort

    public init() {}

    /// 範囲外の数を範囲の端に寄せ、空のモデルを既定に戻した設定
    public func validated() -> AppSettings {
        var s = self
        let trimmed = model.trimmingCharacters(in: .whitespacesAndNewlines)
        s.model = trimmed.isEmpty ? AppSettings.defaultModel : trimmed
        s.maxTurns = Self.clamp(maxTurns, Self.maxTurnsRange)
        s.maxSeconds = Self.clamp(maxSeconds, Self.maxSecondsRange)
        s.autoPauseSeconds = Self.clamp(autoPauseSeconds, Self.autoPauseRange)
        s.port = Self.clamp(port, Self.portRange)
        return s
    }

    /// モデルの指定がおかしければ、その理由。正しければ nil
    public static func modelProblem(_ spec: String) -> String? {
        let trimmed = spec.trimmingCharacters(in: .whitespacesAndNewlines)
        guard let colon = trimmed.firstIndex(of: ":") else {
            return "「提供元:モデル名」の形で書いてください（例：\(defaultModel)）"
        }
        let vendor = trimmed[..<colon].lowercased()
        let name = trimmed[trimmed.index(after: colon)...].trimmingCharacters(in: .whitespaces)
        guard knownVendors.contains(vendor) else {
            return "この提供元は使えません：\(vendor)（使えるもの：\(knownVendors.joined(separator: "、"))）"
        }
        if name.isEmpty {
            return "モデル名がありません（例：\(vendor):モデル名）"
        }
        return nil
    }

    private static func clamp(_ value: Int, _ range: ClosedRange<Int>) -> Int {
        min(max(value, range.lowerBound), range.upperBound)
    }

    // MARK: - 保存

    enum Key {
        static let model = "model"
        static let autonomy = "autonomy"
        static let maxTurns = "maxTurns"
        static let maxSeconds = "maxSeconds"
        static let autoPauseSeconds = "autoPauseSeconds"
        static let quickTurns = "quickTurns"
        static let port = "port"
    }

    /// 保存した設定を読む。ない項目と読めない項目は既定値にする
    public static func load(from defaults: UserDefaults) -> AppSettings {
        var s = AppSettings()
        if let model = defaults.string(forKey: Key.model) {
            s.model = model
        }
        if let raw = defaults.string(forKey: Key.autonomy), let autonomy = Autonomy(rawValue: raw) {
            s.autonomy = autonomy
        }
        if let value = defaults.object(forKey: Key.maxTurns) as? Int {
            s.maxTurns = value
        }
        if let value = defaults.object(forKey: Key.maxSeconds) as? Int {
            s.maxSeconds = value
        }
        if let value = defaults.object(forKey: Key.autoPauseSeconds) as? Int {
            s.autoPauseSeconds = value
        }
        if let value = defaults.object(forKey: Key.quickTurns) as? Bool {
            s.quickTurns = value
        }
        if let value = defaults.object(forKey: Key.port) as? Int {
            s.port = value
        }
        return s.validated()
    }

    /// 範囲に収めてから保存する
    public func save(to defaults: UserDefaults) {
        let s = validated()
        defaults.set(s.model, forKey: Key.model)
        defaults.set(s.autonomy.rawValue, forKey: Key.autonomy)
        defaults.set(s.maxTurns, forKey: Key.maxTurns)
        defaults.set(s.maxSeconds, forKey: Key.maxSeconds)
        defaults.set(s.autoPauseSeconds, forKey: Key.autoPauseSeconds)
        defaults.set(s.quickTurns, forKey: Key.quickTurns)
        defaults.set(s.port, forKey: Key.port)
    }
}
