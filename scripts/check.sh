#!/usr/bin/env bash
# NyPi's checks, in one place (decision D151): what a change is held to before it is called done,
# what the pre-commit hook runs (scripts/githooks/pre-commit), and what CI runs
# (.github/workflows/ci.yml). A check is added, changed, or dropped here and nowhere else.
#
#   scripts/check.sh               every step, in the order below
#   scripts/check.sh page rust     only the steps named, still in that order
#   scripts/check.sh --staged      the steps that fit what is staged (the pre-commit hook's call)
#   scripts/check.sh --quiet ...   cargo and npm print what fails, not what passes
#   scripts/check.sh --list        the steps, one to a line
#
# The steps:
#   hygiene  Nothing of one user and no key is in the tree (decision D97).
#   page     The board's page (crates/nypi-board-ui): its type check, its tests, and its
#            production build into crates/nypi-cli/assets/board/ (scripts/build-board.sh).
#   macos    NyPi.app: it reads the board's JSON as the golden fixture has it
#            (scripts/check-macos-contract.sh), compiles, renders its icons, and its build script
#            parses. macOS with swiftc only; skipped elsewhere, where CI's macOS job runs it.
#   rust     cargo fmt --check, clippy with -D warnings, and the workspace's tests.
#
# The order is not free: `nypi` embeds the page's files as it compiles, so the page is built
# before any cargo step, and never while another cargo build or test of this checkout runs.
# Every step checks the working tree, unstaged and untracked files included.
#
# Cargo's own settings pass through: `CARGO_INCREMENTAL=0 scripts/check.sh` keeps a full run from
# filling the disk with incremental files, and CI sets it for every job.
set -euo pipefail

root="$(cd "$(dirname "$0")/.." && pwd)"
ui="$root/crates/nypi-board-ui"
cd "$root"

STEPS=(hygiene page macos rust)
quiet=()
staged=0
asked=()

usage() {
    # The comment at the top of this file, without its first line.
    sed -n '2,/^set -euo/p' "$0" | sed -e '$d' -e 's/^# \{0,1\}//'
}

for argument in "$@"; do
    case "$argument" in
        --staged) staged=1 ;;
        --quiet) quiet=(--quiet) ;;
        --list) printf '%s\n' "${STEPS[@]}"; exit 0 ;;
        -h|--help) usage; exit 0 ;;
        hygiene|page|macos|rust) asked+=("$argument") ;;
        *) echo "check.sh: no step or option named '$argument' (steps: ${STEPS[*]})" >&2; exit 2 ;;
    esac
done

# What a step leaves while it runs goes here, and goes with the run however it ends.
work="$(mktemp -d)"
step=""
say() {
    step="$1"
    printf '\n==> %s\n' "$step"
}
finish() {
    local status=$?
    rm -rf "$work"
    if [ $status -ne 0 ] && [ -n "$step" ]; then
        printf '\n❌ Failed at: %s\n' "$step" >&2
    fi
    exit $status
}
trap finish EXIT

# Which steps fit what is staged. Names end in NUL (`-z`), so none is split or quoted, whatever
# is in it; they are kept in a file rather than piped, since the loop sets this shell's variables.
staged_steps() {
    local file names="$work/staged"
    git diff --cached --name-only -z > "$names"
    # Docs and everything else: hygiene alone, which every commit gets.
    local page=0 macos=0 rust=0
    while IFS= read -r -d '' file; do
        case "$file" in
            crates/nypi-board-ui/*|scripts/build-board.sh)
                page=1 ;;
            # The page's types are rendered from the wire types, and NyPi.app reads their fixture.
            crates/nypi-board-proto/*)
                rust=1; page=1; macos=1 ;;
            crates/*|Cargo.toml|Cargo.lock|rustfmt.toml)
                rust=1 ;;
            apps/macos/*|scripts/macos-contract/*|scripts/check-macos-contract.sh|scripts/make-icon.swift|scripts/build-macos-app.sh)
                macos=1 ;;
            # The checks themselves changed: all of them are run once.
            scripts/check.sh|scripts/githooks/*)
                page=1; macos=1; rust=1 ;;
        esac
    done < "$names"
    asked=(hygiene)
    [ $page -eq 1 ] && asked+=(page)
    [ $macos -eq 1 ] && asked+=(macos)
    [ $rust -eq 1 ] && asked+=(rust)
    return 0
}

hygiene() {
    say "hygiene: nothing of one user, and no key, is in the tree (D97)"
    # The patterns are written so that this file does not match itself. Tracked files and those
    # not yet added are searched alike; what .gitignore names is not.
    if git grep -n -I -i --untracked -E 'ny[p]orte\.dev|ny[a]pi' -- . ; then
        echo "A personal domain or gateway name is in the tree." >&2
        return 1
    fi
    if git grep -n -I --untracked -E -e '-----BEGIN [A-Z ]*PRIVATE [K]EY-----' -- . ':!*tests*' ':!crates/nypi-vault/src/secrets.rs' ; then
        echo "A private key is in the tree." >&2
        return 1
    fi
    if git ls-files --cached --others --exclude-standard | grep -E '\.(pem|key)$|nypi-release\.key' ; then
        echo "A key file is in the tree." >&2
        return 1
    fi
}

page() {
    if ! command -v npm >/dev/null 2>&1; then
        say "page"
        echo "The board's page needs Node.js 20 or later with npm (https://nodejs.org)." >&2
        return 1
    fi
    say "page: dependencies"
    "$root/scripts/build-board.sh" --deps
    say "page: type check"
    (cd "$ui" && npm run ${quiet[@]+--silent} typecheck)
    say "page: tests"
    (cd "$ui" && npm test ${quiet[@]+--silent})
    say "page: production build, as nypi embeds it"
    "$root/scripts/build-board.sh"
}

macos() {
    if [ "$(uname)" != Darwin ] || ! command -v swiftc >/dev/null 2>&1; then
        say "macos: skipped (NyPi.app is checked on macOS with swiftc; CI's macOS job runs this step)"
        return 0
    fi
    local out="$work/macos"
    mkdir -p "$out"
    say "macos: NyPi.app reads the board's wire types as the contract has them"
    "$root/scripts/check-macos-contract.sh"
    say "macos: NyPi.app compiles"
    swiftc -O -swift-version 5 -target "$(uname -m)-apple-macos14.0" -o "$out/NyPiApp" apps/macos/*.swift
    say "macos: a WebKit window recovers when its board starts listening late"
    swiftc -swift-version 5 -target "$(uname -m)-apple-macos14.0" -o "$out/late-board" \
        apps/macos/{BoardWire,Home,MainWindow,Words}.swift scripts/macos-contract/late-board/main.swift
    "$out/late-board"
    say "macos: the icons render"
    swift scripts/make-icon.swift --app "$out/icons"
    local icon
    for icon in AppIcon.icns MenuBarIcon.png MenuBarIcon@2x.png MenuBarIconAttention.png MenuBarIconAttention@2x.png; do
        test -s "$out/icons/$icon" || { echo "missing $icon" >&2; return 1; }
    done
    say "macos: the build script parses"
    bash -n scripts/build-macos-app.sh
}

rust() {
    say "rust: formatting"
    cargo fmt --all --check || { echo "Run 'cargo fmt --all'." >&2; return 1; }
    say "rust: clippy, warnings denied"
    cargo clippy --workspace --all-targets ${quiet[@]+"${quiet[@]}"} -- -D warnings
    say "rust: tests"
    cargo test --workspace ${quiet[@]+"${quiet[@]}"}
}

[ $staged -eq 1 ] && staged_steps
[ ${#asked[@]} -eq 0 ] && asked=("${STEPS[@]}")

ran=()
for name in "${STEPS[@]}"; do
    for want in "${asked[@]}"; do
        if [ "$want" = "$name" ]; then
            "$name"
            ran+=("$name")
            break
        fi
    done
done
step=""
printf '\n✅ All checks passed (%s) in %ss.\n' "${ran[*]}" "$SECONDS"
