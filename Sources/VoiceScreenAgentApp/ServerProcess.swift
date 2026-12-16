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

    /// 止めるときに待つ秒数。サーバーは指示の終了を3秒、接続の終了を3秒まで待ってから `server.json` を消す。
    /// それより長く待ち、途中で SIGKILL しない
    static let shutdownGrace: TimeInterval = 8
    /// 終わったあと、出力の残りを読み終えるのを待つ秒数
    private static let drainWait: TimeInterval = 0.5

    private var process: Process?
    private var stdinPipe: Pipe?
    private var outputPipe: Pipe?
    private var splitter = LineSplitter(maxLineBytes: 4096)
    private var stopping = false
    /// 起動ごとの番号。古いプロセスの出力と終了の知らせを見分ける
    private var run = 0
    /// 出力のパイプが閉じた（最後の行まで読んだ）
    private var outputClosed = false
    /// 終わったが、まだ出力を読み終えていないときの終了コード
    private var exitStatus: Int32?
    /// サーバーが最後に出した、空でない行（起動に失敗したときの理由に使う）
    private(set) var lastLine: String?

    var isRunning: Bool { process?.isRunning ?? false }

    /// 動いているサーバーのプロセスID。動いていなければ nil
    var pid: Int32? {
        guard let process, process.isRunning else { return nil }
        return process.processIdentifier
    }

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

        run += 1
        let current = run
        outputPipe.fileHandleForReading.readabilityHandler = { [weak self] handle in
            let data = handle.availableData
            if data.isEmpty {
                // 書く側がすべて閉じた（サーバーが終わった）
                handle.readabilityHandler = nil
            }
            DispatchQueue.main.async {
                MainActor.assumeIsolated {
                    if data.isEmpty {
                        self?.outputDidClose(run: current)
                    } else {
                        self?.receive(data, run: current)
                    }
                }
            }
        }
        process.terminationHandler = { [weak self] finished in
            let status = finished.terminationStatus
            DispatchQueue.main.async {
                MainActor.assumeIsolated {
                    self?.didExit(run: current, status: status)
                }
            }
        }

        lastLine = nil
        splitter = LineSplitter(maxLineBytes: 4096)
        stopping = false
        outputClosed = false
        exitStatus = nil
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

    /// サーバーを止める。SIGTERM を送って標準入力を閉じ、`shutdownGrace` 秒まで待つ。終わらなければ SIGKILL する
    func stop() async {
        guard let process else { return }
        let myRun = run
        stopping = true
        if process.isRunning {
            process.terminate()
        }
        closeStdin()
        let deadline = Date().addingTimeInterval(Self.shutdownGrace)
        while process.isRunning && Date() < deadline {
            try? await Task.sleep(nanoseconds: 50_000_000)
        }
        if process.isRunning {
            onLine?("［アプリ］サーバーが終わらないため、強制的に終わらせます")
            kill(process.processIdentifier, SIGKILL)
        }
        // 待つ間に次のサーバーを起動していたら、そちらは消さない
        if run == myRun {
            clear()
        }
    }

    /// アプリの終了時に呼ぶ。`stop()` と同じ順で止めるが、アプリはこのあとすぐ終わるため、ここで待ち切る。
    ///
    /// 待つ間も終了の知らせを受け取れるよう、メインのランループを回す
    func stopBeforeQuit() {
        guard let process else { return }
        stopping = true
        if process.isRunning {
            process.terminate()
        }
        closeStdin()
        let deadline = Date().addingTimeInterval(Self.shutdownGrace)
        while process.isRunning && Date() < deadline {
            _ = RunLoop.current.run(mode: .default, before: Date().addingTimeInterval(0.05))
        }
        if process.isRunning {
            kill(process.processIdentifier, SIGKILL)
        }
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
        exitStatus = nil
    }

    private func receive(_ data: Data, run dataRun: Int) {
        // 前のサーバーの出力が、次のサーバーの行に混ざらないようにする
        guard dataRun == run else { return }
        for line in splitter.push(data) {
            let trimmed = line.trimmingCharacters(in: .whitespaces)
            guard !trimmed.isEmpty else { continue }
            lastLine = trimmed
            onLine?(trimmed)
        }
    }

    private func outputDidClose(run closedRun: Int) {
        guard closedRun == run else { return }
        outputClosed = true
        if exitStatus != nil {
            finishExit(run: closedRun)
        }
    }

    private func didExit(run exitedRun: Int, status: Int32) {
        // 古いプロセスの終了の知らせは無視する
        guard exitedRun == run, process != nil else { return }
        exitStatus = status
        closeStdin()
        if outputClosed {
            finishExit(run: exitedRun)
            return
        }
        // 終了の知らせと最後の行の順は決まっていない。最後の行（ポートが使われている、など）を読み終えてから知らせる。
        // 出力のパイプが閉じないときに備えて、少し待ったら知らせる
        DispatchQueue.main.asyncAfter(deadline: .now() + Self.drainWait) { [weak self] in
            MainActor.assumeIsolated {
                self?.finishExit(run: exitedRun)
            }
        }
    }

    private func finishExit(run exitedRun: Int) {
        guard exitedRun == run, process != nil, let status = exitStatus else { return }
        let expected = stopping
        clear()
        if !expected {
            onUnexpectedExit?(status, lastLine)
        }
    }
}
