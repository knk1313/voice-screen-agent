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
  "next": null,
  "last": { "id": "t_3", "status": "done", "summary": "予定を登録しました", "error": null, "turns": 4, "commands": 9, "finished_at": "2026-12-16T03:03:10Z" },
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
- `next`: 順番待ちの指示。`{ "id", "text" }` か `null`
- `last`: 最後に終わった、実際に動いた指示。まだなければ `null`
- `ready`: 指示を受けられるなら `true`。受けられないときは `problems` に理由が入る。`code` は `missing_key`(例: `"APIキーが設定されていない(ANTHROPIC_API_KEY)"`)、`permission`(例: `"画面収録の許可がない"`。`fix` に直し方)、`unsupported`(この環境ではできない)、`start_failed`(起動に失敗した。次の指示でもう一度起動を試す)

エージェントは最初の指示か`POST /v1/prepare`で起動し、以後は使い回す。起動するまでの `problems` は、キーの有無とmacOSの許可の問い合わせ(何も表示しない)から作る。起動したあとは `ready: true` になる。

### `POST /v1/tasks`

指示を送る。

```json
{ "text": "Googleカレンダーに明日15時から1時間、打ち合わせを入れて", "request_id": "6F1C2A…" }
```

| 項目 | 既定 | 内容 |
| --- | --- | --- |
| `text` | 必須 | 指示の文。空白だけの文は `422` |
| `wait` | `false` | `true` にすると、その指示が終わるまで応答を返さない(結果が返る) |
| `if_busy` | `"follow"` | 実行中だったときの扱い(下の表) |
| `request_id` | なし | 英数字と `-` と `_` で64文字まで。同じ値の再送を1回として扱う |
| `heard` | `false` | つけっぱなしのマイクが拾った文なら `true`。[API-heard.md](API-heard.md) |

| `if_busy` | 実行中に届いたとき |
| --- | --- |
| `follow` | 前の指示に区切りで終わるよう伝える。前の指示は、実行中のコマンドと完了の確認を終えて止まる。2.0秒で終わらなければ今の停止に切り替える。新しい指示は前が終わってから始まる |
| `replace` | 前の指示を待たずに止める。そのあとは `follow` と同じ |
| `reject` | `409`(何も変えない) |
| `steer` | `follow` として扱う(廃止の予定) |

新しい指示のプランナーには、直前の指示の文と終わり方(完了、確認中に止められた、など)と最後のコマンドが渡る。プランナーは画面を見てから動き、済んだ作成や送信を繰り返さない。訂正や追加(「やっぱり」「あと」)は、前の指示を変えたものとして行う。順番待ちは1件だけで、待っている間に次の指示が来ると、待っていた指示は始まらずに終わる。

状態や `if_busy` より先に、次を調べる。

- **重複**: `request_id` が覚えている20件のどれかと同じ、文が実行中か順番待ちの指示と同じ(止めている指示は除く)、`request_id` のないリクエストで文が最後に受けた指示と同じで1.5秒以内(停止の前に受けた文は除く)。新しい指示を作らず、当たった指示を返す(文は前後と続く空白をそろえて比べる)
- **停止の言葉**: `止めて`、`とめて`、`やめて`、`ストップ`、`停止`、`中止`、`キャンセル`、`stop`、`cancel`(末尾の句点、ピリオド、感嘆符と英字の大小は問わない)。指示にせず `POST /v1/stop` と同じことをする。指示が動いている間は、`止めてください`、`えっと、ストップ、ストップ`、`ちょっと待って` のような話し言葉も同じに扱う(文がその言い方だけのとき)

応答の `disposition`:

| `disposition` | 状態コード | 本文 |
| --- | --- | --- |
| `started` | `202` | すぐ始めた。`{ "id", "state": "running", "disposition", "replaces": null }` |
| `queued` | `202` | 前の指示(`replaces`)が終わりしだい始める。`state` は `queued` |
| `duplicate` | `202`、当たった指示が終わっていれば `200` | 新しい指示は作っていない。`id` は当たった指示。`200` のときは結果の形 |
| `ignored` | `200` | `heard` の文を受けなかった。`{ "id": null, "disposition", "error" }`。判定できなかったときだけ `error` に理由 |
| `stopped` | `200` | 停止の言葉だった。`{ "id": 止めた指示か null, "stopped": true/false, "disposition" }` |

`wait: true` は、返す `id` の指示が終わるまで待ち、結果の形に `disposition` を足して `200` で返す。記録から消えた指示なら、待たずに結果の項目が `null` の形(`state` は `finished`)を返す。

ランタイムを起動する前に指示を記録し、起動は切り離して進める。起動中の停止も効き、リクエストが時間切れになっても起動と指示は続く。

### `GET /v1/tasks/{id}`

指示の状態か結果を返す。直近の20件まで覚えている。知らないIDは `404`。

```json
{ "id": "t_4", "state": "finished", "status": "done", "summary": "予定を登録しました", "error": null, "turns": 4, "commands": 9, "replaces": "t_3", "replaced_by": null, "stopped_by": null }
```

`state` は `queued`、`running`、`finished`。終わるまで `status`、`summary`、`error`、`turns`、`commands` は `null`。`status` は `done`(完了を確認)、`asked`(質問を返して終了)、`unverified`(完了を確認できず)、`max_turns`、`timeout`、`stopped`、`error` のどれか。始まる前に終わった指示は `stopped`(`error` に理由)。`replaces` は引き継いだ指示、`replaced_by` は引き継いだ次の指示(停止で落とした指示は指さない)。`stopped_by` は `stopped` で終わった指示を止めたもので、`user`(停止キー、`POST /v1/stop`、停止の言葉)か `next`(次の指示)。ほかは `null`。

### `POST /v1/prepare`

次の指示がすぐ始まるように、エージェントの起動とモデルへの接続を先に済ませる。待たずに返す。画面は撮らず、モデルには何も送らない。音声入力のアプリなら、録音を始めたときに呼ぶとよい。本文は要らない。

```json
{ "preparing": true }
```

キーや許可が足りないときは、始めずに`"preparing": false`を返す。何度呼んでもよい。

### `POST /v1/stop`

実行中の指示を止め、順番待ちの指示を始めずに終える。押したままのキーやボタンは離される。停止キー(Esc)で止めたときも、順番待ちの指示は始まらない。

```json
{ "stopped": true }
```

止めるものがなければ `"stopped": false`。

### `POST /v1/confirm`

取り消せない操作（送信、投稿、削除、支払いなど）の確認に答える。本文は`{ "id": 1, "approve": true }`で、`id`はイベント`confirm`のもの。`approve`が`true`のときだけ、その1行を実行する。答えずに30秒たつか、止めたときは「いいえ」になる。

```json
{ "answered": true }
```

待っている確認がなければ（時間切れのあとなど）`"answered": false`。答えを待っている確認は、`GET /v1/status`の`confirm`（`id`、`line`、`reason`、残りの`seconds`。なければ`null`）にも出る。つなぎ直したクライアントが、見落とした確認を出せるようにするためである。

### `GET /v1/events`

進み具合を Server-Sent Events で流す。接続している間、動きがあるたびに1件届く。つないだ直後と15秒ごとにコメント行(`: ping`)を送る。同時に8本までつなげる(超えたら `429`)。読むのが遅い接続では古いイベントが抜ける。

| `event` | `data` の中身 |
| --- | --- |
| `state` | `{ "task": "t_4", "state": "thinking", "detail": "..." }`(`thinking`、`working`、`paused`、`done`、`error`) |
| `say` | `{ "task": "t_4", "text": "..." }` エージェントからの一言 |
| `acting` | `{ "task": "t_4", "line": "click #12" }` 判定を通ったコマンドを、いまから実行する（入力を送るコマンドと`open`、`wait`）。終わると`command`が続く |
| `command` | `{ "task": "t_4", "line": "click #12", "verdict": "allow", "error": null }` 実行し終えた（判定で断ったものも含む） |
| `refused` | `{ "task": "t_4", "line": "...", "reason": "..." }` |
| `pausing` | `{ "task": "t_4", "line": "press cmd+delete", "seconds": 3 }` 破壊的な操作の前の待ち |
| `confirm` | `{ "task": "t_4", "id": 1, "line": "click 920 590", "reason": "...", "seconds": 30 }` 取り消せない操作の前の確認。`POST /v1/confirm`で答えるまで実行しない |
| `confirmed` | `{ "task": "t_4", "id": 1, "approved": false, "why": "no answer" }` 確認が終わった（`why`は`approved`、`declined`、`no answer`、`stopped`など） |
| `result` | `GET /v1/tasks/{id}` と同じ形 |
| `task` | `{ "task": "t_5", "phase": "queued", "replaces": "t_4" }`。`phase` は `queued`、`started`(`replaces` は `null` のこともある)、`duplicate`(`{ "task", "phase" }` だけ)、`dropped`(始まる前に次の指示 `replaces` が来た) |

前の指示が終わって次の指示が始まるときは、`result`、`task`(`started`)の順に届く。

`task` は指示のID(指示と指示の間なら `null`)。画面やアプリやモデルから来た文字は、制御文字と見えない文字を `\u{1b}` の形に置き換えてから流す。

## クライアントを作る人へ

- 送るのは `text` と `request_id` だけにする。`if_busy` は付けない(既定の `follow` に任せる)
- `request_id` はキーの1回の押下(音声なら1回の発話)ごとに1つ作る(UUIDなど)。通信に失敗したときと `408` のときだけ、同じ値で送り直す。ほかの `4xx` と `503` では送り直さない
- 最初の指示は、エージェントの起動を待つので、応答まで30秒近くかかることがある。30秒を超えると `408` が返るが、指示は続いている。同じ `request_id` で送り直すと、その指示が `duplicate` で返る
- 応答は `disposition` で読む。`started` と `queued` は受け付けた、`duplicate` は前に送ったものと同じ、`stopped` は停止の言葉だった。`queued` の間は「前の指示を終えています」などと出し、停止ボタンを残す
- `id` は `null` のことがある(`stopped`)
- 自分が待っている指示と違う `id` の `result` は、表示を止める理由にしない。`replaced_by` が付いた結果は、次の指示に引き継いだことを表す。ただし `stopped_by` が `user` の結果は、利用者が止めたもので、順番待ちの指示も始まらずに終わっている

## エラーの形

```json
{ "error": { "code": "busy", "message": "ほかの指示を実行中" } }
```

| 状態 | `code` | 意味 |
| --- | --- | --- |
| 401 | `unauthorized` | トークンがないか、違う |
| 403 | `forbidden` | `Host` が違う、ブラウザーからの呼び出し、`OPTIONS` |
| 404 | `not_found` | 知らないパスかID |
| 408 | `timeout` | 30秒以内に答えられない(本文を読む時間と、最初の指示の起動を待つ時間を含む) |
| 409 | `busy` | ほかの指示を実行中(`if_busy: "reject"` のとき) |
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
- `--protect-pid`: 入力を送らず、画面の部品も読まず、スクリーンショットにも写さないプロセス。サーバー自身はいつも含む
- 標準エラーに、アドレス、トークンのファイルの場所(値は出さない)、ライブかドライランか、モデルを1行ずつ出す
- SIGINT、SIGTERM、SIGHUP では、指示を止め、入力を離し、`server.json` を消して、終了コード0で終わる
- ポートが使われていれば終了コード1で終わり、ポートの番号を出す。`server.json` の指すサーバーが動いていれば、すでに動いていると出す(確かめるときはトークンを送らず、`401` と `"code":"unauthorized"` が返ればサーバーとみなす)

## 呼び出しの例

curl と Swift の例は [API-EXAMPLES.md](API-EXAMPLES.md) にある。
