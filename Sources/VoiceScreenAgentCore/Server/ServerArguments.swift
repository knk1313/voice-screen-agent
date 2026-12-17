import Foundation

/// `vsa serve` に渡すコマンドライン引数を組み立てる
public enum ServerArguments {
    /// 設定から引数の配列を作る（実行ファイルのパスは含まない）。
    ///
    /// - `--keys-stdin`：APIキーは標準入力の1行で渡す。サーバーは標準入力が閉じたら終わる（アプリより長生きしない）
    /// - `--protect-pid`：このアプリには入力を送らせない
    /// - `--stop-key esc`：実行中は Esc 1回で止まる
    public static func build(settings: AppSettings, protectPID: Int32, rotateToken: Bool = false) -> [String] {
        let s = settings.validated()
        var args = [
            "serve",
            "--live",
            "--keys-stdin",
            "--protect-pid", String(protectPID),
            "--port", String(s.port),
            "--provider", s.model,
            "--autonomy", s.autonomy.rawValue,
            "--max-turns", String(s.maxTurns),
            "--max-seconds", String(s.maxSeconds),
            "--auto-pause", String(s.autoPauseSeconds),
            "--stop-key", "esc",
        ]
        if s.quickTurns {
            args.append("--quick-turns")
        }
        if rotateToken {
            args.append("--rotate-token")
        }
        return args
    }
}
