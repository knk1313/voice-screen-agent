import AVFoundation
import Speech

/// 発話を、Macの中の音声認識（macOS 26 の SpeechAnalyzer）で文字にする。音声はMacの外に出ない
@available(macOS 26.0, *)
final class UtteranceRecognizer: Sendable {
    enum Failure: LocalizedError {
        case unsupportedLanguage
        case conversion

        var errorDescription: String? {
            switch self {
            case .unsupportedLanguage: return "このMacの音声認識は日本語に対応していません"
            case .conversion: return "マイクの音声を変換できません"
            }
        }
    }

    private enum Module {
        case speech(SpeechTranscriber)
        case dictation(DictationTranscriber)

        var all: [any SpeechModule] {
            switch self {
            case let .speech(m): return [m]
            case let .dictation(m): return [m]
            }
        }
    }

    private let locale: Locale
    private let usesDictation: Bool

    /// 使う認識の方式を決め、なければ言語のデータを取り寄せる（初回だけ、Apple からダウンロードする）
    init(language: Locale) async throws {
        if SpeechTranscriber.isAvailable,
           let supported = await SpeechTranscriber.supportedLocale(equivalentTo: language) {
            locale = supported
            usesDictation = false
        } else if let supported = await DictationTranscriber.supportedLocale(equivalentTo: language) {
            locale = supported
            usesDictation = true
        } else {
            throw Failure.unsupportedLanguage
        }
        let modules = makeModule().all
        if await AssetInventory.status(forModules: modules) != .installed,
           let request = try await AssetInventory.assetInstallationRequest(supporting: modules) {
            try await request.downloadAndInstall()
        }
    }

    private func makeModule() -> Module {
        if usesDictation {
            return .dictation(DictationTranscriber(
                locale: locale, contentHints: [], transcriptionOptions: [.punctuation],
                reportingOptions: [.volatileResults, .frequentFinalization], attributeOptions: []
            ))
        }
        return .speech(SpeechTranscriber(
            locale: locale, transcriptionOptions: [],
            reportingOptions: [.volatileResults, .fastResults], attributeOptions: []
        ))
    }

    /// `audio` が終わるまで聞き、全体の文を返す。`onPartial` には、途中までの文を渡す
    func transcribe(_ audio: AsyncStream<AudioChunk>,
                    onPartial: @escaping @Sendable (String) -> Void) async throws -> String {
        let module = makeModule()
        // 次の発話がすぐ始まるように、モデルはアプリが終わるまで置いておく
        let analyzer = SpeechAnalyzer(
            modules: module.all, options: .init(priority: .userInitiated, modelRetention: .processLifetime)
        )
        let (inputs, input) = AsyncStream<AnalyzerInput>.makeStream()
        let results = Task { () throws -> String in
            var transcript = Transcript()
            switch module {
            case let .speech(m):
                for try await r in m.results {
                    onPartial(transcript.apply(String(r.text.characters), isFinal: r.isFinal))
                }
            case let .dictation(m):
                for try await r in m.results {
                    onPartial(transcript.apply(String(r.text.characters), isFinal: r.isFinal))
                }
            }
            return transcript.text
        }
        do {
            var converter: ChunkConverter?
            for await chunk in audio {
                try Task.checkCancellation()
                if converter == nil {
                    let source = chunk.buffer.format
                    let target = await SpeechAnalyzer.bestAvailableAudioFormat(
                        compatibleWith: module.all, considering: source
                    ) ?? source
                    converter = try ChunkConverter(from: source, to: target)
                    try await analyzer.prepareToAnalyze(in: target)
                    try await analyzer.start(inputSequence: inputs)
                }
                if let converted = try converter?.convert(chunk.buffer) {
                    input.yield(AnalyzerInput(buffer: converted))
                }
            }
            input.finish()
            guard converter != nil else {
                results.cancel()
                await analyzer.cancelAndFinishNow()
                return ""
            }
            try await analyzer.finalizeAndFinishThroughEndOfInput()
            return try await results.value.trimmingCharacters(in: .whitespacesAndNewlines)
        } catch {
            input.finish()
            results.cancel()
            await analyzer.cancelAndFinishNow()
            throw error
        }
    }
}

/// 決まった部分と、まだ変わりうる部分をつなぐ
private struct Transcript {
    private var settled = ""
    private var changing = ""

    var text: String { settled + changing }

    mutating func apply(_ part: String, isFinal: Bool) -> String {
        if isFinal {
            settled += part
            changing = ""
        } else {
            changing = part
        }
        return text
    }
}

/// マイクの形式の音を、音声認識の形式に変える
@available(macOS 26.0, *)
private final class ChunkConverter {
    private let converter: AVAudioConverter?
    private let target: AVAudioFormat

    init(from source: AVAudioFormat, to target: AVAudioFormat) throws {
        self.target = target
        if source == target {
            converter = nil
        } else {
            guard let made = AVAudioConverter(from: source, to: target) else {
                throw UtteranceRecognizer.Failure.conversion
            }
            converter = made
        }
    }

    func convert(_ buffer: AVAudioPCMBuffer) throws -> AVAudioPCMBuffer? {
        guard let converter else { return buffer }
        let ratio = target.sampleRate / buffer.format.sampleRate
        let capacity = AVAudioFrameCount((Double(buffer.frameLength) * ratio).rounded(.up)) + 16
        guard let output = AVAudioPCMBuffer(pcmFormat: target, frameCapacity: capacity) else { return nil }
        let once = Once(buffer)
        var error: NSError?
        let status = converter.convert(to: output, error: &error) { _, state in
            guard let next = once.take() else {
                state.pointee = .noDataNow
                return nil
            }
            state.pointee = .haveData
            return next
        }
        if status == .error {
            throw error ?? UtteranceRecognizer.Failure.conversion
        }
        return output.frameLength > 0 ? output : nil
    }

    /// 変換器に、同じ音を1回だけ渡す
    private final class Once: @unchecked Sendable {
        private var buffer: AVAudioPCMBuffer?

        init(_ buffer: AVAudioPCMBuffer) {
            self.buffer = buffer
        }

        func take() -> AVAudioPCMBuffer? {
            defer { buffer = nil }
            return buffer
        }
    }
}
