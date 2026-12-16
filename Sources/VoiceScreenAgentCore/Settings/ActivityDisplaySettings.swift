import Foundation

/// 「作業中の表示」の設定。サーバーの引数ではないので、保存しても起動し直さない（切り替えるとすぐ反映する）
public struct ActivityDisplaySettings: Equatable, Sendable {
    /// 画面上部の中央（ノッチの位置）に、いまの動きを出す
    public var showsPill = true
    /// ポインタに輪を付け、横にいまの動きを出す
    public var showsCursorLabel = true

    public init(showsPill: Bool = true, showsCursorLabel: Bool = true) {
        self.showsPill = showsPill
        self.showsCursorLabel = showsCursorLabel
    }

    enum Key {
        static let showsPill = "activityShowsPill"
        static let showsCursorLabel = "activityShowsCursorLabel"
    }

    /// 保存した設定を読む。ない項目は既定（どちらもオン）にする
    public static func load(from defaults: UserDefaults) -> ActivityDisplaySettings {
        var s = ActivityDisplaySettings()
        if let value = defaults.object(forKey: Key.showsPill) as? Bool {
            s.showsPill = value
        }
        if let value = defaults.object(forKey: Key.showsCursorLabel) as? Bool {
            s.showsCursorLabel = value
        }
        return s
    }

    public func save(to defaults: UserDefaults) {
        defaults.set(showsPill, forKey: Key.showsPill)
        defaults.set(showsCursorLabel, forKey: Key.showsCursorLabel)
    }
}
