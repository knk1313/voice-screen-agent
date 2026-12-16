import Foundation
import Testing
@testable import VoiceScreenAgentCore

/// 状態の移り変わりと、パネルの1行の表示のテスト
struct AgentStateTests {
    private func status(_ json: String) throws -> StatusResponse {
        try JSONDecoder().decode(StatusResponse.self, from: Data(json.utf8))
    }

    private func run(_ actions: [AgentAction], from state: AgentState = AgentState()) -> AgentState {
        actions.reduce(state) { AgentReducer.reduce($0, $1) }
    }

    /// すぐ始めたときの `POST /v1/tasks` の返事
    private func started(_ id: String) -> AgentAction {
        .taskAccepted(StartTaskResponse(id: id, state: "running", disposition: .started))
    }

    @Test func 起動直後はサーバーを待つ() {
        let s = AgentState()
        #expect(s.phase == .serverDown)
        #expect(!s.isBusy)
    }

    @Test func 準備ができていれば待機中になる() throws {
        let s = run([.serverStarting, .statusLoaded(try status(#"{ "state": "idle", "ready": true, "problems": [] }"#))])
        #expect(s.phase == .idle)
        #expect(s.statusLine == "待機中")
    }

    @Test func 足りないものがあれば理由を出す() throws {
        let s = run([.statusLoaded(try status(
            #"{ "state": "idle", "ready": false, "problems": [{ "code": "missing_key", "message": "APIキーが設定されていません" }] }"#
        ))])
        #expect(s.phase == .notReady)
        #expect(s.statusLine == "APIキーが設定されていません")
        #expect(s.problems.count == 1)
    }

    @Test func 指示を送ってから結果が出るまで() {
        var s = run([.statusLoaded(try! status(#"{ "state": "idle", "ready": true }"#))])
        s = AgentReducer.reduce(s, .taskRequested("TextEditに hello と入力して"))
        #expect(s.phase == .starting)
        #expect(s.isBusy)
        #expect(s.statusLine == "始めています：TextEditに hello と入力して")

        s = AgentReducer.reduce(s, started("t_1"))
        #expect(s.phase == .running)
        #expect(s.taskID == "t_1")

        s = AgentReducer.reduce(s, .event(.state(task: "t_1", state: "thinking", detail: nil)))
        #expect(s.statusLine == "考えています")
        s = AgentReducer.reduce(s, .event(.command(task: "t_1", line: "click #12", verdict: "allow", error: nil)))
        #expect(s.statusLine == "実行：click #12")
        s = AgentReducer.reduce(s, .event(.pausing(task: "t_1", line: "press return", seconds: 3)))
        #expect(s.statusLine == "3秒後に実行：press return（停止できます）")

        s = AgentReducer.reduce(s, .event(.result(TaskResult(id: "t_1", status: "done", summary: "入力しました"))))
        #expect(s.phase == .finished)
        #expect(!s.isBusy)
        #expect(s.statusLine == "完了：入力しました")
    }

    @Test func 返事より先に結果が届いても結果を残す() {
        var s = run([.taskRequested("x")])
        s = AgentReducer.reduce(s, .event(.result(TaskResult(id: "t_2", status: "stopped"))))
        s = AgentReducer.reduce(s, started("t_2"))
        #expect(s.phase == .finished)
        #expect(s.statusLine == "停止しました")
    }

    @Test func 始められなかったら理由を出す() {
        let s = run([.taskRequested("x"), .taskFailed("サーバーにつながりません")])
        #expect(s.phase == .idle)
        #expect(s.statusLine == "始められませんでした：サーバーにつながりません")
    }

    @Test func 終わった表示は状態の再読み込みで消えない() throws {
        let done = run([.event(.result(TaskResult(id: "t_3", status: "done", summary: "済み")))])
        let s = AgentReducer.reduce(done, .statusLoaded(try status(#"{ "state": "idle", "ready": true }"#)))
        #expect(s.phase == .finished)
        #expect(s.statusLine == "完了：済み")
    }

    @Test func 結果を取り逃したら直前の結果を出す() throws {
        let running = run([.taskRequested("x"), started("t_3")])
        let s = AgentReducer.reduce(running, .statusLoaded(try status(
            #"{ "state": "idle", "ready": true, "last": { "id": "t_3", "status": "timeout" } }"#
        )))
        #expect(s.phase == .finished)
        #expect(s.statusLine == "制限時間で止まりました")
    }

    @Test func ほかのアプリが始めた指示も実行中として出す() throws {
        let s = run([.statusLoaded(try status(
            #"{ "state": "running", "ready": true, "task": { "id": "t_9", "text": "天気を調べて" } }"#
        ))])
        #expect(s.phase == .running)
        #expect(s.taskID == "t_9")
        #expect(s.statusLine == "実行中：天気を調べて")
    }

    @Test func サーバーが落ちたら理由を出す() {
        let s = run([.taskRequested("x"), .serverFailed("サーバーが終了しました")])
        #expect(s.phase == .serverDown)
        #expect(!s.isBusy)
        #expect(s.statusLine == "サーバーが終了しました")
    }

    @Test func 停止を押したら止めていると出す() {
        let s = run([.taskRequested("x"), started("t_1"), .stopRequested])
        #expect(s.statusLine == "止めています")
        let idle = run([.stopRequested])
        #expect(idle.statusLine == AgentState().statusLine)
    }

    @Test func 結果の表示() {
        #expect(AgentReducer.line(for: TaskResult(id: "a", status: "asked", summary: "どの予定ですか")) == "質問：どの予定ですか")
        #expect(AgentReducer.line(for: TaskResult(id: "a", status: "unverified")) == "完了を確かめられませんでした")
        #expect(AgentReducer.line(for: TaskResult(id: "a", status: "max_turns")) == "ターン数の上限で止まりました")
        #expect(AgentReducer.line(for: TaskResult(id: "a", status: "error", error: "APIキーが違います")) == "エラー：APIキーが違います")
        #expect(AgentReducer.line(for: TaskResult(id: "a", status: "done", summary: "")) == "完了")
    }

    @Test func イベントの表示() {
        #expect(AgentReducer.line(for: .say(task: nil, text: "開きます")) == "「開きます」")
        #expect(AgentReducer.line(for: .command(task: nil, line: "click 1 2", verdict: "allow", error: "失敗")) == "失敗：click 1 2（失敗）")
        #expect(AgentReducer.line(for: .refused(task: nil, line: "type x", reason: nil)) == "断った操作：type x")
        #expect(AgentReducer.line(for: .pausing(task: nil, line: "press return", seconds: 2.5)) == "2.5秒後に実行：press return（停止できます）")
        #expect(AgentReducer.line(for: .state(task: nil, state: "working", detail: "turn 2")) == "操作しています：turn 2")
        #expect(AgentReducer.line(for: .unknown(name: "x")) == nil)
    }

    @Test func 表示は1行にして長さを切る() {
        #expect(AgentReducer.cap("a\nb\r\nc") == "a b c")
        let long = String(repeating: "あ", count: 200)
        let capped = AgentReducer.cap(long)
        #expect(capped.count == AgentReducer.maxLineLength)
        #expect(capped.hasSuffix("…"))
        #expect(AgentReducer.cap("短い", max: 10) == "短い")
    }

    @Test func 知らないイベントは状態を変えない() {
        let before = run([.taskRequested("x"), started("t_1")])
        let after = AgentReducer.reduce(before, .event(.unknown(name: "x")))
        #expect(after == before)
    }
}
