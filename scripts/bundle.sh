#!/bin/bash
# Builds a release "AI Slope.app" in target/ (signed with an Apple Development identity if there is one, ad hoc otherwise).
# Its bundle id and data folders keep the old DiskBar names, so settings,
# saved API keys and notification permission carry over.
# Usage: scripts/bundle.sh [--universal]
set -euo pipefail
cd "$(dirname "$0")/.."

APP="target/AI Slope.app"
# Source paths in the binary (Rust keeps them for error messages) start at
# ~ or the repository, not at this Mac's home folder.
export RUSTFLAGS="${RUSTFLAGS:-} --remap-path-prefix=$HOME=~ --remap-path-prefix=$PWD=."
BIN=target/release/aislope

if [[ "${1:-}" == "--universal" ]]; then
  rustup target add aarch64-apple-darwin x86_64-apple-darwin >/dev/null
  cargo build --release --target aarch64-apple-darwin
  cargo build --release --target x86_64-apple-darwin
  mkdir -p target/release
  lipo -create -output "$BIN" \
    target/aarch64-apple-darwin/release/aislope \
    target/x86_64-apple-darwin/release/aislope
else
  cargo build --release
fi

rm -rf "$APP"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
cp "$BIN" "$APP/Contents/MacOS/DiskBar"
# The app icon (assets/icon.svg, made into AppIcon.icns).
cp assets/AppIcon.icns "$APP/Contents/Resources/AppIcon.icns"
# The companion Claude Code mod, as a one-plugin marketplace the app's
# "Set up" button registers with Claude Code.
MOD="$APP/Contents/Resources/claude-mod"
mkdir -p "$MOD/.claude-plugin" "$MOD/mod"
cp .claude-plugin/marketplace.json "$MOD/.claude-plugin/"
cp -R mod/session-resources "$MOD/mod/"
rm -rf "$MOD/mod/session-resources/hooks/register.test.tsx" "$MOD/mod/session-resources/.claude-plugin/types"

cat > "$APP/Contents/Info.plist" <<'EOF'
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleName</key><string>AI Slope</string>
  <key>CFBundleDisplayName</key><string>AI Slope</string>
  <key>CFBundleIdentifier</key><string>dev.diskbar.DiskBar</string>
  <key>CFBundleExecutable</key><string>DiskBar</string>
  <key>CFBundleIconFile</key><string>AppIcon</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleShortVersionString</key><string>0.1.0</string>
  <key>CFBundleVersion</key><string>1</string>
  <key>LSMinimumSystemVersion</key><string>13.0</string>
  <key>LSUIElement</key><true/>
  <key>NSUserNotificationAlertStyle</key><string>alert</string>
  <key>NSHighResolutionCapable</key><true/>
</dict>
</plist>
EOF

# Sign with this Mac's Apple Development identity when there is one, so the
# Keychain sees the same app after every rebuild; ad hoc otherwise.
# AISLOPE_SIGN_ID overrides the choice ("-" for ad hoc).
SIGN_ID="${AISLOPE_SIGN_ID:-$(security find-identity -v -p codesigning 2>/dev/null | awk '/Apple Development/ {print $2; exit}')}"
codesign --force --sign "${SIGN_ID:--}" "$APP"
echo "Built $APP ($(du -sh "$APP" | cut -f1))"
