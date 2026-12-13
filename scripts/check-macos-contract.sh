#!/usr/bin/env bash
# Checks what NyPi.app reads and writes of the board's wire types against the golden contract
# fixture, crates/nypi-board-proto/contract/golden.json (decision D123): first that the app reads
# JSON only where it may (the board's wire in apps/macos/BoardWire.swift, the home's own files in
# apps/macos/Home.swift; decision D158), then compiles BoardWire.swift (Foundation only) with the
# check in scripts/macos-contract/ and runs it. The second part needs macOS with the Swift
# toolchain; nothing is downloaded and the app is not built.
set -euo pipefail

root="$(cd "$(dirname "$0")/.." && pwd)"

# JSON is read and written in two files only: anywhere else it would be a reader of the board's
# wire the contract does not compile, or a home file read beside the others.
stray="$(grep -nE 'JSONSerialization|JSONDecoder|JSONEncoder' "$root"/apps/macos/*.swift \
    | grep -vE '^[^:]*/apps/macos/(BoardWire|Home)\.swift:' || true)"
if [[ -n "$stray" ]]; then
    echo "NyPi.app reads or writes JSON outside BoardWire.swift (the board's wire) and Home.swift (the home's files) (decisions D123, D158):" >&2
    echo "$stray" | sed "s|^$root/|  |" >&2
    exit 1
fi

if [[ "$(uname)" != Darwin ]]; then
    echo "NyPi.app's contract is checked on macOS only." >&2
    exit 0
fi
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

swiftc -swift-version 5 -sdk "$(xcrun --show-sdk-path)" -o "$work/check-macos-contract" \
    "$root/apps/macos/BoardWire.swift" "$root/apps/macos/Home.swift" "$root/apps/macos/Words.swift" \
    "$root/apps/macos/Notifications.swift" "$root/scripts/macos-contract/main.swift"
"$work/check-macos-contract" "$root/crates/nypi-board-proto/contract/golden.json"
