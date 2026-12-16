# ローカルAPI

Voice Screen Agentは、同じMacの中からテキストの指示を受け取るHTTPのAPIを持つ。音声入力アプリなど、別のアプリが文字起こしした指示をここへ送ると、エージェントが画面を操作する。

このAPIは「マウスとキーボードを動かせる入口」である。そのため、同じMacの中の、合言葉(トークン)を知っているプログラムだけが使えるようにしている。

## 接続先

| 項目 | 値 |
| --- | --- |
| アドレス | `http://127.0.0.1:47821`(既定のポート。`vsa serve --port` か設定画面で変えられる) |
| 待ち受け | ループバックのみ。ほかの端末からは届かない |
| トークン | `~/Library/Application Support/voice-screen-agent/api-token`(所有者だけが読める) |
| 動作中の情報 | `~/Library/Application Support/voice-screen-agent/server.json`(ポート、プロセスID、版。終了時に消える) |
| macOS以外 | `$XDG_STATE_HOME/voice-screen-agent/` か `~/.local/state/voice-screen-agent/`。`vsa serve --state-dir` で変えられる |

フォルダーは所有者だけが開ける(0700)。2つのファイルも所有者だけが読める(0600)。どちらも一時ファイルに書いてから名前を変えるので、書きかけを読むことはない。

トークンは最初の起動で作られ(OSの乱数32バイトをbase64url、パディングなしで43文字)、以後は同じ値を使う。`vsa serve --rotate-token` で作り直す。

`server.json` の形:

```json
{ "version": 1, "port": 47821, "pid": 12345, "started_at": "2026-12-16T03:00:00Z" }
```

時刻はすべてUTC(末尾 `Z`)で返す。

## 守りの決まり

すべてのリクエストに、次の決まりを順に当てはめる。1つでも外れたら、処理をせずにエラーを返す。

1. `Host` ヘッダーが `127.0.0.1:<ポート>` か `localhost:<ポート>` であること(DNSリバインディングを防ぐ)。外れたら `403`
2. `Origin` ヘッダー、または `Sec-Fetch-Site` ヘッダーが付いていないこと(ブラウザーのページからの呼び出しを断る)。付いていたら `403`。`OPTIONS` もここで `403`
3. `Authorization: Bearer <トークン>` が付いていて、トークンが一致すること(比較は一定時間で行う)。外れたら `401`
4. 本文のある `POST` は `Content-Type: application/json` であること(`charset` などの付け足しは可)。外れたら `415`。本文のない `POST /v1/stop` には要らない
5. 本文は64KiBまで。指示の文は4000文字まで。超えたら `413` か `422`

CORSのヘッダーは返さない。1分以内にトークンを5回間違えた接続元は、その後の `401` を1秒待たせてから返す。

ほかの制限: 同時の接続は32まで、ヘッダーは10秒以内に送り終える、1回のリクエストは30秒まで(`wait: true` と `/v1/events` は除く。超えたら `408`)。

## エンドポイント

### `GET /v1/health`

サーバーが動いているかを確かめる。

```json
{ "ok": true, "version": "0.1.0" }
```

### `GET /v1/status`

いまの状態を返す。

```json
{
  "state": "idle",
  "task": null,
  "last": { "id": "t_3", "status": "done", "summary": "予定を登録しました", "error": null, "turns": 4, "commands": 9, "finished_at": "2026-12-16T12:03:10+09:00" },
  "model": "anthropic:claude-haiku-5-5",
  "mode": "drive",
  "live": true,
  "autonomy": "auto",
  "ready": true,
  "problems": []
}
```

- `state`: `idle`(待機中)か `running`(実行中)
- `task`: 実行中の指示。`{ "id", "text", "started_at", "detail" }`。`detail` は直近の動きを1行で表す
- `last`: 最後に終わった指示。まだなければ `null`
- `ready`: 指示を受けられるなら `true`。受けられないときは `problems` に理由が入る。`code` は `missing_key`(例: `"APIキーが設定されていません(ANTHROPIC_API_KEY)"`)、`permission`(例: `"画面収録の許可がありません"`。`fix` に直し方)、`unsupported`(この環境ではできない)、`start_failed`(起動に失敗した。次の指示でもう一度起動を試す)

エージェントは最初の指示で起動し、以後は使い回す。起動するまでの `problems` は、キーの有無とmacOSの許可の問い合わせ(何も表示しない)から作る。起動したあとは `ready: true` になる。

### `POST /v1/tasks`

指示を送って実行を始める。

```json
{ "text": "Googleカレンダーに明日15時から1時間、打ち合わせを入れて", "wait": false, "if_busy": "reject" }
```

| 項目 | 既定 | 内容 |
| --- | --- | --- |
| `text` | 必須 | 指示の文。空白だけの文は `422` |
| `wait` | `false` | `true` にすると、終わるまで応答を返さない(結果が返る) |
| `if_busy` | `"reject"` | 実行中だったときの扱い。`"reject"` は `409` を返す。`"steer"` は実行中の指示に追加の指示として渡す(渡せなければ `409`)。`"replace"` はいまの指示を止めてから新しい指示を始める |

始められたときは `202`(`wait` が `true` なら終わってから `200`)。`steer` で渡したときは、実行中の指示のIDを返す(`wait: true` ならその指示が終わるまで待つ)。渡した文は、プランナーの次のターンに「ユーザーの発言」として届く。

```json
{ "id": "t_4", "state": "running" }
```

`wait: true` のとき、または `GET /v1/tasks/{id}` の応答:

```json
{ "id": "t_4", "state": "finished", "status": "done", "summary": "予定を登録しました", "error": null, "turns": 4, "commands": 9 }
```

実行中は `"state": "running"` で、`status`、`summary`、`error`、`turns`、`commands` は `null`。`status` は `done`(完了を確認)、`asked`(質問を返して終了)、`unverified`(完了を確認できず)、`max_turns`、`timeout`、`stopped`、`error` のどれか。

### `GET /v1/tasks/{id}`

指示の状態か結果を返す。直近の20件まで覚えている。知らないIDは `404`。

### `POST /v1/stop`

実行中の指示を止める。押したままのキーやボタンは離される。

```json
{ "stopped": true }
```

実行中の指示がなければ `"stopped": false`。

### `GET /v1/events`

進み具合を Server-Sent Events で流す。接続している間、動きがあるたびに1件届く。つないだ直後と15秒ごとにコメント行(`: ping`)を送る。同時に8本までつなげる(超えたら `429`)。読むのが遅い接続では古いイベントが抜ける。

| `event` | `data` の中身 |
| --- | --- |
| `state` | `{ "task": "t_4", "state": "thinking", "detail": "..." }`(`thinking`、`working`、`paused`、`done`、`error`) |
| `say` | `{ "task": "t_4", "text": "..." }` エージェントからの一言 |
| `command` | `{ "task": "t_4", "line": "click #12", "verdict": "allow", "error": null }` |
| `refused` | `{ "task": "t_4", "line": "...", "reason": "..." }` |
| `pausing` | `{ "task": "t_4", "line": "press cmd+delete", "seconds": 3 }` 破壊的な操作の前の待ち |
| `result` | `GET /v1/tasks/{id}` と同じ形 |

`task` は指示のID(指示と指示の間なら `null`)。画面やアプリやモデルから来た文字は、制御文字と見えない文字を `\u{1b}` の形に置き換えてから流す。

## エラーの形

```json
{ "error": { "code": "busy", "message": "ほかの指示を実行中です" } }
```

| 状態 | `code` | 意味 |
| --- | --- | --- |
| 401 | `unauthorized` | トークンがないか、違う |
| 403 | `forbidden` | `Host` が違う、ブラウザーからの呼び出し、`OPTIONS` |
| 404 | `not_found` | 知らないパスかID |
| 408 | `timeout` | 30秒以内にリクエストを読み終えられない |
| 409 | `busy` | ほかの指示を実行中 |
| 413 | `too_large` | 本文が大きすぎる |
| 415 | `unsupported_media_type` | `Content-Type` が `application/json` ではない |
| 422 | `invalid` | 本文の形が違う、文が空か長すぎる |
| 429 | `too_many` | `/v1/events` の接続が多すぎる |
| 503 | `not_ready` | APIキーや許可がなく、指示を受けられない(`error` の中に `problems` が付く) |

## サーバーの起動

```sh
vsa serve [--port 47821] [--live] [--mode drive|background|guide] [--autonomy auto|ask]
  [--stop-key esc|esc-twice] [--provider SPEC] [--keys-stdin] [--protect-pid PID]...
  [--rotate-token] [--state-dir DIR] ...
```

全部の引数は `vsa serve --help` にある。待ち受けるのは `127.0.0.1` だけで、変える引数はない。

- `--live` がなければ、どの指示もドライラン(入力をOSに送らない)。確認の質問も始める前の秒読みもない。`--autonomy ask` では、確認が要る操作は断る(聞く相手がいないため)
- `--keys-stdin`: 起動時に標準入力から1行のJSON(`{"ANTHROPIC_API_KEY":"..."}`)を読み、環境変数より先に使う。そのあと標準入力が閉じたら、実行中の指示を止め、押したままの入力を離して終わる
- `--protect-pid`: 入力を送らず、画面の部品も読まないプロセス。サーバー自身はいつも含む
- 標準エラーに、アドレス、トークンのファイルの場所(値は出さない)、ライブかドライランか、モデルを1行ずつ出す
- SIGINT、SIGTERM、SIGHUP では、指示を止め、入力を離し、`server.json` を消して、終了コード0で終わる
- ポートが使われていれば終了コード1で終わり、ポートの番号を出す。`server.json` の指すサーバーが動いていれば、すでに動いていると出す

## 呼び出しの例

### curl

```sh
TOKEN="$(cat "$HOME/Library/Application Support/voice-screen-agent/api-token")"

# 指示を送る(すぐ返る)
curl -sS http://127.0.0.1:47821/v1/tasks \
  -H "Authorization: Bearer $TOKEN" \
  -H "Content-Type: application/json" \
  -d '{"text":"TextEditに hello と入力して"}'

# 終わるまで待つ
curl -sS http://127.0.0.1:47821/v1/tasks \
  -H "Authorization: Bearer $TOKEN" \
  -H "Content-Type: application/json" \
  -d '{"text":"Safariで筑波の天気を調べて","wait":true}'

# 止める
curl -sS -X POST http://127.0.0.1:47821/v1/stop -H "Authorization: Bearer $TOKEN"

# 進み具合を見る
curl -sS -N http://127.0.0.1:47821/v1/events -H "Authorization: Bearer $TOKEN"
```

### Swift(音声入力アプリから呼ぶ)

```swift
import Foundation

struct AgentClient {
    private let dir = FileManager.default.homeDirectoryForCurrentUser
        .appendingPathComponent("Library/Application Support/voice-screen-agent")

    /// 文字起こしした指示を送る。エージェントが動いていなければ nil を返す
    func send(_ text: String) async throws -> String? {
        struct Info: Decodable { let port: Int }
        guard
            let infoData = try? Data(contentsOf: dir.appendingPathComponent("server.json")),
            let info = try? JSONDecoder().decode(Info.self, from: infoData),
            let token = try? String(contentsOf: dir.appendingPathComponent("api-token"), encoding: .utf8)
        else { return nil }

        var request = URLRequest(url: URL(string: "http://127.0.0.1:\(info.port)/v1/tasks")!)
        request.httpMethod = "POST"
        request.setValue("Bearer \(token.trimmingCharacters(in: .whitespacesAndNewlines))", forHTTPHeaderField: "Authorization")
        request.setValue("application/json", forHTTPHeaderField: "Content-Type")
        request.httpBody = try JSONSerialization.data(withJSONObject: ["text": text, "if_busy": "steer"])

        let (data, _) = try await URLSession.shared.data(for: request)
        return String(data: data, encoding: .utf8)
    }
}
```

音声入力アプリ側では、指示を送る直前に、操作したいアプリが前面にあるようにしておく。エージェントは、指示を受けた時点で前面にあるアプリを操作する。
