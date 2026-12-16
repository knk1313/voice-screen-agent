import Foundation
import Testing
@testable import VoiceScreenAgentCore

/// 状態の移り変わりから「作業中」の表示（`AgentState.activity`）が決まることのテスト
struct ActivityStateTests {
    private func status(_ json: String) throws -> StatusResponse {
        try JSONDecoder().decode(StatusResponse.self, from: Data(json.utf8))
    }

    private func reduce(_ state: AgentState, _ actions: [AgentAction]) -> AgentState {
        actions.reduce(state) { AgentReducer.reduce($0, $1) }
    }

    private func idle() throws -> AgentState {
        reduce(AgentState(), [.statusLoaded(try status(#"{ "state": "idle", "ready": true }"#))])
    }

    private func started(_ id: String) -> AgentAction {
        .taskAccepted(StartTaskResponse(id: id, state: "running", disposition: .started))
    }

    @Test func 待機中は何も出さない() throws {
        #expect(AgentState().activity == nil)
        #expect(try idle().activity == nil)
    }

    @Test func 指示を送ってから結果まで() throws {
        var s = try idle()
        s = AgentReducer.reduce(s, .taskRequested("TextEditに こんにちは と入力して"))
        #expect(s.activity?.kind == .working)
        #expect(s.activity?.text == "指示を送信中…")
        s = AgentReducer.reduce(s, started("t_1"))
        #expect(s.activity?.kind == .working)
        #expect(s.activity?.text == "準備中…")
        s = AgentReducer.reduce(s, .event(.state(task: "t_1", state: "thinking", detail: "turn 1")))
        #expect(s.activity?.kind == .working)
        #expect(s.activity?.text == "考え中…")
        // working は文を変えない（続く acting が具体的な文を出す）
        s = AgentReducer.reduce(s, .event(.state(task: "t_1", state: "working", detail: "turn 1")))
        #expect(s.activity?.kind == .working)
        #expect(s.activity?.text == "考え中…")
        s = AgentReducer.reduce(s, .event(.acting(task: "t_1", line: #"open "TextEdit""#)))
        #expect(s.activity?.kind == .working)
        #expect(s.activity?.text == "TextEditを起動中…")
        #expect(s.statusLine == #"実行：open "TextEdit""#)
        s = AgentReducer.reduce(s, .event(.acting(task: "t_1", line: #"type "こんにちは""#)))
        #expect(s.activity?.kind == .working)
        #expect(s.activity?.text == "「こんにちは」と入力中…")
        s = AgentReducer.reduce(s, .event(.command(task: "t_1", line: #"type "こんにちは""#, verdict: "allow", error: nil)))
        #expect(s.activity?.kind == .working)
        #expect(s.activity?.text == "「こんにちは」と入力中…")
        s = AgentReducer.reduce(s, .event(.command(task: "t_1", line: #"done "入力しました""#, verdict: "allow", error: nil)))
        #expect(s.activity?.kind == .working)
        #expect(s.activity?.text == "完了を確認中…")
        s = AgentReducer.reduce(s, .event(.result(TaskResult(id: "t_1", status: "done", summary: "入力しました"))))
        #expect(s.activity?.kind == .done)
        #expect(s.activity?.text == "完了")
        #expect(s.activity?.detail == "入力しました")
        // 終わったあとの状態の読み直しでも、結果のまま（畳むのは ActivitySchedule）
        s = AgentReducer.reduce(s, .statusLoaded(try status(#"{ "state": "idle", "ready": true }"#)))
        #expect(s.activity?.kind == .done)
    }

    @Test func 破壊的な操作の前は秒読みを出す() throws {
        var s = reduce(try idle(), [.taskRequested("x"), started("t_1")])
        s = AgentReducer.reduce(s, .event(.pausing(task: "t_1", line: "press cmd+delete", seconds: 3)))
        #expect(s.activity?.kind == .countdown)
        #expect(s.activity?.text == "⌘Deleteを入力")
        #expect(s.activity?.detail == "Escで止められます")
        #expect(s.statusLine == "3秒後に実行：press cmd+delete（停止できます）")
    }

    @Test func エージェントの一言は2行目に添え質問の結果に出す() throws {
        var s = reduce(try idle(), [.taskRequested("x"), started("t_1")])
        s = AgentReducer.reduce(s, .event(.say(task: "t_1", text: "どの日に入れますか？")))
        #expect(s.said == "どの日に入れますか？")
        #expect(s.activity?.kind == .working)
        #expect(s.activity?.text == "準備中…")
        #expect(s.activity?.detail == "どの日に入れますか？")
        s = AgentReducer.reduce(s, .event(.state(task: "t_1", state: "thinking", detail: nil)))
        #expect(s.activity?.kind == .working)
        #expect(s.activity?.text == "考え中…")
        #expect(s.activity?.detail == "どの日に入れますか？")
        s = AgentReducer.reduce(s, .event(.result(TaskResult(id: "t_1", status: "asked", summary: "ask"))))
        #expect(s.activity?.kind == .asked)
        #expect(s.activity?.text == "質問があります")
        #expect(s.activity?.detail == "どの日に入れますか？")
        // 次の指示では一言を消す
        s = AgentReducer.reduce(s, .taskRequested("15日"))
        #expect(s.said == nil)
        #expect(s.activity?.kind == .working)
        #expect(s.activity?.text == "指示を送信中…")
    }

    @Test func 停止を押したら結果まで停止中のまま() throws {
        var s = reduce(try idle(), [.taskRequested("x"), started("t_1")])
        s = AgentReducer.reduce(s, .stopRequested)
        #expect(s.activity?.kind == .working)
        #expect(s.activity?.text == "停止中…")
        s = AgentReducer.reduce(s, .event(.state(task: "t_1", state: "thinking", detail: nil)))
        #expect(s.activity?.kind == .working)
        #expect(s.activity?.text == "停止中…")
        s = AgentReducer.reduce(s, .event(.result(TaskResult(id: "t_1", status: "stopped"))))
        #expect(s.activity?.kind == .stopped)
        #expect(s.activity?.text == "停止しました")
    }

    @Test func 順番待ちと引き継ぎ() throws {
        var s = reduce(try idle(), [.taskRequested("a"), started("t_1")])
        s = AgentReducer.reduce(s, .taskRequested("b"))
        s = AgentReducer.reduce(s, .taskAccepted(StartTaskResponse(id: "t_2", state: "queued", disposition: .queued, replaces: "t_1")))
        #expect(s.activity?.kind == .waiting)
        #expect(s.activity?.text == "前の操作の区切りを待機中…")
        s = AgentReducer.reduce(s, .event(.result(TaskResult(id: "t_1", status: "stopped", replacedBy: "t_2", stopCause: "next"))))
        #expect(s.activity?.kind == .waiting)
        #expect(s.activity?.text == "前の操作の区切りを待機中…")
        s = AgentReducer.reduce(s, .event(.task(id: "t_2", phase: .started, replaces: "t_1")))
        #expect(s.activity?.kind == .working)
        #expect(s.activity?.text == "準備中…")
    }

    @Test func 追っている指示が引き継がれたら切り替え中と出す() throws {
        var s = reduce(try idle(), [.taskRequested("a"), started("t_1")])
        s = AgentReducer.reduce(s, .event(.result(TaskResult(id: "t_1", status: "stopped", replacedBy: "t_9", stopCause: "next"))))
        #expect(s.activity?.kind == .waiting)
        #expect(s.activity?.text == "次の指示に切り替え中…")
        #expect(s.phase == .queued)
    }

    @Test func 送れなかったときと送る前に止めたとき() throws {
        var s = reduce(try idle(), [.taskRequested("x"), .taskFailed("パネルが閉じきらなかったため送りませんでした")])
        #expect(s.activity?.kind == .failed)
        #expect(s.activity?.text == "うまくいきませんでした")
        #expect(s.activity?.detail == "パネルが閉じきらなかったため送りませんでした")
        s = reduce(try idle(), [.taskRequested("x"), .stopRequested, .taskCancelled])
        #expect(s.activity?.kind == .stopped)
        #expect(s.activity?.text == "停止しました")
    }

    @Test func 指示の途中でサーバーが終わったらうまくいかなかったと出す() throws {
        var s = reduce(try idle(), [.taskRequested("x"), started("t_1")])
        s = AgentReducer.reduce(s, .serverFailed("サーバーが終了しました：x"))
        #expect(s.activity?.kind == .failed)
        #expect(s.activity?.text == "うまくいきませんでした")
        #expect(s.activity?.detail == "サーバーが終了しました")
        // 待機中に落ちたときは出さない
        let quiet = AgentReducer.reduce(try idle(), .serverFailed("x"))
        #expect(quiet.activity == nil)
        let restarting = AgentReducer.reduce(s, .serverStarting)
        #expect(restarting.activity == nil)
    }

    @Test func ほかのアプリが送った指示の動きでも出す() throws {
        var s = try idle()
        s = AgentReducer.reduce(s, .event(.state(task: "t_7", state: "thinking", detail: nil)))
        #expect(s.phase == .running)
        #expect(s.activity?.kind == .working)
        #expect(s.activity?.text == "考え中…")
        s = AgentReducer.reduce(s, .event(.result(TaskResult(id: "t_7", status: "done"))))
        #expect(s.activity?.kind == .done)
        #expect(s.activity?.text == "完了")
        // 結果のあとに別の指示の動きが来たら、結果のままにしない
        s = AgentReducer.reduce(s, .event(.state(task: "t_8", state: "working", detail: "turn 1")))
        #expect(s.activity?.kind == .working)
        #expect(s.activity?.text == "操作中…")
    }

    @Test func 途中から状態を読んだときは直近の行から文を作る() throws {
        var s = try idle()
        s = AgentReducer.reduce(s, .statusLoaded(try status(
            #"{ "state": "running", "ready": true, "task": { "id": "t_3", "text": "x", "detail": "press cmd+t" } }"#
        )))
        #expect(s.activity?.kind == .working)
        #expect(s.activity?.text == "⌘Tを入力中…")
        var t = try idle()
        t = AgentReducer.reduce(t, .statusLoaded(try status(
            #"{ "state": "running", "ready": true, "task": { "id": "t_3", "text": "x", "detail": "turn 2" } }"#
        )))
        #expect(t.activity?.kind == .working)
        #expect(t.activity?.text == "操作中…")
        // 結果を取り逃したまま待機中になったら、直前の結果を出す
        t = AgentReducer.reduce(t, .statusLoaded(try status(
            #"{ "state": "idle", "ready": true, "last": { "id": "t_3", "status": "timeout" } }"#
        )))
        #expect(t.activity?.kind == .failed)
        #expect(t.activity?.text == "うまくいきませんでした")
        #expect(t.activity?.detail == "制限時間を過ぎました")
    }

    @Test func 動いていないのに作業中の文が残ることはない() throws {
        // 同じ指示（終わっていて結末のない重複）
        var s = reduce(try idle(), [.taskRequested("x")])
        s = AgentReducer.reduce(s, .taskAccepted(StartTaskResponse(id: "t_1", state: "finished", disposition: .duplicate)))
        #expect(!s.isBusy)
        #expect(s.activity == nil)
        // 止める指示がなかった停止の言葉
        var t = reduce(try idle(), [.taskRequested("止めて")])
        t = AgentReducer.reduce(t, .taskAccepted(StartTaskResponse(id: nil, disposition: .stopped, stopped: false)))
        #expect(t.activity == nil)
        // 知らない返事で実行中になったときは、操作中と出す
        var u = reduce(try idle(), [.taskRequested("x")])
        u = AgentReducer.reduce(u, .taskAccepted(StartTaskResponse(id: "t_1", state: "running", disposition: .unknown("later"))))
        #expect(u.isBusy)
        #expect(u.activity != nil)
    }

    @Test func 二行目はほかに出すものがなければ利用者の指示にする() throws {
        var s = reduce(try idle(), [.taskRequested("  TextEditに\nこんにちは と入力して ")])
        #expect(s.instruction == "TextEditに こんにちは と入力して")
        #expect(s.activity?.detail == "TextEditに こんにちは と入力して")
        s = reduce(s, [started("t_1"), .event(.acting(task: "t_1", line: #"type "こんにちは""#))])
        #expect(s.activity?.text == "「こんにちは」と入力中…")
        #expect(s.activity?.short == "入力中…")
        #expect(s.activity?.detail == "TextEditに こんにちは と入力して")
        // エージェントの一言があれば、指示の代わりに出す
        s = AgentReducer.reduce(s, .event(.say(task: "t_1", text: "入力します")))
        #expect(s.activity?.detail == "入力します")
        s = AgentReducer.reduce(s, .event(.state(task: "t_1", state: "thinking", detail: nil)))
        #expect(s.activity?.detail == "入力します")
        // 秒読みの間は止め方
        s = AgentReducer.reduce(s, .event(.pausing(task: "t_1", line: "press return", seconds: 3)))
        #expect(s.activity?.detail == "Escで止められます")
        // 結末に要約があれば要約、なければ指示
        let done = AgentReducer.reduce(s, .event(.result(TaskResult(id: "t_1", status: "done", summary: "入力しました"))))
        #expect(done.activity?.detail == "入力しました")
        let stopped = AgentReducer.reduce(s, .event(.result(TaskResult(id: "t_1", status: "stopped"))))
        #expect(stopped.activity?.detail == "TextEditに こんにちは と入力して")
    }

    @Test func ほかのアプリの指示では状態から指示の文を読む() throws {
        var s = try idle()
        s = AgentReducer.reduce(s, .statusLoaded(try status(
            #"{ "state": "running", "ready": true, "task": { "id": "t_3", "text": "メールを開いて", "detail": "press cmd+t" } }"#
        )))
        #expect(s.activity?.short == "キー入力中…")
        #expect(s.activity?.detail == "メールを開いて")
        // 文のわからない別の指示の動きでは、前の指示の文を出さない
        s = AgentReducer.reduce(s, .event(.result(TaskResult(id: "t_3", status: "done"))))
        s = AgentReducer.reduce(s, .event(.state(task: "t_4", state: "thinking", detail: nil)))
        #expect(s.instruction == nil)
        #expect(s.activity?.detail == nil)
    }

    // MARK: - 設定

    private func emptyDefaults() -> UserDefaults {
        let name = "VoiceScreenAgentCoreTests.activity.\(UUID().uuidString)"
        let defaults = UserDefaults(suiteName: name)!
        defaults.removePersistentDomain(forName: name)
        return defaults
    }

    @Test func 作業中の表示はどちらも既定でオン() {
        let s = ActivityDisplaySettings.load(from: emptyDefaults())
        #expect(s.showsPill)
        #expect(s.showsCursorLabel)
    }

    @Test func 作業中の表示の設定を読み戻せる() {
        let defaults = emptyDefaults()
        let s = ActivityDisplaySettings(showsPill: false, showsCursorLabel: true)
        s.save(to: defaults)
        #expect(ActivityDisplaySettings.load(from: defaults) == s)
        // 形の違う値は既定にする
        defaults.set("yes", forKey: "activityShowsCursorLabel")
        defaults.set(false, forKey: "activityShowsPill")
        #expect(ActivityDisplaySettings.load(from: defaults) == ActivityDisplaySettings(showsPill: false, showsCursorLabel: true))
    }
}
