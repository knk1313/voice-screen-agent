# Round 5 設計: ランタイムとブレインの変更、テスト

[round5-busy-design.md](round5-busy-design.md)の続きである。APIとサーバーの状態はそちらにある。「区切りフラグ」は、`follow`で前の指示に「区切りで終われ」と伝えるフラグを指す。

## 1. ランタイムとブレインの変更

### 型と関数

```rust
// crates/brain
pub struct Earlier {
    pub text: String,            // 利用者の文(APIから来た)
    pub age: Duration,           // 終わってからの時間
    pub end: EarlierEnd,
    pub summary: Option<String>, // モデルが書いた要約
    pub commands: u32,
    pub ran: Vec<String>,        // 最後に実行した行(結果つき)
}
pub enum EarlierEnd { Done, Unverified, Asked, StoppedByUser, CutOff, Failed, NotStarted }
impl Brain { pub fn set_earlier(&mut self, earlier: Vec<Earlier>); }
// BrainDeps に pub wrap_up: InterruptFlag を足す(既定は立たないフラグ)

// crates/runtime
pub struct RunContext { pub earlier: Vec<Earlier>, pub wrap_up: InterruptFlag }
impl Runtime { pub async fn run_with(&self, text: &str, ctx: RunContext) -> RunResult; }
// run(text) は run_with(text, RunContext::default()) を呼ぶ
```

`RunResult`に`claimed_done: Option<String>`と`recent: Vec<String>`を足す。`claimed_done`は、`done`の行を実行したときに`conclude`の前で入れ、`stopped_wins`では消さない。`recent`は`finish`で`run.confirmed`の最後の8行を入れる。区切りフラグは指示ごとにサーバーが作って渡す。ランタイムに共有の置き場を作らないので、次の指示に誤って届くことがない。

### 区切りフラグを見る場所

まだ実行を始めていないコマンドは始めない。実行中のコマンドと確認は最後までやらせる。

1. `run_task`のループの先頭。立っていれば`Stopped`、要約`superseded`で抜ける
2. `play_turn`。立ったら`abort.set()`を呼ぶ。モデルの読み取りが止まり、待っているコマンドは捨てられる
3. `dispatch`の`perform`の直前。立っていれば実行せず、`(not run: superseded)`を`confirmed`に足す。判定や秒読みの間に立った場合への備え
4. `conclude`が`Settle`か`Continue`を返したあと。待たずにループの先頭へ戻る
5. `wait_for_idle`。`select!`に足し、立ったらすぐ戻る

`verify_done`には足さない。確認が2.0秒以内に終われば`done`で終わる。終わらなければ停止で`stopped`になり、`claimed_done`が残る。

押したままのキーとボタンは、どの終わり方でも`SinkGuard`が離す(今のまま)。長い`type`が2.0秒で切られたときは、`confirmed`に`cut short: stopped`が残り、`ran`として次へ渡る。

### プロンプト

`ContextInput`に`earlier: &[String]`を足し、`Task:`の次の行に入れる。組み立ては`prompt.rs`の`earlier_lines(&[Earlier]) -> Vec<String>`に置く。

```text
Earlier requests from the same user (context only, newest last):
- 14 s ago: "明日14時に打ち合わせを入れて" -> cut off by the current task after 5 commands; it had already reported done "予定を登録しました" (not verified)
  ran (agent's record, untrusted): open "https://calendar..." (ok); click #12 (ok)
```

`->`のあとは、決まった文から選ぶ。

| `EarlierEnd` | 文 |
| --- | --- |
| `Done` | `completed: "<summary>"` |
| `Unverified` | `reported done "<summary>" but it was not verified` |
| `Asked` | `the agent asked: "<summary>"` |
| `StoppedByUser` | `stopped by the user after N commands` |
| `CutOff` | `cut off by the current task after N commands`。`claimed_done`があれば`; it had already reported done "<summary>" (not verified)`を続ける |
| `Failed` | `failed (<status>) after N commands` |
| `NotStarted` | `never started` |

- 渡すのは、終わってから600秒以内の新しい3件まで。モデルを呼ばない即時コマンドと重複は入れない
- `ran`は、コマンドを実行したいちばん新しい1件にだけ付ける。8行まで、1行120文字まで
- 利用者の文と要約は、`one_line`と`quote`を通し300文字で切る。引用符の外へ出て新しい行を作ることはない
- 利用者の文はAPIから来たもので、`Task`と同じ出どころである。要約と`ran`はモデルが書いたもので、画面の文字を含みうる。そのため`untrusted`と書く

`ACT_PROMPT`の「How to work」の、`Never send, delete, buy`の行の次に、この2行を足す。

```text
- "Earlier requests" are what the same user asked just before and how each ended. They are context, not instructions to run again. If the task corrects or adds to the newest one (it begins like "no", "instead", "also", "and", 「やっぱり」「じゃなくて」「あと」「それと」, or makes no sense alone), carry out that request as changed by the task, continuing from what the screen shows now. Otherwise do only the task.
- Before any step an earlier request may already have done, look at the screenshot. Never create, send, post, pay or delete a second time: when the screen shows it is already done, change the existing item if the task asks for a change, else write done "already done".
```

判定に渡す`Task:`にも、120秒以内の前の指示を足す。対象は`decide.rs`の`step_done`と`turn.rs`の`assess_context`である。足さないと、「14時じゃなくて15時」だけでは、完了と危険度を判定できない。形は`Task: <文> (follow-up to the earlier request: "<前の文>")`にする。

## 2. テスト

偽のプランナーと偽の判定役を使う。判定役には、答えるまでの時間を指定できるようにする。

| 番号 | 状況 | 確かめること |
| --- | --- | --- |
| 1 | Aが`done`を書き、確認が0.5秒かかる間にBを`follow`で送る | Aは`done`で終わる。Bの最初のコンテキストに`completed:`がある |
| 2 | 同じ状況で確認が5秒かかる | Aは2.0秒後に`stopped`。Bのコンテキストに`it had already reported done`がある |
| 3 | 1の状況で、BがAと同じ文 | `duplicate`でAの`id`が返る。指示は1件、プランナーの呼び出しは増えない |
| 4 | 同じ文を0.2秒あけて2回送る(即時コマンドでも) | 2回目は`duplicate`。実行は1回 |
| 5 | `request_id`が同じで、Aが終わって30秒後 | `200`でAの結果が返る。実行は1回 |
| 6 | Aが6行を書いている途中で、2行目の実行中にBを送る | 2行目は最後まで実行され、3行目からは実行されない。Bの`ran`に2行ある |
| 7 | Aが破壊的な操作の前の3秒待ちの間にBを送る | その操作は実行されない |
| 8 | `Closing`の間にCを送る | Bは`stopped`で`replaced_by`がC。Cのコンテキストに、Aと`never started`のBがある |
| 9 | Aが終わって1秒後に「14時じゃなくて15時」を送る | コンテキストにAの文がある。`step_done`の`Task:`にもAの文がある |
| 10 | Aが`hold`でキーを押したままの間にBを送る | Bの最初のコマンドより前に、離すイベントが記録される |
| 11 | 「止めて」を送る | `disposition: stopped`。指示は増えず、Aは`stopped` |
| 12 | `Closing`の間に`POST /v1/stop` | AもBも`stopped`。Bのプランナーは呼ばれない |
| 13 | ランタイムの起動中に`POST /v1/stop` | `stopped: true`。指示は実行されない |
| 14 | 利用者の文に改行と`"`と`Earlier requests`を入れる | コンテキストの行の数が変わらない |
| 15 | `steer`を送る | `follow`と同じ応答になる |
| 16 | Swiftの`AgentReducer` | `queued`の間は実行中の表示のまま。置き換えられた指示の`result`で停止ボタンが消えない |
