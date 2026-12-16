# 1. ビルドと起動

メニューバーのアプリ「Voice Screen Agent」をビルドし、起動して、指示を受けられる状態にする。全体の順番と安全の決まりは[MAC-TESTPLAN.md](../MAC-TESTPLAN.md)にある。

始める前に、次のものをそろえる。

- macOS 14以降
- Xcodeのコマンドラインツール（Swift 6）と、Rust（1.90以降）
- AnthropicのAPIキー（既定のモデル`anthropic:claude-haiku-5-5`で使う）
- ネットワーク。Swiftのパッケージが`knk1313/mac-settings-ui`を取りに行く

コマンドは、すべてリポジトリのルートで実行する。

## 1-1. Swiftをビルドする

```sh
swift build 2>&1 | tail -30
```

期待する結果は次のとおり。

- 最後に`Build complete!`が出る
- `warning:`の行が1つもない

違ったら、次のものを返す。

- `error:`と`warning:`の行を、前後3行ごとすべて貼る
- パッケージを取れないエラーなら、その行と`swift --version`の出力を貼る

## 1-2. Swiftのテストを動かす

```sh
swift test 2>&1 | tail -30
```

期待する結果は次のとおり。

テストはSwift Testingで書いてある。`Test run with N tests passed`の行が出て、`failed`を含む行がない。XCTestの側の`Executed 0 tests`は気にしなくてよい。

違ったら、次のものを返す。

`failed`を含む行と、その前後の`Expectation failed`などの行をすべて貼る。

## 1-3. アプリを作る

```sh
scripts/build-app.sh 2>&1 | tail -20
ls "build/Voice Screen Agent.app/Contents/MacOS"
```

`scripts/build-app.sh`は、Swiftのアプリと、Rustの`vsa`を両方リリース版でビルドし、`.app`に入れて署名する。初回はRustのビルドに数分かかる。

期待する結果は次のとおり。

- `codesign --verify`の行が2つとも`valid on disk`と`satisfies its Designated Requirement`になる
- 最後に`作成：build/Voice Screen Agent.app`が出る
- `ls`で`Voice Screen Agent`と`vsa`の2つが見える

違ったら、次のものを返す。

止まったところのエラーの行を貼る。Rustのリンクのエラー（`Undefined symbols`）なら、そこに出た記号の名前をすべて貼る。

## 1-4. アプリを起動する

TextEditを開き、空の書類を1つ作っておく。そのあとアプリを起動する。

```sh
open "build/Voice Screen Agent.app"
```

期待する結果は次のとおり。

- メニューバーに、矢印のアイコン（`cursorarrow.rays`）か、丸に感嘆符のアイコン（`exclamationmark.circle`）が出る
- Dockにはアイコンが出ない
- APIキーと許可がまだないので、丸に感嘆符のアイコンでよい

違ったら、次のものを返す。

- アイコンが出なければ、次を実行して出力を貼る

  ```sh
  pgrep -fl "Voice Screen Agent"
  log show --last 2m --predicate 'process == "Voice Screen Agent"' | tail -30
  ```

## 1-5. サーバーが起動したことを確かめる

アプリは起動すると、中の`vsa`を`vsa serve --live ...`として動かす。次で確かめる。

```sh
pgrep -fl "vsa serve"
cat "$HOME/Library/Application Support/voice-screen-agent/server.json"; echo
TOKEN="$(cat "$HOME/Library/Application Support/voice-screen-agent/api-token")"
curl -sS http://127.0.0.1:47821/v1/health -H "Authorization: Bearer $TOKEN"; echo
curl -sS http://127.0.0.1:47821/v1/status -H "Authorization: Bearer $TOKEN"; echo
```

`TOKEN`の中身は画面に出さない。`server.json`にはポートとプロセスIDだけが入っていて、貼ってよい。

期待する結果は次のとおり。

- `pgrep`が、`.app`の中の`vsa serve --live --keys-stdin --protect-pid ...`を1行だけ出す
- `server.json`の`pid`が、`pgrep`の番号と同じになる
- `/v1/health`が`{"ok":true,"version":"0.1.0"}`を返す
- `/v1/status`の`live`が`true`、`autonomy`が`auto`になる。APIキーがまだないので、`ready`は`false`で、`problems`に`missing_key`が入る

違ったら、次のものを返す。

- `pgrep`が何も出さないなら、パネルの状態の1行（「サーバーが動いていません」など）を写す
- `curl`がつながらないなら、そのエラーの文を貼る
- `401`が返るなら、そう書く（トークンの値は貼らない）

## 1-6. APIキーを保存する

1. メニューバーのアイコンを押し、パネルの「設定…」を押す
2. 「モデル」の区画の「APIキー」の欄に、AnthropicのAPIキーを貼り付ける
3. 「キーを保存」を押す

キーはキーチェーンに入り、すぐサーバーに渡る。

期待する結果は次のとおり。

- 「APIキー」の行が「保存済み」になる
- 1-5の`/v1/status`をもう一度実行すると、`problems`から`missing_key`が消える。許可がまだなので、`permission`は残る

違ったら、次のものを返す。

- 「キーチェーンを使えませんでした（…）」が出たら、その文を写す
- `missing_key`が残るなら、`/v1/status`の出力を貼る

## 1-7. 許可を与える

1. 設定の「許可」の区画で、「画面収録」「アクセシビリティ」「入力監視」の3つの「許可を求める」を順に押す
2. 出てきたダイアログか、「システム設定を開く」で開いた画面で、「Voice Screen Agent」をオンにする
3. パネルの「終了」でアプリを終了する
4. `open "build/Voice Screen Agent.app"`で開き直し、設定の「許可」を開く

許可を与える相手は「Voice Screen Agent」である。`vsa`やターミナルではない。

期待する結果は次のとおり。

- 一覧に出る名前が「Voice Screen Agent」である
- 開き直したあと、3つとも「許可済み」になる
- メニューバーのアイコンが矢印（`cursorarrow.rays`）になり、パネルの状態の1行が「待機中」になる
- 1-5の`/v1/status`が`"ready":true`と`"problems":[]`を返す

違ったら、次のものを返す。

- 一覧に出た名前が違えば、その名前を書く
- 開き直しても「未許可」が残る項目があれば、その項目名と、システム設定でオンになっているかを書く
- `/v1/status`の`problems`をそのまま貼る

## 1-8. 終了でサーバーが残らないことを確かめる

[APP.md](../APP.md)の「実機で確かめること」の4と同じ確認である。

1. 設定の「動作」の区画で「最大ターン数」を1つ増やし、「保存」を押す
2. 「保存しました。サーバーを起動し直します」が出たら、すぐパネルの「終了」を押す
3. 10秒待ってから、次を実行する

```sh
pgrep -fl "vsa serve"; ls "$HOME/Library/Application Support/voice-screen-agent/"
```

終わったら、アプリを開き直し、「最大ターン数」を元の値に戻して「保存」を押す。

期待する結果は次のとおり。

- `pgrep`が何も出さない
- `ls`に`server.json`がなく、`api-token`だけが残る

違ったら、次のものを返す。

`pgrep`と`ls`の出力を貼る。プロセスが残っていたら、`kill <番号>`で止めてから次へ進む。
