import Foundation
import Testing
@testable import VoiceScreenAgentCore

/// SSEの読み取りと、APIの応答の読み取りのテスト。JSONは docs/API.md の例を写したもの
struct APITests {
    private func lines(_ text: String) -> [String] {
        var splitter = LineSplitter()
        return splitter.push(Data(text.utf8))
    }

    private func messages(_ text: String) -> [SSEMessage] {
        var parser = SSEParser()
        return lines(text).compactMap { parser.feed(line: $0) }
    }

    // MARK: - 行分け

    @Test func 改行の種類にかかわらず行に分け空の行も返す() {
        #expect(lines("a\nb\r\nc\rd\n\n") == ["a", "b", "c", "d", ""])
        #expect(lines("終わっていない行") == [])
    }

    @Test func 長すぎる行は切る() {
        var splitter = LineSplitter(maxLineBytes: 3)
        #expect(splitter.push(Data("abcdef\n".utf8)) == ["abc"])
    }

    // MARK: - SSE

    @Test func 空の行で1件になる() {
        let got = messages("event: state\ndata: {\"task\":\"t_4\",\"state\":\"thinking\"}\n\n")
        #expect(got == [SSEMessage(event: "state", data: "{\"task\":\"t_4\",\"state\":\"thinking\"}")])
    }

    @Test func コメント行とdataのない区切りは読み飛ばす() {
        let got = messages(": ping\n\n: ping\n\nevent: say\ndata: {\"text\":\"a\"}\n\n")
        #expect(got.count == 1)
        #expect(got.first?.event == "say")
    }

    @Test func 複数のdata行は改行でつなぐ() {
        let got = messages("data: 1\ndata:2\n\n")
        #expect(got == [SSEMessage(event: "message", data: "1\n2")])
    }

    @Test func CRLFの区切りでも読める() {
        let got = messages("event: command\r\ndata: {\"line\":\"click #12\"}\r\n\r\n")
        #expect(got.count == 1)
        #expect(got.first?.event == "command")
    }

    @Test func イベントを型に読む() {
        let all = messages("""
        event: state
        data: { "task": "t_4", "state": "thinking", "detail": "turn 1" }

        event: say
        data: { "task": "t_4", "text": "カレンダーを開きます" }

        event: command
        data: { "task": "t_4", "line": "click #12", "verdict": "allow", "error": null }

        event: refused
        data: { "task": "t_4", "line": "type \\"sudo\\"", "reason": "危険なコマンド" }

        event: pausing
        data: { "task": "t_4", "line": "press cmd+delete", "seconds": 3 }

        event: result
        data: { "id": "t_4", "state": "finished", "status": "done", "summary": "予定を登録しました", "error": null, "turns": 4, "commands": 9 }

        event: new_kind
        data: {}


        """).compactMap { ServerEvent.decode($0) }

        #expect(all == [
            .state(task: "t_4", state: "thinking", detail: "turn 1"),
            .say(task: "t_4", text: "カレンダーを開きます"),
            .command(task: "t_4", line: "click #12", verdict: "allow", error: nil),
            .refused(task: "t_4", line: "type \"sudo\"", reason: "危険なコマンド"),
            .pausing(task: "t_4", line: "press cmd+delete", seconds: 3),
            .result(TaskResult(id: "t_4", state: "finished", status: "done", summary: "予定を登録しました",
                               error: nil, turns: 4, commands: 9)),
            .unknown(name: "new_kind"),
        ])
    }

    @Test func 取り消せない操作の確認のイベントを読む() {
        let all = messages("""
        event: confirm
        data: { "task": "t_4", "id": 3, "line": "click 920 590", "reason": "risk 0.75 >= 0.6", "seconds": 30 }

        event: confirmed
        data: { "task": "t_4", "id": 3, "approved": false, "why": "no answer" }


        """).compactMap { ServerEvent.decode($0) }

        #expect(all == [
            .confirm(task: "t_4", id: 3, line: "click 920 590", reason: "risk 0.75 >= 0.6", seconds: 30),
            .confirmed(task: "t_4", id: 3, approved: false),
        ])
        #expect(all.map(\.taskID) == ["t_4", "t_4"])
        // id のない確認は、答えようがないので捨てる
        #expect(ServerEvent.decode(SSEMessage(event: "confirm", data: #"{ "line": "x" }"#)) == nil)
    }

    @Test func 確認の答えの本文を作る() throws {
        let body = try JSONEncoder().encode(ConfirmRequest(id: 3, approve: true))
        let object = try JSONSerialization.jsonObject(with: body) as? [String: Any]
        #expect(object?["id"] as? Int == 3)
        #expect(object?["approve"] as? Bool == true)
        let answered = try JSONDecoder().decode(ConfirmResponse.self, from: Data(#"{ "answered": false }"#.utf8))
        #expect(answered.answered == false)
    }

    @Test func 形の違うdataは捨てる() {
        #expect(ServerEvent.decode(SSEMessage(event: "state", data: "not json")) == nil)
        #expect(ServerEvent.decode(SSEMessage(event: "say", data: "{}")) == nil)
    }

    // MARK: - 応答

    @Test func healthを読む() throws {
        let r = try JSONDecoder().decode(HealthResponse.self, from: Data(#"{ "ok": true, "version": "0.1.0" }"#.utf8))
        #expect(r.ok)
        #expect(r.version == "0.1.0")
    }

    @Test func statusを読む() throws {
        let json = """
        {
          "state": "idle",
          "task": null,
          "last": { "id": "t_3", "status": "done", "summary": "予定を登録しました", "error": null, "turns": 4, "commands": 9, "finished_at": "2026-12-16T12:03:10+09:00" },
          "model": "anthropic:claude-haiku-5-5",
          "mode": "drive",
          "live": true,
          "autonomy": "auto",
          "ready": true,
          "problems": [],
          "added_later": { "x": 1 }
        }
        """
        let r = try JSONDecoder().decode(StatusResponse.self, from: Data(json.utf8))
        #expect(r.state == "idle")
        #expect(!r.isRunning)
        #expect(r.task == nil)
        #expect(r.last?.id == "t_3")
        #expect(r.last?.finishedAt == "2026-12-16T12:03:10+09:00")
        #expect(r.ready)
        #expect(r.problems.isEmpty)
        #expect(r.autonomy == "auto")
    }

    @Test func 実行中で指示を受けられないstatusを読む() throws {
        let json = """
        {
          "state": "running",
          "task": { "id": "t_4", "text": "予定を入れて", "started_at": "2026-12-16T12:00:00+09:00", "detail": "click #12" },
          "ready": false,
          "problems": [
            { "code": "missing_key", "message": "APIキーが設定されていません" },
            { "code": "permission", "message": "画面収録の許可がありません", "fix": "システム設定で許可する" }
          ]
        }
        """
        let r = try JSONDecoder().decode(StatusResponse.self, from: Data(json.utf8))
        #expect(r.isRunning)
        #expect(r.task?.detail == "click #12")
        #expect(r.task?.startedAt == "2026-12-16T12:00:00+09:00")
        #expect(!r.ready)
        #expect(r.problems.map(\.code) == ["missing_key", "permission"])
        #expect(r.problems.last?.fix == "システム設定で許可する")
    }

    @Test func tasksとstopの応答を読む() throws {
        let start = try JSONDecoder().decode(StartTaskResponse.self, from: Data(#"{ "id": "t_4", "state": "running" }"#.utf8))
        #expect(start.id == "t_4")
        // disposition のない返事は、知らない値として扱う
        #expect(start.disposition == .unknown(""))
        let stop = try JSONDecoder().decode(StopResponse.self, from: Data(#"{ "stopped": false }"#.utf8))
        #expect(!stop.stopped)
        let prepare = try JSONDecoder().decode(PrepareResponse.self, from: Data(#"{ "preparing": true }"#.utf8))
        #expect(prepare.preparing)
    }

    @Test func エラーの応答を読む() throws {
        let body = try JSONDecoder().decode(
            APIErrorBody.self,
            from: Data(#"{ "error": { "code": "busy", "message": "ほかの指示を実行中です" } }"#.utf8)
        )
        #expect(body.error?.code == "busy")
        let error = APIError.http(status: 409, code: body.error?.code, message: body.error?.message, problems: body.allProblems)
        #expect(error.message == "ほかの指示を実行中です")

        let notReady = APIError.http(status: 503, code: "not_ready", message: "x",
                                     problems: [Problem(code: "missing_key", message: "APIキーが設定されていません")])
        #expect(notReady.message == "APIキーが設定されていません")
    }
}
