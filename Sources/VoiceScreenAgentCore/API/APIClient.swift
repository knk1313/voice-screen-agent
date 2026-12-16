import Foundation

/// ローカルAPIの呼び出しの失敗
public enum APIError: Error, Equatable, Sendable {
    /// トークンのファイルがない（サーバーがまだ作っていない）
    case noToken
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
/// トークンは呼び出しのたびにファイルから読む（サーバーが起動時に作り、作り直すこともあるため）。
public struct APIClient: Sendable {
    public let port: Int
    public let paths: AppPaths

    public init(port: Int, paths: AppPaths = AppPaths()) {
        self.port = port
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

    public var baseURL: String { "http://127.0.0.1:\(port)" }

    // MARK: - 呼び出し

    public func health() async throws -> HealthResponse {
        try await send("GET", "/v1/health", body: nil, as: HealthResponse.self)
    }

    public func status() async throws -> StatusResponse {
        try await send("GET", "/v1/status", body: nil, as: StatusResponse.self)
    }

    /// 指示を送る。`ifBusy` は `reject`、`steer`、`replace`
    public func startTask(text: String, ifBusy: String) async throws -> StartTaskResponse {
        let body: Data
        do {
            body = try JSONEncoder().encode(StartTaskRequest(text: text, ifBusy: ifBusy))
        } catch {
            throw APIError.decoding(String(describing: error))
        }
        return try await send("POST", "/v1/tasks", body: body, as: StartTaskResponse.self)
    }

    public func stop() async throws -> StopResponse {
        try await send("POST", "/v1/stop", body: Data("{}".utf8), as: StopResponse.self)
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

    private func send<T: Decodable>(_ method: String, _ path: String, body: Data?, as type: T.Type) async throws -> T {
        let request = try makeRequest(method, path, body: body, timeout: 10)
        let result: (Data, URLResponse)
        do {
            result = try await Self.session.data(for: request)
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
