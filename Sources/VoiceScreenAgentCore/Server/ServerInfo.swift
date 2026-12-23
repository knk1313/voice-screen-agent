import Foundation

/// サーバーとアプリが共有するファイルの置き場所
public struct AppPaths: Equatable, Sendable {
    public let home: URL

    public init(home: URL = FileManager.default.homeDirectoryForCurrentUser) {
        self.home = home
    }

    /// `~/Library/Application Support/voice-screen-agent`
    public var supportDirectory: URL {
        home.appendingPathComponent("Library/Application Support/voice-screen-agent", isDirectory: true)
    }

    /// APIのトークン（所有者だけが読める。サーバーが作る）
    public var tokenFile: URL { supportDirectory.appendingPathComponent("api-token") }

    /// 動いているサーバーの情報（ポート、プロセスID）
    public var serverInfoFile: URL { supportDirectory.appendingPathComponent("server.json") }

    /// 利用者の決まりごと。1行に1つ。サーバーが指示のたびに読む
    public var rulesFile: URL { supportDirectory.appendingPathComponent("rules.txt") }

    /// 決まりごとのファイルがなければ、書き方のメモだけを入れて作る。あるファイルには触らない
    public func createRulesFileIfNeeded() throws {
        guard !FileManager.default.fileExists(atPath: rulesFile.path) else { return }
        try FileManager.default.createDirectory(at: supportDirectory, withIntermediateDirectories: true,
                                                attributes: [.posixPermissions: 0o700])
        try Data(Self.rulesTemplate.utf8).write(to: rulesFile, options: .withoutOverwriting)
    }

    static let rulesTemplate = """
    # いつも守ってほしいことを、1行に1つ書く。# で始まる行は読まない。
    # 使うのは30行まで。1行が200文字を超えると、その行は使わない。
    # 例：
    # メールは Spark を使う
    # 仕事の予定は、カレンダー「仕事」に入れる

    """

    /// 実行のログ（`~/Library/Logs/vsa`）
    public var logsDirectory: URL { home.appendingPathComponent("Library/Logs/vsa", isDirectory: true) }

    /// トークンのファイルを読む。前後の空白と改行を除く。なければ nil
    public func readToken() -> String? {
        guard let data = try? Data(contentsOf: tokenFile) else { return nil }
        let token = String(decoding: data, as: UTF8.self).trimmingCharacters(in: .whitespacesAndNewlines)
        return token.isEmpty ? nil : token
    }
}

/// `server.json` の中身。知らない項目は読み飛ばす
public struct ServerInfo: Decodable, Equatable, Sendable {
    public let version: Int?
    public let port: Int
    public let pid: Int32?
    public let startedAt: String?

    enum CodingKeys: String, CodingKey {
        case version
        case port
        case pid
        case startedAt = "started_at"
    }

    public static func decode(_ data: Data) -> ServerInfo? {
        try? JSONDecoder().decode(ServerInfo.self, from: data)
    }

    public static func load(_ paths: AppPaths) -> ServerInfo? {
        guard let data = try? Data(contentsOf: paths.serverInfoFile) else { return nil }
        return decode(data)
    }

    /// このファイルが、`pid` のプロセスが `port` で待ち受けていると書いているか。
    ///
    /// サーバーはポートで待ち受けを始めてから `server.json` を書く。そのため、アプリが起動した子プロセスの
    /// プロセスIDと一致すれば、そのポートで答えるのは子プロセスだとわかる。前のサーバーが残したファイルや、
    /// 待ち受けを始める前の子プロセスでは一致しない。
    public func isServer(pid expectedPID: Int32, port expectedPort: Int) -> Bool {
        guard let pid, pid > 0 else { return false }
        return pid == expectedPID && port == expectedPort
    }
}
