# voice-screen-agent

[English](README.en.md)

Macの画面を見て、本物のマウスとキーボードを動かすエージェント。メニューバーのアイコンから指示を打つと、モデル（既定は Claude Haiku）が画面を見てコマンドを1行ずつ書き、安全ゲートを通った行からすぐ実行する。Esc を1回押すと止まる。

[Freefall](https://github.com/walidboulanouar/freefall)（MIT）の動作を独立して実装し直したもの（[NOTICE](NOTICE)）。設計は [docs/DESIGN.md](docs/DESIGN.md)。

## 構成

| 部分 | 場所 | 内容 |
| --- | --- | --- |
| エージェント本体（Rust） | `crates/` | 画面の取得、モデル、安全ゲート、入力。コマンド `vsa` |
| ローカルAPI（Rust） | `vsa serve` | 同じMacの中から指示を受けるHTTPのAPI（[docs/API.md](docs/API.md)） |
| メニューバーのアプリ（Swift） | `Sources/` | `vsa serve` を子プロセスとして動かし、APIで指示を送る（[docs/APP.md](docs/APP.md)） |

## 必要なもの

- macOS 14以降
- Xcodeのコマンドラインツール（Swift 6）
- Rust（1.90以降）

## 使い方

```sh
scripts/build-app.sh
open "build/Voice Screen Agent.app"
```

1. メニューバーのアイコンを押し、「設定…」を開く
2. 「モデル」でAPIキーを保存する（キーチェーンに入る）
3. 「許可」で画面収録・アクセシビリティ・入力監視を許可し、アプリを開き直す
4. 操作したいアプリを前面にしてアイコンを押し、指示を打って Return を押す

止めるときは、Esc を1回押すか、パネルの「停止」を押す。

別のアプリ（音声入力など）からは、ローカルAPIで指示を送れる。コマンド `vsa` だけで使う方法は、次の「ビルドと実行」から後にある。

## 現在の状態

Mac で確かめる手順は [docs/MAC-TESTPLAN.md](docs/MAC-TESTPLAN.md) にある。

- Rust のロジックは、Linux 上で単体テストと、保存した画面を再生するテストを通している
- フェーズ1は実機の Mac で動いた。画面の取得、入力タップ、Claude Haiku による TextEdit でのクリックと入力、`done` の確認
- フェーズ2（自律モード `auto`、drive モードでの要素の一覧、`open "https://..."`、Esc 1回での停止）は、型検査と単体テストだけ。実機では未確認
- ローカルAPIは Linux でテスト済み。メニューバーのアプリは、Swift のビルドとテスト、実機での動作が未確認

## ビルドと実行

macOS 14 以降と、Rust のツールチェーン(1.90 以降)が必要です。

```sh
cargo build --release
./target/release/vsa doctor
```

バイナリには `Info.plist`(バンドル識別子とマイクの使用目的の文)を埋め込んでいます。そのため、ターミナルから起動しなくても、macOS がマイクの許可を求められます。

### 最初のドライラン(API キーも権限も不要)

```sh
vsa run --provider fake:demo --text "search for Jev" --frames a.png b.png
```

`fake:demo` は台本どおりに動くプランナーです。`--frames` は保存したスクリーンショットを再生します(PNG か JPEG なら何でもよく、1280x800 が理想です)。オフラインでも、どの OS でも動きます。出力には、各コマンド、安全ゲートの判定、そして実行したら送るはずの入力イベントが出ます。次は Linux での実際の出力です。時間の表と最後の2行は省いています。

```
[  0.000] vsa 0.1.0 | mode drive, dry run (nothing reaches the OS; add --live to act), autonomy auto
[  0.000] planner fake:demo | decider local
[  0.000] kill switch off in this dry run (there is no input tap on this system; nothing is posted)
[  0.068] capture: replay, 1280x800 pt @1x
[  0.068] task: search for Jev
[  0.458] state: thinking (turn 1)
[  0.458] turn 1 (frame #1)
[  0.459] state: working (turn 1)
[  0.459] say: This is a dry run. I plan every click and key, and post nothing.
[  0.463] > move 640 360  [allow] ok, simulated
[  0.463]     would post: mouse_move(640.5,360.5)
[  0.463] > click 640 360 left  [allow] ok, simulated
[  0.463]     would post: mouse_move(640.5,360.5)
[  0.463]     would post: mouse_down(640.5,360.5) left
[  0.463]     would post: mouse_up(640.5,360.5) left
[  0.481] > type "hello from the demo"  [allow] ok, simulated
[  0.481]     would post: unicode("hello from the demo")
[  0.481] > done "dry run finished, nothing was sent to your apps"  [allow] ok
[  0.481] state: done (done: dry run finished, nothing was sent to your apps)
[  0.481] result: done after 1 turn(s), 5 command(s): dry run finished, nothing was sent to your apps
```

すべての行が `[allow]` です。既定の自律モード `auto`(次の章)では、確認を求めず、コマンドの危険度もモデルに尋ねません。`--autonomy ask` を付けると、慎重なモードの動きを見られます。このときクリックの行は `[confirm] ... would ask user` になります。オフラインの判定モデル `local` は画面を見られず、クリックの危険度を誰も判断できないためです。

`vsa run` に `--save-frames DIR` を付けると、プランナーが見られたフレームをすべて JPEG ファイルとして残せます(自分だけが読める権限で保存します)。モデルに何を見せたかを確かめるときに使います。

ほかのツールは次のとおりです。

- `vsa parse`: 標準入力のコマンド行をイベントに変換します。
- `vsa capture --seconds 10`: キャプチャの統計を出します。`--save frames/` を付けると、残したフレームを JPEG として保存するので、モデルに見えているものを確認できます。
- `vsa replay`: 直近の実行の結果と時間の表を出します。`--log-dir` を使った場合は、そのフォルダを渡してください。
- `vsa serve --provider fake:demo --frames a.png b.png`: ローカルAPI（[docs/API.md](docs/API.md)）を動かします（`--live` がなければドライラン）。

## 自律モード、上限、停止キー

結論として、既定ではエージェントが自分で判断して素早く動きます。`--autonomy ask` を付けると、確かめて尋ねてから動きます。

`--autonomy auto` が既定です。`[y/N]` の確認を出さず、コマンドごとの危険度もモデルに尋ねません。そのため、各行は書かれた瞬間に実行されます。

それでも、次のことは常に守ります。

- 危険なシェルのコマンド(`sudo`、`rm -r`、ダウンロードをシェルに渡すものなど)は入力しません。
- エージェントを動かしているターミナルやアプリには、入力を送りません。入力が届く先のアプリを判別できないときも、送りません。
- cmd+delete の仲間と、Return を押すことになるテキストの前では、「pausing 3.0 s before ...」と表示して待ちます。送信や削除になりうるためです。この間に止めれば、そのコマンドは実行されません。待つ秒数は `--auto-pause SECONDS` で変えられ、0 にすると待ちません。
- drive モードでは、あなたがマウスやキーボードを動かした時点で、あなたの操作が優先されます。エージェントは今の作業をやめ、あなたが手を離すまで待ちます。
- 停止キーと Ctrl-C は、いつもどおり使えます。

平たく言うと、`auto` のエージェントは、前面のアプリで普通の利用者ができる操作を何でも行えます。メッセージの送信も含みます。他の人に任せてよい作業だけを頼み、動きを見ていてください。

`--autonomy ask` は、フェーズ1の慎重なモードです。クリックとキー入力は、新しいスクリーンショットをもとに判定モデルが危険度を判断します。判定したときと画面が同じように見える間だけ実行し、危険なものはターミナルで `[y/N]` と尋ねます。詳しくは「モードと `--live`」にあります。

そのほかのオプションは次のとおりです。

- `--max-turns N`(既定 30)と `--max-seconds S`(既定 300)は、1つの作業の上限です。
- `--stop-key esc-twice`(既定。1秒以内に Esc を2回)か `esc`(Esc 1回)で、止めるキーを選びます。

Web のページについても書いておきます。エージェントは `open "https://..."` で Web のアドレスを直接開けます(http と https だけです)。たとえば Google カレンダーの予定作成の画面を、題名と時刻を入れた状態で開きます。予定は、エージェントが保存のボタンを押すまで保存されません。drive モードでは、前面のアプリのコントロールが番号付きの一覧としてモデルに渡ります。ブラウザのページのリンク、ボタン、入力欄も含みます。モデルはそれを `click #N` と書き、本物のポインターでクリックします。

## モデルは文字列1つで選ぶ

```sh
vsa run --provider anthropic:claude-haiku-5-5 --text "..."   # the default
vsa run --provider openai:gpt-5-mini --text "..."
vsa run --provider openrouter:google/gemini-2.5-flash --text "..."
vsa run --provider ollama:qwen3-vl:8b --text "..."            # local, no key
vsa run --provider ollama:qwen3-vl:8b --base-url ollama=http://gpu-box:11434/v1 --text "..."
```

- 判定モデル(危険度、「終わったか」、「自分への指示か」を判断するモデル)は、`--decider` を渡さない限り、プランナーに合わせて決まります(`structured:<planner>`)。キーがないときは、オフラインのキーワード判定 `local` に切り替わり、その旨が表示されます。判定モデルは、画像を受け取れるモデルでなければなりません。クリックやキー入力の危険度を調べるときに、スクリーンショットを送るからです。`structured:` の先のモデルが画像を実際に見ているかどうかは、`vsa` にはわかりません(画像を見られないとわかっているのは `local` だけです)。
- `--key-env VENDOR=ENV` は、別の環境変数からキーを読みます。`--base-url VENDOR=URL` は、そのベンダーを別のエンドポイントに向けます(`openai-compatible:<model>` には必須です)。
- `--coords pixels|norm1000` は、プランナーが座標を書く方式を上書きします。
- 音声は、`--voice --stt openai:gpt-4o-mini-transcribe` で使います。ローカルの whisper を使う場合は `--stt "command:whisper-cli -m model.bin -nt -f"` です。

## モードと `--live`

結論として、OS に実際に届く操作を許すスイッチは `--live` だけです。モードは、エージェントの働き方を決めます。

| モード | できること |
| --- | --- |
| `drive`(既定) | 本物のポインターを動かし、本物のキーボードに入力します。 |
| `background` | 1つのアプリの中だけで、アクセシビリティ経由で作業します。ポインターは動きません。対象は `--target-app NAME` で指定します。指定しない場合は、3秒のカウントダウン中に前面へ出したアプリが対象です(`vsa` を実行しているターミナルは対象にしません)。画面座標のクリックは、そのアプリが前面にあるときだけ実行します(スクリーンショットに前面のアプリが映ります)。それ以外では、モデルはアプリのコントロールを使います(`press #N`)。 |
| `guide` | 指し示す・描くだけです(`--overlay`)。操作はしません。 |

**`--live` がないと、どのモードもそのモードのドライランになります。** 計画を立て、安全ゲートに問い合わせ、送るはずの入力を表示するだけです。live の実行では、次のことが起きます。判定と確認についての項目は、`--autonomy ask` のときの動きです。

- 標準入力と標準出力が実際のターミナルであることが必要です。足りない権限をまとめて一度に求め、`yes` と入力するよう求めます。
- drive モードでは、対象のアプリを前面に出すよう、3秒待ちます。`vsa` を実行しているターミナルが前面にあるとき、または判別できないときは、開始を拒否します(`--allow-terminal-focus` で上書きできます)。ターミナルは、プロセスとバンドル識別子で見分けるため、翻訳された名前(`ターミナル`)にはだまされません。
- `vsa` を実行しているターミナルには、入力を送りません。すべてのコマンドを、届く先のアプリに照らして調べ、その先が別のターミナルなら先に確認を求めます。対象は、入力するテキスト、クリック、そして矢印・Tab・Escape・いくつかの安全なショートカットを除くすべてのキー入力です。`press c` や `press control+m` は、Return と同じようにシェルに届きます。中クリックや「ペースト」メニューも、貼り付けになります。どのアプリに入力が届くか判別できないときは、そのコマンドを拒否します。ターミナルを内蔵したアプリ(VS Code、JetBrains の IDE、Zed)はターミナル扱いにしません。扱うと、エディタでキーを打つたびに確認が出てしまうからです。
- クリックやキー入力は、同じ返答の中で前のコマンドが効いたあとのスクリーンショットで判定します。そして、判定したときと画面が同じように見える間だけ実行します。その間に画面が変わった場合は、新しい画面で判定し直します(最大2回)。それでも変わるときは、その返答の残りごと捨てます。`open` のあとで返答を打ち切るので、次のコマンドは、開いたアプリを見た状態で判定されます。
- 危険な操作の前に、ターミナルで `[y/N]` と尋ねます(60秒、既定は no)。質問の前と直後に、たまっていた入力を捨てます。質問が開いている間にエージェントが入力した場合、その答えは無視します。drive モードでは、yes のあとに `vsa` が元のアプリを前面に戻します。戻せないときは、そのコマンドを実行しません。承認したクリックやキー入力は、判定したときと画面(クリックの場合はその対象のまわり)が同じように見えれば、すぐ実行します。尋ねている間に画面が変わった場合は、そのコマンドと返答の残りを飛ばします。モデルが同じコマンドをもう一度書けば、また尋ねます。
- キルスイッチなしでは開始しません。キルスイッチが働かない間(Secure Input)は、何も送りません。

`--live` は、`guide` と一緒には使えません。`--frames` とも使えません(保存した画像で本物の入力を動かしてはいけないためです)。ターミナルがないときと、テスト用の判定モデル(`--decider fake`)のときも拒否します。台本どおりのプランナーや音声認識(`fake:` と、隠しオプションの `--fake-reply`)も、`--allow-fake-live` を付けない限り拒否します。これは、入力の経路を意図してテストするためのものです。`--autonomy ask` で、判定モデルが画面を見られないとき(オフラインの `local`。指定の書き方は問いません)、live の実行はそのことを知らせます。危険度の確認はキーワードだけになり、クリック、ドラッグ、要素の press、矢印・Tab・Escape・いくつかの安全なショートカット以外のすべてのキー入力は、毎回確認を求めます。

## キルスイッチ

結論として、**Esc を1秒以内に2回**押すと、すべてを止められます。`--stop-key esc` のときは、Esc 1回で止まります。

- Esc は、受信専用の入力タップ(Input Monitoring の権限)で検知します。live の実行は、これがないと始まらず、タップが止まると実行も止まります。
- パスワード欄や、ターミナルの Secure Keyboard Entry にフォーカスがあるときは、macOS がタップからキーを隠します。そのときは `vsa` が知らせ、解除されるまで入力を送りません。ターミナルでの Ctrl-C は、そのまま使えます。
- **Ctrl-C、SIGTERM、SIGHUP** は、実行を止め、押さえているキーとボタンを離すまで2秒待ちます。2秒たつか、Ctrl-C を2回押すと、`vsa` 自身が離して終了します。**SIGQUIT と Ctrl-Z** は、実行を止めてすぐに離し、そのあと終了または一時停止します。パニックでも離します。ただし、SIGKILL で強制終了したときや、システムコードの中でのクラッシュでは、離せません。
- 終了コードは、0 が完了、2 が質問した(または未検証)、3 が停止、1 がエラー・ターン切れ・時間切れです。

## マシンの外に出るもの

- プランナーと判定モデルには、スクリーンショット(JPEG、長辺 1280 px)、タスク、最近の文字起こし、メモ、これまでのコマンドを送ります。コントロールの名前と値も送ります。drive モードでは前面のアプリのもの(ブラウザのページのリンクや入力欄の文字を含みます)、background モードでは対象アプリのものです。パスワード欄は送りません。危険度の質問にスクリーンショットを付けるのは、画面で判定するコマンドだけです。
- 音声認識には、発話ごとの録音した音声を送ります。
- `ollama:`、`lmstudio:`、`command:` の音声モデルを使う場合は、何もマシンの外に出ません。
- API キーは、リクエストを送るときに環境変数から読みます。表示もログ出力もしません。
- **実行ログ**(JSON Lines)には、エージェントが読んだものと入力したものが残ります。欄に入力したテキストも含みます。ログは、自分だけが読めるフォルダに書きます。macOS では `~/Library/Logs/vsa`、それ以外では `$XDG_STATE_HOME/vsa` または `~/.local/state/vsa` です。`--log-dir DIR` でも指定できます。同期フォルダや共有フォルダには置かず、使い終わったら削除してください。

## 権限

結論として、権限は `vsa` を実行しているターミナルアプリに与えます(システム設定 > プライバシーとセキュリティ)。与えたあとは、ターミナルを開き直してください。

| 権限 | 使う場面 |
| --- | --- |
| Screen & System Audio Recording | スクリーンショット |
| Accessibility | 入力の送信(live)、前面にあるアプリのコントロールを読むこと |
| Input Monitoring | キルスイッチ(Esc 2回か Esc 1回、live の実行) |
| Microphone | `--voice` |

`vsa doctor` は、足りないものと直し方を表示します。`vsa doctor --request` は、各権限を macOS に求めるので、ターミナルが各一覧に現れます(マイクの確認には、答えを最大60秒待ちます)。最初の live の実行でも、足りない権限をまとめて求めます。ドライランでは、Input Monitoring は求めません。

## 検証スクリプト

```sh
scripts/verify.sh        # fmt check, clippy -D warnings, all tests, macOS type-check and clippy
scripts/check-macos.sh   # type-check for aarch64-apple-darwin from another OS (no linking)
```

このプロジェクト自身のコードには、ライセンスをまだ決めていません。Freefall の帰属表示は [NOTICE](NOTICE) にあります。

このリポジトリは `knk1313` が管理しています。
