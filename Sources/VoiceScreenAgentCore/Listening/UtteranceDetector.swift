import Foundation

/// マイクの音量から、発話の始まりと終わりを見つける。
///
/// 無音の間は周りの雑音の大きさを追い、それより十分大きい音が続いたら発話とみなす。時間は、受けた音の長さで数える
/// （届く間隔が乱れても変わらない）。文字にするのは発話の間だけなので、黙っている間はほとんど処理をしない
public struct UtteranceDetector: Sendable {
    public enum Event: Equatable, Sendable {
        case opened
        case closed
    }

    /// 発話とみなすまでに、音が続く長さ（秒）。物音で始めないため
    static let startSeconds = 0.09
    /// 発話の終わりとみなす無音の長さ（秒）。短いと、言いよどみで指示が切れる
    static let silenceSeconds = 0.8
    /// 1つの発話の上限（秒）
    static let maxSeconds = 20.0
    /// これより小さい音は、発話とみなさない（dBFS）
    static let quietestVoice = -45.0
    /// 雑音より、これだけ大きければ発話とみなす（dB）
    static let margin = 12.0

    private var noise = -60.0
    private var isOpen = false
    private var voiced = 0.0
    private var silent = 0.0
    private var length = 0.0
    private var quietest = 0.0

    public init() {}

    /// 長さ `seconds`、音量 `level`（dBFS）の音を1つ受ける
    public mutating func feed(level: Double, seconds: Double) -> Event? {
        let isVoice = level > max(Self.quietestVoice, noise + Self.margin)
        guard isOpen else {
            if !isVoice {
                // 20ミリ秒ごとに 5% ずつ近づく速さ
                noise += (max(level, -90) - noise) * (1 - pow(0.95, seconds / 0.02))
                voiced = 0
                return nil
            }
            voiced += seconds
            guard voiced >= Self.startSeconds else { return nil }
            isOpen = true
            silent = 0
            length = voiced
            quietest = level
            return .opened
        }
        length += seconds
        quietest = min(quietest, level)
        silent = isVoice ? 0 : silent + seconds
        if silent >= Self.silenceSeconds {
            close()
            return .closed
        }
        if length >= Self.maxSeconds {
            // 上限まで途切れない音は、換気扇のような雑音かもしれない。その大きさを、雑音の基準にする
            noise = quietest
            close()
            return .closed
        }
        return nil
    }

    private mutating func close() {
        isOpen = false
        voiced = 0
        silent = 0
        length = 0
    }
}
