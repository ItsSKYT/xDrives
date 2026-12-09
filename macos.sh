#!/bin/sh
# Buduje target/xDrives.app. Uruchamiać na Macu: ./macos.sh
set -e
cd "$(dirname "$0")"
# TARGET pozwala zbudować wersję dla Intela na Apple Silicon i odwrotnie.
cargo build --release -p xdrives ${TARGET:+--target "$TARGET"}
APP=target/xDrives.app
VER=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
rm -rf "$APP"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
cp "target/${TARGET:+$TARGET/}release/xdrives" "$APP/Contents/MacOS/xdrives"
cp crates/app/assets/icon.icns "$APP/Contents/Resources/icon.icns"
cat > "$APP/Contents/Info.plist" <<P
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>CFBundleName</key><string>xDrives</string>
<key>CFBundleDisplayName</key><string>xDrives</string>
<key>CFBundleIdentifier</key><string>dev.xdrives.app</string>
<key>CFBundleExecutable</key><string>xdrives</string>
<key>CFBundleIconFile</key><string>icon</string>
<key>CFBundlePackageType</key><string>APPL</string>
<key>CFBundleShortVersionString</key><string>$VER</string>
<key>CFBundleVersion</key><string>$VER</string>
<key>LSMinimumSystemVersion</key><string>12.0</string>
<key>NSHighResolutionCapable</key><true/>
<key>NSHumanReadableCopyright</key><string>© 2026 SKYT</string>
</dict></plist>
P
# Podpis lokalny: bez niego macOS na Apple Silicon nie uruchomi programu.
codesign --force --sign - "$APP"
echo "Gotowe: $APP"
