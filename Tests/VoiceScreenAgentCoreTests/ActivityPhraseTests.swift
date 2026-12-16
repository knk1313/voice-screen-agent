import Foundation
import Testing
@testable import VoiceScreenAgentCore

/// 「作業中」の表示の文のテスト（コマンド、キー、入力する文字、モデルが書いた文、イベント、結果）
struct ActivityPhraseTests {
    private func phrase(_ line: String) -> String? {
        ActivityPhrase.stem(forCommand: line).map { ActivityPhrase.progressive($0) }
    }

    @Test func ポインタのコマンドは動きを名前にする() {
        #expect(phrase("move 10 20") == "ポインタを移動中…")
        #expect(phrase("click 640 80 left") == "クリック中…")
        #expect(phrase("click 640 80 left x2") == "ダブルクリック中…")
        #expect(phrase("click 640 80 left x3") == "トリプルクリック中…")
        #expect(phrase("click 640 80 right") == "右クリック中…")
        #expect(phrase("click 640 80 middle") == "中央ボタンでクリック中…")
        #expect(phrase("double 1 2") == "ダブルクリック中…")
        #expect(phrase("drag 1 2 3 4") == "ドラッグ中…")
        #expect(phrase("press #12") == "クリック中…")
        #expect(phrase("click #12") == "クリック中…")
        #expect(phrase("focus #3") == "項目を選択中…")
    }

    @Test func スクロールは向きを言う() {
        #expect(phrase("scroll 640 400 0 120") == "下にスクロール中…")
        #expect(phrase("scroll 640 400 0 -120") == "上にスクロール中…")
        #expect(phrase("scroll 640 400 200 10") == "右にスクロール中…")
        #expect(phrase("scroll 640 400 -200 0") == "左にスクロール中…")
        #expect(phrase("scroll 640 400 0 0") == "スクロール中…")
        #expect(phrase("scroll") == "スクロール中…")
    }

    @Test func 入力する文字はかぎかっこで囲み20文字までにする() {
        #expect(phrase(#"type "こんにちは""#) == "「こんにちは」と入力中…")
        #expect(phrase(#"type #4 "hello""#) == "「hello」と入力中…")
        #expect(phrase(#"type "a\nb""#) == "「a↩b」と入力中…")
        #expect(phrase(#"type "say \"hi\"""#) == #"「say "hi"」と入力中…"#)
        #expect(phrase(#"type "a\tb\\c""#) == #"「a⇥b\c」と入力中…"#)
        #expect(phrase(#"type """#) == "文字を入力中…")
        let long = String(repeating: "あ", count: 50)
        let shown = ActivityPhrase.typedText(long)
        #expect(shown.count == ActivityPhrase.maxTypedCharacters)
        #expect(shown.hasSuffix("…"))
        #expect(phrase("type \"\(long)\"") == "「\(shown)」と入力中…")
        // ちょうど20文字なら切らない
        let twenty = String(repeating: "x", count: 20)
        #expect(ActivityPhrase.typedText(twenty) == twenty)
    }

    @Test func サーバーが置き換えた見えない文字は入力の表示から除く() {
        #expect(phrase(#"type "a\u{1b}b""#) == "「ab」と入力中…")
        #expect(ActivityPhrase.typedText("a\u{202E}b\u{7}c") == "abc")
    }

    @Test func キーは記号とAppleの名前で書く() {
        #expect(phrase("press cmd+t") == "⌘Tを入力中…")
        #expect(phrase("press cmd+shift+t") == "⇧⌘Tを入力中…")
        #expect(phrase("press shift+cmd+t") == "⇧⌘Tを入力中…")
        #expect(phrase("press control+option+shift+cmd+q") == "⌃⌥⇧⌘Qを入力中…")
        #expect(phrase("press return") == "Returnを入力中…")
        #expect(phrase("press escape") == "Escを入力中…")
        #expect(phrase("press tab") == "Tabを入力中…")
        #expect(phrase("press shift+tab") == "⇧Tabを入力中…")
        #expect(phrase("press cmd+delete") == "⌘Deleteを入力中…")
        #expect(phrase("press forwarddelete") == "Forward Deleteを入力中…")
        #expect(phrase("press cmd+space") == "⌘Spaceを入力中…")
        #expect(phrase("press up") == "↑を入力中…")
        #expect(phrase("press down") == "↓を入力中…")
        #expect(phrase("press left") == "←を入力中…")
        #expect(phrase("press right") == "→を入力中…")
        #expect(phrase("press pageup") == "Page Upを入力中…")
        #expect(phrase("press f5") == "F5を入力中…")
        #expect(phrase("press fn+f11") == "fn F11を入力中…")
        #expect(ActivityPhrase.keyCombo("fn+cmd+f") == "fn ⌘F")
        #expect(ActivityPhrase.keyCombo("fn") == "fn")
        #expect(phrase("press cmd+[") == "⌘[を入力中…")
        #expect(phrase("press cmd++") == "⌘+を入力中…")
        #expect(phrase("press rightcmd+a") == "⌘Aを入力中…")
        #expect(phrase("press cmd") == "⌘を入力中…")
    }

    @Test func モデルが書いた別名のキーも読む() {
        #expect(ActivityPhrase.keyCombo("ctrl+alt+Enter") == "⌃⌥Return")
        #expect(ActivityPhrase.keyCombo("command+backspace") == "⌘Delete")
        #expect(ActivityPhrase.keyCombo("esc") == "Esc")
        #expect(ActivityPhrase.keyCombo("") == nil)
        #expect(phrase("hotkey cmd+l") == "⌘Lを入力中…")
    }

    @Test func 押したままと離すこと() {
        #expect(phrase("hold shift") == "⇧を押下中…")
        #expect(phrase("hold mouse left") == "マウスボタンを押下中…")
        #expect(phrase("release shift") == "⇧を解放中…")
        #expect(phrase("release mouse") == "マウスボタンを解放中…")
        #expect(phrase("release all") == "押していた入力を解放中…")
    }

    @Test func 開くものはアプリとURLとフォルダで言い分ける() {
        #expect(phrase(#"open "Google Chrome""#) == "Google Chromeを起動中…")
        #expect(phrase(#"open "https://www.example.com/path?q=1""#) == "example.comを読み込み中…")
        #expect(phrase(#"open "https://calendar.google.com/calendar/render?action=TEMPLATE""#)
            == "calendar.google.comを読み込み中…")
        #expect(phrase(#"open "~/Documents""#) == "「Documents」フォルダを表示中…")
        #expect(phrase(#"open "/Applications/""#) == "「Applications」フォルダを表示中…")
        #expect(phrase(#"open """#) == "アプリを起動中…")
        let long = String(repeating: "A", count: 60)
        let opened = phrase("open \"\(long)\"") ?? ""
        #expect(opened.hasPrefix(String(repeating: "A", count: ActivityPhrase.maxNameCharacters - 1) + "…"))
    }

    @Test func そのほかのコマンド() {
        #expect(phrase("wait 500") == "待機中…")
        #expect(phrase("inspect 0 0 100 100") == "画面を詳しく確認中…")
        #expect(phrase(#"done "予定を登録しました""#) == "完了を確認中…")
        #expect(phrase(#"point 10 20 "ここ""#) == "場所を案内中…")
        #expect(phrase("point #3") == "場所を案内中…")
        #expect(phrase("circle 1 2 3") == "印を表示中…")
        #expect(phrase("ink arrow 1 2 3 4") == "印を表示中…")
        #expect(phrase("highlight 1 2 3 4") == "印を表示中…")
        #expect(phrase("clear") == "印を消去中…")
        #expect(phrase("frobnicate 1") == "操作中…")
        // 表示を変えないコマンド
        #expect(ActivityPhrase.stem(forCommand: #"say "hi""#) == nil)
        #expect(ActivityPhrase.stem(forCommand: #"note "x""#) == nil)
        #expect(ActivityPhrase.stem(forCommand: "task done 2") == nil)
        #expect(ActivityPhrase.stem(forCommand: "   ") == nil)
    }

    @Test func どの文も中で終わる() {
        let lines = [
            "move 1 2", "click 1 2 left", "double 1 2", "drag 1 2 3 4", "scroll 1 2 0 5", #"type "x""#,
            "press cmd+t", "hold shift", "release all", "wait 10", #"open "Safari""#, "press #1",
            #"type #1 "x""#, "focus #1", "inspect 1 2 3 4", #"done "x""#, #"point 1 2"#, "circle 1 2 3", "clear",
        ]
        for line in lines {
            let p = phrase(line) ?? ""
            #expect(p.hasSuffix("中…"), "\(line) -> \(p)")
            #expect(!p.contains("  "))
        }
        let fixed = [
            ActivityPhrase.Text.sending, ActivityPhrase.Text.preparing, ActivityPhrase.Text.thinking,
            ActivityPhrase.Text.working, ActivityPhrase.Text.queued, ActivityPhrase.Text.handingOver,
            ActivityPhrase.Text.stopping, ActivityPhrase.Text.userBusy, ActivityPhrase.Text.confirming,
            ActivityPhrase.Text.paused, ActivityPhrase.Text.skipped, ActivityPhrase.Text.failedStep,
        ]
        for text in fixed {
            #expect(text.hasSuffix("中…"), "\(text)")
        }
    }

    @Test func 秒読みの文() {
        #expect(ActivityPhrase.countdown("⌘Deleteを入力", remaining: 3) == "3秒後に⌘Deleteを入力…")
        #expect(ActivityPhrase.countdown("⌘Deleteを入力", remaining: 0) == "まもなく⌘Deleteを入力…")
    }

    @Test func モデルが書いた文は1行にして40文字までにする() {
        #expect(ActivityPhrase.sanitizedLine("  カレンダーを\n開きます\t ") == "カレンダーを 開きます")
        #expect(ActivityPhrase.sanitizedLine("a\u{1b}b\u{202E}c") == "abc")
        #expect(ActivityPhrase.sanitizedLine(#"見えない\u{1b}文字\u{202e}"#) == "見えない文字")
        #expect(ActivityPhrase.sanitizedLine("   ") == nil)
        #expect(ActivityPhrase.sanitizedLine(nil) == nil)
        let long = String(repeating: "い", count: 100)
        let capped = ActivityPhrase.sanitizedLine(long) ?? ""
        #expect(capped.count == ActivityPhrase.maxDetailCharacters)
        #expect(capped.hasSuffix("…"))
    }

    @Test func URLのホスト() {
        #expect(ActivityPhrase.host(ofURL: "https://www.example.com/a") == "example.com")
        #expect(ActivityPhrase.host(ofURL: "http://localhost:3000/x") == "localhost")
        #expect(ActivityPhrase.host(ofURL: "https://www./") == "www.")
    }

    // MARK: - イベント

    @Test func 動きのイベントからの変化() {
        typealias U = ActivityPhrase.Update
        #expect(ActivityPhrase.update(for: .state(task: "t", state: "thinking", detail: "turn 1"))
            == U.show(.working("考え中…")))
        #expect(ActivityPhrase.update(for: .state(task: "t", state: "working", detail: "turn 1")) == U.keep)
        #expect(ActivityPhrase.update(for: .state(task: "t", state: "done", detail: nil)) == U.keep)
        #expect(ActivityPhrase.update(for: .state(task: "t", state: "paused", detail: "interrupted: waiting for you to finish"))
            == U.show(.waiting("操作が終わるのを待機中…")))
        #expect(ActivityPhrase.update(for: .state(task: "t", state: "paused", detail: "confirm: press return"))
            == U.show(.waiting("確認を待機中…")))
        #expect(ActivityPhrase.update(for: .acting(task: "t", line: "press cmd+t"))
            == U.show(.working("⌘Tを入力中…", short: "キー入力中…")))
        #expect(ActivityPhrase.update(for: .acting(task: "t", line: #"type "こんにちは""#))
            == U.show(.working("「こんにちは」と入力中…", short: "入力中…")))
        #expect(ActivityPhrase.update(for: .acting(task: "t", line: #"say "x""#)) == U.keep)
        #expect(ActivityPhrase.update(for: .command(task: "t", line: "click 1 2 left", verdict: "allow", error: nil))
            == U.show(.working("クリック中…")))
        #expect(ActivityPhrase.update(for: .command(task: "t", line: #"done "x""#, verdict: "allow", error: nil))
            == U.show(.working("完了を確認中…")))
        #expect(ActivityPhrase.update(for: .command(task: "t", line: "click 1 2 left", verdict: "deny", error: nil))
            == U.show(.working("操作を見送り、考え直し中…")))
        #expect(ActivityPhrase.update(for: .command(task: "t", line: "click #9", verdict: "allow", error: "stale target"))
            == U.show(.working("うまくいかず、考え直し中…")))
        #expect(ActivityPhrase.update(for: .command(task: "t", line: "click 1 2 left", verdict: "allow", error: "stopped"))
            == U.keep)
        #expect(ActivityPhrase.update(for: .refused(task: "t", line: "press cmd+tab", reason: "background mode"))
            == U.show(.working("操作を見送り、考え直し中…")))
        #expect(ActivityPhrase.update(for: .refused(task: "t", line: "click 1 2", reason: "not run: superseded"))
            == U.show(.waiting("次の指示に切り替え中…")))
        #expect(ActivityPhrase.update(for: .say(task: "t", text: "  開きます\n")) == U.said("開きます"))
        #expect(ActivityPhrase.update(for: .say(task: "t", text: "\u{7}")) == U.keep)
        #expect(ActivityPhrase.update(for: .unknown(name: "x")) == U.keep)
    }

    @Test func 破壊的な操作の前の待ちは秒読みにする() {
        let update = ActivityPhrase.update(for: .pausing(task: "t", line: "press cmd+delete", seconds: 3))
        #expect(update == .show(.countdown("⌘Deleteを入力", seconds: 3)))
        let countdown = Activity.countdown("⌘Deleteを入力", seconds: 3)
        #expect(countdown.kind == .countdown)
        #expect(countdown.detail == "Escで止められます")
        #expect(countdown.seconds == 3)
        let typed = ActivityPhrase.update(for: .pausing(task: "t", line: #"type "送信\n""#, seconds: nil))
        #expect(typed == .show(.countdown("「送信↩」と入力", seconds: 3)))
        #expect(Activity.countdown("x", seconds: .infinity).seconds == 0)
        #expect(Activity.countdown("x", seconds: -1).seconds == 0)
    }

    @Test func 結果の文() {
        func r(_ status: String?, summary: String? = nil, error: String? = nil) -> TaskResult {
            TaskResult(id: "t_1", status: status, summary: summary, error: error)
        }
        #expect(ActivityPhrase.result(r("done", summary: "予定を登録しました"), said: nil)
            == .result(.done, "完了", detail: "予定を登録しました"))
        #expect(ActivityPhrase.result(r("done"), said: nil) == .result(.done, "完了"))
        #expect(ActivityPhrase.result(r("asked", summary: "s"), said: "どの予定ですか？")
            == .result(.asked, "質問があります", detail: "どの予定ですか？"))
        #expect(ActivityPhrase.result(r("asked", summary: "s"), said: nil) == .result(.asked, "質問があります", detail: "s"))
        #expect(ActivityPhrase.result(r("unverified", summary: "s"), said: nil)
            == .result(.unverified, "完了（未確認）", detail: "s"))
        #expect(ActivityPhrase.result(r("stopped"), said: "x") == .result(.stopped, "停止しました"))
        #expect(ActivityPhrase.result(r("cancelled"), said: nil) == .result(.stopped, "停止しました"))
        #expect(ActivityPhrase.result(r("max_turns"), said: nil)
            == .result(.failed, "うまくいきませんでした", detail: "ターン数の上限に達しました"))
        #expect(ActivityPhrase.result(r("timeout"), said: nil)
            == .result(.failed, "うまくいきませんでした", detail: "制限時間を過ぎました"))
        #expect(ActivityPhrase.result(r("error", error: "no\nkey"), said: nil)
            == .result(.failed, "うまくいきませんでした", detail: "no key"))
        #expect(ActivityPhrase.result(r(nil), said: nil) == .result(.unverified, "終わりました"))
    }

    @Test func 新しいイベントactingを読む() {
        let event = ServerEvent.decode(SSEMessage(event: "acting", data: #"{"task":"t_4","line":"click 1 2 left"}"#))
        #expect(event == .acting(task: "t_4", line: "click 1 2 left"))
        #expect(event?.taskID == "t_4")
        #expect(ServerEvent.decode(SSEMessage(event: "acting", data: "{}")) == nil)
        #expect(AgentReducer.line(for: .acting(task: nil, line: "press cmd+t")) == "実行：press cmd+t")
    }

    // MARK: - 表示の桁数と短い形

    @Test func 全角は2桁で半角は1桁と数える() {
        #expect(ActivityPhrase.columns(of: "abc") == 3)
        #expect(ActivityPhrase.columns(of: "考え中") == 6)
        #expect(ActivityPhrase.columns(of: "「a」") == 5)
        #expect(ActivityPhrase.columns(of: "ＡＢ") == 4)
        #expect(ActivityPhrase.columns(of: "ｱｲ") == 2)
        #expect(ActivityPhrase.columns(of: "⌘T") == 3)
        #expect(ActivityPhrase.columns(of: "…") == 2)
        #expect(ActivityPhrase.columns(of: "") == 0)
    }

    @Test func 桁数を超えたら末尾を三点にして収める() {
        #expect(ActivityPhrase.fit("考え中…", columns: 18) == "考え中…")
        // ちょうど収まるものは切らない
        #expect(ActivityPhrase.fit("あいうえお", columns: 10) == "あいうえお")
        #expect(ActivityPhrase.fit("あいうえおか", columns: 10) == "あいうえ…")
        #expect(ActivityPhrase.fit("abcdefghijk", columns: 10) == "abcdefgh…")
        // 全角が残りの桁に入らなければ、その手前で切る
        #expect(ActivityPhrase.fit("abcあいう", columns: 8) == "abcあ…")
        #expect(ActivityPhrase.fit("abcdefghi", columns: 7) == "abcde…")
        #expect(ActivityPhrase.fit("あいう", columns: 1) == "")
        let long = String(repeating: "長", count: 100)
        let fitted = ActivityPhrase.fit(long, columns: ActivityPhrase.pillPrimaryColumns)
        #expect(ActivityPhrase.columns(of: fitted) <= ActivityPhrase.pillPrimaryColumns)
        #expect(fitted.hasSuffix("…"))
    }

    @Test func ラベルの短い形は引用した文字とキーの名前を含めない() {
        func short(_ line: String) -> String { ActivityPhrase.shortPhrase(forCommand: line) }
        #expect(short(#"type "こんにちは、今日はいい天気ですね""#) == "入力中…")
        #expect(short(#"type #3 "x""#) == "入力中…")
        #expect(short("press cmd+shift+t") == "キー入力中…")
        #expect(short("press #12") == "クリック中…")
        #expect(short("click 1 2 left") == "クリック中…")
        #expect(short("click 1 2 left x2") == "ダブルクリック中…")
        #expect(short("click 1 2 right") == "右クリック中…")
        #expect(short("click 1 2 middle") == "クリック中…")
        #expect(short("double 1 2") == "ダブルクリック中…")
        #expect(short("move 1 2") == "移動中…")
        #expect(short("drag 1 2 3 4") == "ドラッグ中…")
        #expect(short("scroll 1 2 0 50") == "スクロール中…")
        #expect(short("hold shift") == "押下中…")
        #expect(short("release all") == "解放中…")
        #expect(short("wait 300") == "待機中…")
        #expect(short(#"open "Google Chrome""#) == "起動中…")
        #expect(short(#"open "https://example.com""#) == "読み込み中…")
        #expect(short(#"open "~/Documents""#) == "表示中…")
        #expect(short("focus #2") == "選択中…")
        #expect(short("inspect 1 2 3 4") == "確認中…")
        #expect(short(#"done "x""#) == "完了を確認中…")
        #expect(short("frobnicate") == "操作中…")
        #expect(ActivityPhrase.shortStem(forCommand: #"say "x""#) == nil)
        #expect(ActivityPhrase.shortCountdown(remaining: 3) == "3秒後に実行…")
        #expect(ActivityPhrase.shortCountdown(remaining: 0) == "まもなく実行…")
    }

    @Test func 決まった文の短い形() {
        #expect(Activity.working(ActivityPhrase.Text.thinking).short == "考え中…")
        #expect(Activity.working(ActivityPhrase.Text.sending).short == "送信中…")
        #expect(Activity.waiting(ActivityPhrase.Text.queued).short == "待機中…")
        #expect(Activity.waiting(ActivityPhrase.Text.userBusy).short == "待機中…")
        #expect(Activity.waiting(ActivityPhrase.Text.handingOver).short == "切り替え中…")
        #expect(Activity.working(ActivityPhrase.Text.skipped).short == "考え直し中…")
        #expect(Activity.result(.failed, ActivityPhrase.Text.failed).short == "失敗しました")
        #expect(Activity.result(.done, ActivityPhrase.Text.done).short == "完了")
    }

    @Test func どの短い形もラベルの桁数に収まる() {
        let lines = [
            "move 1 2", "click 1 2 left x2", "click 1 2 right", "double 1 2", "drag 1 2 3 4", "scroll 1 2 0 5",
            #"type "とても長い文字をここに入力する""#, "press control+option+shift+cmd+forwarddelete", "hold shift",
            "release all", "wait 10", #"open "A Very Long Application Name Indeed""#, #"open "https://example.com""#,
            "press #1", "focus #1", "inspect 1 2 3 4", #"done "x""#, "point 1 2", "circle 1 2 3", "clear", "unknownverb",
        ]
        for line in lines {
            let short = ActivityPhrase.shortPhrase(forCommand: line)
            #expect(ActivityPhrase.columns(of: short) <= ActivityPhrase.labelColumns, "\(line) -> \(short)")
            #expect(short.hasSuffix("中…"))
        }
        let fixed = [
            ActivityPhrase.Text.sending, ActivityPhrase.Text.preparing, ActivityPhrase.Text.thinking,
            ActivityPhrase.Text.working, ActivityPhrase.Text.queued, ActivityPhrase.Text.handingOver,
            ActivityPhrase.Text.stopping, ActivityPhrase.Text.userBusy, ActivityPhrase.Text.confirming,
            ActivityPhrase.Text.paused, ActivityPhrase.Text.skipped, ActivityPhrase.Text.failedStep,
            ActivityPhrase.Text.done, ActivityPhrase.Text.unverified, ActivityPhrase.Text.asked,
            ActivityPhrase.Text.stopped, ActivityPhrase.Text.failed, ActivityPhrase.Text.finished,
        ]
        for text in fixed {
            let short = ActivityPhrase.shortText(for: text)
            #expect(ActivityPhrase.columns(of: short) <= ActivityPhrase.labelColumns, "\(text) -> \(short)")
            // 短い形は、決まった文そのもの（ラベルに収まる長さのとき）か、より短い文
            #expect(ActivityPhrase.columns(of: short) <= ActivityPhrase.columns(of: text))
        }
        #expect(ActivityPhrase.columns(of: ActivityPhrase.shortCountdown(remaining: 60)) <= ActivityPhrase.labelColumns)
    }
}
