# ランタイムとサーバー

[設計の入口](../DESIGN.md)に戻る。

部品をまとめる`vsa-runtime`と、その上に載る2つのフロントエンド（`vsa-cli`と`vsa-server`）の役割の分け方を書く。エージェントの振る舞い（音声の振り分け、即時コマンド、`done`の確認、ゲートのターミナルのルール）はライブラリにあり、フロントエンドはそれをつなぐだけである。

## 層

```text
vsa-cli      引数、ターミナル、yesとカウントダウン、TtyConfirmer、シグナル、パニック
vsa-server   ローカルAPI（HTTP、トークン、指示の記録、引き継ぎ、SSE）
   |
vsa-runtime  1つのセッション：モデル、キャプチャ、タップ、アービター、ゲート、実行先、指示ごとのブレイン
   |
部品のクレート
```

公開のAPIは`Runtime::{start, run, run_with, run_voice, steer, stop, shutdown}`である。ほかに`set_protected_pids`、`set_target`、`set_confirmer`などの設定がある。

## セッションと指示

**セッションと同じ寿命のもの**は、`Runtime::start`が作る。

- モデル（プランナー、判定モデル、音声認識）
- フレームのリングとキャプチャのスレッド
- 入力タップと、1つの`InputArbiter`、1つの割り込みフラグ
- ライブなら、`SharedInput`に入れた1つの入力バックエンド。各指示の実行役は、そこから新しいハンドルを取って送る。そのため、キルスイッチはどの指示が押さえたものでも離せる

**指示ごとのもの**は、`Runtime::run`（`run_with`）が作る。

- 停止フラグ。`StopHandle`が今のフラグを持つ。待機中に立ったフラグは、指示の開始で取り替える。アービターは`InputArbiter::set_stop`で新しいフラグに向け直す
- ログのファイル（`JsonlLog::in_dir_numbered`）
- 実行先（sink）、ゲート（分けて打ったテキストの状態を新しく持つ）、ブレイン

同時に動く指示は1つだけである。キャプチャは指示の実行中だけ`set_active(true)`にする。

### 1か所で決める設定

`vsa_runtime::wiring::plan_session(mode, live, ..)`が、ライブかどうかで変わる設定をすべて導く唯一の関数である。

- `BrainConfig`と`GateConfig`（`can_ask`、`autonomy`）を決める
- 実行先の種類（`Plan`、`Hid`、`App`）と、利用者の操作の扱い（`Takeover::for_mode`）を決める。後者は`Auto`と`Ask`で同じである
- `SessionPlan::{acts, show_targets}`が残りを導く
- `live`と`Guide`の組み合わせはここで断る
- 自律モードの既定は、`BrainConfig`と`GateConfig`では`Ask`、ランタイム、CLI、サーバーでは`Auto`である。`plan_session`が、渡された値で両方を上書きする

### 守るプロセス

守るpidは、エージェントのUIを持つアプリ（`host_app_pid`）と、フロントエンドが足すものである。CLIは、そのターミナルと、`yes`を打ったアプリを足す。サーバーは、自分自身と`--protect-pid`を足す。サーバーは`--protect-pid`を`capture_hidden_pids`にも入れ、そのウィンドウをスクリーンショットから除く（[macOS](macos.md#スクリーンショットscreencapturekit)）。

- 操作する実行は、守るpidへの入力を断る（`GateConfig::own_terminal`）
- 守るpidがキーボードの焦点（`AXFocusedApplication`）を持つ間、キーを断る。前面を切り替えないパネルがあるためである
- どの実行も、守るpidのアクセシビリティのツリーを読まない

### ゲートとブレインのつなぎ方

- `BrainDeps.receiver`は、ライブのDriveでは前面のアプリ、Backgroundでは対象のアプリを返す。そのため各コマンドは、実際に届くアプリに照らして調べられる。操作する実行にこのフックがあれば、`receiver_expected`を立てる
- `BrainDeps.keyboard`は、ライブのDriveだけで、キーボードの焦点を持つ守るプロセスを返す
- `BrainDeps.can_act`は、Secure Inputが有効な間とタップが止まった後に入力を断る
- ライブのDriveでは、前面のアプリから作った要素の表を毎ターン付ける（[要素の表](macos.md#要素の表と要素の操作)）
- 確認役は`set_confirmer`で渡す。使うのは`Ask`の、操作する実行だけである。確認役がなければ、確認の要るコマンドは断る

## CLI

主なモジュールは次のとおり。ほかに`presenters`、`term`、`threads`と、サブコマンドごとのファイルがある。

| モジュール | 内容 |
| --- | --- |
| `args` | 引数とその規則 |
| `session` | 引数からランタイムの設定を作る |
| `run` | 終了コード、報告、文字と音声の実行 |
| `focus` | `vsa`を動かすターミナル |
| `confirm` | `TtyConfirmer` |
| `killswitch` | シグナル、パニックのフック |

引数の規則は、それぞれ単体テストした素の関数にする。引数と規則の一覧は[CLI.md](../CLI.md)にある。

### スレッド

非同期の仕事は、いつも自分のランタイムを持つワーカーのスレッドで動かす。メインスレッドは、`--overlay`なら`OverlayApp::run`を、そうでなければ`vsa_macos::run_main_queue`を回す。AppKitとメインキューの仕事をメインスレッドに置くためである。

### ライブの開始

1. 足りない許可をすべて一度に求めて挙げる（[macOS](macos.md)）
2. 警告を出し、`yes`の入力を待つ。停止フラグと競わせる
3. `yes`が届いた時点の前面のアプリと`host_terminal()`で、`vsa`のターミナルを決める。pidとバンドル識別子で決め、名前は使わない
4. Driveでは3秒数えたあと、ターミナルが前面にあるか、前面のアプリとターミナルを見分けられないなら断る（`--allow-terminal-focus`で警告に変わる）
5. Backgroundでは`--target-app`か、同じカウントダウンのあとの`default_target_app()`を対象にする。対象が`vsa`のターミナルなら断る

`GateConfig.own_terminal`には、ターミナルのpidと`yes`を打ったアプリのpidを入れる。`--allow-terminal-focus`では空にする。

### 出力

- モデル、アプリ、文字起こし、コマンドの文字は、すべて`vsa_types::text::escape_hidden`を通す
- コマンドの結果は`vsa_brain::status_text`で書く。離した入力は`released: cmd, left button`の形で出す。`Sleep`は「送るはずの行」「送った行」として出さない
- 標準出力や標準エラーが閉じていても書き込みでパニックしない（SIGHUPや閉じたパイプ）

## サーバー

仕様は[API.md](../API.md)にある。`vsa serve`が使い、メニューバーのアプリが子プロセスとして起動する。

- tokioとhyper 1を使う。HTTP/1.1だけで、TLSはない。待ち受けは`127.0.0.1`だけで、変える手段を作らない
- HTTPの解析は手で書かず、hyperに任せる
- 規則は単体テストした素の関数にする。`guards`（5つの守りの決まり）、`token`と`state`（ファイル）、`tasks`（指示の記録、重複、停止の言葉）、`agent`（ランタイムの起動、引き継ぎ、`ready`）、`events`（SSE）である。`http`はそれらをhyperにつなぐだけである
- ランタイムは最初の指示で起動し、以後は使い回す。指示は、ランタイムの起動より前に記録する。起動中の停止を取りこぼさないためである
- 起動と実行は切り離したタスクで動かす。リクエストが時間切れになっても、起動の結果は捨てない。実行のパニックは`error`の結果として記録する
- イベントは上限のあるbroadcastで配る。遅い購読者は古いイベントを失う
- 起動のとき、残っていた`server.json`のサーバーが動いているかは、トークンを送らずに確かめる。`401`と`"code":"unauthorized"`が返ればサーバーとみなす。別のプログラムが使うポートにトークンを送らないためである
- 実行中に届いた指示の扱いは[引き継ぎ](handover.md)にある

メニューバーのアプリ側（子プロセスの扱い、トークンを送る条件、止めるときの待ち）は[APP.md](../APP.md)にある。
