# 2. 最初の指示と停止

アプリから最初の指示を送り、TextEditに入力させる。次に、3つの止め方を試し、最後にパネルへの打鍵の守りを確かめる。[1. ビルドと起動](01-build-and-launch.md)を終え、パネルの状態の1行が「待機中」になっていることが前提である。安全の決まりは[MAC-TESTPLAN.md](../MAC-TESTPLAN.md)にある。

## 準備

ターミナルを2つ開く。1つ目では、次を実行して、エージェントの動きを流したままにしておく。このウィンドウは画面の端に置き、手順の間はクリックしない。

```sh
TOKEN="$(cat "$HOME/Library/Application Support/voice-screen-agent/api-token")"
curl -sS -N http://127.0.0.1:47821/v1/events -H "Authorization: Bearer $TOKEN"
```

2つ目のターミナルでは、リポジトリのルートに移ってから、次を実行しておく。指示を送る`send`、止める`stop_agent`、状態を見る`status`を使えるようにする。

```sh
TOKEN="$(cat "$HOME/Library/Application Support/voice-screen-agent/api-token")"
API=http://127.0.0.1:47821
send() { curl -sS "$API/v1/tasks" -H "Authorization: Bearer $TOKEN" -H "Content-Type: application/json" -d "$1"; echo; }
stop_agent() { curl -sS -X POST "$API/v1/stop" -H "Authorization: Bearer $TOKEN"; echo; }
status() { curl -sS "$API/v1/status" -H "Authorization: Bearer $TOKEN"; echo; }
VSA="build/Voice Screen Agent.app/Contents/MacOS/vsa"
```

実行の記録は`~/Library/Logs/vsa`に残る。`"$VSA" replay`で、直近の実行の結果と時間の表を出せる。

TextEditの空の書類を、ターミナルと重ならない位置に置く。各手順の前に、書類の中身を消しておく。

## 指示と停止

### 2-1. 最初の指示を送る

1. TextEditの書類をクリックする
2. メニューバーのアイコンを押す
3. 「何をしますか？」の欄に`TextEditに hello と入力して`と打ち、Returnを押す

期待する結果は次のとおり。

- パネルが閉じ、TextEditが前面に戻る
- アイコンが動きのある矢印（`cursorarrow.motionlines`）に変わる
- TextEditに`hello`が入る
- 1つ目のターミナルに`state`、`command`、`result`のイベントが流れる
- 終わると、アイコンが元に戻る。パネルを開くと、状態の1行が「完了：…」になっている

違ったら、次のものを返す。

- パネルの状態の1行を、そのまま写す
- 1つ目のターミナルに流れたイベントを、すべて貼る
- `"$VSA" replay`の出力を貼る

### 2-2. Returnを含む入力の前の待ちを見る

パネルから`TextEditに apple、banana、cherry を1行に1つずつ入力して`を送る。

自律モード`auto`では、Returnを押すことになるテキストと、cmd+deleteの仲間の前に3秒待つ。送信や削除になりうるためである。

期待する結果は次のとおり。

- `type "apple\nbanana\ncherry"`のように改行を含む入力の前に、イベント`pausing`が流れる。パネルを開くと、状態の1行が「3秒後に実行：…（停止できます）」になっている
- 3秒後に3行が入る

モデルが`type "apple"`と`press return`に分けて書いた場合は、待ちが出ない。そのときは、そう書いて返せばよい。

違ったら、次のものを返す。

イベントと`"$VSA" replay`の出力を貼る。

### 2-3. Escで止める

1. パネルから`TextEditに1から100までの数字を1行に1つずつ入力して`を送る
2. 数字が入り始めたら、または「3秒後に実行」の間に、Escを1回押す
3. 止まったら、TextEditに自分で`abc`と打つ
4. 2つ目のターミナルで`status`を実行する

期待する結果は次のとおり。

- 1秒以内に入力が止まる。「3秒後に実行」の間に押したなら、その入力は1文字も入らない
- パネルの状態の1行が「停止しました」になる
- 自分で打った`abc`が、小文字のまま入る（押したままのキーが残っていない）
- `status`の`state`が`idle`、`last.status`が`stopped`になる

違ったら、次のものを返す。

- 止まるまでにかかったおおよその秒数と、止まらなかったかどうかを書く
- 自分で打った文字が大文字になった、または入らなかったなら、そう書く
- イベントと`status`の出力を貼る

### 2-4. 「停止」で止める

1. 2-3と同じ指示をパネルから送る
2. 入力が始まったら、メニューバーのアイコンを押してパネルを開く
3. 「停止」を押す

期待する結果は次のとおり。

- パネルを開いたとき、入力欄は「実行中は入力できません」と出て使えない。「停止」と「続けて指示する」が見える
- 「停止」を押すと入力が止まり、状態の1行が「停止しました」になる

違ったら、次のものを返す。

パネルに出ていたものと状態の1行を写し、イベントを貼る。

### 2-5. `POST /v1/stop`で止める

ターミナルから止めるときも、ターミナルを前面にしたまま指示を送ってはいけない。次の1行は、5秒待ってから指示を送り、さらに10秒後に止める。実行したら、5秒以内にTextEditの書類をクリックする。

```sh
sleep 5; send '{"text":"TextEditに1から100までの数字を1行に1つずつ入力して"}'; sleep 10; stop_agent
```

期待する結果は次のとおり。

- 最初の応答が`{"id":"t_…","state":"running","disposition":"started","replaces":null}`になる
- 10秒後に`{"stopped":true}`が返り、TextEditへの入力が止まる
- 止めたあとに`stop_agent`をもう一度実行すると、`{"stopped":false}`が返る

違ったら、次のものを返す。

2つの応答と、イベントを貼る。入力がターミナルに入った場合は、すぐEscを押し、そう書いて返す。

### 2-6. パネルへの打鍵の守りを確かめる

[APP.md](../APP.md)の「実機で確かめること」の1と2と同じ確認である。前面を切り替えないパネルで、エージェントのキー入力がパネルの入力欄に入らないことを確かめる。守りは2重になっている。

- サーバーの打鍵の守り（`keyboard_check`）：キーボードの焦点を持つアプリを`AXFocusedApplication`で調べ、それがアプリ自身なら、キーを送るコマンドを断る
- パネルの選別（`AgentInputFilter`）：エージェントが送った入力に付いた印（`kCGEventSourceUserData`）を見て、パネルがその入力を捨てる

手順は次のとおり。

1. 2つ目のターミナルで`pgrep -x "Voice Screen Agent"`を実行し、アプリのプロセスIDを控える
2. パネルから`TextEditに1から30までの数字を1行に1つずつ入力して`を送る
3. パネルが閉じたら、すぐメニューバーのアイコンを押してパネルを開く
4. 「続けて指示する」を押す。入力欄が使えるようになり、焦点が入力欄に移る
5. 何も打たずに10秒待ち、入力欄の中身と状態の1行を見る
6. 「停止」を押す

期待する結果は次のとおり。

入力欄には何も入らず、新しい指示も送られない。どちらの守りが効いたかは、次で分かる。

- 状態の1行かイベントに、「断った操作：type …（the keys would go into a window of process NNN, which runs the agent）」が出る。`NNN`は1で控えた番号である。この場合は、サーバーの打鍵の守りが効いている。`AXFocusedApplication`がアプリを返している
- 断った操作が出ず、入力欄も空のままなら、パネルの選別だけが効いている。`AXFocusedApplication`はアプリを返していない

TextEditに数字が入るかどうかは問わない。パネルの入力欄に何も入らなければよい。

違ったら、次のものを返す。

- 入力欄に数字が入った、または状態の1行が「前の指示の区切りを待っています」になったなら、守りが2つとも効いていない。すぐ「停止」を押し、そう書いて返す
- どちらの場合だったかと、状態の1行、イベントを貼る
- 次の出力も貼る

  ```sh
  grep -h '"denied"' ~/Library/Logs/vsa/*.jsonl | tail -5
  ```
