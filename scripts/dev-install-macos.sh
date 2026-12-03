#!/usr/bin/env bash
# Fast local macOS build, install, and restart for development iteration.
# Uses Cargo's incremental `local` profile (no ThinLTO), skips rebuilding the board page, icons,
# and Swift shell when unchanged, and swaps /Applications/NyPi.app atomically before restarting
# the LaunchAgent supervisor and NyPi.app.
#
#   --board     force rebuilding crates/nypi-board-ui even if assets look up to date
#   --release   build with the full release profile (ThinLTO + strip) instead of `local`
#   --no-open   restart the background supervisor without opening the NyPi.app window
set -euo pipefail

root="$(cd "$(dirname "$0")/.." && pwd)"
cd "$root"
if [[ "$(uname)" != Darwin ]]; then
    echo "scripts/dev-install-macos.sh is for macOS only." >&2
    exit 1
fi

profile="local"
force_board=0
open_app=1
for arg in "$@"; do
    case "$arg" in
        --board) force_board=1 ;;
        --release) profile="release" ;;
        --no-open) open_app=0 ;;
        -h|--help)
            sed -n '2,10p' "$0" | sed 's/^# \{0,1\}//'
            exit 0
            ;;
        *) echo "unknown flag: $arg" >&2; exit 1 ;;
    esac
done

apps="/Applications"
if [[ -d "$HOME/Applications/NyPi.app" && ! -d /Applications/NyPi.app ]]; then
    apps="$HOME/Applications"
elif [[ ! -w "$apps" ]]; then
    apps="$HOME/Applications"
fi
installed="$apps/NyPi.app"
board_index="$root/crates/nypi-cli/assets/board/index.html"

need_board=$force_board
if [[ ! -f "$board_index" ]]; then
    need_board=1
else
    # Everything the page is built from: its sources, its static files (icons, the manifest), its
    # dependencies, and the configuration Vite, Tailwind, PostCSS, and TypeScript read.
    ui="$root/crates/nypi-board-ui"
    board_inputs=("$ui/src" "$ui/static" "$ui/index.html" "$ui/package.json" "$ui/package-lock.json")
    for config in "$ui"/vite.config.* "$ui"/tailwind.config.* "$ui"/postcss.config.* "$ui"/tsconfig*.json; do
        if [[ -e "$config" ]]; then board_inputs+=("$config"); fi
    done
    if [[ -n "$(find "${board_inputs[@]}" -newer "$board_index" 2>/dev/null | head -n 1)" ]]; then
        need_board=1
    fi
fi
if [[ "$need_board" -eq 1 ]]; then
    echo "Building board UI…"
    ./scripts/build-board.sh
fi

echo "Building nypi (--profile $profile)…"
cargo build --profile "$profile" -p nypi-cli
binary="$root/target/$profile/nypi"

need_full_bundle=0
if [[ ! -x "$installed/Contents/MacOS/NyPiApp" || ! -f "$installed/Contents/Resources/AppIcon.icns" ]]; then
    need_full_bundle=1
else
    # What the bundle around nypi is made from: the shell's sources, the version in its Info.plist
    # (Cargo.toml), the script that assembles it, and the icons'.
    bundle_inputs=("$root"/apps/macos/*.swift "$root/Cargo.toml" "$root/scripts/build-macos-app.sh"
        "$root/scripts/make-icon.swift")
    if [[ -n "$(find "${bundle_inputs[@]}" -newer "$installed/Contents/MacOS/NyPiApp" 2>/dev/null | head -n 1)" ]]; then
        need_full_bundle=1
    fi
fi

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
staged="$work/NyPi.app"

if [[ "$need_full_bundle" -eq 1 ]]; then
    echo "Assembling full NyPi.app bundle…"
    NYPI_BINARY="$binary" NYPI_SKIP_BOARD=1 ./scripts/build-macos-app.sh
    cp -a "$root/dist/NyPi.app" "$staged"
else
    echo "Updating nypi inside existing NyPi.app bundle…"
    cp -a "$installed" "$staged"
    cp "$binary" "$staged/Contents/MacOS/nypi"
    chmod 755 "$staged/Contents/MacOS/nypi"
    codesign --force --deep --sign "${APPLE_SIGNING_IDENTITY:--}" "$staged" >/dev/null
    codesign --verify --deep --strict "$staged"
fi

"$staged/Contents/MacOS/nypi" --version

uid="$(id -u)"
plist="$HOME/Library/LaunchAgents/dev.nypi.supervisor.plist"
home="${NYPI_HOME:-$HOME/.nypi}"

# `pgrep -f` and `pkill -f` take a regular expression: the path's own dots, pluses, or brackets are
# escaped, so only a command line that holds this very path is matched.
installed_pattern="$(printf '%s' "$installed/Contents/MacOS/" | sed 's/[][\.*^$+?(){}|]/\\&/g')"

echo "Stopping running NyPi services…"
osascript -e 'tell application "NyPi" to quit' 2>/dev/null || true
pkill -x NyPiApp 2>/dev/null || true
launchctl bootout "gui/$uid/dev.nypi.supervisor" 2>/dev/null || true
for _ in $(seq 1 40); do
    if ! launchctl print "gui/$uid/dev.nypi.supervisor" >/dev/null 2>&1 \
        && ! pgrep -f "$installed_pattern" >/dev/null 2>&1; then
        break
    fi
    sleep 0.2
done
pkill -TERM -f "$installed_pattern" 2>/dev/null || true
sleep 0.3

echo "Installing into $installed…"
mkdir -p "$apps" "$home/bin" "$HOME/.local/bin"
rm -rf "$apps/.NyPi.app.new" "$apps/.NyPi.app.old"
cp -a "$staged" "$apps/.NyPi.app.new"
xattr -dr com.apple.quarantine "$apps/.NyPi.app.new" 2>/dev/null || true
if [[ -d "$installed" ]]; then
    mv "$installed" "$apps/.NyPi.app.old"
fi
mv "$apps/.NyPi.app.new" "$installed"
rm -rf "$apps/.NyPi.app.old"
ln -sfn "$installed/Contents/MacOS/nypi" "$home/bin/nypi"
ln -sfn "$installed/Contents/MacOS/nypi" "$HOME/.local/bin/nypi"

if [[ -f "$plist" ]]; then
    echo "Starting supervisor LaunchAgent…"
    launchctl bootstrap "gui/$uid" "$plist"
    sleep 1.5
fi
if [[ "$open_app" -eq 1 ]]; then
    open "$installed"
fi
echo "Done."
