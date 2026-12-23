import Foundation

/// ローカルAPIの呼び出しの失敗
public enum APIError: Error, Equatable, Sendable {
    /// トークンのファイルがない（サーバーがまだ作っていない）
    case noToken
    /// `server.json` が、アプリの起動したサーバーを指していない（まだ待ち受けていない、前のサーバーのファイルなど）。
    /// トークンは送っていない
    case notOurServer
    /// つながらない、時間切れなど
    case transport(String)
    /// 2xx 以外の応答
    case http(status: Int, code: String?, message: String?, problems: [Problem])
    /// 応答の形が違う
    case decoding(String)

    /// 画面に出す日本語の説明
    public var message: String {
        switch self {
        case .noToken:
            return "APIのトークンがまだありません"
        case .notOurServer:
            return "起動したサーバーを確かめられません"
        case let .transport(detail):
            return "サーバーにつながりません（\(detail)）"
        case let .http(status, code, message, problems):
            if let first = problems.first {
                return first.message
            }
            if let message, !message.isEmpty {
                return message
            }
            let suffix = code.map { " " + $0 } ?? ""
            return "サーバーがエラーを返しました（\(status)\(suffix)）"
        case let .decoding(detail):
            return "応答を読めません（\(detail)）"
        }
    }
}

/// `/v1/events` の読み取りで起きたこと
public enum EventStreamItem: Equatable, Sendable {
    case connected
    case event(ServerEvent)
    /// つながっていた接続が切れた（つなぎ直す）
    case disconnected
}

/// ローカルAPI（docs/API.md）のクライアント。
///
/// トークンは、アプリが起動したサーバーにだけ送る。呼び出しのたびに `server.json` を読み、そのプロセスIDが
/// 子プロセスのものでポートも同じときだけ、トークンをファイルから読んで付ける（サーバーが作り直すこともあるため、
/// 毎回読む）。ほかのプログラムがポートを使っていても、トークンは渡らない。
public struct APIClient: Sendable {
    public let port: Int
    /// アプリが起動したサーバー（子プロセス）のプロセスID
    public let serverPID: Int32
    public let paths: AppPaths

    /// 指示を送るときの時間の上限（秒）。サーバーは最初の指示でエージェントを起動し、その上限は30秒なので、少し長くする
    public static let startTaskTimeout: TimeInterval = 35
    /// 動いているかを確かめるときの上限（秒）
    public static let healthTimeout: TimeInterval = 1
    /// ほかの呼び出しの上限（秒）
    public static let defaultTimeout: TimeInterval = 10

    public init(port: Int, serverPID: Int32, paths: AppPaths = AppPaths()) {
        self.port = port
        self.serverPID = serverPID
        self.paths = paths
    }

    /// プロキシを通さない、キャッシュもクッキーも持たないセッション
    private static let session: URLSession = {
        let config = URLSessionConfiguration.ephemeral
        config.connectionProxyDictionary = [:]
        config.timeoutIntervalForRequest = 60
        config.httpCookieStorage = nil
        config.urlCache = nil
        return URLSession(configuration: config)
    }()

    /// 止めるためだけのセッション。返事を待つ呼び出しがたまって同時の接続の上限に達しても、停止は待たせない
    private static let urgent: URLSession = {
        let config = URLSessionConfiguration.ephemeral
        config.connectionProxyDictionary = [:]
        config.httpCookieStorage = nil
        config.urlCache = nil
        return URLSession(configuration: config)
    }()

    public var baseURL: String { "http://127.0.0.1:\(port)" }

    // MARK: - 呼び出し

    public func health() async throws -> HealthResponse {
        try await send("GET", "/v1/health", body: nil, timeout: Self.healthTimeout, as: HealthResponse.self)
    }

    public func status() async throws -> StatusResponse {
        try await send("GET", "/v1/status", body: nil, timeout: Self.defaultTimeout, as: StatusResponse.self)
    }

    /// 指示を送る。`requestID` は Return の1回ごとに作り、送り直すときは同じ値を渡す
    /// `heard` は、つけっぱなしのマイクが拾った文のとき true にする
    public func startTask(text: String, requestID: String, heard: Bool = false) async throws -> StartTaskResponse {
        let body: Data
        do {
            body = try JSONEncoder().encode(StartTaskRequest(text: text, requestID: requestID, heard: heard))
        } catch {
            throw APIError.decoding(String(describing: error))
        }
        return try await send("POST", "/v1/tasks", body: body, timeout: Self.startTaskTimeout, as: StartTaskResponse.self)
    }

    /// 次の指示がすぐ始まるように、エージェントの起動とモデルへの接続を先に済ませるよう頼む
    public func prepare() async throws -> PrepareResponse {
        try await send("POST", "/v1/prepare", body: Data("{}".utf8), timeout: Self.defaultTimeout, as: PrepareResponse.self)
    }

    public func stop() async throws -> StopResponse {
        try await send("POST", "/v1/stop", body: Data("{}".utf8), timeout: Self.defaultTimeout, as: StopResponse.self,
                       session: Self.urgent)
    }

    /// 判定中の聞こえた文（`heard`）を、指示として受けないよう頼む。実行中の指示は続く
    public func forgetHeard() async throws {
        _ = try await send("POST", "/v1/heard/cancel", body: Data("{}".utf8), timeout: Self.defaultTimeout,
                           as: OKResponse.self, session: Self.urgent)
    }

    /// 話し終わる前の文が指示かどうかを、先に判定させる。何も実行しない
    public func previewHeard(_ text: String) async throws {
        struct Request: Encodable {
            let text: String
        }
        struct Response: Decodable {
            let judging: Bool
        }
        let body = try JSONEncoder().encode(Request(text: text))
        _ = try await send("POST", "/v1/heard/preview", body: body, timeout: Self.defaultTimeout, as: Response.self)
    }

    private struct OKResponse: Decodable {
        let ok: Bool
    }

    /// 取り消せない操作の確認 `id` に答える。`approve` が true のときだけ実行される
    public func confirm(id: Int, approve: Bool) async throws -> ConfirmResponse {
        let body: Data
        do {
            body = try JSONEncoder().encode(ConfirmRequest(id: id, approve: approve))
        } catch {
            throw APIError.decoding(String(describing: error))
        }
        return try await send("POST", "/v1/confirm", body: body, timeout: Self.defaultTimeout, as: ConfirmResponse.self)
    }

    /// `/v1/events` を読み続ける。切れたら1秒おいてつなぎ直す。受け取る側のタスクを止めると読み取りも止まる
    public func events() -> AsyncStream<EventStreamItem> {
        let client = self
        return AsyncStream { continuation in
            let task = Task {
                await client.pumpEvents(into: continuation)
                continuation.finish()
            }
            continuation.onTermination = { _ in
                task.cancel()
            }
        }
    }

    // MARK: - 内部

    func makeRequest(_ method: String, _ path: String, body: Data?, timeout: TimeInterval) throws -> URLRequest {
        // 子プロセスがこのポートで待ち受けていると確かめてから、トークンを読む
        guard let info = ServerInfo.load(paths), info.isServer(pid: serverPID, port: port) else {
            throw APIError.notOurServer
        }
        guard let token = paths.readToken() else { throw APIError.noToken }
        guard let url = URL(string: baseURL + path) else { throw APIError.transport("URLを作れません") }
        var request = URLRequest(url: url)
        request.httpMethod = method
        request.timeoutInterval = timeout
        request.setValue("Bearer \(token)", forHTTPHeaderField: "Authorization")
        if let body {
            request.setValue("application/json", forHTTPHeaderField: "Content-Type")
            request.httpBody = body
        }
        return request
    }

    private func send<T: Decodable>(_ method: String, _ path: String, body: Data?, timeout: TimeInterval,
                                    as type: T.Type, session: URLSession? = nil) async throws -> T {
        let request = try makeRequest(method, path, body: body, timeout: timeout)
        let result: (Data, URLResponse)
        do {
            result = try await (session ?? Self.session).data(for: request)
        } catch {
            throw APIError.transport(error.localizedDescription)
        }
        let (data, response) = result
        let status = (response as? HTTPURLResponse)?.statusCode ?? 0
        guard (200..<300).contains(status) else {
            let body = try? JSONDecoder().decode(APIErrorBody.self, from: data)
            throw APIError.http(status: status, code: body?.error?.code, message: body?.error?.message,
                                problems: body?.allProblems ?? [])
        }
        do {
            return try JSONDecoder().decode(T.self, from: data)
        } catch {
            throw APIError.decoding(String(describing: error))
        }
    }

    private func pumpEvents(into continuation: AsyncStream<EventStreamItem>.Continuation) async {
        while !Task.isCancelled {
            var connected = false
            do {
                // サーバーは15秒ごとに ping を送る。60秒何も来なければ切れたとみなす
                var request = try makeRequest("GET", "/v1/events", body: nil, timeout: 60)
                request.setValue("text/event-stream", forHTTPHeaderField: "Accept")
                let (bytes, response) = try await Self.session.bytes(for: request)
                let status = (response as? HTTPURLResponse)?.statusCode ?? 0
                if status == 200 {
                    connected = true
                    continuation.yield(.connected)
                    var splitter = LineSplitter()
                    var parser = SSEParser()
                    for try await byte in bytes {
                        guard let line = splitter.push(byte) else { continue }
                        if let message = parser.feed(line: line), let event = ServerEvent.decode(message) {
                            continuation.yield(.event(event))
                        }
                    }
                }
            } catch {
                // つながらない、切れた、止められた。下でつなぎ直すか終わる
            }
            if Task.isCancelled { break }
            if connected {
                continuation.yield(.disconnected)
            }
            try? await Task.sleep(nanoseconds: 1_000_000_000)
        }
    }
}
