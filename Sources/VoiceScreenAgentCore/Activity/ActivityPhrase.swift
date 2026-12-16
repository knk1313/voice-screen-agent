import CoreGraphics
import Foundation

/// 「作業中」の表示の文を、サーバーのイベントから作る。UIに依存しない純粋な関数にして、テストで確かめる。
///
/// 文の形は1つにそろえる。
/// - 動いている間：コマンドの語幹に「中…」を付ける（考え中…、クリック中…、「こんにちは」と入力中…、⌘Tを入力中…、
///   Safariを起動中…、example.comを読み込み中…、前の操作の区切りを待機中…）
/// - 破壊的な操作の前の待ち：「N秒後に」＋語幹＋「…」（3秒後に⌘Deleteを入力…）
/// - 終わったとき：完了、停止しました、うまくいきませんでした、など（中…を付けない）
///
/// キーは Apple の書き方にする（修飾キーは ⌃⌥⇧⌘ の順の記号、ほかは Return、Esc、Tab、↑ など）。
/// 入力する文字は20文字まで、モデルが書いた文（say、要約、理由）は1行40文字までにする
public enum ActivityPhrase {
    /// 入力する文字として見せる最大の文字数（「…」を含む）
    public static let maxTypedCharacters = 20
    /// アプリ名・ホスト名・フォルダ名の最大の文字数
    public static let maxNameCharacters = 24
    /// 添える文（エージェントの一言、要約、理由）の最大の文字数
    public static let maxDetailCharacters = 40
    /// ピルの文を置ける幅（ポイント）。ピルの決まった幅400から、左右の余白14ずつ、印14、印のあとのすき間9を引いた幅
    public static let pillTextWidth: CGFloat = 400 - 14 * 2 - 14 - 9
    /// 主な文（13ポイントの太字）の1桁の幅の見積もり。全角1文字（2桁）は13ポイントだが、英字の太字の平均に合わせて
    /// 多めに見る
    public static let pillMainColumnWidth: CGFloat = 7.5
    /// 添える文（11ポイント）の1桁の幅の見積もり（多めに見る）
    public static let pillSecondaryColumnWidth: CGFloat = 6.5
    /// 主な文と添える文のすき間（ポイント）
    public static let pillSecondaryGap: CGFloat = 8
    /// 主な文の表示の桁数（全角を2、半角を1と数える）。主な文が先に幅を取り、添える文は残りに入れる
    public static let pillMainColumns = 30
    /// 添える文の桁数の上限（残りの幅がもっとあっても、長くしすぎない）
    public static let pillSecondaryMaxColumns = 40
    /// 添える文を出すのに要る最小の桁数。これより残りが少なければ添える文は出さない
    public static let pillSecondaryMinColumns = 6

    /// 主な文の桁数が `mainColumns` のときに、添える文に使える桁数。残りの幅から決め、少なすぎれば0にする
    public static func pillSecondaryColumns(afterMain mainColumns: Int) -> Int {
        let used = CGFloat(max(0, mainColumns)) * pillMainColumnWidth + pillSecondaryGap
        let left = ((pillTextWidth - used) / pillSecondaryColumnWidth).rounded(.down)
        guard left.isFinite, left >= CGFloat(pillSecondaryMinColumns) else { return 0 }
        return min(Int(left), pillSecondaryMaxColumns)
    }
    /// ポインタのラベルの表示の桁数（12ポイント）。短い形はどれもこれに収まる
    public static let labelColumns = 18

    /// 決まった文
    public enum Text {
        public static let sending = "指示を送信中…"
        public static let preparing = "準備中…"
        public static let thinking = "考え中…"
        public static let working = "操作中…"
        public static let queued = "前の操作の区切りを待機中…"
        public static let handingOver = "次の指示に切り替え中…"
        public static let stopping = "停止中…"
        public static let userBusy = "操作が終わるのを待機中…"
        public static let confirming = "確認を待機中…"
        public static let paused = "一時停止中…"
        public static let skipped = "操作を見送り、考え直し中…"
        public static let failedStep = "うまくいかず、考え直し中…"
        public static let done = "完了"
        public static let unverified = "完了（未確認）"
        public static let asked = "質問があります"
        public static let stopped = "停止しました"
        public static let failed = "うまくいきませんでした"
        public static let finished = "終わりました"
        /// 秒読みのあとに添える文。アプリはサーバーを `--stop-key esc` で起動する
        public static let stopHint = "Escで止められます"
        public static let maxTurns = "ターン数の上限に達しました"
        public static let timeout = "制限時間を過ぎました"
        public static let serverExited = "サーバーが終了しました"
    }

    // MARK: - 文の形

    /// 動いている間の文（語幹＋「中…」）
    public static func progressive(_ stem: String) -> String {
        stem + "中…"
    }

    /// 秒読みの文。残りが0秒になったら「まもなく」にする
    public static func countdown(_ stem: String, remaining: Int) -> String {
        remaining > 0 ? "\(remaining)秒後に\(stem)…" : "まもなく\(stem)…"
    }

    /// 秒読みの短い形（ポインタのラベル）
    public static func shortCountdown(remaining: Int) -> String {
        remaining > 0 ? "\(remaining)秒後に実行…" : "まもなく実行…"
    }

    /// 決まった文の短い形（ポインタのラベル）。決まった文でなければ、ラベルの桁数に収めた同じ文
    public static func shortText(for text: String) -> String {
        switch text {
        case Text.sending: return "送信中…"
        case Text.queued, Text.userBusy, Text.confirming: return "待機中…"
        case Text.handingOver: return "切り替え中…"
        case Text.skipped, Text.failedStep: return "考え直し中…"
        case Text.failed: return "失敗しました"
        default: return fit(text, columns: labelColumns)
        }
    }

    // MARK: - イベント

    /// イベントが「作業中」の表示に与える変化
    public enum Update: Equatable, Sendable {
        /// 変えない
        case keep
        /// この表示にする
        case show(Activity)
        /// エージェントの一言（添える文に出す）
        case said(String)
    }

    /// 動きのイベント（`state`、`say`、`acting`、`command`、`refused`、`pausing`）からの変化。
    /// 指示の始まりと終わり（`task`、`result`）は `AgentReducer` が扱う
    public static func update(for event: ServerEvent) -> Update {
        switch event {
        case let .state(_, state, detail):
            switch state {
            case "thinking":
                return .show(.working(Text.thinking))
            case "paused":
                let reason = (detail ?? "").lowercased()
                if reason.hasPrefix("confirm") {
                    return .show(.waiting(Text.confirming))
                }
                if reason.hasPrefix("interrupted") {
                    return .show(.waiting(Text.userBusy))
                }
                return .show(.waiting(Text.paused))
            default:
                // working は、続く acting が具体的な文を出す。done と error は結果に任せる
                return .keep
            }

        case let .say(_, text):
            guard let line = sanitizedLine(text) else { return .keep }
            return .said(line)

        case let .acting(_, line):
            guard let base = Self.stem(forCommand: line) else { return .keep }
            return .show(.working(progressive(base), short: shortPhrase(forCommand: line)))

        case let .command(_, line, verdict, error):
            if let error, !error.isEmpty {
                // 利用者が止めたときは、すぐに結果が届く。考え直すとは出さない
                let lower = error.lowercased()
                if lower.contains("stopped") || lower.contains("interrupt") {
                    return .keep
                }
                return .show(.working(Text.failedStep))
            }
            if let verdict, verdict != "allow" {
                return .show(.working(Text.skipped))
            }
            guard let base = Self.stem(forCommand: line) else { return .keep }
            return .show(.working(progressive(base), short: shortPhrase(forCommand: line)))

        case let .refused(_, _, reason):
            if let reason, reason.lowercased().contains("superseded") {
                return .show(.waiting(Text.handingOver))
            }
            return .show(.working(Text.skipped))

        case let .pausing(_, line, seconds):
            let base = Self.stem(forCommand: line) ?? "操作"
            return .show(.countdown(base, seconds: seconds ?? 3))

        case .result, .task, .unknown:
            return .keep
        }
    }

    /// 終わった指示の表示。`said` はエージェントの直近の一言（質問で終わったときに出す）
    public static func result(_ result: TaskResult, said: String?) -> Activity {
        let summary = sanitizedLine(result.summary)
        switch result.status ?? "" {
        case "done":
            return .result(.done, Text.done, detail: summary)
        case "asked":
            return .result(.asked, Text.asked, detail: said ?? summary)
        case "unverified":
            return .result(.unverified, Text.unverified, detail: summary)
        case "stopped", "cancelled":
            return .result(.stopped, Text.stopped)
        case "max_turns":
            return .result(.failed, Text.failed, detail: Text.maxTurns)
        case "timeout":
            return .result(.failed, Text.failed, detail: Text.timeout)
        case "error":
            return .result(.failed, Text.failed, detail: sanitizedLine(result.error) ?? summary)
        default:
            return .result(.unverified, Text.finished, detail: summary)
        }
    }

    // MARK: - コマンドの語幹

    /// コマンドの1行（`acting`、`command`、`pausing` の `line`。正規の形）から、語幹を作る。
    /// 表示を変えないコマンド（say、note、task）と空の行は nil
    public static func stem(forCommand line: String) -> String? {
        var tokens = tokenize(line)
        // ガイドのインクの接頭辞（`ink circle …`）
        if tokens.count > 1, tokens.first?.word?.lowercased() == "ink" {
            tokens.removeFirst()
        }
        guard let first = tokens.first?.word?.lowercased() else { return nil }
        let args = Array(tokens.dropFirst())
        switch first {
        case "move", "hover":
            return "ポインタを移動"
        case "click":
            return clickStem(args)
        case "rightclick":
            return "右クリック"
        case "double", "doubleclick":
            return "ダブルクリック"
        case "drag":
            return "ドラッグ"
        case "scroll":
            return scrollStem(args)
        case "type", "write":
            return typeStem(args)
        case "press", "key", "hotkey":
            return pressStem(args)
        case "hold":
            return holdStem(args)
        case "release":
            return releaseStem(args)
        case "wait", "sleep":
            return "待機"
        case "open":
            return openStem(args)
        case "focus":
            return "項目を選択"
        case "inspect":
            return "画面を詳しく確認"
        case "done", "finish":
            return "完了を確認"
        case "point":
            return "場所を案内"
        case "circle", "arrow", "highlight":
            return "印を表示"
        case "clear":
            return "印を消去"
        case "say", "note", "task":
            return nil
        default:
            return "操作"
        }
    }

    /// ポインタのラベルに出す、コマンドの短い形（引用した文字、キーの名前、アプリ名を含めない）
    public static func shortPhrase(forCommand line: String) -> String {
        progressive(shortStem(forCommand: line) ?? "操作")
    }

    /// 短い形の語幹。表示を変えないコマンドは nil
    public static func shortStem(forCommand line: String) -> String? {
        var tokens = tokenize(line)
        if tokens.count > 1, tokens.first?.word?.lowercased() == "ink" {
            tokens.removeFirst()
        }
        guard let first = tokens.first?.word?.lowercased() else { return nil }
        let args = Array(tokens.dropFirst())
        switch first {
        case "move", "hover": return "移動"
        case "click":
            switch clickStem(args) {
            case "右クリック": return "右クリック"
            case "ダブルクリック", "トリプルクリック": return "ダブルクリック"
            default: return "クリック"
            }
        case "rightclick": return "右クリック"
        case "double", "doubleclick": return "ダブルクリック"
        case "drag": return "ドラッグ"
        case "scroll": return "スクロール"
        case "type", "write": return "入力"
        case "press", "key", "hotkey":
            return args.first?.word?.hasPrefix("#") == true ? "クリック" : "キー入力"
        case "hold": return "押下"
        case "release": return "解放"
        case "wait", "sleep": return "待機"
        case "open":
            let stem = openStem(args)
            if stem.hasSuffix("を読み込み") { return "読み込み" }
            if stem.hasSuffix("フォルダを表示") { return "表示" }
            return "起動"
        case "focus": return "選択"
        case "inspect": return "確認"
        case "done", "finish": return "完了を確認"
        case "point": return "案内"
        case "circle", "arrow", "highlight": return "表示"
        case "clear": return "消去"
        case "say", "note", "task": return nil
        default: return "操作"
        }
    }

    private static func clickStem(_ args: [Token]) -> String {
        var button = "left"
        var count = 1
        for token in args {
            guard let word = token.word?.lowercased() else { continue }
            if word.hasPrefix("#") {
                return "クリック"
            }
            if word == "right" || word == "middle" {
                button = word
            } else if word.hasPrefix("x"), let n = Int(word.dropFirst()) {
                count = n
            }
        }
        switch button {
        case "right": return "右クリック"
        case "middle": return "中央ボタンでクリック"
        default:
            switch count {
            case 2: return "ダブルクリック"
            case 3: return "トリプルクリック"
            default: return "クリック"
            }
        }
    }

    private static func scrollStem(_ args: [Token]) -> String {
        let numbers = args.compactMap { $0.word.flatMap { Int($0) } }
        guard numbers.count >= 4 else { return "スクロール" }
        let dx = numbers[2]
        let dy = numbers[3]
        if dy != 0, abs(dy) >= abs(dx) {
            return dy > 0 ? "下にスクロール" : "上にスクロール"
        }
        if dx != 0 {
            return dx > 0 ? "右にスクロール" : "左にスクロール"
        }
        return "スクロール"
    }

    private static func typeStem(_ args: [Token]) -> String {
        guard let text = args.compactMap({ $0.quoted }).first else { return "文字を入力" }
        let shown = typedText(text)
        return shown.isEmpty ? "文字を入力" : "「\(shown)」と入力"
    }

    private static func pressStem(_ args: [Token]) -> String {
        guard let spec = args.first?.word else { return "キーを入力" }
        if spec.hasPrefix("#") {
            return "クリック"
        }
        guard let combo = keyCombo(spec) else { return "キーを入力" }
        return "\(combo)を入力"
    }

    private static func holdStem(_ args: [Token]) -> String {
        guard let spec = args.first?.word else { return "キーを押下" }
        if spec.lowercased() == "mouse" {
            return "マウスボタンを押下"
        }
        guard let combo = keyCombo(spec) else { return "キーを押下" }
        return "\(combo)を押下"
    }

    private static func releaseStem(_ args: [Token]) -> String {
        guard let spec = args.first?.word else { return "押していた入力を解放" }
        switch spec.lowercased() {
        case "mouse": return "マウスボタンを解放"
        case "all": return "押していた入力を解放"
        default:
            guard let combo = keyCombo(spec) else { return "押していた入力を解放" }
            return "\(combo)を解放"
        }
    }

    private static func openStem(_ args: [Token]) -> String {
        let quoted = args.compactMap({ $0.quoted }).first
        let raw = quoted ?? args.compactMap({ $0.word }).joined(separator: " ")
        let name = visibleText(raw).trimmingCharacters(in: .whitespaces)
        guard !name.isEmpty else { return "アプリを起動" }
        let lower = name.lowercased()
        if lower.hasPrefix("http://") || lower.hasPrefix("https://") {
            return "\(truncate(host(ofURL: name), max: maxNameCharacters))を読み込み"
        }
        if name.hasPrefix("/") || name.hasPrefix("~") {
            let last = name.split(separator: "/").last.map(String.init) ?? ""
            let folder = last.isEmpty ? name : last
            return "「\(truncate(folder, max: maxNameCharacters))」フォルダを表示"
        }
        return "\(truncate(name, max: maxNameCharacters))を起動"
    }

    /// URL のホスト（先頭の `www.` を除く）。読めなければスキームを除いた文字
    static func host(ofURL url: String) -> String {
        var host = URLComponents(string: url)?.host ?? ""
        if host.isEmpty {
            let afterScheme = url.components(separatedBy: "://").dropFirst().joined(separator: "://")
            host = String(afterScheme.prefix { $0 != "/" && $0 != "?" && $0 != "#" })
        }
        if host.lowercased().hasPrefix("www."), host.count > 4 {
            host = String(host.dropFirst(4))
        }
        return host.isEmpty ? url : host
    }

    // MARK: - キー

    /// 修飾キーの並び（Apple のメニューと同じ順）
    private static let modifierOrder: [(name: String, symbol: String)] = [
        ("fn", "fn"), ("control", "⌃"), ("option", "⌥"), ("shift", "⇧"), ("cmd", "⌘"),
    ]

    /// キーの組み合わせ（`cmd+shift+t`）を Apple の書き方（`⇧⌘T`）にする。読めなければ nil
    public static func keyCombo(_ spec: String) -> String? {
        let parts = splitCombo(spec)
        guard !parts.isEmpty else { return nil }
        var modifiers = Set<String>()
        var keys: [String] = []
        for part in parts {
            if let modifier = modifierName(part) {
                modifiers.insert(modifier)
            } else {
                keys.append(keyName(part))
            }
        }
        var symbols = modifierOrder.filter { modifiers.contains($0.name) }.map { $0.symbol }.joined()
        // fn は記号がないので、続くキーと空白で分ける（fn F11、fn ⌘F）
        if symbols.hasPrefix("fn"), symbols.count > 2 || !keys.isEmpty {
            symbols = "fn " + String(symbols.dropFirst(2))
        }
        let rest = keys.joined(separator: "+")
        let combo = symbols + rest
        return combo.isEmpty ? nil : combo
    }

    /// `+` で区切る。`+` のキー自体（`cmd++`、`+`）も1つのキーとして残す
    static func splitCombo(_ spec: String) -> [String] {
        let trimmed = spec.trimmingCharacters(in: .whitespaces)
        if trimmed.isEmpty { return [] }
        if trimmed == "+" { return ["+"] }
        if trimmed.hasSuffix("++") {
            let head = String(trimmed.dropLast(2))
            return head.split(separator: "+").map(String.init) + ["+"]
        }
        return trimmed.split(separator: "+").map(String.init)
    }

    /// 修飾キーの正規の名前。修飾キーでなければ nil（`right` の付いた名前と別名も読む）
    static func modifierName(_ raw: String) -> String? {
        switch raw.lowercased() {
        case "cmd", "command", "rightcmd", "rightcommand", "⌘", "meta", "super": return "cmd"
        case "shift", "rightshift", "⇧": return "shift"
        case "option", "opt", "alt", "rightoption", "rightalt", "⌥": return "option"
        case "control", "ctrl", "rightcontrol", "rightctrl", "⌃": return "control"
        case "fn", "globe": return "fn"
        default: return nil
        }
    }

    /// 修飾キー以外のキーの表示名
    public static func keyName(_ raw: String) -> String {
        let lower = raw.lowercased()
        switch lower {
        case "return", "enter": return "Return"
        case "tab": return "Tab"
        case "space", "spacebar": return "Space"
        case "delete", "backspace": return "Delete"
        case "forwarddelete": return "Forward Delete"
        case "escape", "esc": return "Esc"
        case "up": return "↑"
        case "down": return "↓"
        case "left": return "←"
        case "right": return "→"
        case "home": return "Home"
        case "end": return "End"
        case "pageup": return "Page Up"
        case "pagedown": return "Page Down"
        default:
            if lower.count >= 2, lower.count <= 3, lower.hasPrefix("f"), let n = Int(lower.dropFirst()), (1...20).contains(n) {
                return "F\(n)"
            }
            let shown = visibleText(raw)
            if shown.count == 1 {
                return shown.uppercased()
            }
            return truncate(shown, max: 12)
        }
    }

    // MARK: - 文字

    /// 入力する文字の見せ方。改行は ↩、タブは ⇥ にし（どちらもキーとして押される）、見えない文字を除き、20文字までにする
    public static func typedText(_ text: String) -> String {
        var out = ""
        for ch in text {
            switch ch {
            case "\n", "\r", "\r\n", "\u{2028}", "\u{2029}":
                out.append("↩")
            case "\t":
                out.append("⇥")
            default:
                if isVisible(ch) {
                    out.append(ch)
                }
            }
        }
        return truncate(out, max: maxTypedCharacters)
    }

    /// モデルが書いた文（say、要約、理由）を1行にする。見えない文字とサーバーが置き換えた `\u{…}` を除き、
    /// 空白をまとめ、`max` 文字までにする。空なら nil
    public static func sanitizedLine(_ text: String?, max: Int = maxDetailCharacters) -> String? {
        guard let text else { return nil }
        let unescaped = text.replacingOccurrences(of: #"\\u\{[0-9A-Fa-f]{1,6}\}"#, with: "",
                                                  options: .regularExpression)
        var out = ""
        var lastWasSpace = true
        for ch in unescaped {
            if ch.isWhitespace || ch.isNewline {
                if !lastWasSpace {
                    out.append(" ")
                    lastWasSpace = true
                }
                continue
            }
            guard isVisible(ch) else { continue }
            out.append(ch)
            lastWasSpace = false
        }
        let trimmed = out.trimmingCharacters(in: .whitespaces)
        guard !trimmed.isEmpty else { return nil }
        return truncate(trimmed, max: max)
    }

    /// 見えない文字（制御文字と書式文字）を除いた文字
    static func visibleText(_ text: String) -> String {
        String(text.filter { isVisible($0) })
    }

    /// 制御文字（Cc）と書式文字（Cf。双方向の制御など）を含まない文字か
    static func isVisible(_ ch: Character) -> Bool {
        ch.unicodeScalars.allSatisfy { scalar in
            switch scalar.properties.generalCategory {
            case .control, .format: return false
            default: return true
            }
        }
    }

    /// 表示の桁数。全角（かな、漢字、全角の記号、⌘ や ↩ などの記号、…）を2、半角を1と数える
    public static func columns(of text: String) -> Int {
        text.reduce(0) { $0 + columns(of: $1) }
    }

    /// 1文字の表示の桁数
    public static func columns(of ch: Character) -> Int {
        guard let scalar = ch.unicodeScalars.first else { return 0 }
        let v = scalar.value
        let wide: [ClosedRange<UInt32>] = [
            0x1100...0x115F, 0x2026...0x2026, 0x2190...0x23FF, 0x25A0...0x27BF, 0x2E80...0x303E,
            0x3040...0xA4CF, 0xAC00...0xD7A3, 0xF900...0xFAFF, 0xFE30...0xFE4F, 0xFF00...0xFF60,
            0xFFE0...0xFFE6, 0x1F300...0x1FAFF, 0x20000...0x3FFFD,
        ]
        return wide.contains { $0.contains(v) } ? 2 : 1
    }

    /// 表示の桁数が `columns` を超えたら、末尾を「…」（2桁）にして `columns` 桁以内にする
    public static func fit(_ text: String, columns budget: Int) -> String {
        guard columns(of: text) > budget else { return text }
        guard budget >= 2 else { return "" }
        var out = ""
        var used = 0
        for ch in text {
            let w = columns(of: ch)
            if used + w > budget - 2 { break }
            out.append(ch)
            used += w
        }
        return out + "…"
    }

    /// `max` 文字を超えたら、末尾を「…」にして `max` 文字にする
    public static func truncate(_ text: String, max: Int) -> String {
        guard max > 1, text.count > max else { return text }
        return String(text.prefix(max - 1)) + "…"
    }

    // MARK: - 字句

    /// コマンドの1行の語。二重引用符で囲んだ文字は、エスケープ（\\ \" \n \r \t）を戻して1つの語にする
    enum Token: Equatable {
        case word(String)
        case quoted(String)

        var word: String? {
            if case let .word(w) = self { return w }
            return nil
        }

        var quoted: String? {
            if case let .quoted(q) = self { return q }
            return nil
        }
    }

    static func tokenize(_ line: String) -> [Token] {
        var tokens: [Token] = []
        var chars = Array(line)
        // 行頭の箇条書きの記号やバッククォートは読み飛ばす（断られた行はモデルが書いたままのため）
        while let c = chars.first, c == "-" || c == "*" || c == "`" || c == "•" {
            chars.removeFirst()
        }
        var i = 0
        while i < chars.count {
            let c = chars[i]
            if c.isWhitespace {
                i += 1
                continue
            }
            if c == "\"" || c == "“" || c == "”" {
                var text = ""
                i += 1
                while i < chars.count {
                    let d = chars[i]
                    if d == "\\", i + 1 < chars.count {
                        let e = chars[i + 1]
                        // サーバーが見えない文字を置き換えた `\u{…}` は、文字ごと除く
                        if e == "u", i + 2 < chars.count, chars[i + 2] == "{" {
                            var j = i + 3
                            while j < chars.count, chars[j] != "}", chars[j] != "\"" {
                                j += 1
                            }
                            i = j < chars.count && chars[j] == "}" ? j + 1 : j
                            continue
                        }
                        switch e {
                        case "n": text.append("\n")
                        case "r": text.append("\r")
                        case "t": text.append("\t")
                        default: text.append(e)
                        }
                        i += 2
                        continue
                    }
                    if d == "\"" || d == "”" || d == "“" {
                        i += 1
                        break
                    }
                    text.append(d)
                    i += 1
                }
                tokens.append(.quoted(text))
                continue
            }
            var word = ""
            while i < chars.count, !chars[i].isWhitespace, chars[i] != "\"" {
                word.append(chars[i])
                i += 1
            }
            tokens.append(.word(word))
        }
        return tokens
    }
}
