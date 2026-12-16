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

# Swift のアプリ
swift build -c release --product VoiceScreenAgentApp
BIN="$(swift build -c release --show-bin-path)/VoiceScreenAgentApp"

# Rust のエージェント本体（ローカルAPIのサーバー）
cargo build --release -p vsa-cli
HELPER="target/release/vsa"

rm -rf "$APP"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
cp "$BIN" "$APP/Contents/MacOS/Voice Screen Agent"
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
  codesign --force --options runtime --sign "$SIGN_IDENTITY" "$APP"
else
  # アドホック署名の既定の要件はバイナリのハッシュで、ビルドし直すたびに変わり、許可が外れる。
  # 要件を識別子にしておき、ビルドし直しても同じアプリとして扱われるようにする。
  # ただし同じ識別子を名乗る別のバイナリも許可とキーチェーンの項目を使えるため、普段使いでは SIGN_IDENTITY を渡す
  codesign --force --options runtime --sign - --identifier "$HELPER_ID" \
    --requirements "=designated => identifier \"$HELPER_ID\"" "$APP/Contents/MacOS/vsa"
  codesign --force --options runtime --sign - \
    --requirements "=designated => identifier \"$APP_ID\"" "$APP"
fi
codesign --verify --verbose "$APP/Contents/MacOS/vsa"
codesign --verify --verbose "$APP"
echo "作成：$APP"

if [[ "${1:-}" == "--install" ]]; then
  osascript -e "quit app id \"$APP_ID\"" 2>/dev/null || true
  rm -rf "/Applications/Voice Screen Agent.app"
  cp -R "$APP" "/Applications/Voice Screen Agent.app"
  echo "配置：/Applications/Voice Screen Agent.app"
fi
