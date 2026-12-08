#!/bin/bash
# Makes "AI Slope <version>.dmg" in target/: the app for Intel and Apple
# Silicon Macs, beside a shortcut to Applications to drag it onto.
#
# With a "Developer ID Application" certificate in the Keychain the app and
# the disk image are signed for other people's Macs, and the last step,
# notarizing, is printed for you to run. Without one the image is signed
# like a local build: fine on this Mac, blocked by Gatekeeper on others.
# AISLOPE_RELEASE_ID overrides the certificate ("-" for ad hoc).
# For a build others download before there is a Developer ID, sign it ad hoc
# (AISLOPE_SIGN_ID=- scripts/dmg.sh): a development certificate names its
# owner's Apple ID in the signature.
# Usage: scripts/dmg.sh
set -euo pipefail
cd "$(dirname "$0")/.."

scripts/bundle.sh --universal
VERSION=$(awk -F'"' '/^version/ {print $2; exit}' Cargo.toml)
DMG="target/AI Slope $VERSION.dmg"
STAGE=$(mktemp -d)
trap 'rm -rf "$STAGE"' EXIT
# A copy is signed, so the app in target/ keeps the signature the Keychain knows.
cp -R "target/AI Slope.app" "$STAGE/AI Slope.app"
ln -s /Applications "$STAGE/Applications"

RELEASE_ID="${AISLOPE_RELEASE_ID:-$(security find-identity -v -p codesigning 2>/dev/null | awk '/Developer ID Application/ {print $2; exit}')}"
if [[ -n "$RELEASE_ID" && "$RELEASE_ID" != "-" ]]; then
  # Notarizing needs the hardened runtime and a signing time from Apple.
  codesign --force --options runtime --timestamp --sign "$RELEASE_ID" "$STAGE/AI Slope.app"
fi

rm -f "$DMG"
hdiutil create -quiet -volname "AI Slope" -srcfolder "$STAGE" -fs HFS+ -format UDZO "$DMG"

if [[ -n "$RELEASE_ID" && "$RELEASE_ID" != "-" ]]; then
  codesign --force --timestamp --sign "$RELEASE_ID" "$DMG"
  echo "Built $DMG ($(du -sh "$DMG" | cut -f1)), signed for other Macs."
  echo "Last step, with your Apple ID (a keychain profile made by: xcrun notarytool store-credentials):"
  echo "  xcrun notarytool submit \"$DMG\" --keychain-profile <profile> --wait && xcrun stapler staple \"$DMG\""
else
  echo "Built $DMG ($(du -sh "$DMG" | cut -f1)). No Developer ID certificate: it opens on this Mac only."
fi
