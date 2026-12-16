import Foundation
import VoiceScreenAgentCore

/// ローカルAPIのサーバー（`vsa serve`）を子プロセスとして動かす。
///
/// APIキーは標準入力に1行で渡し、そのあともパイプを開いたままにする。サーバーは標準入力が閉じたら終わるため、
/// アプリが落ちてもサーバーだけが残ることはない。標準出力と標準エラーは行に分けて `onLine` に渡す。
@MainActor
final class ServerProcess {
    /// サーバーが出した1行
    var onLine: ((String) -> Void)?
    /// こちらから止めたのではないのに、サーバーが終わった（終了コード、最後の行）
    var onUnexpectedExit: ((Int32, String?) -> Void)?

    private var process: Process?
    private var stdinPipe: Pipe?
    private var outputPipe: Pipe?
    private var splitter = LineSplitter(maxLineBytes: 4096)
    private var stopping = false
    /// サーバーが最後に出した、空でない行（起動に失敗したときの理由に使う）
    private(set) var lastLine: String?

    var isRunning: Bool { process?.isRunning ?? false }

    // MARK: - 実行ファイル

    /// サーバーの実行ファイルを探す。.app の中（Contents/MacOS/vsa）を先に見て、
    /// `swift run` で動かしているときは、作業ディレクトリの target/release/vsa を使う
    static func findExecutable() -> URL? {
        let fm = FileManager.default
        let bundled = Bundle.main.bundleURL.appendingPathComponent("Contents/MacOS/vsa")
        if fm.isExecutableFile(atPath: bundled.path) {
            return bundled
        }
        let dev = URL(fileURLWithPath: fm.currentDirectoryPath).appendingPathComponent("target/release/vsa")
        if fm.isExecutableFile(atPath: dev.path) {
            return dev
        }
        return nil
    }

    // MARK: - 起動と終了

    /// サーバーを起動し、APIキーの行を標準入力に書く。動いているサーバーがあれば先に `stop()` を呼んでおく
    func start(executable: URL, arguments: [String], keyLine: Data) throws {
        let process = Process()
        let stdinPipe = Pipe()
        let outputPipe = Pipe()
        process.executableURL = executable
        process.arguments = arguments
        process.standardInput = stdinPipe
        process.standardOutput = outputPipe
        process.standardError = outputPipe

        outputPipe.fileHandleForReading.readabilityHandler = { [weak self] handle in
            let data = handle.availableData
            if data.isEmpty {
                // 書く側がすべて閉じた（サーバーが終わった）
                handle.readabilityHandler = nil
                return
            }
            DispatchQueue.main.async {
                MainActor.assumeIsolated {
                    self?.receive(data)
                }
            }
        }
        process.terminationHandler = { [weak self] finished in
            let pid = finished.processIdentifier
            let status = finished.terminationStatus
            DispatchQueue.main.async {
                MainActor.assumeIsolated {
                    self?.didExit(pid: pid, status: status)
                }
            }
        }

        lastLine = nil
        splitter = LineSplitter(maxLineBytes: 4096)
        stopping = false
        try process.run()
        self.process = process
        self.stdinPipe = stdinPipe
        self.outputPipe = outputPipe

        // キーの行を書いたあとも、パイプは閉じない（閉じるとサーバーが終わる）
        do {
            try stdinPipe.fileHandleForWriting.write(contentsOf: keyLine)
        } catch {
            onLine?("［アプリ］サーバーにAPIキーを渡せませんでした")
        }
    }

    /// サーバーを止め、終わるまで最大2秒待つ。終わらなければ強制的に終わらせる
    func stop() async {
        guard let process else { return }
        stopping = true
        if process.isRunning {
            process.terminate()
        }
        closeStdin()
        for _ in 0..<40 {
            if !process.isRunning { break }
            try? await Task.sleep(nanoseconds: 50_000_000)
        }
        if process.isRunning {
            kill(process.processIdentifier, SIGKILL)
        }
        clear()
    }

    /// アプリの終了時に呼ぶ。待たずに止める（標準入力が閉じれば、サーバーは自分でも終わる）
    func terminateNow() {
        guard let process else { return }
        stopping = true
        if process.isRunning {
            process.terminate()
        }
        closeStdin()
        clear()
    }

    // MARK: - 内部

    private func closeStdin() {
        try? stdinPipe?.fileHandleForWriting.close()
    }

    private func clear() {
        outputPipe?.fileHandleForReading.readabilityHandler = nil
        process = nil
        stdinPipe = nil
        outputPipe = nil
    }

    private func receive(_ data: Data) {
        for line in splitter.push(data) {
            let trimmed = line.trimmingCharacters(in: .whitespaces)
            guard !trimmed.isEmpty else { continue }
            lastLine = trimmed
            onLine?(trimmed)
        }
    }

    private func didExit(pid: Int32, status: Int32) {
        // 古いプロセスの終了の知らせは無視する
        guard let process, process.processIdentifier == pid else { return }
        let expected = stopping
        closeStdin()
        clear()
        if !expected {
            onUnexpectedExit?(status, lastLine)
        }
    }
}
