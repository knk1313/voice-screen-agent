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

- `anthropic:<model>`はMessages APIをSSEで使う。`x-api-key`と`anthropic-version`を付ける。システムプロンプト（規則とコマンドの文法。ターンをまたいで変わらない）は、最上位の`system`に`cache_control: {"type":"ephemeral"}`つきの1ブロックとして入れ、ターンごとに変わる画像（base64の`image`ブロック。文の前に置く）と文はその後ろに置く。区切りはここ1か所だけで、`messages`には付けない。システムプロンプトが空なら`system`も`cache_control`も付けない
- `openai`、`openrouter`、`ollama`、`lmstudio`、`openai-compatible`は、どれもChat Completionsを`stream: true`で使う。画像は`image_url`のdata URLにする。違うのは、接続先、キーの環境変数、キーが必須かどうかだけである
- OpenAI系は、システムメッセージを必ず先頭に置く（キャッシュは自動で、前置きが同じなら効く）。リクエストに`cache_control`は付けない
- `fake:<name>`は台本どおりに返す。呼び出しごとの返事と、チャンクごとの遅れを指定でき、受けたリクエストを記録する
- 座標の方式の既定は、モデルの系統から決める（`Provider::coordinate_space`）。名前に`gemini`を含むモデルは`Norm1000`、ほかは`Pixels`である

### 考える量

Claude Haiku 5.5は、何も指定しないと返信の前に考える（思考は既定でオン、量は`medium`）。思考は画面に出ないが、出力トークンとして`max_tokens`に数えられ、最初のコマンド行が届くまでの時間をそのまま延ばす（[公式の文書](https://platform.claude.com/docs/en/build-with-claude/effort)）。そこで、プランナーと判定モデルのリクエストに`output_config: {"effort": "low"}`を付ける。プランナーの量は`--effort`で変えられる（`default`ならモデルの既定）。判定モデルは短い分類なので、常に`low`にし、思考も切る（`thinking: {"type": "disabled"}`）。

- `effort`を受け付けないモデル（Haiku 4.5など）に送ると400になるため、Anthropicの接続は、名前が対応する系統（`claude-haiku-5`、`claude-sonnet-5`、`claude-opus-5`、`claude-opus-4-5`〜`4-8`、`claude-sonnet-4-6`、`claude-fable-5`、`claude-mythos-5`）のときだけ送る。OpenAI系には送らない
- プランナーには`thinking`を送らない（適応的な思考のまま）。`--quick-turns`（既定はオフ）を付けると、直前の操作が`type`で、うまくいっただけのターンに限り、思考を切る。エラー、拒否、割り込み、完了の差し戻しのあとと、音声の入力がある実行では考えさせる。判定モデルの思考を切る指定は、名前が`claude-haiku-5`のときだけ送る。Opus 5.5などでは400になり、Haiku 5.5でも`effort`が`high`以下のときしか効かないため
- プランナーの`max_tokens`は1500にする。600では、思考だけで上限に達し、コマンドのない返信になることがあった

### キャッシュの効き方

プロンプトのキャッシュには最小の長さがある。公式の文書（https://platform.claude.com/docs/en/build-with-claude/prompt-caching）では、Claude Haiku 5.5は512トークン、Claude Haiku 4.5は4,096トークンである。足りない長さでもエラーにはならず、キャッシュされないだけである。

このプロジェクトのシステムプロンプトは、操作モードの英語で約2,800文字（約700トークン）、要素の一覧つきで約3,050文字（約760トークン）である。Haiku 5.5では効く（512トークン以上を保つようテストで固定している）。Haiku 4.5を指定したときは効かない。判定モデルのシステムプロンプトは約70トークンで、どのHaikuでも最小に届かない（長さを水増しはしない）。効いたかどうかは、実行ログの`usage`の`cache_read_input_tokens`と`cache_creation_input_tokens`で見る。どちらも0なら、キャッシュされていない。

### 使用量と停止理由

プランナーと判定モデルの呼び出しごとに、応答が報告した次の値を`ModelUsage`にして実行ログへ書く（画面の文字は入らない）。報告のない項目は0ではなく`null`にする。

- `input_tokens`、`output_tokens`、`cache_read_input_tokens`、`cache_creation_input_tokens`、`stop_reason`。Anthropicは`message_start`の`usage`を先に、`message_delta`の`usage`と`stop_reason`を後に読み、後のものが前のものを置き換える。OpenAI系は、OpenAIとOpenRouterにだけ`stream_options: {"include_usage": true}`を付け（ローカルのサーバーは未知の項目を拒むことがあるので付けない）、`finish_reason`と、チャンクに`usage`があるときだけ`prompt_tokens`、`completion_tokens`、`prompt_tokens_details.cached_tokens`を読む。数でない値は報告なしとして扱う
- `headers_ms`：リクエストを送ってから応答のヘッダが届くまで。新しく接続したときは、その接続とTLSを含む。最初の文字までの時間（`ttft_ms`）とは別に記録する

プランナーは`turn_done`の`usage`に、判定モデルは`decision`の`usage`に書く。呼び出し側は`ChatRequest.usage`（`UsageSlot`）を渡し、provider が書き込む。判定モデルは`Decider::decide_with_usage`で受け取る。

### 接続の使い回しとウォームアップ

- HTTPクライアントは`ModelConfig`に1つで、そこから作ったproviderと判定モデルが共有する。`vsa serve`ではランタイムを起動するときに1回だけ作り、ターンをまたいでも、タスクをまたいでも同じ接続を使う。常にHTTP/1.1のkeep-aliveである（reqwestの`http2`は使わない。macOSのnative-tlsはALPNを送らず、HTTP/2にならないため）
- 返信が`message_stop`などで完結したら、本文の残り（終端のチャンク）を別のタスクで読み切る。読まずに閉じると、HTTP/1.1では接続が閉じ、次のターンが接続とTLSをやり直す
- `Provider::warm_up()`は、キーも本文もない`HEAD`を接続先に送り、接続（DNS、TCP、TLS）だけを先に開く。トークンは使わず、応答のステータスは見ない。直近60秒以内にその接続を使っていたら送らず、失敗しても無視する。送ったときだけ、かかったミリ秒を返す
- 最初のリクエストは、進行中のウォームアップが終わるまで最大300ミリ秒待ち、同じ接続を使う（待たないと、開きかけの接続とは別の接続を開く）
- ブレインはタスクを受けたとき、最初のキャプチャを待つのと並行して`warm_up()`を呼ぶ（待たない）。送ったときだけ、`warm_up`イベントの`connect_ms`に記録する。モデルを使わない即時コマンドでは呼ばない
- 接続時間は、リクエストごとには取れない（`headers_ms`に混ざる）。純粋な接続時間は`warm_up`の`connect_ms`で見る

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

- `structured:<プランナーの指定>`は、JSONの`{"answers":[{name,probability|choice|score}]}`を求める（`type`があれば一致も検証する）。数、名前、種類、範囲、知っている選択肢を厳しく確かめる。コードフェンスは外す。違反はすべて`ModelError::Protocol`にする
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
