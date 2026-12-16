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

`RunSummary::from_events`は、ログの行から1回の実行を組み立て直す。文字列の直書きではなく`kinds`の名前で読む。`vsa replay [DIR]`は、フォルダの中のいちばん新しいログを、これで要約して出す。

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
