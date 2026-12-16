# 契約とコードの決まり

[設計の入口](../DESIGN.md)に戻る。

`vsa-types`に置く契約と、すべてのクレートで守るコードの決まりを書く。シグネチャの全体はコードにある。ここには、複数のクレートが前提にしている点だけを挙げる。

## `vsa-types`の契約

### 画面とフレーム

- `ScreenGrabber::grab_into(&mut self, max_edge, out: &mut RawImage) -> Result<(), CaptureError>`。呼び出し側が、使い回すバッファを1つ持つ
- 画像の大きさを決める規則は`geometry::fit_size`の1つだけである。長辺を`max_edge`以下にし、縦横比を保ち、拡大はしない
- `FrameFeed::last_error`は、キャプチャが今失敗しているかを返す。ブレインは、古い画面で計画しないためにこれを見る
- `Mapping`は、1つのフレームのスクリーンショットのピクセルと、グローバルなポイントを相互に変換する（[コマンドと座標](commands.md)）

### 安全

- `SafetyGate::assess`は副作用のない評価で、並行に呼んでよい
- `SafetyGate::finalize(&self, cmd, assessment, now: &Situation<'_>)`は、コマンドの順に、実行の直前に呼ぶ。`Situation`は次の3つを持つ
  - `held`：エージェントが今押さえているキーとボタン
  - `receiver`：入力が今届くアプリ（`AppRef { pid, name, bundle_id }`）
  - `keyboard`：キー入力が届くウィンドウの持ち主が、入力してはいけないプロセスのとき、そのアプリ
- `finalize`の結果が`Confirm`なら、それは「尋ねられなかった」という意味である。ライブでは決して実行しない
- `Assessment`の印
  - `unjudged`：誰も判定できなかった`Confirm`（`Assessment::unjudged(reason)`）
  - `asked`：ゲートが利用者に尋ねた（確認役を呼んだ）。答えは問わない
  - `pause`：`Auto`で、固定のルールなら尋ねていたコマンド。実行の前に待つ
- `Command::judged_on_screen()`と`Command::is_safe_press()`は、ゲートとブレインが共有する判定である。安全なキーと組み合わせの一覧は`key::{SAFE_KEYS, SAFE_COMBOS}`の1つだけにする
- `Decider::sees_screen()`は既定で`true`である。オフラインの`local`だけが`false`を返す
- `HeldState::apply(&OsEvent)`が、押さえている入力を追う唯一の規則である。実際に送ったイベントから追う

### 実行

- `InputBackend::settle(&mut self)`は、各コマンドのあとと、エラーや停止で離したあとに呼ぶ。既定は何もしない。CGEventのバックエンドは、ここで入力ソースを元に戻す
- `ExecOutcome.error: Option<ExecError>`は型のあるエラーである。`Display`がそのままモデルへのフィードバックになる。利用者が割り込んだときは`Interrupted`になる
- `impl Display for Command`が正規の1行である。`quote`、`ParsedCommand::canonical(command, index)`、`Command::is_combo(names)`もここにある
- `StopFlag::stopped().await`と`InterruptFlag::wait_set().await`は、待てるフラグである。ブレインはフラグを繰り返し読まず、待つ

### 表示と文字

- `text::{is_hidden_format, is_hidden_or_control, escape_hidden}`が、人に見せる信頼しない文字を無害にする唯一の処理である。制御文字と見えない文字を`\u{..}`の形にする。ほかに文字の一覧の写しを作らない
- `Presenter::{turn, command, refused, released, pausing}`には既定の中身があり、実装しなくてよい。`ElementSource::latest`と`FrameFeed::last_error`も同じである
- 共有の上限は`limits`にある。`MAX_LABEL_CHARS`（40）、`MAX_TABLE_ELEMENTS`（150）、`DEFAULT_TABLE_ELEMENTS`（40）、`SCROLL_PX_PER_LINE`（40）、`MAX_TYPE_CHARS`（2000）である
- `VoiceEvent`、`ModelError::Truncated`、`Autonomy`、`StopKey`、`url`のルールもここに置く

## macOSのクレートはどのOSでもビルドできる

`vsa-macos`、`vsa-macos-ax`、`vsa-overlay`は、どのOSでもコンパイルできるようにする。理由は、Linuxでテストと型検査を回すためである。

```rust
#[cfg(target_os = "macos")] mod imp;
#[cfg(not(target_os = "macos"))] mod stub;
```

両方を同じ公開APIとして再公開する。macOS以外では、コンストラクタは`Unsupported`に当たるエラーを返し、問い合わせは空か`None`を返す。macOSだけの依存は`[target.'cfg(target_os = "macos")'.dependencies]`に置く。

プラットフォームに依存しない判断は、別のモジュールに分けて単体テストする。例は、文字の整形、並べ方、上限、範囲の座標の変換、古さの比較、IMEの切り替えの判断である。AppKitやAXに触れる部分は、それを使うだけにする。

## コードの決まり

- テストの外では、`unwrap`、`expect`、`panic!`、パニックしうる添え字を使わない。エラーは値として返す。不正なコマンドやOSの呼び出しの失敗で、プロセスを落とさない
- `unsafe`はmacOSのクレートの中だけで使う。小さな関数に分け、守る前提を`// SAFETY:`のコメントに書く。AppleのAPIの束縛は、使う前にobjc2とそのフレームワークのクレートのソースで確かめる。FFIで受け取った値は、すべてnullを確かめる
- 次のものを、ログにも出力にもエラーの文にも入れない
  - APIキー
  - 入力したテキストのうち、利用者がターミナルで見る以上のもの
  - パスワード欄（secure field）の値
- 画面の文字、アクセシビリティのラベル、文字起こしは信頼しないデータである。プロンプトには、データとして引用する形でしか入れない
- テストはオフラインで動かす。ネットワーク、本物の入力、画面の取得、マイクを使わない。テストの名前は、守る動作を表す
- コメントとドキュメント文字列は日本語で、何をなぜするかを書く。コメントアウトしたコードを残さない
- 変更は`scripts/verify.sh`を通す（[ログと検査](logging-and-verification.md)）
