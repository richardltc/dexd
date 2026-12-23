#!/usr/bin/env bash
set -euo pipefail
# Runs test/live_swap_test.dart: a whole swap through the app's screens on this computer. The playground must be running,
# at HOST (default 127.0.0.1): ./mobile/live_test.sh [folder for screenshots]
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
FLUTTER="${FLUTTER:-$HOME/bin/flutter/bin/flutter}"
SHOTS="${1:-$(mktemp -d)}"
cargo build --manifest-path "$HERE/../Cargo.toml" -p dex-mobile --lib
DEFINES="$(mktemp)"
trap 'rm -f "$DEFINES"' EXIT
sed "s/HOST/${HOST:-127.0.0.1}/g" > "$DEFINES" <<'JSON'
{"DEX_NETWORK":"regtest","DEX_TEST_NET":"{\"coins\":{\"BTC\":[\"HOST:29201\"],\"LTC\":[\"HOST:29211\"]},\"dexds\":[\"HOST:29220\",\"HOST:29221\",\"HOST:29222\"],\"faucet\":\"HOST:29230\"}"}
JSON
cd "$HERE"
DEX_LIVE=1 DEX_SHOTS="$SHOTS" LD_LIBRARY_PATH="$HERE/../target/debug" FLUTTER_ROOT="$(dirname "$(dirname "$FLUTTER")")" \
  "$FLUTTER" test --update-goldens --dart-define-from-file="$DEFINES" test/live_swap_test.dart
echo "screenshots: $SHOTS"
