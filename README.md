# voice-screen-agent

[English](README.en.md)

`vsa` は、Rust で書いた macOS 向けの音声・画面エージェントです。やりたいことを文字か声で伝えると、プランナー(計画を立てるモデル)が画面を見て、1行に1つずつコマンドを書きます(`click 640 360`、`type "hello"`、`press cmd+t`)。各行は安全ゲートを通り、1行が書き終わるとすぐ実行されます。作業が終わるまで、新しいスクリーンショットが返り続けます。

これは [Freefall](https://github.com/walidboulanouar/freefall)(MIT)の動作を、独立して実装し直したものです。コマンド文法、プランナーのプロンプト、判定の質問、安全ルール、既定のしきい値は Freefall に従います。[NOTICE](NOTICE) を見てください。設計は [docs/DESIGN.md](docs/DESIGN.md) にあります。

## 現在の状態

確認できていることと、できていないことをはっきり書きます。Mac で最初にやることは [docs/MAC-TESTPLAN.md](docs/MAC-TESTPLAN.md) です。

- ロジックは Linux 上で単体テスト済みです。対象は、パーサー、イベントの計画、安全ゲート、偽のモデルを使ったプランナーのループ、キャプチャの流れ、音声のルーティング、コマンドラインの規則です。バイナリも、保存した画面を再生して Linux 上でエンドツーエンドにテストしています。
- macOS のコードは、`aarch64-apple-darwin` 向けに型検査と lint を通しています。対象は、画面キャプチャ、入力の送信、入力タップ、アクセシビリティ、オーバーレイ、マイクです。ただし、**Mac ではまだ何も実行していません**。バグが残っている前提で使ってください。最初に `vsa doctor` とドライラン(実際には何も操作せず、計画だけを見せる実行)を試してください。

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

`fake:demo` は台本どおりに動くプランナーです。`--frames` は保存したスクリーンショットを再生します(PNG か JPEG なら何でもよく、1280x800 が理想です)。そのため、オフラインでも、どの OS でも動きます。出力には、各コマンド、安全ゲートの判定、そして実行したら送るはずの入力イベントが出ます。次は Linux での実際の出力です。ただし、時間の表と、最後の2行(キャプチャの統計とログの場所)は省いています。

```
[  0.000] vsa 0.1.0 | mode drive, dry run (nothing reaches the OS; add --live to act)
[  0.000] planner fake:demo | decider local
[  0.000] kill switch off in this dry run (there is no input tap on this system; nothing is posted)
[  0.038] capture: replay, 1280x800 pt @1x
[  0.038] task: search for Jev
[  0.406] state: thinking (turn 1)
[  0.406] turn 1 (frame #1)
[  0.407] state: working (turn 1)
[  0.411] say: This is a dry run. I plan every click and key, and post nothing.
[  0.411] > move 640 360  [allow] ok, simulated
[  0.411]     would post: mouse_move(640.5,360.5)
[  0.411] > click 640 360 left  [confirm] ok, simulated, would ask user (risk 0.00)
[  0.411]     would post: mouse_move(640.5,360.5)
[  0.411]     would post: mouse_down(640.5,360.5) left
[  0.411]     would post: mouse_up(640.5,360.5) left
[  0.424] > type "hello from the demo"  [allow] ok, simulated (risk 0.00)
[  0.424]     would post: unicode("hello from the demo")
[  0.424] > done "dry run finished, nothing was sent to your apps"  [allow] ok
[  0.425] state: done (done: dry run finished, nothing was sent to your apps)
[  0.425] result: done after 1 turn(s), 5 command(s): dry run finished, nothing was sent to your apps
```

クリックの行に `would ask user` と出ているのは、オフラインの判定モデル `local` が画面を見られないためです。誰もクリックの危険度を判断できないので、実際の実行(live)では確認を求めます。

`vsa run` に `--save-frames DIR` を付けると、プランナーが見られたフレームをすべて JPEG ファイルとして残せます(自分だけが読める権限で保存します)。モデルに何を見せたかを確かめるときに使います。

そのほかのツールは次のとおりです。

- `vsa parse`: 標準入力のコマンド行をイベントに変換します。
- `vsa capture --seconds 10`: キャプチャの統計を出します。`--save frames/` を付けると、残したフレームを JPEG として保存するので、モデルに見えているものを確認できます。
- `vsa replay`: 直近の実行の結果と時間の表を出します。`--log-dir` を使った場合は、そのフォルダを渡してください。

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

**`--live` がないと、どのモードもそのモードのドライランになります。** 計画を立て、安全ゲートに問い合わせ、送るはずの入力を表示するだけです。live の実行では、次のことが起きます。

- 標準入力と標準出力が実際のターミナルであることが必要です。足りない権限をまとめて一度に求め、`yes` と入力するよう求めます。
- drive モードでは、対象のアプリを前面に出すよう、3秒待ちます。`vsa` を実行しているターミナルが前面にあるとき、または判別できないときは、開始を拒否します(`--allow-terminal-focus` で上書きできます)。ターミナルは、プロセスとバンドル識別子で見分けるため、翻訳された名前(`ターミナル`)にはだまされません。
- `vsa` を実行しているターミナルには、入力を送りません。すべてのコマンドを、届く先のアプリに照らして調べ、その先が別のターミナルなら先に確認を求めます。対象は、入力するテキスト、クリック、そして矢印・Tab・Escape・いくつかの安全なショートカットを除くすべてのキー入力です。`press c` や `press control+m` は、Return と同じようにシェルに届きます。中クリックや「ペースト」メニューも、貼り付けになります。どのアプリに入力が届くか判別できないときは、そのコマンドを拒否します。ターミナルを内蔵したアプリ(VS Code、JetBrains の IDE、Zed)はターミナル扱いにしません。扱うと、エディタでキーを打つたびに確認が出てしまうからです。
- クリックやキー入力は、同じ返答の中で前のコマンドが効いたあとのスクリーンショットで判定します。そして、判定したときと画面が同じように見える間だけ実行します。その間に画面が変わった場合は、新しい画面で判定し直します(最大2回)。それでも変わるときは、その返答の残りごと捨てます。`open` のあとで返答を打ち切るので、次のコマンドは、開いたアプリを見た状態で判定されます。
- 危険な操作の前に、ターミナルで `[y/N]` と尋ねます(60秒、既定は no)。質問の前と直後に、たまっていた入力を捨てます。質問が開いている間にエージェントが入力した場合、その答えは無視します。drive モードでは、yes のあとに `vsa` が元のアプリを前面に戻します。戻せないときは、そのコマンドを実行しません。承認したクリックやキー入力は、判定したときと画面(クリックの場合はその対象のまわり)が同じように見えれば、すぐ実行します。尋ねている間に画面が変わった場合は、そのコマンドと返答の残りを飛ばします。モデルが同じコマンドをもう一度書けば、また尋ねます。
- キルスイッチなしでは開始しません。キルスイッチが働かない間(Secure Input)は、何も送りません。

`--live` は、`guide` と一緒には使えません。`--frames` とも使えません(保存した画像で本物の入力を動かしてはいけないためです)。ターミナルがないときと、テスト用の判定モデル(`--decider fake`)のときも拒否します。台本どおりのプランナーや音声認識(`fake:` と、隠しオプションの `--fake-reply`)も、`--allow-fake-live` を付けない限り拒否します。これは、入力の経路を意図してテストするためのものです。判定モデルが画面を見られないとき(オフラインの `local`。指定の書き方は問いません)、live の実行はそのことを知らせます。危険度の確認はキーワードだけになり、クリック、ドラッグ、要素の press、矢印・Tab・Escape・いくつかの安全なショートカット以外のすべてのキー入力は、毎回確認を求めます。`--no-confirm` を付けると、何も尋ねません。モデルが判定できたコマンドは実行し、誰も判定できなかったコマンド(先ほどのクリックとキー入力、または判定モデルが落ちているときのすべて)は拒否します。

## キルスイッチ

結論として、**Esc を1秒以内に2回**押すと、すべてを止められます。

- **Esc 2回**は、受信専用の入力タップ(Input Monitoring の権限)で検知します。live の実行は、これがないと始まらず、タップが止まると実行も止まります。
- パスワード欄や、ターミナルの Secure Keyboard Entry にフォーカスがあるときは、macOS がタップからキーを隠します。そのときは `vsa` が知らせ、解除されるまで入力を送りません。ターミナルでの Ctrl-C は、そのまま使えます。
- **Ctrl-C、SIGTERM、SIGHUP** は、実行を止め、押さえているキーとボタンを離すまで2秒待ちます。2秒たつか、Ctrl-C を2回押すと、`vsa` 自身が離して終了します。**SIGQUIT と Ctrl-Z** は、実行を止めてすぐに離し、そのあと終了または一時停止します。パニックでも離します。ただし、SIGKILL で強制終了したときや、システムコードの中でのクラッシュでは、離せません。
- 終了コードは、0 が完了、2 が質問した(または未検証)、3 が停止、1 がエラー・ターン切れ・時間切れです。

## マシンの外に出るもの

結論として、モデルと音声認識に何を送るかは、選んだ指定で決まります。

- プランナーと判定モデルには、スクリーンショット(JPEG、長辺 1280 px)、タスク、最近の文字起こし、メモ、これまでのコマンドを送ります。background モードでは、対象アプリのコントロールの名前と値も送ります(パスワード欄は送りません)。危険度の質問にスクリーンショットを付けるのは、画面で判定するコマンドだけです。
- 音声認識には、発話ごとの録音した音声を送ります。
- `ollama:`、`lmstudio:`、`command:` の音声モデルを使う場合は、何もマシンの外に出ません。
- API キーは、リクエストを送るときに環境変数から読みます。表示もログ出力もしません。
- **実行ログ**(JSON Lines)には、エージェントが読んだものと入力したものが残ります。欄に入力したテキストも含みます。ログは、自分だけが読めるフォルダに書きます。macOS では `~/Library/Logs/vsa`、それ以外では `$XDG_STATE_HOME/vsa` または `~/.local/state/vsa` です。`--log-dir DIR` でも指定できます。同期フォルダや共有フォルダには置かず、使い終わったら削除してください。

## 権限

結論として、権限は `vsa` を実行しているターミナルアプリに与えます(システム設定 > プライバシーとセキュリティ)。与えたあとは、ターミナルを開き直してください。

| 権限 | 使う場面 |
| --- | --- |
| Screen & System Audio Recording | スクリーンショット |
| Accessibility | 入力の送信(live)、background モード |
| Input Monitoring | Esc 2回のキルスイッチ(live の実行) |
| Microphone | `--voice` |

`vsa doctor` は、足りないものと直し方を表示します。`vsa doctor --request` は、各権限を macOS に求めるので、ターミナルが各一覧に現れます(マイクの確認には、答えを最大60秒待ちます)。最初の live の実行でも、足りない権限をまとめて求めます。ドライランでは、Input Monitoring は求めません。

## 検証スクリプト

```sh
scripts/verify.sh        # fmt check, clippy -D warnings, all tests, macOS type-check and clippy
scripts/check-macos.sh   # type-check for aarch64-apple-darwin from another OS (no linking)
```

このプロジェクト自身のコードには、ライセンスをまだ決めていません。Freefall の帰属表示は [NOTICE](NOTICE) にあります。

このリポジトリは `knk1313` が管理しています。
