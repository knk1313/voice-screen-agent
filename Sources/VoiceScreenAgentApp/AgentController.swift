import AppKit
import VoiceScreenAgentCore

/// アプリの中心。設定とAPIキーを持ち、サーバーを動かし、APIを呼び、イベントから状態を作る。
@MainActor
final class AgentController: ObservableObject {
    @Published private(set) var state = AgentState()
    @Published private(set) var settings: AppSettings
    /// サーバーが出した直近の行（設定画面の「ログ」に出す）
    @Published private(set) var logLines: [String] = []
    /// キーチェーンにキーがある環境変数の名前
    @Published private(set) var savedKeyNames: Set<String> = []

    /// 状態が変わったとき（メニューバーのアイコンを変える）
    var onStateChange: ((AgentState) -> Void)?

    let paths = AppPaths()
    private let defaults = UserDefaults.standard
    private let server = ServerProcess()
    private let maxLogLines = 300

    /// いま動いているサーバーのポート（設定を変えて保存するまでは、設定の値と違うことがある）
    private var serverPort: Int
    /// いま動いているサーバーに渡した引数とキー。変わったら起動し直す
    private var runningArguments: [String]?
    private var runningKeys: [String: String]?
    /// 起動し直しが重なったとき、古い方を途中でやめるための番号
    private var generation = 0
    private var eventsTask: Task<Void, Never>?
    private var statusTimer: Timer?

    init() {
        let loaded = AppSettings.load(from: UserDefaults.standard)
        settings = loaded
        serverPort = loaded.port
        refreshSavedKeys()

        server.onLine = { [weak self] line in
            self?.appendLog(line)
        }
        server.onUnexpectedExit = { [weak self] status, lastLine in
            guard let self else { return }
            self.stopEvents()
            self.runningArguments = nil
            let reason = lastLine ?? "終了コード \(status)"
            self.dispatch(.serverFailed("サーバーが終了しました：\(reason)"))
        }
    }

    var client: APIClient { APIClient(port: serverPort, paths: paths) }

    /// いまのモデルが使うキーの環境変数の名前。キーのいらないモデルなら nil
    var requiredKeyName: String? { ProviderKey.envName(for: settings.model) }

    // MARK: - 起動と終了

    func launch() {
        restartServer()
        statusTimer?.invalidate()
        // 許可を与えた、キーを入れた、などの変化を拾うため、ときどき状態を読み直す
        statusTimer = Timer.scheduledTimer(withTimeInterval: 5, repeats: true) { [weak self] _ in
            MainActor.assumeIsolated {
                self?.refreshStatusIfRunning()
            }
        }
    }

    func shutdown() {
        statusTimer?.invalidate()
        statusTimer = nil
        stopEvents()
        server.terminateNow()
    }

    /// サーバーを起動し直す。`rotateToken` が true なら、APIのトークンを作り直させる
    func restartServer(rotateToken: Bool = false) {
        generation += 1
        let current = generation
        Task {
            await self.performRestart(rotateToken: rotateToken, generation: current)
        }
    }

    private func performRestart(rotateToken: Bool, generation current: Int) async {
        stopEvents()
        dispatch(.serverStarting)
        await server.stop()
        guard current == generation else { return }

        guard let executable = ServerProcess.findExecutable() else {
            runningArguments = nil
            dispatch(.serverFailed("サーバー（vsa）が見つかりません。scripts/build-app.sh でアプリを作り直す"))
            return
        }
        let pid = ProcessInfo.processInfo.processIdentifier
        let arguments = ServerArguments.build(settings: settings, protectPID: pid, rotateToken: rotateToken)
        let keys = currentKeys()
        appendLog("［アプリ］サーバーを起動します：\(executable.path)")
        do {
            try server.start(executable: executable, arguments: arguments, keyLine: ProviderKey.stdinLine(keys: keys))
        } catch {
            runningArguments = nil
            dispatch(.serverFailed("サーバーを起動できません：\(error.localizedDescription)"))
            return
        }
        serverPort = settings.validated().port
        runningArguments = ServerArguments.build(settings: settings, protectPID: pid)
        runningKeys = keys

        // /v1/health が答えるまで、最大5秒待つ
        var healthy = false
        for _ in 0..<25 {
            guard current == generation else { return }
            if !server.isRunning { break }
            if let health = try? await client.health(), health.ok {
                healthy = true
                break
            }
            try? await Task.sleep(nanoseconds: 200_000_000)
        }
        guard current == generation else { return }
        guard healthy else {
            let reason = server.lastLine ?? "応答がありません"
            dispatch(.serverFailed("サーバーが応答しません：\(reason)"))
            return
        }
        await refreshStatus()
        startEvents()
    }

    // MARK: - 指示

    /// 指示を送る。実行中の指示があれば止めてから始める（if_busy: replace）
    func submit(_ text: String) {
        let trimmed = text.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty else { return }
        dispatch(.taskRequested(trimmed))
        let client = self.client
        Task {
            do {
                let response = try await client.startTask(text: trimmed, ifBusy: "replace")
                self.dispatch(.taskAccepted(id: response.id))
            } catch let error as APIError {
                if case let .http(_, _, _, problems) = error, !problems.isEmpty {
                    await self.refreshStatus()
                }
                self.dispatch(.taskFailed(error.message))
            } catch {
                self.dispatch(.taskFailed(error.localizedDescription))
            }
        }
    }

    func stopTask() {
        dispatch(.stopRequested)
        let client = self.client
        Task {
            do {
                _ = try await client.stop()
            } catch let error as APIError {
                self.appendLog("［アプリ］止められませんでした：\(error.message)")
            } catch {
                self.appendLog("［アプリ］止められませんでした：\(error.localizedDescription)")
            }
        }
    }

    // MARK: - 状態

    func refreshStatusIfRunning() {
        guard server.isRunning else { return }
        Task {
            await self.refreshStatus()
        }
    }

    private func refreshStatus() async {
        do {
            let status = try await client.status()
            dispatch(.statusLoaded(status))
        } catch {
            // 一時的に読めないときは、状態を変えない。サーバーが終わったときは onUnexpectedExit が知らせる
        }
    }

    private func startEvents() {
        eventsTask?.cancel()
        let stream = client.events()
        eventsTask = Task { [weak self] in
            for await item in stream {
                guard let self else { return }
                switch item {
                case .connected:
                    await self.refreshStatus()
                case let .event(event):
                    self.dispatch(.event(event))
                case .disconnected:
                    break
                }
            }
        }
    }

    private func stopEvents() {
        eventsTask?.cancel()
        eventsTask = nil
    }

    private func dispatch(_ action: AgentAction) {
        let next = AgentReducer.reduce(state, action)
        guard next != state else { return }
        state = next
        onStateChange?(next)
    }

    // MARK: - 設定

    /// 設定を保存する。サーバーの引数が変わるなら起動し直す
    func save(settings newSettings: AppSettings) {
        let validated = newSettings.validated()
        validated.save(to: defaults)
        settings = validated
        restartIfNeeded()
    }

    /// APIキーを保存する。失敗したら理由を返す
    func saveKey(_ value: String, name: String) -> String? {
        let trimmed = value.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty else { return "キーが空です" }
        if let error = KeychainStore.save(trimmed, account: name) {
            return error
        }
        refreshSavedKeys()
        restartIfNeeded()
        return nil
    }

    /// APIキーを消す。失敗したら理由を返す
    func deleteKey(name: String) -> String? {
        if let error = KeychainStore.delete(account: name) {
            return error
        }
        refreshSavedKeys()
        restartIfNeeded()
        return nil
    }

    func rotateToken() {
        restartServer(rotateToken: true)
    }

    private func refreshSavedKeys() {
        savedKeyNames = Set(ProviderKey.allNames.filter { KeychainStore.exists(account: $0) })
    }

    /// いまのモデルが使うキー。キーチェーンから読む（値はここから先、サーバーの標準入力にだけ渡す）
    private func currentKeys() -> [String: String] {
        guard let name = requiredKeyName, let value = KeychainStore.read(account: name) else { return [:] }
        return [name: value]
    }

    private func restartIfNeeded() {
        let pid = ProcessInfo.processInfo.processIdentifier
        let arguments = ServerArguments.build(settings: settings, protectPID: pid)
        if arguments != runningArguments || currentKeys() != runningKeys || !server.isRunning {
            restartServer()
        }
    }

    // MARK: - ログ

    private func appendLog(_ line: String) {
        let capped = line.count > 500 ? String(line.prefix(500)) + "…" : line
        logLines.append(capped)
        if logLines.count > maxLogLines {
            logLines.removeFirst(logLines.count - maxLogLines)
        }
    }

    // MARK: - ローカルAPIの案内

    /// 設定画面の「curlの例をコピー」で渡す文
    var curlExample: String {
        let port = settings.validated().port
        return """
        TOKEN="$(cat "$HOME/Library/Application Support/voice-screen-agent/api-token")"
        curl -sS http://127.0.0.1:\(port)/v1/tasks \\
          -H "Authorization: Bearer $TOKEN" \\
          -H "Content-Type: application/json" \\
          -d '{"text":"TextEditに hello と入力して"}'
        """
    }
}
