# ローカルAPIの呼び出しの例

仕様は [API.md](API.md) にある。

## curl

```sh
TOKEN="$(cat "$HOME/Library/Application Support/voice-screen-agent/api-token")"

# 指示を送る(すぐ返る)。request_id は押下ごとに1つ作る
curl -sS http://127.0.0.1:47821/v1/tasks \
  -H "Authorization: Bearer $TOKEN" \
  -H "Content-Type: application/json" \
  -d "{\"text\":\"TextEditに hello と入力して\",\"request_id\":\"$(uuidgen)\"}"
# => {"id":"t_1","state":"running","disposition":"started","replaces":null}

# 実行中に別の指示を送る(前の指示が区切りで終わってから始まる)
curl -sS http://127.0.0.1:47821/v1/tasks \
  -H "Authorization: Bearer $TOKEN" \
  -H "Content-Type: application/json" \
  -d '{"text":"あと保存もして"}'
# => {"id":"t_2","state":"queued","disposition":"queued","replaces":"t_1"}

# 終わるまで待つ
curl -sS http://127.0.0.1:47821/v1/tasks \
  -H "Authorization: Bearer $TOKEN" \
  -H "Content-Type: application/json" \
  -d '{"text":"Safariで筑波の天気を調べて","wait":true}'

# 止める(停止の言葉を指示として送っても同じ)
curl -sS -X POST http://127.0.0.1:47821/v1/stop -H "Authorization: Bearer $TOKEN"

# 進み具合を見る
curl -sS -N http://127.0.0.1:47821/v1/events -H "Authorization: Bearer $TOKEN"
```

## Swift(音声入力アプリから呼ぶ)

`server.json` の `pid` のプロセスが `vsa` であることを確かめてからトークンを送る。強制終了のあとに残った `server.json` のポートやプロセスIDを、別のプログラムが使っていることがあるため(`kill(pid, 0)` では、プロセスが動いていることしかわからない)。

```swift
import Foundation

struct AgentClient {
    private let dir = FileManager.default.homeDirectoryForCurrentUser
        .appendingPathComponent("Library/Application Support/voice-screen-agent")

    struct Accepted: Decodable {
        let id: String?          // stopped のとき null
        let disposition: String  // started、queued、duplicate、stopped
        let replaces: String?
    }

    /// 文字起こしした指示を送る。発話ごとに新しい request_id で呼ぶ。
    /// エージェントが動いていなければ nil を返す。
    func send(_ text: String, requestID: String = UUID().uuidString) async throws -> Accepted? {
        struct Info: Decodable { let port: Int; let pid: Int32 }
        guard
            let infoData = try? Data(contentsOf: dir.appendingPathComponent("server.json")),
            let info = try? JSONDecoder().decode(Info.self, from: infoData),
            isAgent(info.pid),
            let token = try? String(contentsOf: dir.appendingPathComponent("api-token"), encoding: .utf8),
            let url = URL(string: "http://127.0.0.1:\(info.port)/v1/tasks")
        else { return nil }

        var request = URLRequest(url: url, timeoutInterval: 35)
        request.httpMethod = "POST"
        request.setValue("Bearer \(token.trimmingCharacters(in: .whitespacesAndNewlines))", forHTTPHeaderField: "Authorization")
        request.setValue("application/json", forHTTPHeaderField: "Content-Type")
        // if_busy は付けない(既定の follow に任せる)。
        request.httpBody = try JSONSerialization.data(withJSONObject: ["text": text, "request_id": requestID])

        // 通信の失敗と 408(最初の指示は起動を待つ)だけ、同じ request_id で1回送り直す
        // (同じ指示が duplicate で返り、2回は実行されない)。
        var result = try? await URLSession.shared.data(for: request)
        if result == nil || (result?.1 as? HTTPURLResponse)?.statusCode == 408 {
            result = try await URLSession.shared.data(for: request)
        }
        guard let result, let http = result.1 as? HTTPURLResponse,
              (200...299).contains(http.statusCode) else {
            return nil  // 401、409、422、503 など。本文の error.message を見せる
        }
        return try JSONDecoder().decode(Accepted.self, from: result.0)
    }

    /// `pid` の実行ファイルの名前が `vsa` か。
    private func isAgent(_ pid: Int32) -> Bool {
        var buf = [CChar](repeating: 0, count: Int(MAXPATHLEN))
        guard proc_pidpath(pid, &buf, UInt32(buf.count)) > 0 else { return false }
        let path = String(decoding: buf.prefix { $0 != 0 }.map { UInt8(bitPattern: $0) }, as: UTF8.self)
        return URL(fileURLWithPath: path).lastPathComponent == "vsa"
    }
}
```

音声入力アプリ側では、指示を送る直前に、操作したいアプリが前面にあるようにしておく。エージェントは、指示を受けた時点で前面にあるアプリを操作する。
