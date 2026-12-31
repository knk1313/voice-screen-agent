import AppKit
import AVFoundation
import VoiceScreenAgentCore

/// 「聞きっぱなしモード」。オンの間はマイクを開いたままにし、発話ごとに文字にして、サーバーに渡す。
///
/// 指示かどうかはサーバーが決める（docs/API.md の `heard`）。次のときは、自分でマイクを切る：指示がないまま
/// 決めた時間がたった、画面をロックした、スリープする、マイクを使えなくなった
@MainActor
final class HandsFreeController: ObservableObject {
    @Published private(set) var phase: ListeningPhase = .off {
        didSet {
            if phase != oldValue { onPhaseChange?(phase) }
        }
    }
    @Published private(set) var settings: ListeningSettings

    /// ⌥⇧Space を登録できたか（ほかのアプリが使っていると false）
    @Published var hotKeyWorks = true

    var onPhaseChange: ((ListeningPhase) -> Void)?
    /// 聞こえた文が指示として受けられたときに呼ぶ（パネルを閉じる）
    var onAccepted: (() -> Void)?

    private let agent: AgentController
    private let defaults = UserDefaults.standard
    /// 動いている間だけある。型に macOS 26 の条件が付くので、`Any` で持つ
    private var session: Any?
    /// オンとオフの切り替えのたびに進める。前の回の遅れた結果を捨てるため
    private var generation = 0

    init(agent: AgentController) {
        self.agent = agent
        settings = ListeningSettings.load(from: UserDefaults.standard)
        let off: @Sendable (Notification) -> Void = { [weak self] _ in
            MainActor.assumeIsolated { self?.turnOff() }
        }
        NSWorkspace.shared.notificationCenter.addObserver(
            forName: NSWorkspace.willSleepNotification, object: nil, queue: .main, using: off)
        NSWorkspace.shared.notificationCenter.addObserver(
            forName: NSWorkspace.sessionDidResignActiveNotification, object: nil, queue: .main, using: off)
        DistributedNotificationCenter.default().addObserver(
            forName: Notification.Name("com.apple.screenIsLocked"), object: nil, queue: .main, using: off)
    }

    func toggle() {
        if phase.isOn {
            turnOff()
        } else {
            turnOn()
        }
    }

    func turnOff() {
        generation += 1
        if #available(macOS 26.0, *) {
            (session as? HandsFreeSession)?.stop()
        }
        session = nil
        phase = .off
    }

    func setIdleMinutes(_ minutes: Int) {
        settings.idleMinutes = minutes
        settings.save(to: defaults)
    }

    private func turnOn() {
        guard #available(macOS 26.0, *) else {
            phase = .failed("聞きっぱなしモードは macOS 26 から使えます")
            return
        }
        // 使う理由の文がないと、マイクの許可を求めたときに macOS がアプリを終わらせる（swift run で動かしたとき）
        guard Bundle.main.object(forInfoDictionaryKey: "NSMicrophoneUsageDescription") != nil else {
            phase = .failed("scripts/build-app.sh で作ったアプリで使ってください")
            return
        }
        generation += 1
        let current = generation
        phase = .preparing
        agent.prepare()
        Task { [self] in
            guard await AVAudioApplication.requestRecordPermission() else {
                self.fail("マイクの許可がありません。設定の「許可」から許可してください", generation: current)
                return
            }
            do {
                let recognizer = try await UtteranceRecognizer(language: Locale(identifier: "ja-JP"))
                guard current == self.generation else { return }
                let session = HandsFreeSession(recognizer: recognizer, agent: self.agent,
                                               idleMinutes: { [weak self] in self?.settings.idleMinutes ?? 0 })
                session.onPhase = { [weak self] phase in
                    guard let self, current == self.generation else { return }
                    self.phase = phase
                }
                session.onEnd = { [weak self] message in
                    guard let self, current == self.generation else { return }
                    self.turnOff()
                    if let message { self.phase = .failed(message) }
                }
                session.onAccepted = { [weak self] in self?.onAccepted?() }
                // 通話中なら、start がすぐに「聞きません」に変える
                self.phase = .listening
                try session.start()
                self.session = session
            } catch {
                self.fail("聞き始められませんでした：\(error.localizedDescription)", generation: current)
            }
        }
    }

    private func fail(_ message: String, generation current: Int) {
        guard current == generation else { return }
        phase = .failed(message)
    }
}

/// マイクを開いてから切るまでの1回分
@available(macOS 26.0, *)
@MainActor
private final class HandsFreeSession {
    var onPhase: ((ListeningPhase) -> Void)?
    /// 自分で終わるとき。うまくいかなかったなら、その理由
    var onEnd: ((String?) -> Void)?
    var onAccepted: (() -> Void)?

    private let recognizer: UtteranceRecognizer
    private let agent: AgentController
    private let idleMinutes: () -> Int
    private var microphone: MicrophoneSource?
    private var timer: Timer?
    private var idle = IdleLimit(now: HandsFreeSession.now())
    private var usage = MicrophoneUsage()
    /// マイクを使っているほかのアプリの名前
    private var pausedBy: String?
    /// 前の発話の文字起こし。話した順に送るために待つ
    private var previous: Task<Void, Never>?
    private var utterances: [Int: Task<Void, Never>] = [:]
    /// 送って、返事を待っている文
    private var sending: [Int: Task<Void, Never>] = [:]
    /// いちばん新しい発話の番号と、始まった時刻
    private var count = 0
    private var spokenSince: TimeInterval = 0
    /// いまの発話の、途中までの文
    private var partial = ""
    private var isPausing = false
    private var resetTask: Task<Void, Never>?
    private var isStopped = false

    init(recognizer: UtteranceRecognizer, agent: AgentController, idleMinutes: @escaping () -> Int) {
        self.recognizer = recognizer
        self.agent = agent
        self.idleMinutes = idleMinutes
    }

    func start() throws {
        let source = MicrophoneSource(
            onUtterance: { [weak self] id, audio in
                Task { @MainActor [weak self] in self?.begin(audio, id: id) }
            },
            onPause: { [weak self] pausing in
                Task { @MainActor [weak self] in self?.pause(pausing) }
            },
            onLost: { [weak self] message in
                Task { @MainActor [weak self] in self?.onEnd?(message) }
            }
        )
        try source.start()
        microphone = source
        let tick = Timer(timeInterval: 0.5, repeats: true) { [weak self] _ in
            MainActor.assumeIsolated { self?.tick() }
        }
        tick.tolerance = 0.1
        RunLoop.main.add(tick, forMode: .common)
        timer = tick
        checkOtherApps()
    }

    func stop() {
        isStopped = true
        timer?.invalidate()
        timer = nil
        microphone?.stop()
        microphone = nil
        resetTask?.cancel()
        utterances.values.forEach { $0.cancel() }
        utterances = [:]
        // 送ったあとで判定を待っている文も、始めさせない
        sending.values.forEach { $0.cancel() }
        if !sending.isEmpty {
            agent.forgetHeard()
        }
        sending = [:]
    }

    private static func now() -> TimeInterval { ProcessInfo.processInfo.systemUptime }

    private func tick() {
        checkOtherApps()
        let now = Self.now()
        if agent.state.isBusy {
            idle.touch(now: now)
        }
        if idle.isOver(now: now, minutes: idleMinutes()) {
            onEnd?(nil)
        }
    }

    private func checkOtherApps() {
        let users = MicrophoneUsers.current() ?? ["（確かめられないアプリ）"]
        usage.update(inUse: !users.isEmpty, now: Self.now())
        let name = users.first
        guard name != pausedBy else { return }
        pausedBy = name
        show(resting)
    }

    private var resting: ListeningPhase {
        pausedBy.map(ListeningPhase.paused) ?? .listening
    }

    private func show(_ phase: ListeningPhase) {
        guard !isStopped else { return }
        resetTask?.cancel()
        resetTask = nil
        onPhase?(phase)
        if case .heard = phase {
            resetTask = Task { [weak self] in
                try? await Task.sleep(for: .seconds(2.5))
                guard !Task.isCancelled, let self else { return }
                self.show(self.resting)
            }
        }
    }

    private func begin(_ audio: AsyncStream<AudioChunk>, id: Int) {
        guard !isStopped else { return }
        let startedAt = Self.now()
        checkOtherApps()
        if pausedBy == nil {
            show(.hearing(""))
        }
        count = id
        spokenSince = startedAt
        partial = ""
        isPausing = false
        // 話している間に、エージェントの起動とモデルへの接続を済ませる
        agent.prepare()
        let before = previous
        let task = Task { [weak self, recognizer] in
            let text: Result<String, any Error>
            do {
                text = .success(try await recognizer.transcribe(audio) { [weak self] partial in
                    Task { @MainActor [weak self] in self?.showPartial(partial, of: id) }
                })
            } catch {
                text = .failure(error)
            }
            await before?.value
            guard !Task.isCancelled else { return }
            self?.finish(text, startedAt: startedAt, id: id)
        }
        previous = task
        utterances[id] = task
    }

    private func showPartial(_ text: String, of id: Int) {
        guard id == count, utterances[id] != nil, pausedBy == nil else { return }
        show(.hearing(text))
        guard text != partial else { return }
        partial = text
        let silence = UtteranceEnding.silence(after: text)
        microphone?.endUtterance(id, afterSilence: silence)
        // 言い切った形なら、途切れるのも待たずに尋ねておく
        previewIf(isPausing || silence < UtteranceEnding.unfinished)
    }

    /// 話の切れ目に入ったら、指示かどうかの判定を先に始めてもらう。話し終わるのを待つ間に答えが出る
    private func pause(_ pausing: Bool) {
        isPausing = pausing
        previewIf(pausing)
    }

    private func previewIf(_ ready: Bool) {
        guard ready, !partial.isEmpty, !isStopped else { return }
        // 通話中の言葉は、話し終わったあとに捨てる。その前にも送らない
        checkOtherApps()
        guard pausedBy == nil, !usage.overlapped(utteranceStartedAt: spokenSince) else { return }
        agent.previewHeard(partial)
    }

    private func finish(_ result: Result<String, any Error>, startedAt: TimeInterval, id: Int) {
        utterances[id] = nil
        if id == count {
            isPausing = false
        }
        checkOtherApps()
        guard !usage.overlapped(utteranceStartedAt: startedAt) else {
            if id == count { show(resting) }
            return
        }
        let text: String
        switch result {
        case let .success(said):
            text = said
        case let .failure(error):
            show(.heard("", .failed("文字にできませんでした（\(error.localizedDescription)）")))
            return
        }
        guard !text.isEmpty else {
            if id == count { show(resting) }
            return
        }
        // 判定を待つ間も、次の発話（「止めて」など）を送れるように、返事は別に待つ
        sending[id] = Task { [weak self, agent] in
            let outcome = await agent.hear(text)
            guard let self, !self.isStopped else { return }
            self.sending[id] = nil
            if outcome == .accepted {
                self.onAccepted?()
            }
            if outcome == .accepted || outcome == .stopped {
                self.idle.touch(now: Self.now())
            }
            // 次を話し始めていたら、そちらを見せ続ける
            if self.utterances.isEmpty {
                self.show(.heard(text, outcome))
            }
        }
    }
}
