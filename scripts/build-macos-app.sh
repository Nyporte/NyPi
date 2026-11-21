#!/usr/bin/env bash
# Builds NyPi.app (decision D103) into dist/NyPi.app and packs it as the macOS release archive
# dist/nypi-<version>-<arch>-apple-darwin.tar.gz: the app icon and menu-bar icons
# (scripts/make-icon.swift --app), the board's page (scripts/build-board.sh), nypi itself
# (cargo build --release -p nypi-cli), and the Swift/AppKit shell in apps/macos (plain swiftc, no
# Xcode project and no packages to download), signed with APPLE_SIGNING_IDENTITY or ad hoc.
#
#   NYPI_BINARY=<path>   use this nypi instead of building one (it must have the board in it)
#   NYPI_SKIP_BOARD=1    the board's page is built already (crates/nypi-cli/assets/board/)
set -euo pipefail

root="$(cd "$(dirname "$0")/.." && pwd)"
cd "$root"
if [[ "$(uname)" != Darwin ]]; then
    echo "NyPi.app is built on macOS only." >&2
    exit 1
fi

version="$(sed -n '/^\[workspace.package\]/,/^\[/s/^version = "\(.*\)"/\1/p' Cargo.toml)"
case "$(uname -m)" in
    arm64) arch=aarch64; swift_arch=arm64 ;;
    x86_64) arch=x86_64; swift_arch=x86_64 ;;
    *) echo "no macOS build for $(uname -m)" >&2; exit 1 ;;
esac
target="$arch-apple-darwin"
dist="$root/dist"
app="$dist/NyPi.app"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

echo "Rendering the icons…"
swift scripts/make-icon.swift --app "$work/icons"

if [[ -n "${NYPI_BINARY:-}" ]]; then
    binary="$NYPI_BINARY"
else
    if [[ "${NYPI_SKIP_BOARD:-}" != 1 ]]; then
        ./scripts/build-board.sh
    fi
    cargo build --release -p nypi-cli
    binary="$root/target/release/nypi"
fi

echo "Compiling the app…"
swiftc -O -swift-version 5 -target "$swift_arch-apple-macos14.0" -o "$work/NyPiApp" apps/macos/*.swift

echo "Assembling $app…"
rm -rf "$app"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
# The app's own executable is NyPiApp: a disk that ignores case would take NyPi for nypi.
cp "$work/NyPiApp" "$app/Contents/MacOS/NyPiApp"
cp "$binary" "$app/Contents/MacOS/nypi"
chmod 755 "$app/Contents/MacOS/NyPiApp" "$app/Contents/MacOS/nypi"
cp "$work/icons/AppIcon.icns" "$work/icons"/MenuBarIcon*.png "$app/Contents/Resources/"
printf 'APPL????' > "$app/Contents/PkgInfo"
cat > "$app/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleIdentifier</key><string>dev.nypi.app</string>
  <key>CFBundleName</key><string>NyPi</string>
  <key>CFBundleDisplayName</key><string>NyPi</string>
  <key>CFBundleExecutable</key><string>NyPiApp</string>
  <key>CFBundleIconFile</key><string>AppIcon</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleShortVersionString</key><string>$version</string>
  <key>CFBundleVersion</key><string>$version</string>
  <key>CFBundleInfoDictionaryVersion</key><string>6.0</string>
  <key>LSMinimumSystemVersion</key><string>14.0</string>
  <key>LSApplicationCategoryType</key><string>public.app-category.productivity</string>
  <key>NSPrincipalClass</key><string>NSApplication</string>
  <key>NSHighResolutionCapable</key><true/>
  <key>NSSupportsAutomaticTermination</key><false/>
  <key>NSSupportsSuddenTermination</key><false/>
  <key>NSAppTransportSecurity</key><dict><key>NSAllowsLocalNetworking</key><true/></dict>
</dict>
</plist>
PLIST
plutil -lint "$app/Contents/Info.plist" >/dev/null

echo "Signing…"
codesign --force --deep --sign "${APPLE_SIGNING_IDENTITY:--}" "$app"
codesign --verify --deep --strict "$app"

said="$("$app/Contents/MacOS/nypi" --version)"
case "$said" in
    "nypi $version"*) echo "$said" ;;
    *) echo "the app's nypi says \"$said\", not nypi $version" >&2; exit 1 ;;
esac

archive="$dist/nypi-$version-$target.tar.gz"
# No ._ files for extended attributes: they are no part of the app and would break its seal.
COPYFILE_DISABLE=1 tar -C "$dist" -czf "$archive" NyPi.app
echo "Built $app and $archive ($(du -sh "$archive" | awk '{print $1}'))."
