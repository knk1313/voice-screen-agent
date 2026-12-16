# メニューバーのアプリ

`Voice Screen Agent.app` は、エージェントを指示の入力欄1つで使うためのメニューバーのアプリである。エージェント本体は持たず、Rust のサーバー（`vsa serve`）を子プロセスとして動かし、ローカルAPI（[API.md](API.md)）で指示を送る。

## 画面

### パネル

メニューバーのアイコンを押すと、真下に小さなパネルが出る。

| 部分 | 内容 |
| --- | --- |
| 「何をしますか？」 | 指示を打ち、Return で始める |
| 状態の1行 | 待機中、考えています、実行：click #12、完了：… など。サーバーのイベントから作る |
| 足りないもの | APIキーがない、許可がない、など。「設定を開いて直す…」で設定を開く |
| 「停止」 | 実行中だけ出る。Esc 1回でも止まる |

パネルは前面のアプリを切り替えない。Return を押すと、パネルを閉じ、パネルを開いたときに前面にあったアプリを前面に戻し、0.3秒待ってから指示を送る。エージェントは前面のアプリを操作するためである。実行中に新しい指示を送ると、いまの指示を止めてから新しい指示を始める（`if_busy: "replace"`）。

アイコンは状態で変わる。

| アイコン | 状態 |
| --- | --- |
| `cursorarrow.rays` | 待機中、終わった |
| `cursorarrow.motionlines` | 実行中 |
| `exclamationmark.circle` | サーバーが動いていない、指示を受けられない |

### 設定

| 区画 | 項目 |
| --- | --- |
| モデル | モデル（既定 `anthropic:claude-haiku-5-5`）、APIキー |
| 動作 | 自律モード、最大ターン数、制限時間、破壊的な操作の前の待ち |
| 許可 | 画面収録、アクセシビリティ、入力監視の状態と、許可を求めるボタン |
| ローカルAPI | ポート（既定 47821）、トークンのファイル、トークンの作り直し、curlの例 |
| ログ | サーバーが出した直近の行、ログのフォルダ |

モデル・動作・ポートは「保存」で反映し、サーバーを起動し直す。APIキーは「キーを保存」ですぐ反映する。

## 保存先

| もの | 場所 |
| --- | --- |
| APIキー | キーチェーン（汎用パスワード。サービス `io.github.knk1313.voice-screen-agent`、アカウントは `ANTHROPIC_API_KEY` などの環境変数の名前） |
| ほかの設定 | `UserDefaults`（`io.github.knk1313.voice-screen-agent`） |
| APIのトークン | `~/Library/Application Support/voice-screen-agent/api-token`（サーバーが作る） |
| 実行の記録 | `~/Library/Logs/vsa` |

APIキーはファイルにもログにも書かない。サーバーに渡すときは、標準入力に1行のJSON（`{"ANTHROPIC_API_KEY":"…"}`）で渡す。

## サーバーの動かし方

アプリは起動すると、次の形でサーバーを起動する。

```sh
vsa serve --live --keys-stdin --protect-pid <アプリのプロセスID> --port 47821 \
  --provider anthropic:claude-haiku-5-5 --autonomy auto --max-turns 30 \
  --max-seconds 300 --auto-pause 3 --stop-key esc
```

- 実行ファイルは `.app` の中の `Contents/MacOS/vsa` を使う。`swift run` で動かしているときは、作業ディレクトリの `target/release/vsa` を使う
- APIキーの行を書いたあとも、標準入力のパイプは開いたままにする。サーバーは標準入力が閉じたら終わるので、アプリが落ちてもサーバーは残らない
- `/v1/health` が答えるまで最大5秒待つ。答えなければ、サーバーが最後に出した行（ポートが使われている、など）をパネルに出す
- 引数になる設定かAPIキーが変わったら、起動し直す
- アプリの終了時に、サーバーを止めてパイプを閉じる

## 許可と署名

`vsa` はアプリの子プロセスなので、macOS はアプリを責任のあるプロセスとみなし、画面収録・アクセシビリティ・入力監視の許可をアプリに対して確かめる。そのため、許可を与える相手は「Voice Screen Agent」である。

`scripts/build-app.sh` は、中の `vsa` を識別子 `io.github.knk1313.voice-screen-agent.vsa` で先に署名し、次にアプリ全体を署名する。アドホック署名でも、要件を識別子にしてあるため、ビルドし直しても許可が残る。証明書で署名するときは、環境変数 `SIGN_IDENTITY` を渡す。

## コードの置き場所

| 場所 | 内容 |
| --- | --- |
| `Sources/VoiceScreenAgentCore/` | 設定と検証、サーバーの引数、キーの名前、SSEの読み取り、APIの型とクライアント、状態の移り変わり。UIに依存しない |
| `Sources/VoiceScreenAgentApp/` | メニューバー、パネル、設定の画面、サーバーのプロセス、キーチェーン、許可 |
| `Tests/VoiceScreenAgentCoreTests/` | Core のテスト（`swift test`） |
| `Resources/Info.plist` | アプリの Info.plist |
