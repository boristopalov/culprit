#!/bin/bash
# Builds Culprit and installs the app, the command line tool and the recorder.
set -euo pipefail
cd "$(dirname "$0")"

[[ "$(uname)" == Darwin ]] || { echo "Culprit records on macOS only." >&2; exit 1; }
[[ $EUID -ne 0 ]] || { echo "Run this without sudo; it asks when it needs to." >&2; exit 1; }
command -v cargo >/dev/null || { echo "Install Rust first: https://rustup.rs" >&2; exit 1; }

export MACOSX_DEPLOYMENT_TARGET=14.0 CARGO_TARGET_DIR="$PWD/target"
cargo build --release --locked

app="$HOME/Applications/Culprit.app"
rm -rf "$app"
mkdir -p "$app/Contents/MacOS"
cp target/release/culprit-app "$app/Contents/MacOS/Culprit"
cat > "$app/Contents/Info.plist" <<'PLIST'
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleIdentifier</key><string>dev.culprit.app</string>
  <key>CFBundleName</key><string>Culprit</string>
  <key>CFBundleExecutable</key><string>Culprit</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleShortVersionString</key><string>0.1.0</string>
  <key>LSMinimumSystemVersion</key><string>14.0</string>
  <key>NSHighResolutionCapable</key><true/>
</dict>
</plist>
PLIST
codesign --force --sign - "$app"

echo "Checking that recording works on this Mac (needs your password):"
sudo target/release/culprit doctor
sudo mkdir -p /usr/local/bin
sudo install -m 755 target/release/culprit /usr/local/bin/culprit
sudo /usr/local/bin/culprit install

echo
echo "Open Culprit from ~/Applications, or run: culprit"
