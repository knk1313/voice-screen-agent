# コマンドと座標

[設計の入口](../DESIGN.md)に戻る。

プランナーが書くコマンドの文法、座標の扱い、モデルを呼ばない即時コマンドを書く。解析は`vsa-grammar`、型と正規の1行は`vsa-types`にある。

Freefallの対応箇所：`src/freefall/commands.py`、`act/keys.py`、`instant.py`と、それらのテストが期待する動作。

## 文法の要約

1行に1コマンドを書く。座標はスクリーンショットのピクセルである。

```text
move X Y            click X Y [left|right|middle] [xN]     double X Y
drag X1 Y1 X2 Y2    scroll X Y DX DY                        type "text"
press KEY[+KEY]     hold MOD | release MOD | release all    wait N [ms|s] (0..=10000 ms)
hold mouse [left|right|middle] | release mouse            (MOD: cmd shift option control fn)
open "App or folder" | open "https://..."
inspect X Y W H     say "text"     note "text"     done "summary"
task add "..." | task activate ID | task done ID
press #N | click #N    type #N "text"    focus #N           (elements)
point X Y ["label"] | point #N ["label"]                    (guide)
circle X Y R    arrow X1 Y1 X2 Y2    highlight X Y W H    clear   (an `ink ` prefix is accepted)
```

`#N`は、そのターンの要素の表（[要素の表](macos.md#要素の表と要素の操作)）の番号を指す。`point`とインクは`Guide`の表示用である。

## モデルの書き方に寛容にする

モデルは文法から少しずれた形で書くことが多い。そのため次の形も受け付ける。

- 行頭の箇条書きの記号、番号、バッククォート
- コードフェンス。開閉で切り替え、言語名の行は無視する
- 数の間のカンマ、`click(10, 20)`の形、スマートクォート
- 動詞の別名（`doubleclick`、`rightclick`、`hover`、`key`、`hotkey`、`sleep`、`finish`、`write`）。`rightclick X Y`は右クリックになる

知らない動詞で始まる行は地の文として無視し、`prose()`に残す。動詞で始まる大文字の文でも、数も引用符の文字列もなければ地の文とみなす（「Type the query into...」「Move the mouse to the left」）。エラーにはしない。

コマンドらしく始まって不正な行は`Rejected`にし、モデルが直せる理由を付けてフィードバックに返す。理由の例は、範囲外の座標、知らないキー、引数の不足、閉じていない引用符、長すぎるテキスト、知らない要素の番号、無効な要素、このターンに要素の表がない、完結したコマンドのあとの余分な語である。

## 引用符、制御文字、上限

- `type`、`open`、`done`は、テキストを二重引用符で囲む。`say`と`note`は囲まなくてよい
- `type`の`\n`はReturnを押し、`\t`はTabを押す（[入力の組み立て](capture-and-input.md#入力の組み立て)）
- `type`、`say`、`note`、`done`、`task add`では、`\n`、`\r`、`\t`（とU+2028、U+2029）以外の制御文字を断る。書式の文字は通し、表示する側がエスケープする
- 上限は次のとおり

| 項目 | 上限 |
| --- | --- |
| `type`のテキスト | 2000文字 |
| ラベル | 40文字 |
| `open`のアプリ名・フォルダ名 | 表示できる60文字 |
| `open`のURL | 2048文字 |
| クリックの回数 | 1〜3 |
| 要素の番号 | 1〜9999 |
| `wait` | 0〜10000ミリ秒（上限。画面が落ち着けば早く返る） |

`hold`は修飾キーと`mouse`だけを受け付ける。ほかのキーは理由を付けて断る。キーを押したままにして、安全のルールをすり抜けられないようにするためである。

## URL

`vsa_types::url`に2つの判定がある。`looks_like_url`はスキームとコロンがあるかを見る。`check_web_url`は、httpかhttpsであること、ホストがあること、2048文字以内であること、空白・制御文字・見えない文字がないことを確かめる。

- 文法は、この規則を通る`open "https://..."`だけを受け付け、ほかのスキームは断る
- `MacOpener`は、URLを`OpenTarget::Url`にして`/usr/bin/open <url>`を動かす。前面に出さないときは`-g`を付ける。引数は1つで、シェルを通さず、`-`で始めない。ドライランでは確かめるだけにする
- ブレインは、`done`のときにURLの名前のアプリが前面にあることを期待しない
- プロンプトは、Webアプリに操作用の直接のURLがあればそれを使うよう勧める。例はGoogleカレンダーの`render?action=TEMPLATE`である。複数の手順のWeb作業では、長い`wait`より次のスクリーンショットを見るよう勧める
- `wait N`は、画面が落ち着く（600ミリ秒以上変わらず、変化なしの取得が2回続く）まで待つ。N以上は待たない。変化を見ないまま早く返ったら、返答の残りは（`say`、`note`、`done`を除いて）実行しない（[ターンのループ](turn-loop.md)）。ライブでの実行だけで、ドライランは待たない。`open`のあとは自動で最大2秒、画面が落ち着くのを待つので、モデルは`wait`を書かなくてよい。コマンドの記録には`wait_requested_ms`と`wait_actual_ms`（`wait`）、`settle_ms`（`open`）を残す

## 正規の1行

`ParsedCommand.line`は、いつも`command.to_string()`である。`source`は、モデルが書いた元の行を整えたものが`line`と違うときだけ`Some`になる。ログ、フィードバック、確認の質問は`line`を使う。

`parse/mod.rs`が振り分け、命令の系統ごとに`pointer`、`keys`、`strings`、`guide`のモジュールに分ける。キーの名前は`keys::normalize_key`が別名（`enter`、`esc`、`command`、`ctrl`、`alt`、`opt`、`backspace`、`⌘`など）を正規の名前にそろえる。`parse_combo`は修飾キーを先に、書かれた順で返す。

## 座標の変換

### 2つの座標の書き方

プランナーが座標を書く方式（`CoordinateSpace`）は2つある。

- `Pixels`：スクリーンショットのピクセル。原点は左上
- `Norm1000`：スクリーンショットにかぶせた0〜1000の格子。Geminiの系統のモデルはこの方式で位置を指す

既定はモデルの系統で決まる（`Provider::coordinate_space`）。`--coords`か`BrainConfig.coordinate_space`で上書きできる。

`Norm1000`では、数をまず0〜1000の範囲で確かめ、それからフレームのピクセルに変える。変換は`int(v/1000*size)`で、`size-1`を上限にする。長さは最低1にする。円の半径は、幅と高さの平均で縮尺する。`scroll`の`DX DY`は量なので変換しない。`line`はピクセルの形、`source`はモデルが書いた形である。

### ピクセルとグローバルなポイント

モデルが見るのは、長辺を最大1008pxに縮めたスクリーンショットである。OSの入力は、メインディスプレイの左上を原点とするグローバルなポイントを使う。`Mapping`が、1つのフレームについてこの2つを相互に変換する。

- `Mapping::for_frame(&frame)`は、フレームのディスプレイの位置と大きさ（ポイント）から作る。ディスプレイの情報がないフレームは1:1にする
- Retinaはポイントで扱い、バッキングピクセルは使わない
- `to_global`は、ピクセルの中心にあたるポイントを返す。範囲外はフレームの中に丸める
- `to_shot`は、ポイントがこのフレームの外なら`None`を返す
- 座標を持つコマンドは、`Mapping`がないと実行できない（`PlanError`）

コマンドを判定したフレームと実行するフレームの大きさやディスプレイが違えば、その返答の残りを捨てる（[ターンのループ](turn-loop.md)）。

## 即時コマンド

短い指示（「Safariを開いて」「下にスクロール」「もう少し」など）は、モデルを呼ばずに1つのフレームでゲートと実行先に回す。`Brain::run_request`が即時コマンドかを調べ、違えば通常の実行にする。照合の規則はFreefallと同じにし、日本語の形を足した。

- 作業らしい語を含む文は即時コマンドにしない
- `again`と`a little more`は、スクロールから15秒以内だけ前のスクロールを繰り返す
- スクロールの1段は120px、既定は3段、上限は30段。次の指示の「もっと」「もう少し」も繰り返せるのは、直前の指示が即時コマンドのスクロールだったときだけである。モデルが動かしたあとの「もう一度」は、モデルへの返事のことが多い
- 日本語（`instant/ja.rs`）は、文のすべてが決まった形のときだけ一致する。画面のボタンを指すことがある「保存して」「送信して」「戻って」は入れない。1つのキーは「Deleteキーを押して」のように「キー」と言ったときに受け、例外はEnter、Esc、スペースだけである
- 開くものの名前は`vsa_types::apps`の表で引く（「クローム」→`Google Chrome`、「ユーチューブ」→URL。同じ名前のアプリがあれば、アプリを先に使う）。「カレンダー」のように、指すものが人によって分かれる名前は入れない。「設定」「メッセージ」のように、画面の中のものも指す名前は、「設定アプリ」と言ったときだけ即時に開く。`open "Chrome"`も、書かれた名前のアプリがなければこの表で引く
- 開くアプリが入っていなければ、モデルに任せる

「Chromeを開いて、東京の天気を調べて」のように、最初に開くアプリかフォルダがはっきりしている指示では、計画を待たずに先に開く（`brain::head_start`）。`open`だけのターンが1つ減る。すでに最前面なら開き直さない。前面に出さないBackgroundでは行わない。サイトは先に開かない。モデルが検索結果のURLを直接開けるので、使わないタブが残るためである。
