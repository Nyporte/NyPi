#!/usr/bin/env bash
# Builds the board's page (crates/nypi-board-ui, a React + TypeScript app, decision D107) into
# crates/nypi-cli/assets/board/, which `nypi` embeds at compile time. Run it, then rebuild nypi
# (`cargo build`). Needs Node.js 20 or later with npm.
set -euo pipefail

root="$(cd "$(dirname "$0")/.." && pwd)"
ui="$root/crates/nypi-board-ui"
out="$root/crates/nypi-cli/assets/board"

if ! command -v npm >/dev/null; then
    echo "The board's page needs Node.js and npm (https://nodejs.org)." >&2
    exit 1
fi
cd "$ui"
# A clean install from the lock file when it is missing or older than the lock.
if [[ ! -d node_modules || package-lock.json -nt node_modules/.package-lock.json ]]; then
    npm ci --no-audit --no-fund
fi
npm run build
# Phones download the page; the board sends these when the browser takes gzip.
find "$out" -maxdepth 1 -type f \( -name '*.js' -o -name '*.css' -o -name '*.svg' -o -name '*.html' \) \
    -exec gzip -9 -k -f {} \;
echo "Built the board page in $out ($(du -sh "$out" | awk '{print $1}')). Now rebuild nypi: cargo build"
