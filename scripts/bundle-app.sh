#!/bin/sh
# Build the menu bar app and wrap it as target/VoiceScreenAgent.app.
#
# Usage (on a Mac, from anywhere in the repository):
#   scripts/bundle-app.sh
#
# Environment:
#   VSA_SIGN_IDENTITY   codesign identity (default "-": ad-hoc).
#   VSA_CARGO_FEATURES  cargo features for vsa-app (default "runtime", the agent).
#
# Privacy permissions (Screen Recording, Accessibility, Input Monitoring)
# are granted to the app's code signature. An ad-hoc signature changes on
# every build, so after a rebuild macOS may ask for the permissions again
# (or list the app twice in System Settings: remove the old entry), and the
# Keychain may ask once more before it hands over the saved API key. Signing
# with a stable certificate avoids that: create a self-signed "Code Signing"
# certificate in Keychain Access (Certificate Assistant > Create a
# Certificate...), then run
#   VSA_SIGN_IDENTITY="<certificate name>" scripts/bundle-app.sh
set -eu

cd "$(dirname "$0")/.."

APP_NAME="VoiceScreenAgent"
BUNDLE_ID="com.knk1313.voice-screen-agent"
BIN_NAME="vsa-menubar"
IDENTITY="${VSA_SIGN_IDENTITY:--}"
FEATURES="${VSA_CARGO_FEATURES-runtime}"

if [ "$(uname -s)" != "Darwin" ]; then
    echo "bundle-app.sh: the app bundle can only be built on macOS." >&2
    exit 1
fi

if [ -n "$FEATURES" ]; then
    cargo build --release -p vsa-app --features "$FEATURES"
else
    cargo build --release -p vsa-app
fi

# The version of the vsa-app package, e.g. "0.1.0" (the part of the package
# id after its last '@' or '#').
PKGID="$(cargo pkgid -p vsa-app)"
VERSION="${PKGID##*[@#]}"
case "$VERSION" in
    [0-9]*) ;;
    *)
        echo "bundle-app.sh: cannot read the version from '$PKGID'" >&2
        exit 1
        ;;
esac

TARGET_DIR="${CARGO_TARGET_DIR:-target}"
BIN="$TARGET_DIR/release/$BIN_NAME"
APP="$TARGET_DIR/$APP_NAME.app"

if [ ! -x "$BIN" ]; then
    echo "bundle-app.sh: $BIN was not built" >&2
    exit 1
fi

rm -rf "$APP"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
cp "$BIN" "$APP/Contents/MacOS/$BIN_NAME"

cat > "$APP/Contents/Info.plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
	<key>CFBundleIdentifier</key>
	<string>$BUNDLE_ID</string>
	<key>CFBundleName</key>
	<string>$APP_NAME</string>
	<key>CFBundleDisplayName</key>
	<string>$APP_NAME</string>
	<key>CFBundleExecutable</key>
	<string>$BIN_NAME</string>
	<key>CFBundlePackageType</key>
	<string>APPL</string>
	<key>CFBundleInfoDictionaryVersion</key>
	<string>6.0</string>
	<key>CFBundleShortVersionString</key>
	<string>$VERSION</string>
	<key>CFBundleVersion</key>
	<string>$VERSION</string>
	<key>LSMinimumSystemVersion</key>
	<string>14.0</string>
	<key>LSUIElement</key>
	<true/>
	<key>NSHighResolutionCapable</key>
	<true/>
	<key>NSMicrophoneUsageDescription</key>
	<string>VoiceScreenAgent listens for spoken tasks when you use voice input.</string>
</dict>
</plist>
EOF

printf 'APPL????' > "$APP/Contents/PkgInfo"

codesign --force --sign "$IDENTITY" --identifier "$BUNDLE_ID" "$APP"
codesign --verify --verbose=1 "$APP"

cat <<EOF

Built $APP (version $VERSION, signed with identity "$IDENTITY").

Open it:
  open "$APP"
(or copy it to /Applications first and open it from there.)

Then click the icon in the menu bar, open Settings, paste your API key,
press "Request..." and turn these on for "$APP_NAME" in
System Settings > Privacy & Security:
  - Screen Recording (Screen & System Audio Recording)
  - Accessibility
  - Input Monitoring
Quit and reopen the app after granting Screen Recording and Input Monitoring.
EOF
