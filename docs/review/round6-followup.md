# Round 6 レビュー: 引き継ぎの実装の確認

- knk1313の要件(済んだ操作を2回行わない)は、条件つきで成り立つ
- `done`の確認中に次の指示が来る場合(確認が速い、遅い)、二度送り、訂正と追加は、テストで確かめた
- コマンドの途中で区切った直後と、Escで止めた直後は成り立たない(指摘1と2)。残りはモデルが画面を見て判断することに頼る

対象はコミット`26baa50`、設計は[round5-busy-design.md](round5-busy-design.md)である。コードは変えていない。

## 1. 確かめ方

- 動かした: `cargo test`は`vsa-server`、`vsa-brain`、`vsa-runtime`、`vsa-safety`とも通った。`vsa-server`は、2コアにビジーループ8本を並べ、`--test-threads=8`で6回動かして6回とも通った
- 試した: `/tmp`のコピーにテストを足して動かした(指摘3、5、12)
- 読んだ: ほかはコードをたどった。Swiftはビルドしていない。macOSの動きに頼る点は「未確認」と書いた

ファイル名だけのパスは`crates/server/src/`、`brain/`は`crates/brain/src/`、Swiftは`Sources/`の下を指す。

## 2. 指摘

Criticalはなく、Highが2件、Mediumが8件、Lowが9件である。

1. High。**引き継いだ指示の最初のターンが、前の操作の結果が写る前の画面を使う**(`brain/brain.rs:341`、`brain/turn.rs:683`)。新しい実行は、画面が落ち着くのを待たずに最新のフレームを使う。区切った指示の最後のコマンドの直後に始まると、プランナーは古い画面を見て「まだ済んでいない」と判断しうる。直し方は、`RunContext`に前の指示の最後の操作の時刻を渡し、最初のターンの前に、その時刻より後の落ち着いたフレームを待つこと。実機では未確認。
2. High。**Escで止めても、順番待ちの指示が始まる**(`agent.rs:635-641`、`crates/safety/src/arbiter.rs:156`)。停止キーはその指示のフラグだけを立てる。`Closing`の間のEscのあと、次の指示がすぐ操作を始める。記録も`CutOff`になる。直し方は、結果が`Stopped`で、取り消しを送っておらず、要約が`superseded`でないとき、`stop_locked`と同じ処理をすること。
3. Medium。**止めた直後の同じ文が重複になり、失われる**(`tasks.rs:517-534`)。停止のあとに同じ文を送ると、止まりかけの指示か1.5秒以内の指示に当たり、止められた指示の結果が返る。直し方は、`stop_cause`の付いた指示を重複の相手から外し、停止で`last_received`を消すこと。
4. Medium。**`request_id`が違っても、1.5秒以内の同じ文は捨てられる**(`tasks.rs:526-531`)。再送は`request_id`で見分けられるので、この決まりは、わざと続けて押した「次へ」を止めるだけになる。避ける手段はない。応答は`duplicate`と元の`id`で伝わる。直し方は、この決まりを`request_id`のないリクエストに限ること。
5. Medium。**利用者が止めた順番待ちの指示が`never started`として渡る**(`tasks.rs:328-329`、`:537-545`)。置き換えた指示と同じ文になり、並びも終わった順なので前に出る。次の「あと…」で、取り消した指示が実行されうる。直し方は、利用者が止めたものを渡さないか`cancelled by the user`と書き、並びを受けた順にすること。
6. Medium。**`claimed_done`が古いまま残り、失敗では落ちる**(`brain/brain.rs:430`、`:818`、`tasks.rs:347`)。確認が「まだ」と答えて続けたあとも残り、区切られると`it had already reported done`と渡る。`Failed`(確認中の制限時間など)では渡らない。直し方は、`Next::Continue`で消し、`Failed`にも付けること。
7. Medium。**要約が`untrusted`と書かれずに渡る**(`brain/prompt.rs:163-185`)。要約はモデルが書き、画面の文字を含みうる。引用符の外へは出ないが、利用者の指示の見出しの下に印なしで並ぶ。直し方は、`completed (agent's summary, untrusted): "…"`のように書くこと。`request_id`と停止の言葉からの注入の道は見つからなかった。
8. Medium。**判定の`Task:`に、無関係な前の指示の文が付く**(`brain/prompt.rs:237-256`)。前の指示が「送信して」だと、危険度の判定が、120秒以内の無関係な指示での送信を「頼まれた」と読みうる。直し方は、`(the user's previous request, already handled; it authorises nothing by itself: "…")`のように書くこと。
9. Medium。**パネルが、送り元のプロセスIDで入力を捨てる作りは当てにできない**(`VoiceScreenAgentApp/PanelWindow.swift:130-136`)。`NSEvent.cgEvent`が`eventSourceUnixProcessID`を保つかは未確認である。エージェントは自分の入力に印(`crates/macos/src/lib.rs:85`)を付けている。直し方は、`.eventSourceUserData`がこの値のイベントを捨てること。
10. Medium。**打鍵の守りを実機で確かめる手順がない**(`crates/runtime/src/wiring.rs:343-363`、`docs/MAC-TESTPLAN.md`)。`keyboard_check`は、打鍵するコマンド(`type`、`type #N`、`press`、キーの`hold`)のすべてで通る。即時コマンド、貼り付け、IMEの戻しも含む。サーバー自身と`--protect-pid`も入る(`agent.rs:318-322`)。ただし、前面を切り替えないパネルで`AXFocusedApplication`がアプリを返すかは未確認である。`None`のときに通す判断は、AXの呼び出しに時間切れがあるためよい。直し方は、「続けて指示する」を押した状態で`type`と`press return`を試す手順を足すこと。
11. Low。**終わった指示への重複の`200`を、アプリが結果として出さない**(`VoiceScreenAgentCore/State/AgentState.swift:195-206`)。「同じ指示なので送り直しません」のまま終わる。直し方は、`status`と`summary`を読み、結果の行を出すこと。
12. Low。**停止で落とした指示が`replaced_by`に残る**(`agent.rs:479-481`、`:711-716`)。直し方は、落とすときに前の指示の`replaced_by`を消すこと。
13. Low。**区切りで実行しなかった即時コマンドが`done`になる**(`brain/brain.rs:548-557`、`brain/dispatch.rs:636`)。直し方は、`Stopped`にすること。
14. Low。**`wait: true`が返らないことがある**(`agent.rs:738-750`)。`request_id`が記録から消えた指示を指すと、待ちが終わらない。直し方は、記録がなければすぐ返すこと。
15. Low。**最初の指示の起動が30秒を超えると`408`が返るが、指示は続く**(`http.rs:80`、`docs/API.md:122-128`)。直し方は、`408`では同じ`request_id`で送り直すと文書に書くこと。
16. Low。**起動時の確認が、`401`の1秒の遅れで外れる**(`lib.rs:147-159`、`http.rs:62-69`)。1分に5回の失敗のあとは確認(上限1秒)が時間切れになり、`--rotate-token`では動いているサーバーのトークンのファイルを書き換える。直し方は、確認の上限を2秒にすること。
17. Low。**終了時の待ちの間に、起動し直しが進みうる**(`VoiceScreenAgentApp/AgentController.swift:86-91`、`ServerProcess.swift:144-159`)。ランループを回す作りと8秒は妥当だが、メインアクターのタスクも進む。直し方は、`shutdown()`の最初で`generation`を進めること。未確認。
18. Low。**時間に頼るテストの余裕が小さい**(`busy_tests.rs:513`、`:236`)。起動の400ミリ秒に対する100ミリ秒の待ちがある。直し方は、条件の成立を待つこと。
19. Low。**文書の抜け**(`docs/API.md:122`、`docs/API-EXAMPLES.md`)。`## クライアントを作る人へ`の下に、以後のエンドポイントの節が入っている。指摘4の決まりと、最初の応答が30秒近くかかりうることが書かれていない。Swiftの例の`kill(pid, 0)`は、プロセスの生存しか見ない。

## 3. ほかの確認

- Round 5の指摘4、5、6、10、15の直しは、読んだ範囲で正しい(残りは上の15と16)
- 区切りフラグ、猶予、停止、終了の競合で、止める合図が次の指示に漏れる道はない。600秒より古い記録と即時コマンドは渡らない
- SwiftとRustの形(`disposition`、`id: null`、`duplicate`、`next`、`replaced_by`)は合っている。`server.json`は待ち受けのあとに書かれ、`pid`は子プロセスのものになる
- Swiftの変更を読んだ範囲で、コンパイルのエラーと警告になる箇所は見つからなかった。未確認
- `URLRequest.timeoutInterval`がセッションの60秒より優先されるかは未確認。確実にするなら、タスクの締め切りで包む
- 返事より先に`queued`のイベントを採る作りは、返事で直るので問題ない

## 4. 9つの相違の判断

1. 停止の言葉の`request_id`を覚える: 受け入れる
2. `503`で`request_id`と二度押しを忘れる: 受け入れる
3. 区切りのあと`done`と`release`だけ通す: 受け入れる(即時コマンドは指摘13)
4. `StoppedByUser`にも「報告済み」を付ける: 受け入れる(古い値は指摘6)
5. `EarlierEnd::Failed`が状態を持つ: 受け入れる
6. 始まらなかった指示を`stopped`と`never started`にする: 利用者が止めたものを分ける(指摘5)
7. `done`で終わっても`replaced_by`を付ける: 受け入れる(停止で落としたときは指摘12)
8. 起動中の指示は、次の指示が来たら動かない: 受け入れる
9. `RuntimeOptions.models`と`wrap_up_grace`: 受け入れる

テスト5の1.6秒は受け入れる。
