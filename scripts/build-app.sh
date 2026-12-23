#!/usr/bin/env bash
# メニューバーのアプリとエージェント本体（vsa）をビルドし、build/Voice Screen Agent.app に包んで署名する。
#
# 使い方：
#   scripts/build-app.sh            # build/Voice Screen Agent.app を作る
#   scripts/build-app.sh --install  # 作ったうえで /Applications に置き換える
#
# 署名：環境変数 SIGN_IDENTITY があればその証明書で署名し、なければアドホック署名にする。
# アドホック署名でも、要件をバンドルIDにしてあるため、ビルドし直しても画面収録・アクセシビリティ・入力監視の許可が残る。
set -euo pipefail

cd "$(dirname "$0")/.."
APP="build/Voice Screen Agent.app"
APP_ID="io.github.knk1313.voice-screen-agent"
HELPER_ID="$APP_ID.vsa"
# Hardened Runtime では、この権利がないとマイクの許可を求めることもできない
ENTITLEMENTS="Resources/App.entitlements"

# Swift のアプリ
swift build -c release --product VoiceScreenAgentApp
BIN="$(swift build -c release --show-bin-path)/VoiceScreenAgentApp"

# Rust のエージェント本体（ローカルAPIのサーバー）
cargo build --release -p vsa-cli
HELPER="target/release/vsa"

rm -rf "$APP"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
cp "$BIN" "$APP/Contents/MacOS/Voice Screen Agent"
# swift build はSDKの版に最低動作環境の版を書くため、ボタンやスイッチが古いmacOSの見た目になる。使ったSDKの版に直す
MIN_OS="$(vtool -show-build "$APP/Contents/MacOS/Voice Screen Agent" | awk '$1 == "minos" { print $2; exit }')"
vtool -set-build-version macos "$MIN_OS" "$(xcrun --sdk macosx --show-sdk-version)" -replace -output "$APP/Contents/MacOS/Voice Screen Agent" "$APP/Contents/MacOS/Voice Screen Agent"
cp "$HELPER" "$APP/Contents/MacOS/vsa"
cp Resources/Info.plist "$APP/Contents/Info.plist"

# 署名の順番：中の vsa を先に署名し、最後にアプリ全体を署名する（外側の署名が中身の署名を封じるため）。
#
# 許可（TCC）の持ち主：vsa はアプリが子プロセスとして起動するため、macOS はアプリを「責任のあるプロセス」とみなし、
# 画面収録・アクセシビリティ・入力監視の許可をアプリ（io.github.knk1313.voice-screen-agent）に対して確かめる。
# vsa には別の識別子（…voice-screen-agent.vsa）を付け、ターミナルから単体で動かしたときと区別できるようにする。
# どちらも要件を識別子にしておき、ビルドし直してハッシュが変わっても、同じものとして扱われるようにする。
if [[ -n "${SIGN_IDENTITY:-}" ]]; then
  codesign --force --options runtime --sign "$SIGN_IDENTITY" --identifier "$HELPER_ID" "$APP/Contents/MacOS/vsa"
  codesign --force --options runtime --entitlements "$ENTITLEMENTS" --sign "$SIGN_IDENTITY" "$APP"
else
  # アドホック署名の既定の要件はバイナリのハッシュで、ビルドし直すたびに変わり、許可が外れる。
  # 要件を識別子にしておき、ビルドし直しても同じアプリとして扱われるようにする。
  # ただし同じ識別子を名乗る別のバイナリも許可とキーチェーンの項目を使えるため、普段使いでは SIGN_IDENTITY を渡す
  codesign --force --options runtime --sign - --identifier "$HELPER_ID" \
    --requirements "=designated => identifier \"$HELPER_ID\"" "$APP/Contents/MacOS/vsa"
  codesign --force --options runtime --entitlements "$ENTITLEMENTS" --sign - \
    --requirements "=designated => identifier \"$APP_ID\"" "$APP"
fi
codesign --verify --verbose "$APP/Contents/MacOS/vsa"
codesign --verify --verbose "$APP"
echo "作成：$APP"

if [[ "${1:-}" == "--install" ]]; then
  DEST="/Applications/Voice Screen Agent.app"
  # 置き場所のバンドルから動いているプロセス（アプリと、アプリが起動した vsa）のPID
  running() { pgrep -f "^$DEST/Contents/MacOS/" || true; }

  # 動いたまま置き換えると、古い版がメモリ上で動き続ける。先に止めてから置き換え、置いたあとで開き直す。
  # 「quit app id」は、バンドルを一度置き換えると動いているアプリに届かなくなる（エラー -600）ため、
  # 届かなければPIDに SIGTERM を送る。
  WAS_RUNNING=""
  if [[ -n "$(running)" ]]; then
    WAS_RUNNING=1
    osascript -e "quit app id \"$APP_ID\"" >/dev/null 2>&1 || true
    for _ in {1..20}; do
      [[ -z "$(running)" ]] && break
      sleep 0.5
    done
    PIDS="$(running)"
    if [[ -n "$PIDS" ]]; then
      kill -TERM $PIDS 2>/dev/null || true
      for _ in {1..20}; do
        [[ -z "$(running)" ]] && break
        sleep 0.5
      done
    fi
    if [[ -n "$(running)" ]]; then
      echo "エラー：動いている $DEST を止められなかったため、置き換えない（PID：$(running | xargs)）" >&2
      exit 1
    fi
  fi

  rm -rf "$DEST"
  cp -R "$APP" "$DEST"
  echo "配置：$DEST"
  if [[ -n "$WAS_RUNNING" ]]; then
    open "$DEST"
    echo "再起動：$DEST"
  fi
fi
