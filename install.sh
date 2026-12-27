#!/bin/bash
# Builds CD Copy on this Mac and puts it in your Applications folder.
set -e
cd "$(dirname "$0")"
[ -f "$HOME/.cargo/env" ] && . "$HOME/.cargo/env"

if [ "$(uname)" != "Darwin" ]; then echo "This installer is for a Mac."; exit 1; fi
if ! xcode-select -p >/dev/null 2>&1; then
  echo "Your Mac needs Apple's free command line tools first."
  echo "Click Install in the window that opens, wait for it to finish, then run this again."
  xcode-select --install || true
  exit 1
fi
if ! command -v cargo >/dev/null; then
  echo "Rust isn't installed. Paste this, then run this installer again:"
  echo "curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y"
  exit 1
fi

# The window library needs Rust 1.95 or newer.
MINOR=$(rustc --version | sed -E 's/^rustc 1\.([0-9]+).*/\1/')
if [ "$MINOR" -lt 95 ] 2>/dev/null; then
  if command -v rustup >/dev/null; then
    echo "Updating Rust..."
    rustup update stable
    export RUSTUP_TOOLCHAIN=stable
  else
    echo "Your Rust is too old (needs 1.95 or newer). Update it, then run this again."
    exit 1
  fi
fi

echo "Building CD Copy. The first time takes a few minutes..."
export CARGO_TARGET_DIR="$PWD/target"
cargo build --release --locked

APP="$HOME/Applications/CD Copy.app"
mkdir -p "$APP/Contents/MacOS"
rm -f "$APP/Contents/MacOS/cdcopy"
cp target/release/cdcopy "$APP/Contents/MacOS/cdcopy"
cat > "$APP/Contents/Info.plist" <<'PLIST'
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleName</key><string>CD Copy</string>
  <key>CFBundleDisplayName</key><string>CD Copy</string>
  <key>CFBundleIdentifier</key><string>local.cdcopy</string>
  <key>CFBundleExecutable</key><string>cdcopy</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleShortVersionString</key><string>1.0.0</string>
  <key>CFBundleVersion</key><string>1</string>
  <key>NSHighResolutionCapable</key><true/>
  <key>NSRemovableVolumesUsageDescription</key><string>CD Copy reads your CDs and saves them to your SSD.</string>
  <key>NSDesktopFolderUsageDescription</key><string>CD Copy saves your CDs to the folder you choose.</string>
  <key>NSDocumentsFolderUsageDescription</key><string>CD Copy saves your CDs to the folder you choose.</string>
  <key>NSDownloadsFolderUsageDescription</key><string>CD Copy saves your CDs to the folder you choose.</string>
</dict>
</plist>
PLIST
codesign --force --sign - "$APP"

echo
echo "Done. CD Copy is in the Applications folder inside your home folder."
[ -n "$NO_OPEN" ] || open "$APP"
