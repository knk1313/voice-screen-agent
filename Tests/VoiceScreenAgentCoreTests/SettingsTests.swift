import Foundation
import Testing
@testable import VoiceScreenAgentCore

/// 設定・キーの名前・サーバーの引数のテスト
struct SettingsTests {
    private func emptyDefaults() -> UserDefaults {
        let name = "VoiceScreenAgentCoreTests.\(UUID().uuidString)"
        let defaults = UserDefaults(suiteName: name)!
        defaults.removePersistentDomain(forName: name)
        return defaults
    }

    @Test func 何も保存していなければ既定値になる() {
        let s = AppSettings.load(from: emptyDefaults())
        #expect(s == AppSettings())
        #expect(s.model == "anthropic:claude-haiku-5-5")
        #expect(s.autonomy == .auto)
        #expect(s.maxTurns == 30)
        #expect(s.maxSeconds == 300)
        #expect(s.autoPauseSeconds == 3)
        #expect(!s.quickTurns)
        #expect(s.port == 47821)
    }

    @Test func 保存した設定を読み戻せる() {
        let defaults = emptyDefaults()
        var s = AppSettings()
        s.model = "openai:gpt-5-mini"
        s.autonomy = .ask
        s.maxTurns = 50
        s.maxSeconds = 600
        s.autoPauseSeconds = 0
        s.quickTurns = true
        s.port = 50000
        s.save(to: defaults)
        #expect(AppSettings.load(from: defaults) == s)
    }

    @Test func 範囲外の値は範囲の端に寄せる() {
        var s = AppSettings()
        s.model = "   "
        s.maxTurns = 0
        s.maxSeconds = 99999
        s.autoPauseSeconds = -1
        s.port = 80
        let v = s.validated()
        #expect(v.model == AppSettings.defaultModel)
        #expect(v.maxTurns == 1)
        #expect(v.maxSeconds == 3600)
        #expect(v.autoPauseSeconds == 0)
        #expect(v.port == 1024)
    }

    @Test func 読めない値は既定値にする() {
        let defaults = emptyDefaults()
        defaults.set("どちらでもない", forKey: "autonomy")
        defaults.set("abc", forKey: "maxTurns")
        let s = AppSettings.load(from: defaults)
        #expect(s.autonomy == .auto)
        #expect(s.maxTurns == 30)
    }

    @Test func モデルの指定を確かめる() {
        #expect(AppSettings.modelProblem("anthropic:claude-haiku-5-5") == nil)
        #expect(AppSettings.modelProblem("ollama:llama3.2:3b") == nil)
        #expect(AppSettings.modelProblem("claude") != nil)
        #expect(AppSettings.modelProblem("anthropic:") != nil)
        #expect(AppSettings.modelProblem("nanika:model") != nil)
        #expect(AppSettings.modelProblem("openai-compatible:local-model") == nil)
    }

    @Test func プランナーに使えない提供元は断る() {
        // fake は --live では起動しない。structured は判定役、groq は文字起こし用
        #expect(AppSettings.modelProblem("fake:demo") != nil)
        #expect(AppSettings.modelProblem("structured:anthropic:claude-haiku-5-5") != nil)
        #expect(AppSettings.modelProblem("groq:whisper-large-v3") != nil)
    }

    @Test func モデルの提供元からキーの名前を決める() {
        #expect(ProviderKey.envName(for: "anthropic:claude-haiku-5-5") == "ANTHROPIC_API_KEY")
        #expect(ProviderKey.envName(for: " Anthropic:claude ") == "ANTHROPIC_API_KEY")
        #expect(ProviderKey.envName(for: "openai:gpt-5-mini") == "OPENAI_API_KEY")
        #expect(ProviderKey.envName(for: "openrouter:x/y") == "OPENROUTER_API_KEY")
        #expect(ProviderKey.envName(for: "structured:openai:gpt") == "OPENAI_API_KEY")
        #expect(ProviderKey.envName(for: "ollama:llama3.2:3b") == nil)
        #expect(ProviderKey.envName(for: "lmstudio:qwen") == nil)
        #expect(ProviderKey.envName(for: "fake:demo") == nil)
    }

    @Test func キーは1行のJSONで渡す() {
        let line = String(decoding: ProviderKey.stdinLine(keys: ["ANTHROPIC_API_KEY": "sk-ant/1\"2"]), as: UTF8.self)
        #expect(line == "{\"ANTHROPIC_API_KEY\":\"sk-ant/1\\\"2\"}\n")
        #expect(String(decoding: ProviderKey.stdinLine(keys: [:]), as: UTF8.self) == "{}\n")
    }

    @Test func サーバーの引数を設定から組み立てる() {
        var s = AppSettings()
        s.autonomy = .ask
        s.maxTurns = 40
        #expect(ServerArguments.build(settings: s, protectPID: 4242) == [
            "serve", "--live", "--keys-stdin",
            "--protect-pid", "4242",
            "--port", "47821",
            "--provider", "anthropic:claude-haiku-5-5",
            "--autonomy", "ask",
            "--max-turns", "40",
            "--max-seconds", "300",
            "--auto-pause", "3",
            "--stop-key", "esc",
        ])
    }

    @Test func トークンを作り直すときだけ引数を足す() {
        let args = ServerArguments.build(settings: AppSettings(), protectPID: 1, rotateToken: true)
        #expect(args.last == "--rotate-token")
        #expect(!ServerArguments.build(settings: AppSettings(), protectPID: 1).contains("--rotate-token"))
    }

    @Test func 連続入力を速くする設定は選んだときだけ渡す() {
        var s = AppSettings()
        #expect(!ServerArguments.build(settings: s, protectPID: 1).contains("--quick-turns"))
        s.quickTurns = true
        #expect(ServerArguments.build(settings: s, protectPID: 1).contains("--quick-turns"))
    }

    @Test func 引数は範囲に収めた値を使う() {
        var s = AppSettings()
        s.maxSeconds = 1
        s.model = ""
        let args = ServerArguments.build(settings: s, protectPID: 1)
        let i = args.firstIndex(of: "--max-seconds")!
        #expect(args[i + 1] == "10")
        let p = args.firstIndex(of: "--provider")!
        #expect(args[p + 1] == AppSettings.defaultModel)
    }

    @Test func server_jsonを読む() {
        let json = #"{ "version": 1, "port": 47821, "pid": 12345, "started_at": "2026-12-16T12:00:00+09:00", "extra": true }"#
        let info = ServerInfo.decode(Data(json.utf8))
        #expect(info?.port == 47821)
        #expect(info?.pid == 12345)
        #expect(info?.startedAt == "2026-12-16T12:00:00+09:00")
        #expect(ServerInfo.decode(Data("not json".utf8)) == nil)
    }

    @Test func ファイルの置き場所() {
        let paths = AppPaths(home: URL(fileURLWithPath: "/Users/me"))
        #expect(paths.tokenFile.path == "/Users/me/Library/Application Support/voice-screen-agent/api-token")
        #expect(paths.serverInfoFile.path == "/Users/me/Library/Application Support/voice-screen-agent/server.json")
        #expect(paths.logsDirectory.path == "/Users/me/Library/Logs/vsa")
        #expect(paths.rulesFile.path == "/Users/me/Library/Application Support/voice-screen-agent/rules.txt")
    }

    @Test func 決まりごとのファイルは_なければメモだけで作り_あれば触らない() throws {
        let home = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: home) }
        let paths = AppPaths(home: home)
        try paths.createRulesFileIfNeeded()
        let made = try String(contentsOf: paths.rulesFile, encoding: .utf8)
        #expect(made.split(separator: "\n").allSatisfy { $0.hasPrefix("#") })
        try Data("返事は短く\n".utf8).write(to: paths.rulesFile)
        try paths.createRulesFileIfNeeded()
        #expect(try String(contentsOf: paths.rulesFile, encoding: .utf8) == "返事は短く\n")
    }
}
