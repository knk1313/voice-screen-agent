# 画面の取得と入力の送信

[設計の入口](../DESIGN.md)に戻る。

`vsa-capture`がフレームを選んでブレインに渡す仕組みと、`vsa-act`がコマンドをOSのイベントに変えて送る仕組みを書く。macOSでの取得と送信の実装は[macOS](macos.md)にある。

## キャプチャ

Freefallの対応箇所：`capture/gate.py`、`ring.py`、`capturer.py`、Swiftの`FrameGate.swift`（変わった範囲）。

### 既定の数値

| 項目 | 既定 | 意味 |
| --- | --- | --- |
| `fps` | 4 | 指示を実行している間の取得の頻度 |
| `idle_fps` | 1 | 待機中の頻度 |
| `max_edge` | 1008 | 縮めたあとの長辺（px）。環境変数`VSA_MAX_EDGE` |
| `jpeg_quality` | 70 | モデルに送るJPEGの品質。環境変数`VSA_JPEG_QUALITY` |
| `threshold` | 1.5 | 変化とみなす点数 |
| `heartbeat` | 2秒 | 変化がなくても1枚残す間隔 |
| `join_wait` | 2秒 | 止めるとき、固まった取得を待つ上限 |
| `permission_backoff` | 1秒 | 許可のエラーのあと、取り直すまでの間 |
| リングの大きさ | 8 | 残すフレームの数（`RING_SIZE`） |

画像の長辺は、画像のトークン数（28x28 pxのパッチの数、`ceil(幅/28) x ceil(高さ/28)`。[Anthropicのvisionの文書](https://platform.claude.com/docs/en/build-with-claude/vision)）で選んだ。1512x982 ptの画面では、1280pxで1380トークン、1120pxで1040トークン、1008pxで864トークンである。トークンが少ないほど、モデルが最初の文字を返すまでが短い。1008は28の倍数で、パッチに端数が出ない。小さな文字（13 ptが8.7 px）は読めるが、細かい文字は要素の表の名前で補う。読みにくい画面は`VSA_MAX_EDGE=1120`か`1280`で戻す。トークン数は品質によらない。品質は送るバイト数にだけ効く。`inspect`は保存したフレームを拡大するだけで、取り直さない。そのため細部が増えるわけではない。

### 残すフレームを選ぶ（`ChangeGate`）

- 点数は、96x60のグレースケールの縮小画像と、最後に**残した**フレームの縮小画像の、差の絶対値の平均（0〜255）である
- 点数が`threshold`以上か、`heartbeat`の時刻が来たら残す
- 捨てたフレームでは、`FrameRing::mark_verified(t)`を呼ぶ。時刻`t`に画面が変わっていないと確かめたことになる。ブレインは、この時刻で「操作のあとの画面が落ち着いた」と判断する
- `changed_rect`は、明るさの差が6を超えた縮小画像の区画を囲む範囲で、フレームのピクセルで表す。最初のフレームでは`None`

### リングとスレッド

- `FrameRing`は繰り返し読まずに待つ（`tokio::sync::Notify`か`watch`）。`wait_change_after`は、確かめてから待つまでの間に入ったフレームを取りこぼしてはいけない
- `FrameRing::push`が通し番号（`seq`）を付ける。`set_error`は、今の取得の失敗をブレインに見せる（`FrameFeed::last_error`）
- キャプチャのスレッドは、取得のエラーで止まらない。`last_failure`とリングのエラーに記録して続け、パニックしない。許可のエラーは1回だけはっきり知らせ、`permission_backoff`のあとに取り直す。落とされたら、固まった取得を最大`join_wait`待って、すぐ止まる
- `set_active(false)`で待機中の頻度に落とす。実行中の指示があるときだけ`true`にする。`true`にしたらすぐ起きる

### 再生（`ReplayGrabber`）

`ReplayGrabber::new(paths, period)`は、PNGかJPEGのファイルを`period`ごとに順に出す。ファイルが1つなら画面は変わらない。テスト、デモ、macOS以外での実行、`--frames`に使う。ライブの実行は`--frames`を断る。保存した画像で本物の入力を動かしてはいけないためである。

## 入力の組み立て

Freefallの対応箇所：`act/events.py`、`act/executor.py`、`act/mapping.py`（変換そのものは`vsa_types::Mapping`にある）。

`plan_events(cmd, mapping, held)`は、コマンドをOSイベントの列に変える純粋な関数である。ドライランとライブで同じ列を作る。

| コマンド | イベントの列 |
| --- | --- |
| `click` | 移動のあと、クリックごとに押す・離す。`click_state`は1〜n |
| `drag` | 移動、押す、50ミリ秒、12ミリ秒おきに補間した8回のドラッグ、離す |
| `scroll` | 移動のあと行の単位でスクロール。スクリーンショットの40pxを1行にし、符号を反転する。0でなければ最低1行 |
| `type` | `Unicode`のイベント。1つにUTF-16で最大20単位を入れ、サロゲートペアを分けない。改行（`\n`、`\r`、`\r\n`）は本物のReturn、`\t`はTabのキーとして送る。テキストとキーの間は4ミリ秒あける |
| `press` | 修飾キーを順に押し、本体のキーを押して離し、修飾キーを逆順に離す。フラグは積み上げる |
| `hold`、`release` | `held`を更新する |
| `move` | ボタンを押さえていればドラッグになる |

改行をキーで送るのは、1行の入力欄（Webの検索欄など）がUnicodeの改行を無視し、送信にならないためである。モデルが`type "...\n"`と書くのはReturnを押すつもりで、ゲートも改行を「Returnを押す」と扱っている。ログの`events`は送ったとおり`unicode("...")`、`key_down(return)`、`key_up(return)`になる。macOSのバックエンドは、テキストの間だけASCIIの入力ソースに切り替え、文字でないキーの前に利用者の入力ソースへ戻す。テキストは変換されずに確定しているので、戻したあとのReturnが変換の確定に使われることはない（実機で確かめる項目）。

移動のすぐあとに押すときは、15ミリ秒（`HOVER_MS`）の`Sleep`を列に入れる。対象にホバーを見せるためである。`Sleep`はどの経路でも`ExecOutcome.events`に残し、表示する側だけが除く。

- 座標を持つコマンドで`Mapping`がなければ`PlanError`にする
- 要素とGuideのコマンドは、この実行役の担当ではない。`ExecError::WrongSink("element")`か`WrongSink("guide")`を返す
- 入力でないコマンド（`say`、`note`、`task`、`done`、`inspect`）は`Via::Noop`を返す

## 入力の実行（`EventExecutor`）

`EventExecutor`は`CommandSink`を実装する。`live`で振る舞いが分かれる。

**ライブでないとき**は何も送らず、`via: DryRun`を返す。組み立てたイベント（`Sleep`を含む）をすべて返すが、待たない。`open`は開く役を`check_only`で呼び、名前を解決するだけにする。

**ライブのとき**は次のように送る。

- 送り先（`PostTarget::Hid`かプロセス）へ順に送り、`Sleep`では待つ
- 各イベントの前に`StopFlag`と、渡されていれば割り込みフラグを調べる。立っていれば`ExecError::Stopped`か`Interrupted`で止める
- エラー、停止、割り込みでは、押さえているものをすべて離す
- 押さえているキーとボタンは、実際に送ったものから追う（`HeldState::apply`）
- 各コマンドのイベントのあと、およびエラーや停止で離したあと、バックエンドの`settle()`を呼ぶ。ドライランでは呼ばない
- `open`は開く役を`activate: true`で呼ぶ

送信には短い待ち（スリープ、送信）がある。送信は`tokio::task::spawn_blocking`の中で行うか、待ちを非同期にする。ドラッグの長さの分だけ非同期ランタイムを止めてはいけない。

`posted_t`は、最後のイベントかAXの呼び出しが返ったあとに記録する。何もしないコマンドでは`None`である。

テストでは`RecordingBackend`を使う。受け取ったイベントを`posted()`で、`settle()`の回数を`settles()`で返す。
