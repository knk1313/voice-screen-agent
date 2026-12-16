import Foundation

/// 「作業中の表示」の設定。サーバーの引数ではないので、保存しても起動し直さない（切り替えるとすぐ反映する）
public struct ActivityDisplaySettings: Equatable, Sendable {
    /// ポインタに輪を付け、横にいまの動きを出す
    public var showsCursorLabel = true

    public init(showsCursorLabel: Bool = true) {
        self.showsCursorLabel = showsCursorLabel
    }

    enum Key {
        static let showsCursorLabel = "activityShowsCursorLabel"
    }

    /// 保存した設定を読む。ない項目は既定（オン）にする。以前の画面上部の表示の設定（`activityShowsPill`）は読まない
    public static func load(from defaults: UserDefaults) -> ActivityDisplaySettings {
        var s = ActivityDisplaySettings()
        if let value = defaults.object(forKey: Key.showsCursorLabel) as? Bool {
            s.showsCursorLabel = value
        }
        return s
    }

    public func save(to defaults: UserDefaults) {
        defaults.set(showsCursorLabel, forKey: Key.showsCursorLabel)
    }
}
