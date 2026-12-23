# 設計

voice-screen-agentは、macOSの画面を見て、本物のマウスとキーボードを動かすエージェントである。利用者が指示を打つか話すと、プランナー（画面を見てコマンドを書くモデル）がコマンドを1行ずつ書く。各行は書き終わった時点で安全ゲートを通り、すぐ実行される。実行のあとの新しい画面が、次のターンに渡る。

この文書と`docs/design/`の各部は、エージェント本体（Rustの`crates/`）が今どう作られていて、なぜそうなっているかを書く。コードを変えるときに破ってはいけない決まりも書く。使う側の説明は次の文書にある。

| 文書 | 内容 |
| --- | --- |
| [README.md](../README.md) | 全体の構成と使い方 |
| [APP.md](APP.md) | メニューバーのアプリ（Swift） |
| [API.md](API.md) | ローカルAPI（`vsa serve`） |
| [CLI.md](CLI.md) | コマンド`vsa`の引数、自律モード、終了コード、権限 |
| [MODELS.md](MODELS.md) | モデルの指定、APIキー、マシンの外に出るもの、実行ログ |

## Freefallとの関係

[Freefall](https://github.com/walidboulanouar/freefall)（MIT、帰属表示は[NOTICE](../NOTICE)）の動作を、Rustで独立に実装し直した。コマンドの文法、プランナーのプロンプト、判定の質問、安全のルール、既定のしきい値はFreefallに従う。コードは新しく書いたもので、逐語の移植ではない。各部の文書の「Freefallの対応箇所」に、従った部分を挙げる。Pythonの本体は`src/freefall`、Swiftのクライアントは`app/Sources`にある。

## 1ターンの流れ

```text
ScreenGrabber -> ChangeGate -> FrameRing ----newest frame----+
                                                             v
user text / voice -> (instant command?) -> Brain turn: context + system prompt
                                                             v
                                   Provider.stream() -> LineParser (per line)
                                                             v
      SafetyGate.assess (concurrent) -> finalize (in order, held + receiver)
                                                             v
                                         CommandSink.execute -> OS / overlay
                                                             v
                               wait for a changed frame -> next turn / verify done
```

キャプチャのスレッドは、変化のあったフレームだけをリングに残す。ブレインはターンごとに最新のフレームを取り、プランナーの返答をストリームで読む。完結した行から順にコマンドにし、評価を並行して始め、1つのディスパッチャが順に確定して実行する。詳しくは[ターンのループ](design/turn-loop.md)にある。

## 全体を決めている方針

1. **チャットの履歴を持たない**。毎ターン、状態からシステムプロンプト1つとユーザーメッセージ1つを組み直す。状態は、タスク、実行したコマンドと結果、フィードバック、最新のフレームである。状態はブレインが持ち、会話の記録には持たない。
2. **行はストリームの途中で実行する**。改行が届いた時点で行を解析し、キューに積む。危険度の評価はすぐ始まり、モデルが書き続けている間に進む。実行は1つのディスパッチャが厳密に順に行う。
3. **プランナーは計画だけをする**。範囲の決まった判断（自分への発話か、終わったか、危険か、計画が古いか）は`Decider`（判定モデル）に任せる。
4. **既定はライブではない**。モード（`Drive`が既定、`Background`、`Guide`）は働き方を決め、別の`live: bool`がOSに届くかを決める。コマンドからOSイベントへの変換は純粋な関数である。そのためドライランは、同じモードをライブで動かしたときに送るものを、そのまま見せる。実際に動かすのは`live && mode != Guide`のときだけである。
5. **モデルは文字列で指定する**。`vendor:model`の文字列から、プランナー、判定モデル、音声認識を作る。ベンダー名を知るのは`vsa-models`だけである。判定モデルは、画面を見られるかを`Decider::sees_screen`で答える。
6. **自律の度合いは設定にする**。`Autonomy::Auto`（ランタイムとCLIの既定）は確認を出さず、判定モデルに危険度を聞かない。`Autonomy::Ask`は、確認と画面での判定をすべて行う。どちらでも外さない決まりは[安全ゲート](design/safety.md)にある。

## クレートの構成

| クレート | 役割 | 内部の依存 |
| --- | --- | --- |
| `vsa-types` | 値の型とトレイト（契約）。I/Oを持たない | なし |
| `vsa-grammar` | 行の解析、キーの名前、即時コマンド | types |
| `vsa-act` | コマンドからOSイベントへの変換と、イベントの実行 | types |
| `vsa-safety` | ルール、危険度のゲート、Esc 2回、入力の調停 | types |
| `vsa-capture` | 変化の判定、JPEG、フレームのリング、キャプチャのスレッド、再生 | types |
| `vsa-models` | プランナー、判定モデル、音声認識（HTTP）、テスト用の代役 | types |
| `vsa-voice` | 発話区間の検出、音声の処理、WAVの読み込み | types |
| `vsa-brain` | プランナーのループ、プロンプト、コンテキスト、タスク、時間の計測 | types、grammar |
| `vsa-macos` | 画面の取得、`CGEvent`、入力タップ、マイク、`open`、`say`、権限 | types |
| `vsa-macos-ax` | アクセシビリティの要素の表、要素を使う実行 | types |
| `vsa-overlay` | クリックを通すオーバーレイのウィンドウ | types |
| `vsa-runtime` | 1つのセッション。モデル、キャプチャ、タップ、ゲート、実行先、指示ごとのブレイン | overlayとserverとcli以外のすべて |
| `vsa-server` | ローカルAPI（[API.md](API.md)） | types、macos、models、runtime |
| `vsa-cli` | バイナリ`vsa`。引数、ターミナル、開始時の`yes`、シグナル、`vsa serve` | すべて |

メニューバーのアプリ（`Sources/`）は、このワークスペースの外にあるSwiftのパッケージである。エージェント本体を持たず、`vsa serve`を子プロセスとして動かす。

依存の向きには次の決まりがある。

- すべてのクレートが`vsa-types`に依存する。`vsa-types`はtokioの`sync`だけを使い、非同期ランタイムと`serde`に依存しない
- 部品のクレートは`vsa-types`だけに依存する。例外は`vsa-brain`で、`vsa-grammar`にも依存する。ブレインの外にあるもの（モデル、キャプチャ、実行、安全、表示、ログ）は、すべてトレイトオブジェクトとして届く
- 部品をまとめるのは`vsa-runtime`である。その上に`vsa-server`と`vsa-cli`が載る
- 部品どうしの横の依存は作らない。2つのクレートが共有するものは`vsa-types`に置く
- 契約を変えるときは、`vsa-types`を先に変え、使うクレートをすべて同じ変更で直す

## 各部の文書

| 文書 | 内容 |
| --- | --- |
| [design/contracts.md](design/contracts.md) | `vsa-types`の契約、macOSのクレートの作り方、コードの決まり |
| [design/commands.md](design/commands.md) | コマンドの文法、座標と変換、即時コマンド、URL |
| [design/turn-loop.md](design/turn-loop.md) | 1ターンのデータの流れ、画面での判定、`done`の確認、モードごとの違い |
| [design/fast-paths.md](design/fast-paths.md) | `Auto`で、危険度の問い合わせと完了の確認を待たずに進む条件 |
| [design/safety.md](design/safety.md) | 安全ゲート（`Ask`と`Auto`）、届き先とターミナルのルール、確認の質問、キルスイッチ、利用者の割り込み、押さえている入力を離す経路 |
| [design/capture-and-input.md](design/capture-and-input.md) | キャプチャの変化の判定と数値、OSイベントの組み立てと実行 |
| [design/macos.md](design/macos.md) | macOSの権限、イベントの印、IME、ターミナルの判別、ScreenCaptureKit、マイク、オーバーレイ、アクセシビリティの要素の表と要素の操作 |
| [design/models-and-voice.md](design/models-and-voice.md) | モデルの作り方、ストリームの読み方、判定モデル、音声の処理 |
| [design/runtime-and-server.md](design/runtime-and-server.md) | ランタイムの層、CLIのつなぎ方、ローカルAPIのサーバーの層 |
| [design/handover.md](design/handover.md) | 実行中に届いた次の指示の扱い（`follow`） |
| [design/logging-and-verification.md](design/logging-and-verification.md) | 実行ログと再生、時間の計測、テストと検査の方法 |
