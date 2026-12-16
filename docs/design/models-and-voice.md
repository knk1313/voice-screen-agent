# モデルと音声

[設計の入口](../DESIGN.md)に戻る。

`vsa-models`がモデルへの接続をどう作るかと、`vsa-voice`が音声をどう指示に変えるかを書く。ベンダーの一覧、キーの環境変数、マシンの外に出るものは[MODELS.md](../MODELS.md)にある。

Freefallの対応箇所：`providers/base.py`、`anthropic.py`、`openai_compatible.py`、`openrouter.py`、`fake.py`、`_http.py`、`decide/structured.py`、`decide/local.py`、`audio/stt.py`、`audio/vad.py`、`audio/voice.py`、`audio/sources.py`、`redact.py`、`config.py`。

## 文字列からモデルを作る

`provider(spec, cfg)`、`decider(spec, cfg)`、`stt(spec, cfg)`が、`vendor:model`の文字列からトレイトオブジェクトを作る。ベンダーの名前を知るのはこのクレートだけである。ほかのクレートが要るベンダーの知識は、関数で尋ねる。

- `required_key_env(spec, cfg)`：その指定に要るキーの環境変数
- `key_envs(cfg)`：キーを持つベンダーと環境変数の一覧（`vsa doctor`が名前だけを出す）
- `default_decider_for(provider)`：判定モデルの既定。`structured:<プランナーの指定>`、プランナーが`fake:`なら`local`
- `is_fake_spec(spec)`：テスト用の代役か。ライブの実行はこれを断る

既定のプランナーは`DEFAULT_PROVIDER`（`anthropic:claude-haiku-5-5`）である。キーがないとき、ランタイムは判定モデルを`local`に切り替えて知らせる。

### プランナーの接続

- `anthropic:<model>`はMessages APIをSSEで使う。`x-api-key`と`anthropic-version`を付け、システムプロンプトは最上位の`system`に入れ、画像はbase64の`image`ブロックとして文の前に置く
- `openai`、`openrouter`、`ollama`、`lmstudio`、`openai-compatible`は、どれもChat Completionsを`stream: true`で使う。画像は`image_url`のdata URLにする。違うのは、接続先、キーの環境変数、キーが必須かどうかだけである
- `fake:<name>`は台本どおりに返す。呼び出しごとの返事と、チャンクごとの遅れを指定でき、受けたリクエストを記録する
- 座標の方式の既定は、モデルの系統から決める（`Provider::coordinate_space`）。名前に`gemini`を含むモデルは`Norm1000`、ほかは`Pixels`である

### キーの扱い

- キーは、リクエストを送るときに環境変数（または`ModelConfig`が受け取った値）から読む
- `Debug`で出力される構造体にキーを持たない。エラーにも入れない
- ベンダーのエラーの本文からは、キーと`sk-...`の形の文字列を取り除く

### ストリームの読み方

- 文の差分を届いた順にそのまま渡す
- SSEの行の読み取りは、小さくよくテストした1つの部品にする。行の途中やUTF-8の途中で切れたチャンク、`data:`の後の空白のあるなし、`[DONE]`、コメント行を扱う
- ストリームが始まる前のHTTPのエラーは、短く無害にした文の`ModelError::Http`にする
- 正常な終わり（`end_turn`、`stop_sequence`、`stop`、理由なし）以外で止まった返事は、最後に`ModelError::Truncated`を返す。ブレインは、そのとき改行のない末尾を捨てる。途中で切れた行を実行しないためである

## 判定モデル

判定モデルは、決まった形の質問（自分への発話か、指示が完結したか、終わったか、危険度、計画が古いか）に答える。

- `structured:<プランナーの指定>`は、JSONの`{"answers":[{name,type,probability|choice|score}]}`を求める。数、名前、種類、範囲、知っている選択肢を厳しく確かめる。コードフェンスは外す。違反はすべて`ModelError::Protocol`にする
- `local`はオフラインのキーワードの判定で、`sees_screen()`は`false`である
  - 危険度：送信、削除、支払い、パスワードなどは最上位、保存、ダウンロード、インストールなどは中位
  - `addressed_to_agent`：命令の形なら0.85、ほかは0.3
  - `needs_replan`は0.1、ほかの確率の質問は0.5
  - 選択肢は語の重なりで選ぶ
- `fake`は質問の名前ごとに決まった答えを返し、受けた質問を記録する

画面を見られる判定モデルかどうかは、ゲートと`done`の確認が使う（[安全ゲート](safety.md)、[ターンのループ](turn-loop.md)）。`structured:`の先のモデルが画像を本当に見ているかは、`vsa`にはわからない。

## 音声認識

- `openai:<model>`、`groq:<model>`、`openai-compatible:<model>`は、メモリ上のWAVを`audio/transcriptions`にmultipartで送る
- `command:<プログラムと引数>`は、一時ファイルにWAVを書き、そのパスを引数の最後に足して動かし、標準出力を読む。手元のwhisperのため
- `fake:<text>`は決まった文を返す

## 音声の処理

### 発話区間の検出（`EnergyVad`）

- 無音の間、雑音の基準を0.95と0.05の重みで追う
- RMSのdBFSが`max(-45, 基準 + 12)`を超えたら有声とみなす
- 有声が90ミリ秒続いたら区間を開く。前の約10チャンクを残しておく
- 無音が500ミリ秒続くか、20秒に達したら閉じる
- 時間はチャンクの数ではなくサンプルの数で数える

### パイプライン（`VoicePipeline`）

1つのタスクが1つの`select!`で全体を動かす。ループの本体は何も待たないので、文字起こしやイベントの受け手が詰まっても、VADは音声を読み続ける。

- 話している間、1秒ごとにそこまでの発話を文字起こしする。途中の文字起こしは同時に1つだけ
- 途中の文字起こしが4語以上なら、`addressed_to_agent`と`intent_complete`を1回の呼び出しで尋ねる。小さいほうの確率が0.7以上なら、`Intent`を1回だけ出す
- 発話が終わったら、出していない途中の文字起こしを取り消し、全体を文字起こしする。自分への発話の確率が0.5以上なら`Final`を出す（`Intent`がまだなら、その後に）。そうでなければ`Ignored`にする
- 判定モデルの失敗は「自分への発話ではない」とみなす（閉じる側に倒す）。判定モデルが1回の呼び出しで5秒答えなければ失敗とする。判定モデルがなければ、すべて自分への発話とみなす
- 前の発話の処理中に待たせておける終わった発話は4件までで、超えたら古いものを`Ignored`にする
- `Speech`のたびに発話全体をコピーしない

### 読み上げ中のマイク（`MuteGate`）

`--speak`と音声入力を一緒に使うと、エージェントの読み上げをマイクが拾う。そのため、読み上げている間と、その後300ミリ秒はパイプラインを黙らせる。

- 黙らせると、聞いている途中の発話を捨てる
- `unmute_after`は次の`mute`まで眠り、50ミリ秒ごとに読み上げ中かを調べ、`tail`の間静かなら戻す

### 音声の振り分け

音声の指示を実行中のブレインへどう渡すか（`VoiceRouter`、`run_voice`）と、即時コマンドの記録はブレインの中にある。CLIとランタイムはストリームをつなぐだけである。`WavFileSource`は、16ビットのWAV（モノラルかステレオ。ステレオは混ぜる）を20ミリ秒のチャンクにする。
