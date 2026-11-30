#!/usr/bin/env bash
# Checks what NyPi.app reads and writes of the board's wire types against the golden contract
# fixture, crates/nypi-board-proto/contract/golden.json (decision D123): compiles
# apps/macos/BoardWire.swift (Foundation only) with the check in scripts/macos-contract/ and runs
# it. macOS only, with the Swift toolchain; nothing is downloaded and the app is not built.
set -euo pipefail

root="$(cd "$(dirname "$0")/.." && pwd)"
if [[ "$(uname)" != Darwin ]]; then
    echo "NyPi.app's contract is checked on macOS only." >&2
    exit 0
fi
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

swiftc -swift-version 5 -sdk "$(xcrun --show-sdk-path)" -o "$work/check-macos-contract" \
    "$root/apps/macos/BoardWire.swift" "$root/scripts/macos-contract/main.swift"
"$work/check-macos-contract" "$root/crates/nypi-board-proto/contract/golden.json"
