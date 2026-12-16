# 第7回レビュー：速度の変更（T1〜T6）

対象は`git diff daef345..HEAD -- crates docs`（ブランチ`feat/menubar-autonomy`）。コードは読むだけで、変えていない。`cargo test`を`vsa-safety`、`vsa-models`、`vsa-brain`、`vsa-macos-ax`、`vsa-capture`、`vsa-cli`で走らせ、すべて通った。`vsa replay`を実行ログ3件に当てた。Macでの実行はしていない。

## 判定

1. Macでの試験に出してよいか：yes with fixes
2. C1とH1〜H3を直すまでは、ライブのDriveで試さない
3. 件数：Critical 1、High 3、Medium 5、Low 4

## 指摘

### Critical

#### C1. `open`のあとに、焦点も届き先も確かめずに`type`と`press`を続ける

- 場所：`crates/brain/src/chain.rs:24-37`、`crates/brain/src/dispatch.rs:672`、`crates/brain/src/prompt.rs:51`
- 問題：以前は、ライブのDriveで`open`が成功したら返答の残りを捨てていた。開いたアプリが前面に出る前の入力が、それまでの最前面のアプリに届くためである。今は`type`、`press`（`press return`を含む）を続けて実行し、プロンプトも「type into the focused field, press return」を勧める。落ち着きの待ち（`run.rs:244`）は、最初の変化が2秒内に来なくても、2秒で打ち切って続ける。起動の遅いアプリ、ログイン画面、ダイアログ、別のウィンドウ、URLで開いたページの入力欄（作成欄に焦点がある場合など）に、見ていない画面のまま文字とReturnが届く。`Auto`では`press return`に一時停止がない。
- 直し方：`open`のあと、キー入力を続ける条件を足す。
  - 落ち着きの待ちで最初の変化を見た（時間切れでない）
  - `sh.receiver`が開いた名前のアプリと一致する。URLのときは既知のブラウザーである
  - 改行を含む`type`と`press return`/`enter`は、焦点の分類が検索欄かアドレスバーのときだけ続ける

  どれかが欠けたら`needs_look`にする。テストに、変化がないまま2秒たつ場合と、届き先が違う場合に`type`を実行しないことを足す。

### High

#### H1. `type #N`の一時停止の免除が、#Nではなく、それまでの焦点で決まる

- 場所：`crates/brain/src/dispatch.rs:433`、`crates/safety/src/gate.rs:143-149`
- 問題：`typed_text()`は`TypeElement`も返す。焦点は確定の前に読むが、`TypeElement`の実行は#Nをクリックしてから打つ（`crates/macos-ax/src/drive.rs:192`、`296`）。それまでの焦点が検索欄だと、#Nがメッセージの欄でも3秒の一時停止を省く。
- 直し方：`pause_is_needless`を`Command::Type`だけに限る。gateのテストに、検索欄に焦点があるときの`type #N "x\n"`は一時停止を残すことを足す。

#### H2. 直前のクリックの直後に焦点を読み、古い焦点で免除する

- 場所：`crates/brain/src/dispatch.rs:433`
- 問題：`Auto`では、`click X Y`の直後に`type "x\n"`を確定する。ログでは、クリックから次の行まで数ミリ秒から250ミリ秒である。クリックは非同期に届くので、AXの問い合わせが先に答え、前の焦点（検索欄）を返すことがある。新しく押した欄が作成欄でも免除される。逆に、免除が働かず、短縮が出ないこともある。Macでの再現は未確認である。
- 直し方：同じ返答で、焦点を動かしうるコマンド（ポインターの押下、要素のコマンド、`open`、`press tab`）のあとは、焦点を読む前に`settle`で最後の操作のあとのフレームを待つ。待てなければ免除しない。`FocusedField`に位置を足し、直前のクリックの点を含むかも確かめる。

#### H3. `wait N`が、読み込み中の静かな画面で300ミリ秒で返る

- 場所：`crates/brain/src/dispatch.rs:1026-1028`、`crates/brain/src/run.rs:244-262`、`crates/brain/src/chain.rs:13`
- 問題：静けさは「変化ありのフレームが300ミリ秒来ない」で判定する。キャプチャは4fps（250ミリ秒ごと）なので、窓の中の取得は1回ほどである。変化の点数が1.5未満の変化（小さなスピナー、進捗バー、白いままの読み込み）は変化に数えない。そのため、ページの読み込みが終わる前に返る。同じ返答の続きの座標のクリックと`inspect`が、読み込み前の画面に向く。`Auto`はそのクリックを判定し直さない。ログ3件では、`click`のあとの`wait`、`wait`のあとの`inspect`が繰り返し出る。
- 直し方：最後の操作のあと変化を1度も見ずに早く返った`wait`は、返答の残りを捨てて新しいスクリーンショットを見させる。静けさは、変化なしの取得2回（`settle`と同じ判断）か600ミリ秒以上にする。

### Medium

#### M1. 表の使い回しが、小さな変化を隠す時間を延ばす

- 場所：`crates/macos-ax/src/table.rs:979-992`、`crates/capture/src/capturer.rs:293`
- 問題：変化の点数がしきい値未満のフレームは、前のJPEGをそのまま使う。そのため`picture_key`は同じになり、表を最大3回（ハートビート2秒ごとで約6秒）使い回す。押した切り替えボタンの状態や、小さなバッジの変化は、スクリーンショットにも表にも出なくなる。以前は、新しいフレームのたびに表を読み直し、AXの名前と値で見えていた。結果が見えないと、モデルは同じ操作を繰り返しやすい（[引き継ぎ](../design/handover.md)の二重投稿と同じ形）。
- 直し方：表を読んだあとに状態を変えるコマンドを実行していたら、使い回さない（`read_seen`に最後の操作の時刻か世代を渡す）。`docs/design/macos.md:104`の「ページの中だけが変わる場合は絵が変わるので、読み直す」は、しきい値未満の変化では成り立たない。同じ変更で直す。

#### M2. すでに前面にあるアプリの`open`が、毎回2秒待つ

- 場所：`crates/brain/src/dispatch.rs:606`、`crates/brain/src/run.rs:256-262`
- 問題：`await_first`は、最初の変化を最大2秒待つ。画面が変わらない`open`（すでに前面のアプリ）は、2秒まるごと待つ。以前は返答を捨てたあと、ターンの終わりの`settle`（変化なしの確認2回、約0.5秒）で進んでいた。ログ1件目には`open`が3回ある。
- 直し方：最初の変化を待つ上限を`app_response_timeout`の中の短い値（例：変化なしの確認2回）にする。届き先がすでにそのアプリなら、`await_first`を外す。

#### M3. 焦点の読み取りが、非同期のタスクの上で止まる

- 場所：`crates/brain/src/dispatch.rs:433`、`crates/macos-ax/src/drive.rs:105`
- 問題：`sh.focus`は、AXのプロセス間呼び出しを2回、その場で同期に行う。応答しないアプリでは、メッセージの時間切れ（`imp.rs:50`、1秒）まで止まる。その間、停止と割り込みの`select`は回らない。前面のアプリが変わったときは、フルツリーの要求（属性の書き込み）も走る。
- 直し方：`spawn_blocking`で読み、150ミリ秒ほどで打ち切る。打ち切ったら`None`（不明）にする。

#### M4. 分類が部分一致で、検索でない欄を検索欄とみなす

- 場所：`crates/safety/src/focus.rs:21`、`49-50`、`59-68`
- 問題：「search」の部分一致なので、「research」などの名前や、`AXIdentifier`の内部名にも当たる。Return で送信するページの欄が、名前に「search」を含むだけで免除される。
- 直し方：単語の境界で比べる。名前の一致は`AXSearchField`（ロールかサブロール）か、既知のブラウザーのアドレスバーに限る。識別子は分類に使わない。

#### M5. `obs`（`observation_ms`）が観測の時間を測っていない

- 場所：`crates/brain/src/summary.rs:126-130`
- 問題：ターンごとの`request_t - frame_t`は、フレームの古さと、割り込みのあとの待ちを含む。実行ログ3件に`vsa replay`を当てると、`obs`は6.9秒、7.3秒、7.4秒になる。速度の資料の実測（1.4秒、1.7秒、1.8秒）と合わない。T2の効果をこの列で判断すると誤る。
- 直し方：ターンの始まりからリクエストまでを`turn`に記録して合計する。または`timing`の`obs`の時計を使う。`docs/design/logging-and-verification.md`の説明も直す。

### Low

#### L1. `http2`はmacOSでは効かない

- 場所：`Cargo.toml:38`、`crates/models/Cargo.toml:27`、`docs/design/models-and-voice.md:45`
- 問題：reqwest 0.12.28は、native-tlsでALPNを`native-tls-alpn`の機能があるときだけ要求する（`async_impl/client.rs:531`）。macOSはnative-tlsだけなので、常にHTTP/1.1になる。文書の「サーバーがHTTP/2を示せばHTTP/2」は、macOSでは誤りである。
- 直し方：macOSの依存に`native-tls-alpn`を足す。足さないなら、文書をHTTP/1.1のkeep-aliveに直す。

#### L2. 最初の実行のウォームアップが、本番のリクエストと競う

- 場所：`crates/brain/src/brain.rs:745`、`crates/models/src/http.rs`（`warm_up`）
- 問題：最初のターンの観測は、ログ1件目で116ミリ秒、ほかは740ミリ秒と1030ミリ秒である。短いときは、HEADのTLSが終わる前にPOSTが別の接続を開く。HTTP/1.1なので、開きかけの接続は共有されず、短縮がない。HEADにキーと本文はなく、送るものに問題はない。
- 直し方：最初のリクエストが、進行中のウォームアップを最大300ミリ秒待つ。または`vsa serve`の起動時に1回開く。

#### L3. OpenAI系では使用量が届かない

- 場所：`crates/models/src/openai_compat.rs:107`
- 問題：ストリームで`usage`を返させる`stream_options: {"include_usage": true}`を送っていない。`in`、`cr`、`out`は常に`-`になる。
- 直し方：対応する接続先（OpenAI、OpenRouter）で`stream_options`を付ける。

#### L4. 免除される行でも、一瞬「確認」の状態を出す

- 場所：`crates/brain/src/dispatch.rs`（`finalize`の`prompting`）
- 問題：`prompting`は、免除を決める前の判定（`Confirm`）で計算する。そのため、メニューバーに`Paused`と「confirm:」が出てから消える。
- 直し方：gateの`finalize`のあとの判定で状態を出す。

## 短縮の見込み

| 変更 | 見込み | 根拠 |
| --- | --- | --- |
| プロンプトキャッシュ | 効く（小さい） | 既定のHaiku 5.5の最小は512トークン（[公式](https://platform.claude.com/docs/en/build-with-claude/prompt-caching)）。システムプロンプトは約1,300トークン。判定モデルの分は最小に届かない |
| 本文を読み切る | 効く | macOSはHTTP/1.1なので、接続の使い回しに要る。返答を途中で捨てたターン（C1の打ち切り、失敗）では、今も接続を閉じる |
| ウォームアップ | 2回目以降の最初のターンだけ | L2 |
| `http2` | 効かない | L1 |
| 要素の表を40件に | 効く | ログの1ターンの要素は75〜111件 |
| 画像を1120pxに | 効く | 画像のトークンが約25%減る |
| 表の使い回し | ほぼ効かない | 同じJPEGはしきい値未満の変化のときだけで、M1の危険な場面と重なる |
| `wait`の早い返り | 差し引きで未確認 | ログの`wait`は3.0秒、0.8秒、5.5秒。早すぎる返りは、余分なターン（最初の応答まで1.4〜2.4秒）を生む（H3） |
| `open`のあとの続き | 効く | 1回の`open`で1ターン減る。ただしM2で2秒を足すことがある |
| 3秒待ちの免除 | Macで未確認 | ログ3件目の6.0秒が対象。H2の競合で、効かないことも誤って効くこともある |
| `done`の確認 | 効く | 操作のない`done`のターンで、落ち着きの待ちと表の読み直しを省く。同じ主張のキャッシュは、しきい値未満の答えだけを使い回すので、安全の向きに働く |

## 文書

- `docs/design/macos.md:104`：M1のとおり誤り
- `docs/design/models-and-voice.md:45`：L1のとおり誤り
- `docs/design/logging-and-verification.md`の`observation_ms`の説明：M5のとおり、名前と中身が合わない
- 変更したMarkdownは、どれも10,000文字未満である（最大は`docs/design/macos.md`の8,423文字）

## 確かめて問題がなかったこと

- 失敗したコマンドのあと、返答の残りを捨てる。以前より安全の向きである
- 判定モデルのdoneの確認の使い回しは、確認を始めたあとの操作と、確かめたフレームのあとの変化で無効になる
- 番号は絞り込みのあとに振り、ターンの`#N`はそのターンの表を指す。表から外れた要素は、番号を持たない
- Anthropicの使用量は、`message_start`と`message_delta`の両方から読み、あとの値で上書きする
- 免除のあとでも、シェルのルール、届き先のルール、押さえている入力のルールは働く（`finalize`が免除のあとに足す）
