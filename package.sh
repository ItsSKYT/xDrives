#!/bin/bash
# Buduje program i składa pliki do wydania w katalogu dist/.
set -euo pipefail
cd "$(dirname "$0")"
VER=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
rm -rf dist
mkdir dist
case "$(uname -s)" in
Darwin)
  ./macos.sh
  ARCH=$(lipo -archs target/xDrives.app/Contents/MacOS/xdrives)
  [ "$ARCH" = x86_64 ] && ARCH=x64
  D=$(mktemp -d)
  cp -R target/xDrives.app "$D/"
  ln -s /Applications "$D/Applications"
  # Na serwerach CI hdiutil bywa chwilowo zajęty.
  for i in 1 2 3 4 5; do
    hdiutil create -volname xDrives -srcfolder "$D" -ov -format UDZO "dist/xDrives-$VER-macos-$ARCH.dmg" && break
    [ $i = 5 ] && exit 1
    sleep 5
  done
  ;;
Linux)
  cargo build --release -p xdrives
  ARCH=$(uname -m)
  [ "$ARCH" = x86_64 ] && DEB=amd64 || DEB=arm64
  tar -C target/release -czf "dist/xDrives-$VER-linux-$ARCH.tar.gz" xdrives
  R=$(mktemp -d)
  install -Dm755 target/release/xdrives "$R/usr/bin/xdrives"
  install -Dm644 crates/app/assets/icon256.png "$R/usr/share/icons/hicolor/256x256/apps/xdrives.png"
  install -Dm644 LICENSE "$R/usr/share/doc/xdrives/copyright"
  mkdir -p "$R/usr/share/applications" "$R/DEBIAN"
  chmod 755 "$R"
  cat > "$R/usr/share/applications/xdrives.desktop" <<D
[Desktop Entry]
Type=Application
Name=xDrives
Comment=Remote drives
Comment[pl]=Dyski zdalne
Exec=xdrives
Icon=xdrives
Terminal=false
Categories=Network;FileTransfer;
StartupWMClass=xdrives
D
  cat > "$R/DEBIAN/control" <<D
Package: xdrives
Version: $VER
Architecture: $DEB
Maintainer: SKYT <noreply@github.com>
Section: net
Priority: optional
Depends: libc6 (>= 2.35), fuse3, libxcb1, libxcb-xkb1, libxkbcommon0, libxkbcommon-x11-0
Recommends: mesa-vulkan-drivers, xdg-utils
Homepage: https://github.com/ItsSKYT/xDrives
Description: Remote servers and cloud storage as native drives
D
  dpkg-deb --root-owner-group --build "$R" "dist/xDrives-$VER-linux-$ARCH.deb"
  ;;
*)
  cargo build --release -p xdrives
  cp target/release/xdrives.exe "dist/xDrives-$VER-windows-x64.exe"
  ;;
esac
ls -la dist
