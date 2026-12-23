import Foundation
import Testing
@testable import VoiceScreenAgentCore

@Suite struct ListeningTests {
    /// 0.04秒ずつ、`seconds` 秒分の同じ音量を渡し、起きたことを返す
    private func feed(_ d: inout UtteranceDetector, _ level: Double, seconds: Double) -> [UtteranceDetector.Event] {
        (0..<Int((seconds / 0.04).rounded())).compactMap { _ in d.feed(level: level, seconds: 0.04) }
    }

    @Test func 話すと始まり_少し黙ると終わる() {
        var d = UtteranceDetector()
        #expect(feed(&d, -70, seconds: 2) == [])
        #expect(feed(&d, -25, seconds: 1) == [.opened])
        // 言いよどみでは切らない
        #expect(feed(&d, -70, seconds: 0.6) == [])
        #expect(feed(&d, -25, seconds: 1) == [])
        #expect(feed(&d, -70, seconds: 1) == [.closed])
        #expect(feed(&d, -25, seconds: 1) == [.opened])
    }

    @Test func 一瞬の物音と_周りの雑音では始まらない() {
        var d = UtteranceDetector()
        #expect(feed(&d, -70, seconds: 1) == [])
        #expect(feed(&d, -20, seconds: 0.08) == [])
        #expect(feed(&d, -70, seconds: 1) == [])
        // 雑音が大きい部屋では、基準が上がる
        #expect(feed(&d, -48, seconds: 5) == [])
        #expect(feed(&d, -40, seconds: 2) == [])
        #expect(feed(&d, -25, seconds: 1) == [.opened])
    }

    @Test func 途切れない音は_上限で終え_次からは雑音とみなす() {
        var d = UtteranceDetector()
        #expect(feed(&d, -70, seconds: 1) == [])
        #expect(feed(&d, -35, seconds: 60) == [.opened, .closed])
        #expect(feed(&d, -15, seconds: 1) == [.opened])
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
        // 10 は、聞き始める前からマイクを使っている（Hey Siri など）
        var usage = MicrophoneUsage(alreadyUsing: [10])
        #expect(usage.update(using: [10], now: 1) == [])
        #expect(!usage.overlapped(utteranceStartedAt: 0))
        #expect(usage.update(using: [10, 20], now: 5) == [20])
        #expect(usage.overlapped(utteranceStartedAt: 4))
        #expect(usage.update(using: [10], now: 6) == [])
        #expect(usage.overlapped(utteranceStartedAt: 5))
        #expect(!usage.overlapped(utteranceStartedAt: 5.5))
        // 一度使い終わったら、次からは数える
        #expect(usage.update(using: [], now: 7) == [])
        #expect(usage.update(using: [10], now: 8) == [10])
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
        let ignored = try JSONDecoder().decode(
            StartTaskResponse.self, from: Data(#"{ "id": null, "disposition": "ignored" }"#.utf8))
        #expect(HeardOutcome(ignored.disposition) == .ignored)
        #expect(HeardOutcome(.queued) == .accepted)
        #expect(HeardOutcome(.stopped) == .stopped)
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
