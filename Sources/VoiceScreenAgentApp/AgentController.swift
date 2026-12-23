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
    /// 「作業中の表示」の設定。サーバーの引数ではないので、変えても起動し直さない
    @Published private(set) var activityDisplay: ActivityDisplaySettings

    /// 状態が変わったとき（メニューバーのアイコンと「作業中」の表示を変える）
    var onStateChange: ((AgentState) -> Void)?
    /// 「作業中の表示」の設定が変わったとき
    var onActivityDisplayChange: ((ActivityDisplaySettings) -> Void)?
    /// 取り消せない操作の確認が来たとき（`id`、行、理由、待つ秒数）
    var onConfirm: ((Int, String, String?, Double?) -> Void)?
    /// 確認が終わったとき（`id`。nil はどの確認も）
    var onConfirmClosed: ((Int?) -> Void)?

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
    /// アプリの終了の処理を始めた
    private var isQuitting = false
    private var eventsTask: Task<Void, Never>?
    private var statusTimer: Timer?
    /// 待機中に、状態を読まずに過ごした回数
    private var quietTicks = 0

    /// Return を押してから、サーバーの返事が来るまでの指示
    private struct Submission {
        /// 送り直しても変えない `request_id`
        let requestID: String
        /// 送る前か送っている間に、停止を押した
        var stopRequested = false
    }
    private var submission: Submission?

    init() {
        let loaded = AppSettings.load(from: UserDefaults.standard)
        settings = loaded
        activityDisplay = ActivityDisplaySettings.load(from: UserDefaults.standard)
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

    /// アプリが起動したサーバーのクライアント。サーバーが動いていなければ nil。
    /// トークンは、`server.json` が子プロセスを指すと確かめてから送る（APIClient を参照）
    var client: APIClient? {
        guard let pid = server.pid else { return nil }
        return APIClient(port: serverPort, serverPID: pid, paths: paths)
    }

    /// サーバーのプロセスID。パネルは、このプロセスが送った入力を受けない
    var serverPID: Int32? { server.pid }

    /// いまのモデルが使うキーの環境変数の名前。キーのいらないモデルなら nil
    var requiredKeyName: String? { ProviderKey.envName(for: settings.model) }

    // MARK: - 起動と終了

    func launch() {
        restartServer()
        statusTimer?.invalidate()
        // 許可を与えた、キーを入れた、などの変化を拾うため、ときどき状態を読み直す
        let timer = Timer.scheduledTimer(withTimeInterval: 5, repeats: true) { [weak self] _ in
            MainActor.assumeIsolated {
                self?.statusTimerFired()
            }
        }
        // ほかの処理とまとめて起きてよい。待機中に、このためだけにCPUを起こさない
        timer.tolerance = 2
        statusTimer = timer
    }

    /// 準備ができて待機している間は、12回に1回（約1分）だけ読む。状態の変化はイベントで届き、
    /// パネルを開いたときにも読み直す
    private func statusTimerFired() {
        switch state.phase {
        case .idle, .finished:
            quietTicks += 1
            guard quietTicks >= 12 else { return }
        case .serverDown, .notReady, .starting, .queued, .running:
            break
        }
        quietTicks = 0
        refreshStatusIfRunning()
    }

    /// パネルを開いたときに呼ぶ。指示を打っている間に、エージェントの起動とモデルへの接続を済ませる。
    /// 失敗しても、指示を送ったときに同じ準備をするので、知らせない
    func prepare() {
        guard let client else { return }
        Task {
            _ = try? await client.prepare()
        }
    }

    /// アプリの終了時に呼ぶ。サーバーが後始末（押したままの入力を離す、server.json を消す）を終えるまで待つ
    func shutdown() {
        // 先に番号を進め、途中の起動し直しが、終了を待つ間に次のサーバーを起動しないようにする
        generation += 1
        isQuitting = true
        statusTimer?.invalidate()
        statusTimer = nil
        stopEvents()
        server.stopBeforeQuit()
    }

    /// サーバーを起動し直す。`rotateToken` が true なら、APIのトークンを作り直させる
    func restartServer(rotateToken: Bool = false) {
        // 終了の処理を始めたら、起動し直さない
        guard !isQuitting else { return }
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
            dispatch(.serverFailed("サーバー（vsa）が見つかりません。scripts/build-app.sh でアプリを作り直してください"))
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

        // /v1/health が答えるまで、最大5秒待つ。server.json が子プロセスを指すまでは、トークンを送らない
        var healthy = false
        let deadline = Date().addingTimeInterval(5)
        while Date() < deadline {
            guard current == generation else { return }
            guard let client else { break }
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

    /// 指示を送る。実行中の指示があれば、サーバーが前の指示を区切りで終わらせてから始める（if_busy は送らない）。
    ///
    /// Return の1回ごとに `request_id` を作る。前面のアプリが戻るまで（`isSettled` が true になるまで）、最大
    /// `settleSeconds` 秒待ってから送る。送る直前に `isSafeToSend` が false なら送らない（パネルがキーウィンドウのまま、など）
    func submit(_ text: String, settleSeconds: TimeInterval = 0,
                isSettled: @escaping @MainActor () -> Bool = { true },
                isSafeToSend: @escaping @MainActor () -> Bool = { true }) {
        let trimmed = text.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty else { return }
        let requestID = StartTaskRequest.makeRequestID()
        submission = Submission(requestID: requestID)
        dispatch(.taskRequested(trimmed))
        Task {
            let deadline = Date().addingTimeInterval(settleSeconds)
            while !isSettled() && Date() < deadline {
                try? await Task.sleep(nanoseconds: 20_000_000)
            }
            await self.send(trimmed, requestID: requestID, isSafeToSend: isSafeToSend)
        }
    }

    private func send(_ text: String, requestID: String, isSafeToSend: @MainActor () -> Bool) async {
        // 待つ間に次の指示を送った
        guard submission?.requestID == requestID else { return }
        if submission?.stopRequested == true {
            submission = nil
            dispatch(.taskCancelled)
            return
        }
        guard isSafeToSend() else {
            submission = nil
            dispatch(.taskFailed("パネルが閉じきらなかったため送りませんでした"))
            return
        }
        var retried = false
        while true {
            guard let client else {
                finishSubmission(requestID, failure: "サーバーが動いていません")
                return
            }
            do {
                let response = try await client.startTask(text: text, requestID: requestID)
                guard submission?.requestID == requestID else { return }
                let stopAgain = submission?.stopRequested == true
                submission = nil
                dispatch(.taskAccepted(response))
                switch response.disposition {
                case .started, .queued:
                    // 返事を待つ間に停止を押した。サーバーが停止を先に受けていたときのため、もう一度止める
                    if stopAgain {
                        sendStop()
                    }
                case .duplicate, .stopped, .ignored:
                    break
                case .unknown:
                    if stopAgain {
                        sendStop()
                    }
                    await refreshStatus()
                }
                return
            } catch let error as APIError {
                // 通信の失敗では、同じ request_id で1回だけ送り直す（サーバーが受けていれば同じ指示として扱う）
                if case .transport = error, !retried, submission?.requestID == requestID,
                   submission?.stopRequested != true {
                    retried = true
                    try? await Task.sleep(nanoseconds: 500_000_000)
                    continue
                }
                if case let .http(_, _, _, problems) = error, !problems.isEmpty {
                    await refreshStatus()
                }
                finishSubmission(requestID, failure: error.message)
                return
            } catch {
                finishSubmission(requestID, failure: error.localizedDescription)
                return
            }
        }
    }

    /// つけっぱなしのマイクが拾った文を渡す。指示だったときの表示は、サーバーのイベントに任せる
    func hear(_ text: String) async -> HeardOutcome {
        guard let client else { return .failed("サーバーが動いていません") }
        do {
            let response = try await client.startTask(
                text: text, requestID: StartTaskRequest.makeRequestID(), heard: true
            )
            return HeardOutcome(response)
        } catch let error as APIError {
            return .failed(error.message)
        } catch {
            return .failed(error.localizedDescription)
        }
    }

    /// 話の切れ目で、そこまでの文が指示かどうかを先に判定させる。何も実行しない。失敗しても、話し終わったあとに
    /// 判定するので、知らせない
    func previewHeard(_ text: String) {
        guard let client else { return }
        Task {
            try? await client.previewHeard(text)
        }
    }

    /// マイクを切ったときに呼ぶ。判定中の文が、あとから始まらないようにする
    func forgetHeard() {
        guard let client else { return }
        Task {
            try? await client.forgetHeard()
        }
    }

    private func finishSubmission(_ requestID: String, failure message: String) {
        guard submission?.requestID == requestID else { return }
        submission = nil
        dispatch(.taskFailed(message))
    }

    func stopTask() {
        dispatch(.stopRequested)
        // 送る前なら送らない。送っている間なら、返事が来たらもう一度止める
        if submission != nil {
            submission?.stopRequested = true
        }
        sendStop()
    }

    private func sendStop() {
        guard let client else { return }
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
        guard let client else { return }
        do {
            let status = try await client.status()
            dispatch(.statusLoaded(status))
            // イベントを見落としても、待っている確認は出す
            if let c = status.confirm {
                onConfirm?(c.id, c.line, c.reason, c.seconds)
            }
        } catch {
            // 一時的に読めないときは、状態を変えない。サーバーが終わったときは onUnexpectedExit が知らせる
        }
    }

    private func startEvents() {
        eventsTask?.cancel()
        guard let client else { return }
        let stream = client.events()
        eventsTask = Task { [weak self] in
            for await item in stream {
                guard let self else { return }
                switch item {
                case .connected:
                    await self.refreshStatus()
                case let .event(event):
                    switch event {
                    case let .confirm(_, id, line, reason, seconds):
                        self.onConfirm?(id, line, reason, seconds)
                    case let .confirmed(_, id, _):
                        self.onConfirmClosed?(id)
                    case .result:
                        self.onConfirmClosed?(nil)
                    default:
                        break
                    }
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
        onConfirmClosed?(nil)
    }

    /// 確認に答える。届かなければ、サーバーは時間切れで「いいえ」にする
    func answerConfirm(id: Int, approve: Bool) {
        guard let client else { return }
        Task {
            _ = try? await client.confirm(id: id, approve: approve)
        }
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

    /// 「作業中の表示」の設定を保存して、すぐ反映する
    func setActivityDisplay(_ newValue: ActivityDisplaySettings) {
        guard newValue != activityDisplay else { return }
        newValue.save(to: defaults)
        activityDisplay = newValue
        onActivityDisplayChange?(newValue)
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
