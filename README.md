# voice-screen-agent

Macの画面を見て、本物のマウスとキーボードを動かすエージェント。メニューバーのアイコンから指示を打つと、モデル（既定はClaude Haiku）が画面を見てコマンドを1行ずつ書き、安全ゲートを通った行からすぐ実行する。Escを1回押すと止まる。

[Freefall](https://github.com/walidboulanouar/freefall)（MIT）の動作を独立して実装し直したもの（[NOTICE](NOTICE)）。

## 構成

| 部分 | 場所 | 内容 |
| --- | --- | --- |
| エージェント本体（Rust） | `crates/` | 画面の取得、モデル、安全ゲート、入力。コマンド`vsa`（[docs/CLI.md](docs/CLI.md)） |
| ローカルAPI（Rust） | `vsa serve` | 同じMacの中から指示を受けるHTTPのAPI（[docs/API.md](docs/API.md)） |
| メニューバーのアプリ「Voice Screen Agent」（Swift） | `Sources/` | `vsa serve`を子プロセスとして動かし、APIで指示を送る（[docs/APP.md](docs/APP.md)） |

アプリはエージェント本体を持たない。`scripts/build-app.sh`が`vsa`を`.app`の中に入れ、アプリは起動するとそれを`vsa serve --live`で動かす。APIキーは、キーチェーンから読んでサーバーの標準入力に渡す。指示を打ってReturnを押すと、アプリはパネルを閉じ、元のアプリを前面に戻してから、APIで指示を送る。エージェントは前面のアプリを操作するためである。詳しくは[docs/APP.md](docs/APP.md)にある。

## 必要なもの

- macOS 14以降
- Xcodeのコマンドラインツール（Swift 6）
- Rust（1.90以降）
- モデルのAPIキー（既定のモデルではAnthropicのキー）

## 使い方

1. アプリを作って開く。`build/Voice Screen Agent.app`ができる。`/Applications`に置くときは`--install`を付ける。置いてあるアプリが動いていれば、止めて置き換え、開き直す

   ```sh
   scripts/build-app.sh
   open "build/Voice Screen Agent.app"
   ```

2. メニューバーのアイコンを押し、「設定…」を開く
3. 「モデル」でAPIキーを保存する（キーチェーンに入る）
4. 「許可」で画面収録・アクセシビリティ・入力監視を許可し、アプリを開き直す。許可を与える相手は「Voice Screen Agent」である
5. 操作したいアプリを前面にしてアイコンを押し、指示を打ってReturnを押す。⌥⇧Spaceを押すと、マイクを開いたままにして、話した指示を順に実行する（[聞きっぱなしモード](docs/APP.md#聞きっぱなしモード)。macOS 26以降）

止めるときは、Escを1回押すか、パネルの「停止」を押す。止めると、押したままのキーやボタンも離す。アプリを終了すると、中で動いている`vsa serve`も止まる。

APIキーや許可が足りないと、パネルにそのことが出る。「設定を開いて直す…」から設定を開いて直す。

既定の自律モード`auto`では、エージェントは確認を求めずに動く。送信、投稿、削除、支払いのような取り消せない操作の前だけは確認の窓を出し、「実行する」を押すまで実行しない。ただし、判定モデルが見落とすことや、答えられずに進むことがある。他の人に任せてよい作業だけを頼み、動きを見ておく。常に守る決まりは[docs/CLI.md](docs/CLI.md)の「自律モード」にある。

アプリを通さず、ターミナルから`vsa`だけで使う方法は[docs/CLI.md](docs/CLI.md)にある。

## ローカルAPI

別のアプリ（音声入力など）からは、`http://127.0.0.1:47821`のローカルAPIで指示を送れる。

アプリが起動している間は、アプリが動かすサーバーが答える。同じMacの中からだけ届き、`~/Library/Application Support/voice-screen-agent/api-token`のトークンが要る。

送り方、エンドポイント、守りの決まりは[docs/API.md](docs/API.md)にある。

## 現在の状態

- Rustのロジックは、Linux上で単体テストと、保存した画面を再生するテストを通している
- フェーズ1は実機のMacで動いた。画面の取得、入力タップ、Claude HaikuによるTextEditでのクリックと入力、`done`の確認
- フェーズ2（自律モード`auto`、driveモードでの要素の一覧、`open "https://..."`、Esc 1回での停止）は、型検査と単体テストだけ。実機では未確認
- ローカルAPIはLinuxでテスト済み。メニューバーのアプリは、Swiftのビルドとテスト、実機での動作が未確認

実機で動かさないと決着がつかない点は[LOG.md](LOG.md)の「未確認のこと」にある。Macで確かめる手順は[docs/MAC-TESTPLAN.md](docs/MAC-TESTPLAN.md)にある。

## ドキュメント

| ファイル | 内容 |
| --- | --- |
| [docs/APP.md](docs/APP.md) | メニューバーのアプリ。画面、設定、保存先、サーバーの動かし方、許可と署名 |
| [docs/API.md](docs/API.md) | ローカルAPI。接続先、守りの決まり、エンドポイント、実行中の指示の扱い、エラー。例は[docs/API-EXAMPLES.md](docs/API-EXAMPLES.md) |
| [docs/API-heard.md](docs/API-heard.md) | つけっぱなしのマイクが拾った文の扱い（`heard`） |
| [docs/CLI.md](docs/CLI.md) | コマンド`vsa`。ドライラン、自律モード、モードと`--live`、キルスイッチ、終了コード、権限 |
| [docs/MODELS.md](docs/MODELS.md) | モデルの選び方、APIキーの環境変数、音声、マシンの外に出るもの、実行ログ |
| [docs/DESIGN.md](docs/DESIGN.md) | エージェント本体の設計の入口。全体の方針、クレートの構成、各部の文書（[docs/design/](docs/design/)）の一覧 |
| [docs/MAC-TESTPLAN.md](docs/MAC-TESTPLAN.md) | 実機のMacで確かめる手順 |
| [evals/typing.html](evals/typing.html) | タイピングの評価ページ。ブラウザーで開き、10問の精度と速度を測る |
| [docs/review/](docs/review/) | ローカルAPIと引き継ぎのレビューの記録（第5回、第6回）。それより前の記録はgitの履歴にある |
| [LOG.md](LOG.md) | 作業ログと、実機で未確認のこと |
| [AGENTS.md](AGENTS.md) | コーディングエージェント向けの決まりと、ビルド・テストのコマンド |
