import Foundation
import Testing
@testable import VoiceScreenAgentCore

@Suite struct ListeningTests {
    /// 0.04秒ずつ、`seconds` 秒分の同じ音量を渡し、起きたことを返す
    private func feed(_ d: inout UtteranceDetector, _ level: Double, seconds: Double,
                      step: Double = 0.04) -> [UtteranceDetector.Event] {
        (0..<Int((seconds / step).rounded())).compactMap { _ in d.feed(level: level, seconds: step) }
    }

    @Test func 話すと始まり_少し黙ると終わる() {
        var d = UtteranceDetector()
        #expect(feed(&d, -70, seconds: 2) == [])
        #expect(feed(&d, -25, seconds: 1) == [.opened])
        // 言いよどみでは切らない
        #expect(feed(&d, -70, seconds: 0.8) == [])
        #expect(feed(&d, -25, seconds: 1) == [])
        #expect(feed(&d, -70, seconds: 1.2) == [.closed])
        #expect(feed(&d, -25, seconds: 1) == [.opened])
    }

    @Test func 一瞬の物音と_周りの雑音では始まらない() {
        var d = UtteranceDetector()
        #expect(feed(&d, -70, seconds: 1) == [])
        #expect(feed(&d, -20, seconds: 0.08) == [])
        #expect(feed(&d, -70, seconds: 1) == [])
        // 雑音が大きい部屋では、基準が上がる
        #expect(feed(&d, -48, seconds: 12) == [])
        #expect(feed(&d, -40, seconds: 2) == [])
        #expect(feed(&d, -25, seconds: 1) == [.opened])
    }

    @Test func マイクが長めの単位で渡してきても_物音1つでは始まらない() {
        var d = UtteranceDetector()
        #expect(feed(&d, -70, seconds: 1, step: 0.1) == [])
        #expect(feed(&d, -20, seconds: 0.1, step: 0.1) == [])
        #expect(feed(&d, -70, seconds: 1, step: 0.1) == [])
        #expect(feed(&d, -25, seconds: 0.2, step: 0.1) == [.opened])
    }

    @Test func 小さめの話し始めを雑音として覚えない() {
        var d = UtteranceDetector()
        #expect(feed(&d, -50, seconds: 10) == [])
        #expect(feed(&d, -40, seconds: 1) == [])
        #expect(feed(&d, -30, seconds: 1) == [.opened])
    }

    @Test func 途切れない音は_上限で終え_次からは雑音とみなす() {
        var d = UtteranceDetector()
        #expect(feed(&d, -70, seconds: 1) == [])
        #expect(feed(&d, -35, seconds: 60) == [.opened, .closed])
        #expect(feed(&d, -15, seconds: 1) == [.opened])
    }

    @Test func 言い切った文なら早く終わり_次の発話では元に戻る() {
        var d = UtteranceDetector()
        #expect(feed(&d, -70, seconds: 1) == [])
        #expect(feed(&d, -25, seconds: 1) == [.opened])
        #expect(!d.isPausing)
        #expect(feed(&d, -70, seconds: 0.36) == [])
        #expect(d.isPausing)
        #expect(feed(&d, -25, seconds: 0.2) == [])
        #expect(!d.isPausing)
        d.endSilence = UtteranceEnding.silence(after: "Slackを開いてください")
        #expect(feed(&d, -70, seconds: 0.56) == [.closed])
        // 終わったあとに届いた文の長さは、次の発話に使わない
        d.endSilence = UtteranceEnding.stop
        #expect(feed(&d, -25, seconds: 1) == [.opened])
        #expect(feed(&d, -70, seconds: 0.8) == [])
        #expect(feed(&d, -70, seconds: 0.4) == [.closed])
    }

    @Test func 文の終わり方で_待つ長さを変える() {
        for text in ["止めて", "止めて。", "Stop", "ちょっと待って"] {
            #expect(UtteranceEnding.silence(after: text) == UtteranceEnding.stop, "\(text)")
        }
        for text in ["メモを開いてください。", "下にスクロールお願いします", "これ消してほしい"] {
            #expect(UtteranceEnding.silence(after: text) == UtteranceEnding.complete, "\(text)")
        }
        for text in ["Slackを開いて", "この文を読んで。", "閉じて", "田中さんに送って", "音量を落として"] {
            #expect(UtteranceEnding.silence(after: text) == UtteranceEnding.request, "\(text)")
        }
        for text in ["", "て", "メモを", "明日の予定について", "今日は天気がいい", "田中さんだって"] {
            #expect(UtteranceEnding.silence(after: text) == UtteranceEnding.unfinished, "\(text)")
        }
    }

    @Test func 指示がないまま時間がたつと切る() {
        var idle = IdleLimit(now: 100)
        #expect(!idle.isOver(now: 399, minutes: 5))
        #expect(idle.isOver(now: 400, minutes: 5))
        idle.touch(now: 300)
        #expect(!idle.isOver(now: 599, minutes: 5))
        #expect(idle.isOver(now: 600, minutes: 5))
    }

    @Test func ほかのアプリがマイクを使った間の発話は捨てる() {
        var usage = MicrophoneUsage()
        usage.update(inUse: false, now: 1)
        #expect(!usage.overlapped(utteranceStartedAt: 0))
        usage.update(inUse: true, now: 5)
        usage.update(inUse: false, now: 6)
        #expect(usage.overlapped(utteranceStartedAt: 4))
        #expect(usage.overlapped(utteranceStartedAt: 5))
        #expect(!usage.overlapped(utteranceStartedAt: 5.5))
    }

    @Test func HeySiriを待つプロセスだけを数えない() {
        #expect(MicrophoneUsage.isAlwaysListening(bundleID: "com.apple.CoreSpeech"))
        #expect(!MicrophoneUsage.isAlwaysListening(bundleID: "us.zoom.xos"))
        #expect(!MicrophoneUsage.isAlwaysListening(bundleID: "com.apple.FaceTime"))
        #expect(!MicrophoneUsage.isAlwaysListening(bundleID: "com.example.siri"))
        #expect(!MicrophoneUsage.isAlwaysListening(bundleID: ""))
    }

    @Test func 設定は選べる値だけを読む() throws {
        let name = "ListeningTests.\(UUID().uuidString)"
        let defaults = try #require(UserDefaults(suiteName: name))
        defer { defaults.removePersistentDomain(forName: name) }
        #expect(ListeningSettings.load(from: defaults).idleMinutes == 5)
        ListeningSettings(idleMinutes: 30).save(to: defaults)
        #expect(ListeningSettings.load(from: defaults).idleMinutes == 30)
        ListeningSettings(idleMinutes: 0).save(to: defaults)
        #expect(ListeningSettings.load(from: defaults).idleMinutes == 5)
    }

    @Test func 聞こえた文の扱いと表示() throws {
        func outcome(_ json: String) throws -> HeardOutcome {
            HeardOutcome(try JSONDecoder().decode(StartTaskResponse.self, from: Data(json.utf8)))
        }
        #expect(try outcome(#"{ "id": null, "disposition": "ignored", "error": null }"#) == .ignored)
        #expect(try outcome(#"{ "id": null, "disposition": "ignored", "error": "判定できない" }"#) == .failed("判定できない"))
        #expect(try outcome(#"{ "id": "t_1", "state": "queued", "disposition": "queued" }"#) == .accepted)
        #expect(try outcome(#"{ "id": "t_1", "stopped": true, "disposition": "stopped" }"#) == .stopped)
        // 何も動いていないときの「やめて」は、会話とみなす
        #expect(try outcome(#"{ "id": null, "stopped": false, "disposition": "stopped" }"#) == .ignored)
        #expect(ListeningPhase.off.line == nil)
        #expect(ListeningPhase.heard("明日さ", .ignored).line == "聞き流しました：明日さ")
        #expect(!ListeningPhase.failed("x").isOn)
        #expect(ListeningPhase.paused("Zoom").isOn)
        let long = String(repeating: "あ", count: 50) + "い"
        let line = try #require(ListeningPhase.hearing(long).line)
        #expect(line.hasPrefix("…") && line.hasSuffix("い") && line.count == 40)
    }

    @Test func 聞こえた文だと伝える() throws {
        let body = try JSONEncoder().encode(StartTaskRequest(text: "x", requestID: "r", heard: true))
        let json = try #require(try JSONSerialization.jsonObject(with: body) as? [String: Any])
        #expect(json["heard"] as? Bool == true)
    }
}
