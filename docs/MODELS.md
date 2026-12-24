# モデルと、マシンの外に出るもの

コマンド`vsa`（[CLI.md](CLI.md)）が使うモデルの選び方と、モデルに送るデータ、実行ログの説明。メニューバーのアプリでは、モデルとAPIキーを設定の画面で選ぶ（[APP.md](APP.md)）。

## モデルは文字列1つで選ぶ

プランナー（画面を見てコマンドを書くモデル）は、`--provider`に`ベンダー:モデル`の文字列1つで渡す。

```sh
vsa run --provider anthropic:claude-haiku-5-5 --text "..."   # 既定
vsa run --provider openai:gpt-5-mini --text "..."
vsa run --provider openrouter:google/gemini-2.5-flash --text "..."
vsa run --provider ollama:qwen3-vl:8b --text "..."            # ローカル、キー不要
vsa run --provider ollama:qwen3-vl:8b --base-url ollama=http://gpu-box:11434/v1 --text "..."
```

| ベンダー | 使える所 | キーを読む環境変数 | 既定の接続先 |
| --- | --- | --- | --- |
| `anthropic` | プランナー | `ANTHROPIC_API_KEY` | `https://api.anthropic.com` |
| `openai` | プランナー、音声認識 | `OPENAI_API_KEY` | `https://api.openai.com/v1` |
| `openrouter` | プランナー | `OPENROUTER_API_KEY` | `https://openrouter.ai/api/v1` |
| `groq` | 音声認識 | `GROQ_API_KEY` | `https://api.groq.com/openai/v1` |
| `ollama` | プランナー | 不要 | `http://localhost:11434/v1` |
| `lmstudio` | プランナー | 不要 | `http://localhost:1234/v1` |
| `openai-compatible` | プランナー、音声認識 | `OPENAI_COMPATIBLE_API_KEY`（なくてもよい） | なし（`--base-url`が必須） |
| `command` | 音声認識 | 不要 | 手元のコマンドを実行する |
| `fake` | プランナー、音声認識 | 不要 | 台本どおりに動くテスト用 |

- APIキーは、リクエストを送るときに環境変数から読む。表示もログ出力もしない
- `--key-env VENDOR=ENV`は、別の環境変数からキーを読む。`--base-url VENDOR=URL`は、そのベンダーを別のエンドポイントに向ける。どちらも繰り返して指定できる
- `--coords pixels|norm1000`は、プランナーが座標を書く方式を上書きする。既定はモデルの系統ごとの方式である

## 判定モデル

判定モデルは、危険度、「終わったか」、「自分への指示か」を判断するモデルである。`--decider`を渡さない限り、プランナーに合わせて決まる（`structured:<プランナーの指定>`）。プランナーが`fake:`のときは`local`になる。

キーがないときは、オフラインのキーワード判定`local`に切り替わり、その旨が表示される。

判定モデルは、画像を受け取れるモデルでなければならない。クリックやキー入力の危険度を調べるときに、スクリーンショットを送るためである。`structured:`の先のモデルが画像を実際に見ているかどうかは、`vsa`にはわからない。画像を見られないとわかっているのは`local`だけである。

## 音声

音声入力は`--voice --stt openai:gpt-4o-mini-transcribe`で使う。ローカルのwhisperを使う場合は`--stt "command:whisper-cli -m model.bin -nt -f"`と書く。

## マシンの外に出るもの

- プランナーと判定モデルには、スクリーンショット（JPEG、長辺1008px。`VSA_MAX_EDGE`で変える）、タスク、最近の文字起こし、メモ、これまでのコマンドを送る
- コントロールの名前と値も送る。driveモードでは前面のアプリのもの（ブラウザのページのリンクや入力欄の文字を含む）、backgroundモードでは対象アプリのものである。パスワード欄は送らない
- 危険度の質問にスクリーンショットを付けるのは、画面で判定するコマンドだけである
- 音声認識には、発話ごとに録音した音声を送る（`vsa run --voice`）
- アプリの[聞きっぱなしモード](APP.md#聞きっぱなしモード)は、音声を送らない。文字にした文は、指示でない会話も含めて判定モデルに送る
- タスクを受けたとき、接続先に、キーも本文もない`HEAD`を1回送って接続を先に開く（60秒以内に使った接続があれば送らない）
- プランナーに`ollama:`か`lmstudio:`を既定の接続先のまま使い、音声認識に`command:`を使う場合は、何もマシンの外に出ない

## 実行ログ

実行ログ（JSON Lines）には、エージェントが読んだものと入力したものが残る。欄に入力したテキストも含む。

ログは、自分だけが読めるフォルダに書く。macOSでは`~/Library/Logs/vsa`、それ以外では`$XDG_STATE_HOME/vsa`か`~/.local/state/vsa`である。`--log-dir DIR`でも指定できる。同期フォルダや共有フォルダには置かず、使い終わったら削除する。

プランナーの`turn_done`と判定モデルの`decision`には、`usage`（トークン数、キャッシュの読み書き、`stop_reason`、`headers_ms`）が入る。数と理由だけで、画面の文字は入らない。`warm_up`には`connect_ms`が入る。詳しくは[モデルと音声](design/models-and-voice.md)。

直近の実行の結果と時間の表は、`vsa replay`で見られる（[CLI.md](CLI.md)）。
