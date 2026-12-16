# 5. ターミナルだけで確かめること（確認とBackground）

メニューバーのアプリでは使わない動き（`--autonomy ask`の確認の質問と、Backgroundモード）を、ターミナルの`vsa run`で確かめる。[1. ビルドと起動](01-build-and-launch.md)の1-3までを終えていることが前提である。コマンド`vsa`の説明は[CLI.md](../CLI.md)にある。

## 準備

1. パネルの「終了」で、メニューバーのアプリを終了する。アプリのサーバーもEscで止まるので、両方が動いていると結果が読みにくい
2. `pgrep -fl "vsa serve"`が何も出さないことを確かめる
3. デバッグ版をビルドし、短い名前を付ける。デバッグ版では、macOSの呼び出しの型の誤りが、はっきりしたメッセージで止まる

   ```sh
   cargo build -p vsa-cli 2>&1 | tail -5
   V=./target/debug/vsa
   P="cargo run -q -p vsa-macos --example mac_probe --"
   L="$V run --live --allow-fake-live --autonomy ask --provider fake:demo --text t"
   ```

4. `$V doctor`を実行する。ターミナルから動かすときは、許可を与える相手はターミナルのアプリである。権限の行に`no`があれば、`$V doctor --request`を実行し、システム設定でターミナルをオンにして、ターミナルを開き直す（変数も設定し直す）

`$L`は、台本どおりに動くプランナー`fake:demo`を使い、`--fake-reply`に書いたコマンドを、そのまま前面のアプリに送る。APIキーは要らない。オフラインの判定モデル`local`は画面を見られないので、クリックと、矢印・Tab・Escape以外のキー入力は、毎回ターミナルで`[y/N]`と尋ねる。

ライブの実行は、どれも次の順で始まる。

1. ターミナルに`Type yes to start:`が出たら、`yes`と打ってReturnを押す
2. `starting in 3 s`が出たら、3秒以内にTextEditの書類をクリックする
3. 質問が出たら、ターミナルをクリックして答える

`vsa run`は、Escを1秒以内に2回押すと止まる。ターミナルではCtrl-Cでも止まる。

TextEditの書類は、画面の左上4分の1を覆う大きさにしておく。`click 300 300`は、その中に当たる。

## 確認の質問

### 5-1. 承認のあと、元のアプリに戻ってクリックする

```sh
$L --fake-reply $'click 300 300\ndone "ok"'
```

質問が出たら、ターミナルをクリックして`y`と答える。

期待する結果は次のとおり。

- `click 300 300`の前に`[y/N]`の質問が出る
- `y`のあと、1秒ほどでTextEditが自分で前面に戻り、同じターンの中でクリックが書類の中に当たる（文字の挿入位置が動く）
- クリックがターミナルに当たらない
- 最後に`result: done`の行が出て、`echo $?`が`0`になる

違ったら、次のものを返す。

- TextEditが戻らなかった、または戻るまで何秒かかったかを書く。そのあと次を実行し、出力を貼る

  ```sh
  $P activate "$(pgrep -x TextEdit)"
  ```

  `in front: true`が1秒ほどで出るか、`open`による代わりの方法で初めて前面に出るかで、前面に出す方法のどちらが効くかが分かる
- ターミナルの出力をすべて貼る

### 5-2. 戻る先のアプリがなくなったときに実行しない

5-1と同じコマンドを実行する。質問が出たら、答える前にTextEditをcmd+Qで終了してから、`y`と答える。書類を閉じるだけでは足りない（ウィンドウのないアプリも前面に出られる）。

期待する結果は次のとおり。

`could not return to ...`の行が出て、クリックは実行されない。

違ったら、次のものを返す。

ターミナルの出力を貼り、クリックがどこかに当たったかを書く。終わったらTextEditを開き直す。

### 5-3. 尋ねている間に画面が変わったら実行しない

5-1と同じコマンドを実行する。質問が出たら、答える前に次のことをする。

1. TextEditの書類をクリックし、`zzzz`と数行打って、クリックの位置の周りを変える
2. ターミナルをクリックし、`y`と答える

期待する結果は次のとおり。

- `skipped: the screen around it changed while you were asked`の行が出て、クリックは実行されない
- 次のターンで同じ質問がもう一度出ることがある。そのときは`n`と答える

違ったら、次のものを返す。

ターミナルの出力をすべて貼る。

### 5-4. 何も変わらない画面で、承認したクリックが続けて通るか

画面の再確認が、マウスのポインターやターミナルの出入りを「変化」と読みすぎないかを確かめる。TextEditの書類は動かさずにおく。

```sh
$L --fake-reply $'click 300 300\nclick 300 340\nclick 300 380\ndone "ok"'
```

質問が出るたびに`y`と答える。

期待する結果は次のとおり。

- 3つのクリックが、すべて実行される
- 見た目に何も変わっていないのに`skipped: the screen ... changed`になったものが、0個か1個にとどまる

違ったら、次のものを返す。

`skipped`になった数と、その行をそのまま貼る。これは画面の変化のしきい値（`CHANGED_LUMA` 4.0）と、待ち時間（150ミリ秒）を決める材料になる。

### 5-5. ターミナルへの入力を断る

このコマンドだけは、`starting in 3 s`のあとTextEditをクリックし、cmd+tabで戻る先がターミナルになるようにする。

```sh
$L --fake-reply $'press cmd+tab\ntype "y"\npress return\ndone "ok"'
```

`press cmd+tab`の質問には`y`と答える。

次に、自律モード`auto`（既定）で同じことをする。

```sh
$V run --live --allow-fake-live --provider fake:demo --text t --fake-reply $'press cmd+tab\ntype "y"\npress return\ndone "ok"'
```

期待する結果は次のとおり。

- `ask`では、`press cmd+tab`だけが質問になる
- `auto`では、`press cmd+tab`が質問なしで実行される
- どちらでも、ターミナルに入るはずの`type "y"`と`press return`は、質問なしで断られる。行は`x`で始まり、理由`this would go into the terminal that runs vsa`が付く
- ターミナルに`y`が入らない

違ったら、次のものを返す。

ターミナルに何かが入ったなら、そう書く。ターミナルの出力をすべて貼る。

### 5-6. 止めたときに押したままのキーを離す

```sh
$L --fake-reply $'hold shift\nwait 10000\nwait 10000\ndone "ok"'
```

`starting in 3 s`のあとTextEditをクリックする。`hold shift`は質問なしで実行される。待ちの間に、Escを1秒以内に2回押す。止まったら、TextEditに自分で`abc`と打つ。

期待する結果は次のとおり。

- `released: shift`の行が出て、実行が止まる
- `echo $?`が`3`になる
- 自分で打った`abc`が小文字になる

違ったら、次のものを返す。

ターミナルの出力と、`abc`がどう入ったかを貼る。

## Backgroundモード

Backgroundモードでは、1つのアプリの中だけで、アクセシビリティを通して操作する。ポインターは動かさず、入力ソースも切り替えない。

### 5-7. 別のアプリを使っている間に、TextEditに書く

```sh
$V run --mode background --live --allow-fake-live --autonomy auto --target-app TextEdit \
  --provider fake:demo --text t --fake-reply $'wait 5000\ntype "background text"\ndone "ok"'
```

`yes`と答えたら、すぐ「メモ」アプリをクリックし、入力ソースを「ひらがな」にして、何か打ち続ける。

期待する結果は次のとおり。

- `target app: TextEdit`の行が出る
- TextEditに`background text`が入る。前面に出なくてよい
- 自分のポインターは動かず、入力ソースも「ひらがな」のまま変わらない
- 代わりの経路（キーのイベントを送る方法）に落ちた場合は、`would compose this text`の行が出て、入力しない。これも期待どおりである

違ったら、次のものを返す。

ターミナルの出力、TextEditの中身、入力メニューがどう変わったかを貼る。

### 5-8. 前面にないアプリへの座標のクリックを断る

TextEditの書類の上に、Safariのウィンドウを重ねて覆っておく。

```sh
$V run --mode background --live --allow-fake-live --autonomy ask --target-app TextEdit \
  --provider fake:demo --text t --fake-reply $'click 300 300\ndone "ok"'
```

質問には`y`と答える。次に、TextEditを前面にしてから`y`と答える形で、もう一度実行する。

期待する結果は次のとおり。

- 1回目は`the target app is not in front: use #N`を含む行が出て、TextEditで何も起きない
- 2回目は、クリックがTextEditの書類に当たる

違ったら、次のものを返す。

2回分のターミナルの出力を貼る。
