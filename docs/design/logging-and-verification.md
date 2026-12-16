# ログと検査

[設計の入口](../DESIGN.md)に戻る。

実行の記録をどう残し、どう読み戻すかと、コードの変更をどう確かめるかを書く。ログの置き場所と中身の注意は、利用者向けに[MODELS.md](../MODELS.md)の「実行ログ」にもある。

Freefallの対応箇所：`telemetry.py`、`clock.py`。

## 実行ログ

`JsonlLog`（`EventLog`の実装）は、1行に1つのJSONオブジェクトを書く。どこにも送らない。

- 各行は`t`（セッションの秒）、`type`、そのイベントの欄を持つ。`type`の一覧は`vsa_brain::log::kinds`にあり、ブレインはそこの名前だけを使う
- 入力したテキストとプランナーのコンテキストを記録する。そのため、ファイルとフォルダは所有者だけが読める権限で作る（`in_dir`）
- ランタイムは、指示ごとに新しい番号のファイルを作る（`JsonlLog::in_dir_numbered`）

既定のフォルダは、macOSでは`~/Library/Logs/vsa`、ほかでは`$XDG_STATE_HOME/vsa`か`~/.local/state/vsa`である。ホームのフォルダがないときだけ`./runs`にする。`--log-dir`で変えられ、`vsa replay`も同じ既定を使う。ログは利用者ごとの場所に置き、今のフォルダには置かない。今のフォルダはgitのリポジトリや同期されるフォルダであることが多く、ログには入力したテキストが入るためである。

### 読み戻し

`RunSummary::from_events`は、ログの行から1回の実行を組み立て直す。文字列の直書きではなく`kinds`の名前で読む。`vsa replay --detail [DIR|FILE]`は、いちばん新しいログの最後の実行を、これで要約し、コマンドごとの時計を出す。

### 実行ごとの内訳（`run_summary`）

実行の終わりに、`run_done`の次の行として`run_summary`を1つ書く。時間がどこへ行ったかの数字だけで、画面の文字、入力した文字、コマンドの行は持たない。計算は`RunStats::from_events`で、実行中は数字だけを残した控え（`Shared::trace`、`lean_event`）から作る。`vsa replay`は同じ計算で、`run_summary`のない古いログも読む。

| フィールド | 中身 |
| --- | --- |
| `total_ms`、`turns`、`commands` | `run_start`から`run_done`までの時間、ターン数、コマンド数 |
| `ttft_sum_ms`、`ttft_avg_ms` | プランナーの、リクエストから最初のテキストまでの合計と平均（`turn_done.ttft_ms`） |
| `decider_ms` | decider（`decision`）の呼び出しの合計。質問を並行して聞いた分は長いほう |
| `done_check_ms` | `done`の確認の合計（`done_check_timing.latency_ms`） |
| `connect_ms` | モデルへの接続を先に開いた時間（`warm_up`）。接続を使い回したときは書かれず`null` |
| `wait_requested_ms`、`wait_actual_ms` | モデルが書いた`wait`の、頼んだ時間と実際に待った時間の合計（`command`） |
| `settle_ms` | 画面が落ち着くのを自動で待った時間の合計（`command.settle_ms`） |
| `auto_pause_ms` | 自動の一時停止の合計（`auto_pause.seconds`。中断した分も予定の長さ） |
| `observation_ms` | 観測（キャプチャと要素の表）。ターンごとの、画面がフレームと一致すると最後に確認した時刻からリクエストまでの合計。`turn`の`observation_ms`を使い、古いログは、ターンの最初の`timing`の`clocks.observation`、なければ最初の`command`の`clocks`の`obs=`を使う。`request_t - frame_t`は、フレームの待ちを含むので使わない |
| `input_tokens`、`cache_read_tokens`、`cache_write_tokens`、`output_tokens` | プランナーのトークンの合計（`turn_done.usage`。deciderの分は含まない） |
| `max_tokens_cuts` | `max_tokens`で打ち切られた返信の数 |

- 知らない値は`null`で、0とは区別する。モデルが使用量を返さなかったときのトークン、接続を開かなかったときの`connect_ms`、モデルを使わない実行の`ttft_*`がそうである
- `run_done`に`done_check_ms`がある新しい形式のログでは、書かれないカウンタ（`wait_*`、`settle_ms`、`done_check_ms`、`decider_ms`）は0と数える。古いログでは`null`のままにする
- 実行が終わる前にプロセスが死んだログには`run_summary`がない。`vsa replay`は計算し直すが、`total_ms`などは`null`になる

### 表の読み方（`vsa replay`）

`vsa replay [DIR|FILE]`は、1行が1回の実行の表を出し、最後に合計（`sum`）と平均（`average`）の行を足す。フォルダなら中のログをすべて読み、新しい実行から`--last N`（既定10）件を、古い順に並べる。単位は秒で、トークンは個数（1000以上は`k`）、知らない値は`-`である。`--json`は同じ内容を`runs`・`totals`・`averages`で出す（`task`は頼んだ文なので共有に注意）。

| 列 | 意味 |
| --- | --- |
| `total` `turns` `cmds` | 合計時間、ターン数、コマンド数 |
| `ttft` `tt/t` | プランナーの最初の応答までの合計、1ターンあたり |
| `dec` `chk` | decider、`done`の確認 |
| `conn` | 接続を開いた時間 |
| `wait r/a` | モデルが書いた`wait`の、頼んだ時間/実際 |
| `settl` `pause` `obs` | 自動で落ち着くのを待った時間、自動の一時停止、観測 |
| `in` `cr` `cw` `out` | 入力、キャッシュ読み出し、キャッシュ書き込み、出力のトークン |
| `cut` | `max_tokens`で切れた返信の数 |

速度の変更が効いているかは、次の列で見る。

- プロンプトキャッシュ: 2ターン目以降の実行で`cr`が0より大きい。1ターンだけの実行は`cw`だけ増える
- 接続の先開き: `conn`が小さい（接続を使い回したときは`-`）
- `wait`の短縮: `wait r/a`の実際が、頼んだ時間より小さい
- 自動の一時停止の削減: 検索欄やアドレスバーへの1行入力だけの実行で`pause`が0
- `done`の確認: `chk`が短い。`tt/t`と`dec`は、モデルの応答が遅くなっていないかを見る
- `cut`が0より大きいなら、返信が`max_tokens`で切れて、コマンドが落ちている

### 見せたフレームを残す

- `vsa run --save-frames DIR`は、プランナーが見られたフレームをすべて`frame-NNNNNN.jpg`で残す
- `vsa capture --save DIR`は、残したフレームを、プランナーが受け取るJPEGのまま残す

どちらもフォルダは`0700`、ファイルは`0600`で作る。

## 時間の計測

コマンドごとに、次の時刻をセッションの時計（`SessionClock`）で記録する。

| 時刻 | 意味 |
| --- | --- |
| `frame_t` | 計画に使ったフレームの取得時刻 |
| `request_t` | プランナーに送った時刻 |
| `first_token_t` | 最初の文字が届いた時刻 |
| `line_start_t`、`line_done_t` | その行の書き始めと書き終わり |
| `dispatched_t` | 実行した時刻 |
| `app_response_t` | アプリの反応が写ったフレームの時刻 |

ここから、観察、最初の文字までの時間（ttft）、行、実行、アプリの反応、合計のミリ秒を導く。判定の結果、危険度、判定にかかった時間、実行の経路（`via`）、エラーも持つ。記録は`EventLog`を通す。

`timing_table`は、時間の表を文字で組む。コマンドの列は表示幅でそろえる。東アジアの全角の文字は2として数える（`vsa_types::text::display_width`）。

## テスト

- テストはオフラインで動かす。ネットワーク、本物の入力、画面の取得、マイクを使わない
- HTTPのテストは、手元の`tokio`のTCPの待ち受けが、決まったSSEを返すだけのHTTPを話す
- ループ全体は、クレートの中の代役で動かす。台本どおりのプランナー（チャンクに分けた出力）、偽のフレームの供給、記録する実行先、台本どおりのゲートと判定モデルである。時間が要る所は`tokio::time::pause`の下で動かす
- 確かめる動作の例は次のとおり
  - ストリームを読みながら実行する順、不正な行のフィードバック
  - `done`の確認の各結果、早めの完了、質問
  - 割り込みと再開、ストリームを読む途中の停止で離すこと
  - Guideの拒否、Backgroundのショートカットの拒否、ターン切れ、プロバイダのエラー
  - 各コマンドを判定したフレーム、承認の扱い
- `vsa-cli`の`tests/agent_loop.rs`は、本物のゲート、実行役、フレームのリングで同じループを動かす
- 引き継ぎのテストは、`crates/brain/src/tests/handover_tests.rs`と`crates/server/src/busy_tests.rs`にある
- テストの名前は、守る動作を表す

## 検査の手順

変更は`scripts/verify.sh`を通す。中身は次のとおり。

1. `cargo fmt --all -- --check`
2. `cargo clippy --workspace --all-targets -- -D warnings`
3. `cargo test --workspace`
4. Macでは`cargo build --workspace`。ほかのOSでは、macOS向けの型検査とclippy（`scripts/check-macos.sh`）

### LinuxからmacOS向けに型検査する

`scripts/check-macos.sh`は、`aarch64-apple-darwin`向けに`cargo check`をリンクせずに動かす。macOSのクレートの`imp`（本物の実装）は、Linuxではふつうコンパイルされない。そのため、これで型と束縛の誤りを見つける。

- `-Zbuild-std=std,panic_abort`で標準ライブラリをターゲット向けにビルドする。そのため`RUSTC_BOOTSTRAP=1`を設定し、ツールチェーンに標準ライブラリのソースが要る
- objc2の例外の補助など、ターゲット向けにCをコンパイルするビルドスクリプトがあるので、`clang`があれば`CC_aarch64_apple_darwin`に使う
- `VSA_CARGO_CMD=clippy`で、同じ形でclippyを動かす

型検査が通っても、macOSでの動きは確かめられない。Swiftのアプリは、Linuxではビルドもできない。

## Macで確かめること

実機で確かめる手順は[MAC-TESTPLAN.md](../MAC-TESTPLAN.md)にある。実機で動かさないと決着がつかない点は[LOG.md](../../LOG.md)の「未確認のこと」にある。数値の多くは推測で、実機で直す見込みがある。たとえば、判定から実行までの比較のしきい値（`CHANGED_LUMA` 4.0）、ASCIIに切り替えたあとの30ミリ秒、戻す前の150ミリ秒、アプリが反応するまでの1.5秒、1秒に4枚の取得である。
