import Foundation

/// 文の終わり方から、発話が終わったとみなす無音の長さ（秒）を決める。
///
/// 言い切った文は早く終わらせ、動き出しを速くする。途中の文は、言いよどみで切らないように長く待つ。
/// 早く切りすぎても、続きは次の指示として順に実行される
public enum UtteranceEnding {
    /// まだ続きそうな文、文字になっていない音
    public static let unfinished = 1.0
    /// 「〜して」「〜を開いて」。「〜を開いて、…」と続くこともある
    static let request = 0.7
    /// 「〜してください」「〜お願い」のように言い切った文
    static let complete = 0.5
    /// 「止めて」など。待たせない
    static let stop = 0.35

    private static let stops = [
        "止めて", "とめて", "やめて", "ストップ", "停止", "中止", "キャンセル", "stop", "ちょっと待って", "待って",
    ]
    private static let completes = [
        "ください", "下さい", "お願い", "お願いします", "おねがい", "おねがいします", "くれる", "もらえる", "ほしい", "欲しい",
        "please",
    ]
    /// 「て」で終わるが、たいてい続きがあるもの
    private static let continues = ["について", "にとって", "によって", "に対して", "として", "そして", "なくて", "って"]

    /// 上の終わり方に見えるが、頼む文
    private static let asks = [
        "送って", "やって", "持って", "行って", "戻って", "言って", "使って", "切って", "取って", "撮って", "貼って", "打って",
        "作って", "買って", "直して", "を落として", "を出して",
    ]

    public static func silence(after text: String) -> Double {
        let said = text.trimmingCharacters(in: .whitespacesAndNewlines.union(.punctuationCharacters))
            .lowercased()
        if stops.contains(said) { return stop }
        if completes.contains(where: said.hasSuffix) { return complete }
        if asks.contains(where: said.hasSuffix) { return request }
        if continues.contains(where: said.hasSuffix) { return unfinished }
        // 「して」「開いて」「閉じて」「読んで」。1文字だけの「て」は、文字になる途中かもしれない
        if said.count >= 3, said.hasSuffix("て") || said.hasSuffix("んで") { return request }
        return unfinished
    }
}
