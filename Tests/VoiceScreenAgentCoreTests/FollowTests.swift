import Foundation
import Testing
@testable import VoiceScreenAgentCore

/// 実行中に届いた指示の扱い（docs/review/round5-busy-design.md の follow）のテスト。
/// JSONは設計の文書の3節の例を写したもの
struct FollowTests {
    private func decode<T: Decodable>(_ type: T.Type, _ json: String) throws -> T {
        try JSONDecoder().decode(type, from: Data(json.utf8))
    }

    private func event(_ name: String, _ data: String) -> ServerEvent? {
        ServerEvent.decode(SSEMessage(event: name, data: data))
    }

    private func run(_ actions: [AgentAction], from state: AgentState = AgentState()) -> AgentState {
        actions.reduce(state) { AgentReducer.reduce($0, $1) }
    }

    private func accepted(_ json: String) throws -> AgentAction {
        .taskAccepted(try decode(StartTaskResponse.self, json))
    }

    private func status(_ json: String) throws -> AgentAction {
        .statusLoaded(try decode(StatusResponse.self, json))
    }

    // MARK: - リクエスト

    @Test func 指示の本文はif_busyを付けずrequest_idを付ける() throws {
        let data = try JSONEncoder().encode(StartTaskRequest(text: "hello", requestID: "3f1c0a52-8d0e-4c55-9b0a-0d6f2b7e9c11"))
        let object = try #require(try JSONSerialization.jsonObject(with: data) as? [String: Any])
        #expect(Set(object.keys) == ["text", "request_id"])
        #expect(object["text"] as? String == "hello")
        #expect(object["request_id"] as? String == "3f1c0a52-8d0e-4c55-9b0a-0d6f2b7e9c11")
    }

    @Test func request_idはサーバーが受け付ける形で毎回変わる() {
        let a = StartTaskRequest.makeRequestID()
        let b = StartTaskRequest.makeRequestID()
        #expect(a != b)
        // 英数字と - と _ で64文字まで
        let allowed = CharacterSet.alphanumerics.union(CharacterSet(charactersIn: "-_"))
        #expect(a.count <= 64)
        #expect(a.unicodeScalars.allSatisfy { $0.isASCII && allowed.contains($0) })
    }

    // MARK: - 応答

    @Test func 応答のdispositionを読む() throws {
        let queued = try decode(StartTaskResponse.self,
                                #"{ "id": "t_5", "state": "queued", "disposition": "queued", "replaces": "t_4" }"#)
        #expect(queued == StartTaskResponse(id: "t_5", state: "queued", disposition: .queued, replaces: "t_4"))

        let started = try decode(StartTaskResponse.self, #"{ "id": "t_1", "state": "running", "disposition": "started" }"#)
        #expect(started.disposition == .started)

        let duplicate = try decode(StartTaskResponse.self, #"{ "id": "t_4", "state": "running", "disposition": "duplicate" }"#)
        #expect(duplicate.disposition == .duplicate)
        #expect(duplicate.id == "t_4")

        let stopped = try decode(StartTaskResponse.self, #"{ "id": null, "disposition": "stopped", "stopped": false }"#)
        #expect(stopped.id == nil)
        #expect(stopped.disposition == .stopped)
        #expect(stopped.stopped == false)
    }

    @Test func 知らない値や形の違う項目でも応答を読める() throws {
        let r = try decode(StartTaskResponse.self,
                           #"{ "id": "t_9", "state": "merged", "disposition": "merged", "replaces": 4, "extra": [1, 2] }"#)
        #expect(r.id == "t_9")
        #expect(r.disposition == .unknown("merged"))
        #expect(r.replaces == nil)

        let odd = try decode(StartTaskResponse.self, #"{ "id": "t_9", "disposition": 3 }"#)
        #expect(odd.disposition == .unknown(""))
    }

    @Test func 置き換えられた結果とstatusのnextを読む() throws {
        let result = try decode(TaskResult.self, """
        { "id": "t_4", "state": "finished", "status": "stopped", "summary": null, "error": null,
          "turns": 2, "commands": 5, "replaced_by": "t_5", "disposition": "started" }
        """)
        #expect(result.replacedBy == "t_5")
        #expect(result.status == "stopped")

        let s = try decode(StatusResponse.self, """
        { "state": "running", "task": { "id": "t_4", "text": "予定を入れて" }, "next": { "id": "t_5", "text": "15時にして" },
          "ready": true, "problems": [] }
        """)
        #expect(s.next == QueuedTask(id: "t_5", text: "15時にして"))

        let noNext = try decode(StatusResponse.self, #"{ "state": "idle", "next": null, "ready": true }"#)
        #expect(noNext.next == nil)
        let oddNext = try decode(StatusResponse.self, #"{ "state": "idle", "next": "t_5", "ready": true }"#)
        #expect(oddNext.next == nil)
    }

    @Test func 知らないstateでも実行中の指示があれば実行中とみなす() throws {
        let s = try decode(StatusResponse.self, #"{ "state": "closing", "task": { "id": "t_4" }, "ready": true }"#)
        #expect(s.isRunning)
        let idle = try decode(StatusResponse.self, #"{ "state": "idle", "ready": true }"#)
        #expect(!idle.isRunning)
    }

    // MARK: - SSE

    @Test func taskのイベントを読む() {
        #expect(event("task", #"{ "task": "t_5", "phase": "queued", "replaces": "t_4" }"#)
            == .task(id: "t_5", phase: .queued, replaces: "t_4"))
        #expect(event("task", #"{ "task": "t_5", "phase": "started", "replaces": null }"#)
            == .task(id: "t_5", phase: .started, replaces: nil))
        #expect(event("task", #"{ "task": "t_4", "phase": "duplicate" }"#)
            == .task(id: "t_4", phase: .duplicate, replaces: nil))
        #expect(event("task", #"{ "task": "t_5", "phase": "dropped", "replaces": "t_6" }"#)
            == .task(id: "t_5", phase: .dropped, replaces: "t_6"))
        #expect(event("task", #"{ "task": "t_5", "phase": "merged", "added": true }"#)
            == .task(id: "t_5", phase: .unknown("merged"), replaces: nil))
        #expect(event("task", #"{ "task": "t_5", "phase": "stopped" }"#)
            == .task(id: "t_5", phase: .stopped, replaces: nil))
        #expect(event("task", "not json") == nil)
        #expect(AgentReducer.line(for: .task(id: "t_5", phase: .queued, replaces: nil)) == nil)
    }

    // MARK: - 状態

    /// t_4 を実行中に、このアプリが新しい指示を送る
    private func runningT4() throws -> AgentState {
        run([.taskRequested("予定を入れて"), try accepted(#"{ "id": "t_4", "state": "running", "disposition": "started" }"#)])
    }

    @Test func 前の指示の区切りを待ってから始める() throws {
        var s = try runningT4()
        s = AgentReducer.reduce(s, .taskRequested("15時にして"))
        #expect(s.phase == .starting)
        #expect(s.taskID == nil)

        // 返事を待つ間の、前の指示の動きでは表示を変えない
        s = AgentReducer.reduce(s, .event(.command(task: "t_4", line: "click #3", verdict: "allow", error: nil)))
        #expect(s.statusLine == "始めています：15時にして")

        s = AgentReducer.reduce(s, try accepted(#"{ "id": "t_5", "state": "queued", "disposition": "queued", "replaces": "t_4" }"#))
        #expect(s.phase == .queued)
        #expect(s.isBusy)
        #expect(s.taskID == "t_5")
        #expect(s.statusLine == "前の指示の区切りを待っています")

        // 前の指示の動きと、置き換えられた結果では表示を変えない
        s = AgentReducer.reduce(s, .event(.state(task: "t_4", state: "working", detail: nil)))
        #expect(s.statusLine == "前の指示の区切りを待っています")
        s = AgentReducer.reduce(s, .event(.result(TaskResult(id: "t_4", status: "stopped", replacedBy: "t_5"))))
        #expect(s.phase == .queued)
        #expect(s.taskID == "t_5")

        s = AgentReducer.reduce(s, .event(.task(id: "t_5", phase: .started, replaces: "t_4")))
        #expect(s.phase == .running)
        #expect(s.statusLine == "始めました")

        s = AgentReducer.reduce(s, .event(.result(TaskResult(id: "t_5", status: "done", summary: "15時に変えました"))))
        #expect(s.phase == .finished)
        #expect(s.statusLine == "完了：15時に変えました")
    }

    @Test func 返事より先にqueuedのイベントが届いても順番待ちになる() throws {
        var s = try runningT4()
        s = AgentReducer.reduce(s, .taskRequested("15時にして"))
        s = AgentReducer.reduce(s, .event(.task(id: "t_5", phase: .queued, replaces: "t_4")))
        #expect(s.phase == .queued)
        #expect(s.taskID == "t_5")
        s = AgentReducer.reduce(s, try accepted(#"{ "id": "t_5", "state": "queued", "disposition": "queued", "replaces": "t_4" }"#))
        #expect(s.phase == .queued)
    }

    @Test func 実行中に届いたほかの指示の結果は無視する() throws {
        // 指摘9：置き換えた指示の結果で、実行中の表示が消えない
        var s = try runningT4()
        s = AgentReducer.reduce(s, .event(.result(TaskResult(id: "t_3", status: "stopped"))))
        #expect(s.phase == .running)
        #expect(s.taskID == "t_4")
    }

    @Test func ほかのアプリの指示に置き換えられたら次の指示を追う() throws {
        var s = try runningT4()
        s = AgentReducer.reduce(s, .event(.task(id: "t_7", phase: .queued, replaces: "t_4")))
        #expect(s.phase == .queued)
        #expect(s.taskID == "t_7")

        // task のイベントを取り逃しても、replaced_by から追う
        var missed = try runningT4()
        missed = AgentReducer.reduce(missed, .event(.result(TaskResult(id: "t_4", status: "stopped", replacedBy: "t_7"))))
        #expect(missed.phase == .queued)
        #expect(missed.taskID == "t_7")
        #expect(missed.statusLine == "次の指示に引き継ぎます")
    }

    @Test func 順番待ちが次の指示に置き換えられた() throws {
        var s = run([.taskRequested("x"), try accepted(#"{ "id": "t_5", "state": "queued", "disposition": "queued", "replaces": "t_4" }"#)])
        s = AgentReducer.reduce(s, .event(.task(id: "t_5", phase: .dropped, replaces: "t_6")))
        #expect(s.phase == .queued)
        #expect(s.taskID == "t_6")
        #expect(s.statusLine == "新しい指示に置き換えました")
    }

    @Test func 停止で順番待ちの指示が止まったら停止しましたと出す() throws {
        // Round 6 指摘2、5：利用者の停止では、順番待ちの指示も始まらずに終わる
        let queued = run([.taskRequested("x"), try accepted(#"{ "id": "t_5", "state": "queued", "disposition": "queued", "replaces": "t_4" }"#)])

        // 置き換えた指示のない dropped
        var s = AgentReducer.reduce(queued, .stopRequested)
        #expect(s.statusLine == "止めています")
        s = AgentReducer.reduce(s, .event(.task(id: "t_5", phase: .dropped, replaces: nil)))
        #expect(s.phase == .finished)
        #expect(s.taskID == "t_5")
        #expect(s.statusLine == "停止しました")
        #expect(!s.isBusy)

        // 結果だけが届く（今のサーバー）。そのあと前の指示の結果に replaced_by が残っていても、引き継がない
        var r = AgentReducer.reduce(queued, .stopRequested)
        r = AgentReducer.reduce(r, .event(.result(TaskResult(id: "t_5", status: "stopped", error: "始まる前に止めた"))))
        #expect(r.phase == .finished)
        #expect(r.statusLine == "停止しました")
        r = AgentReducer.reduce(r, .event(.result(TaskResult(id: "t_4", status: "stopped", replacedBy: "t_5"))))
        #expect(r.phase == .finished)
        #expect(r.statusLine == "停止しました")
        #expect(!r.isBusy)

        // 新しい phase の値
        let stopped = AgentReducer.reduce(queued, .event(.task(id: "t_5", phase: .stopped, replaces: nil)))
        #expect(stopped.phase == .finished)
        #expect(stopped.statusLine == "停止しました")
    }

    @Test func 利用者が止めた結果ではreplaced_byを追わない() throws {
        // 前の指示を追っている間に停止を押した。順番待ちの指示（t_5）は始まらない
        var s = try runningT4()
        s = AgentReducer.reduce(s, .stopRequested)
        s = AgentReducer.reduce(s, .event(.result(TaskResult(id: "t_4", status: "stopped", replacedBy: "t_5"))))
        #expect(s.phase == .finished)
        #expect(s.taskID == "t_4")
        #expect(s.statusLine == "停止しました")

        // 停止を押していなくても、サーバーが利用者の停止と知らせたら引き継がない
        let told = try decode(TaskResult.self, #"{ "id": "t_4", "state": "finished", "status": "stopped", "replaced_by": "t_5", "stop_cause": "user" }"#)
        #expect(told.stoppedByUser)
        let t = AgentReducer.reduce(try runningT4(), .event(.result(told)))
        #expect(t.phase == .finished)
        #expect(t.statusLine == "停止しました")

        // 置き換え（停止ではない）なら、これまでどおり次の指示を追う
        let next = try decode(TaskResult.self, #"{ "id": "t_4", "status": "stopped", "replaced_by": "t_5", "stop_cause": "next" }"#)
        let n = AgentReducer.reduce(try runningT4(), .event(.result(next)))
        #expect(n.phase == .queued)
        #expect(n.taskID == "t_5")
    }

    @Test func 結果の新しい項目は形が違っても読める() throws {
        let by = try decode(TaskResult.self, #"{ "id": "t_5", "status": "stopped", "stopped_by": "user" }"#)
        #expect(by.stoppedByUser)
        let odd = try decode(TaskResult.self, #"{ "id": "t_5", "status": "stopped", "stop_cause": { "kind": "user" } }"#)
        #expect(odd.stopCause == nil)
        #expect(!odd.stoppedByUser)
        let none = try decode(TaskResult.self, #"{ "id": "t_5", "status": "done", "summary": "済み" }"#)
        #expect(none.stopCause == nil)
        #expect(none.summary == "済み")
    }

    @Test func 終わった指示の重複は結末を出す() throws {
        // Round 6 指摘11：`200` の結果の形
        let s = run([.taskRequested("x"), try accepted(
            #"{ "id": "t_2", "state": "finished", "status": "done", "summary": "予定を登録しました", "error": null, "turns": 4, "commands": 9, "replaces": null, "replaced_by": null, "disposition": "duplicate" }"#
        )])
        #expect(s.phase == .finished)
        #expect(s.taskID == "t_2")
        #expect(s.statusLine == "完了：予定を登録しました")
    }

    @Test func 同じ指示なら送り直さないと出す() throws {
        var s = try runningT4()
        s = AgentReducer.reduce(s, .taskRequested("予定を入れて"))
        s = AgentReducer.reduce(s, try accepted(#"{ "id": "t_4", "state": "running", "disposition": "duplicate" }"#))
        #expect(s.phase == .running)
        #expect(s.taskID == "t_4")
        #expect(s.statusLine == "同じ指示なので送り直しません")

        let done = run([.taskRequested("x"), try accepted(#"{ "id": "t_2", "state": "finished", "disposition": "duplicate" }"#)])
        #expect(done.phase == .finished)
        #expect(!done.isBusy)
    }

    @Test func 停止の言葉で止めた() throws {
        var s = try runningT4()
        s = AgentReducer.reduce(s, .taskRequested("止めて"))
        s = AgentReducer.reduce(s, try accepted(#"{ "id": "t_4", "disposition": "stopped", "stopped": true }"#))
        #expect(s.phase == .finished)
        #expect(s.statusLine == "停止しました")
        s = AgentReducer.reduce(s, .event(.result(TaskResult(id: "t_4", status: "stopped"))))
        #expect(s.statusLine == "停止しました")

        let nothing = run([.taskRequested("stop"), try accepted(#"{ "id": null, "disposition": "stopped", "stopped": false }"#)])
        #expect(nothing.phase == .idle)
        #expect(nothing.statusLine == "実行中の指示はありません")
    }

    @Test func 知らない返事は近い区分に倒す() throws {
        let withID = run([.taskRequested("x"), try accepted(#"{ "id": "t_8", "state": "running", "disposition": "merged" }"#)])
        #expect(withID.phase == .running)
        #expect(withID.taskID == "t_8")
        let queued = run([.taskRequested("x"), try accepted(#"{ "id": "t_8", "state": "queued" }"#)])
        #expect(queued.phase == .queued)
        let none = run([.taskRequested("x"), try accepted(#"{ "disposition": "merged" }"#)])
        #expect(none.phase == .idle)
        #expect(!none.isBusy)
    }

    @Test func 送る前に止めたら送らなかったと出す() {
        let s = run([.taskRequested("x"), .stopRequested, .taskCancelled])
        #expect(s.phase == .idle)
        #expect(s.statusLine == "送る前に止めました")
    }

    @Test func 状態の読み直しで順番待ちを保つ() throws {
        var s = run([.taskRequested("x"), try accepted(#"{ "id": "t_5", "state": "queued", "disposition": "queued", "replaces": "t_4" }"#)])
        s = AgentReducer.reduce(s, try status(#"""
        { "state": "running", "task": { "id": "t_4", "text": "前" }, "next": { "id": "t_5", "text": "x" }, "ready": true }
        """#))
        #expect(s.phase == .queued)
        #expect(s.taskID == "t_5")

        // 返事を待つ間の読み直しでは、前の指示を実行中と出さない
        let starting = run([.taskRequested("y"), try status(#"{ "state": "running", "task": { "id": "t_4" }, "ready": true }"#)])
        #expect(starting.phase == .starting)
    }

    @Test func doneとerrorのstateは表示に使わない() throws {
        // 指摘12：結末は result の行に任せる
        #expect(AgentReducer.line(for: .state(task: "t_4", state: "done", detail: nil)) == nil)
        #expect(AgentReducer.line(for: .state(task: "t_4", state: "error", detail: "x")) == nil)
        #expect(AgentReducer.line(for: .state(task: "t_4", state: "new_state", detail: nil)) == "実行中")
        // 終わった指示の遅れたイベントで、実行中に戻らない
        let done = run([.event(.result(TaskResult(id: "t_4", status: "done")))])
        let s = AgentReducer.reduce(done, .event(.say(task: "t_4", text: "終わりました")))
        #expect(s.phase == .finished)
    }

    // MARK: - server.json

    @Test func 子プロセスのserver_jsonだけを信じる() throws {
        let info = try #require(ServerInfo.decode(Data(#"{ "version": 1, "port": 47821, "pid": 12345, "started_at": "2026-12-16T03:00:00Z" }"#.utf8)))
        #expect(info.isServer(pid: 12345, port: 47821))
        // 前のサーバーが残したファイル
        #expect(!info.isServer(pid: 999, port: 47821))
        // 設定と違うポート
        #expect(!info.isServer(pid: 12345, port: 50000))
        let noPID = try #require(ServerInfo.decode(Data(#"{ "port": 47821 }"#.utf8)))
        #expect(!noPID.isServer(pid: 12345, port: 47821))
    }
}
