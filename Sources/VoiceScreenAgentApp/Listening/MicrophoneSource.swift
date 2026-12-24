import AVFoundation
import VoiceScreenAgentCore

/// マイクから取り出した音の1かたまり。写しなので、ほかのスレッドで読んでよい
struct AudioChunk: @unchecked Sendable {
    let buffer: AVAudioPCMBuffer
}

/// マイクを開いたままにし、発話ごとに音の列を渡す。列の終わりが、発話の終わりである。
///
/// 発話の判定より前の約0.4秒も渡す（話し始めの音が欠けないように）
final class MicrophoneSource: @unchecked Sendable {
    enum Failure: LocalizedError {
        case noDevice

        var errorDescription: String? { "使えるマイクがありません" }
    }

    private static let leadSeconds = 0.4

    /// 音の処理の順番を守る。下の変数は、始めたあとはこの中だけで触る
    private let queue = DispatchQueue(label: "VoiceScreenAgent.microphone")
    /// 発話の番号（1から）と、その音
    private let onUtterance: @Sendable (Int, AsyncStream<AudioChunk>) -> Void
    /// 話の切れ目に入った（true）か、また話し始めた（false）
    private let onPause: @Sendable (Bool) -> Void
    private let onLost: @Sendable (String) -> Void
    /// マイクを開くたびに作り直す（差し替えたあとに、前のマイクの形式が残らないように）
    private var engine: AVAudioEngine?
    private var detector = UtteranceDetector()
    private var lead: [AudioChunk] = []
    private var utterance: AsyncStream<AudioChunk>.Continuation?
    private var utteranceID = 0
    private var isStopped = false
    private var observer: (any NSObjectProtocol)?

    init(onUtterance: @escaping @Sendable (Int, AsyncStream<AudioChunk>) -> Void,
         onPause: @escaping @Sendable (Bool) -> Void,
         onLost: @escaping @Sendable (String) -> Void) {
        self.onUtterance = onUtterance
        self.onPause = onPause
        self.onLost = onLost
    }

    func start() throws {
        try queue.sync { try open() }
    }

    func stop() {
        queue.sync {
            isStopped = true
            close()
        }
    }

    /// 発話 `id` を、無音が `seconds` 続いたら終わりとみなす。次の発話が始まっていれば、何もしない
    func endUtterance(_ id: Int, afterSilence seconds: Double) {
        queue.async {
            guard id == self.utteranceID else { return }
            self.detector.endSilence = seconds
        }
    }

    private func close() {
        if let observer {
            NotificationCenter.default.removeObserver(observer)
        }
        observer = nil
        engine?.inputNode.removeTap(onBus: 0)
        engine?.stop()
        engine = nil
        utterance?.finish()
        utterance = nil
        lead = []
        detector = UtteranceDetector()
    }

    private func open() throws {
        let engine = AVAudioEngine()
        let input = engine.inputNode
        let format = input.outputFormat(forBus: 0)
        guard format.sampleRate > 0, format.channelCount > 0 else { throw Failure.noDevice }
        input.installTap(onBus: 0, bufferSize: 2048, format: format) { [weak self] buffer, _ in
            guard let self, let copy = buffer.copied() else { return }
            let chunk = AudioChunk(buffer: copy)
            self.queue.async { self.receive(chunk) }
        }
        engine.prepare()
        do {
            try engine.start()
        } catch {
            input.removeTap(onBus: 0)
            throw error
        }
        self.engine = engine
        // マイクを差し替えたときなど。エンジンは止まっているので、新しいマイクで開き直す
        observer = NotificationCenter.default.addObserver(
            forName: .AVAudioEngineConfigurationChange, object: engine, queue: nil
        ) { [weak self, weak engine] _ in
            self?.queue.async {
                // 続けて届いた知らせで、開き直したばかりのものを閉じない
                guard let self, let engine, self.engine === engine else { return }
                self.reopen()
            }
        }
    }

    private func reopen() {
        guard !isStopped else { return }
        close()
        do {
            try open()
        } catch {
            onLost("マイクを使えなくなりました：\(error.localizedDescription)")
        }
    }

    private func receive(_ chunk: AudioChunk) {
        guard !isStopped else { return }
        let wasPausing = detector.isPausing
        let event = detector.feed(level: chunk.buffer.level, seconds: chunk.buffer.seconds)
        if event == .opened {
            let (stream, continuation) = AsyncStream<AudioChunk>.makeStream()
            for early in lead {
                continuation.yield(early)
            }
            lead = []
            utterance = continuation
            utteranceID += 1
            onUtterance(utteranceID, stream)
        }
        if let utterance {
            utterance.yield(chunk)
        } else {
            lead.append(chunk)
            var kept = lead.reduce(0) { $0 + $1.buffer.seconds }
            while let first = lead.first, kept - first.buffer.seconds >= Self.leadSeconds {
                kept -= first.buffer.seconds
                lead.removeFirst()
            }
        }
        if detector.isPausing != wasPausing, event == nil {
            onPause(detector.isPausing)
        }
        if event == .closed {
            utterance?.finish()
            utterance = nil
        }
    }
}

extension AVAudioPCMBuffer {
    var seconds: Double {
        format.sampleRate > 0 ? Double(frameLength) / format.sampleRate : 0
    }

    /// 最初のチャンネルの音量（dBFS）
    var level: Double {
        guard let data = floatChannelData, frameLength > 0 else { return -90 }
        var sum: Float = 0
        for i in 0..<Int(frameLength) {
            let sample = data[0][i * stride]
            sum += sample * sample
        }
        return 20 * log10(max(Double((sum / Float(frameLength)).squareRoot()), 1e-6))
    }

    func copied() -> AVAudioPCMBuffer? {
        guard let copy = AVAudioPCMBuffer(pcmFormat: format, frameCapacity: frameLength) else { return nil }
        copy.frameLength = frameLength
        let source = UnsafeMutableAudioBufferListPointer(mutableAudioBufferList)
        let target = UnsafeMutableAudioBufferListPointer(copy.mutableAudioBufferList)
        for (s, t) in zip(source, target) {
            guard let from = s.mData, let to = t.mData else { continue }
            memcpy(to, from, Int(min(s.mDataByteSize, t.mDataByteSize)))
        }
        return copy
    }
}
