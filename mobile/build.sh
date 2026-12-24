#!/usr/bin/env bash
set -euo pipefail

# Build script for the Android-first Flutter mobile wallet (`mobile/`).
# Usage: ./mobile/build.sh [test|debug|release|testcoins]
#
# testcoins: a separate app ("dexd TEST", with its own wallet) for trying swaps against the playground on this computer
# (docs/spec/09-phone-swaps.md, "Trying it"). HOST_FOR_PHONE is where the phone finds this computer: its address on the
# home network, or 127.0.0.1 (the default) on a USB cable with `adb reverse`, or 10.0.2.2 for the emulator (ABI=x86_64).

MODE="${1:-debug}"
ABI="${ABI:-arm64-v8a}"
case "$ABI" in
  arm64-v8a) RUST_TARGET=aarch64-linux-android; FLUTTER_TARGET=android-arm64 ;;
  x86_64) RUST_TARGET=x86_64-linux-android; FLUTTER_TARGET=android-x64 ;;
  *) echo "error: ABI must be arm64-v8a or x86_64" >&2; exit 1 ;;
esac
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"
FLUTTER="${FLUTTER:-$HOME/bin/flutter/bin/flutter}"
ANDROID_SDK="${ANDROID_HOME:-$HOME/Android/Sdk}"

if [[ ! -x "$FLUTTER" ]]; then
  FLUTTER="$(command -v flutter || true)"
fi
if [[ -z "$FLUTTER" ]]; then
  echo "error: flutter not found (set FLUTTER=/path/to/flutter)" >&2
  exit 1
fi

NDK_DIR="${ANDROID_NDK_HOME:-}"
if [[ -z "$NDK_DIR" && -d "$ANDROID_SDK/ndk" ]]; then
  NDK_DIR="$(find "$ANDROID_SDK/ndk" -maxdepth 1 -mindepth 1 -type d | sort -V | tail -n 1)"
fi
if [[ -z "$NDK_DIR" || ! -d "$NDK_DIR" ]]; then
  echo "error: Android NDK not found under $ANDROID_SDK/ndk (set ANDROID_NDK_HOME)" >&2
  exit 1
fi

# The app has the version of the dexd inside it. The build number is the date and hour (UTC, YYMMDDHH): Android only
# installs an update over the app when its number is not lower.
APP_VERSION="$(sed -n 's/^version = "\(.*\)"$/\1/p' "$REPO_ROOT/Cargo.toml" | head -n 1)"
APP_BUILD="$(date -u +%y%m%d%H)"
APP_COMMIT="$(git -C "$REPO_ROOT" describe --always --exclude '*' --dirty=+ 2>/dev/null || echo unknown)"
[[ -n "$APP_VERSION" ]] || { echo "error: no version in Cargo.toml" >&2; exit 1; }
STAMP=(--build-name "$APP_VERSION" --build-number "$APP_BUILD"
  "--dart-define=APP_VERSION=$APP_VERSION" "--dart-define=APP_BUILD=$APP_BUILD" "--dart-define=APP_COMMIT=$APP_COMMIT")
echo "==> dexd mobile $APP_VERSION (build $APP_BUILD, $APP_COMMIT)"

TOOLCHAIN="$NDK_DIR/toolchains/llvm/prebuilt/linux-x86_64/bin"
CLANG="$TOOLCHAIN/${RUST_TARGET}24-clang"
AR="$TOOLCHAIN/llvm-ar"

echo "==> Building libdex_mobile.so ($RUST_TARGET, release)"
UNDERSCORED="${RUST_TARGET//-/_}"
env "CARGO_TARGET_${UNDERSCORED^^}_LINKER=$CLANG" "CC_$UNDERSCORED=$CLANG" "AR_$UNDERSCORED=$AR" \
  cargo build --manifest-path "$REPO_ROOT/Cargo.toml" -p dex-mobile --target "$RUST_TARGET" --release

LIBS="$SCRIPT_DIR/android/app/src/main/jniLibs"
# only the one being built for goes into the app
rm -f "$LIBS/arm64-v8a/libdex_mobile.so" "$LIBS/x86_64/libdex_mobile.so"
OUT_DIR="$LIBS/$ABI"
mkdir -p "$OUT_DIR"
cp "$REPO_ROOT/target/$RUST_TARGET/release/libdex_mobile.so" "$OUT_DIR/libdex_mobile.so"
ls -lh "$OUT_DIR/libdex_mobile.so"

if [[ "$MODE" == testcoins ]]; then
  echo "==> Building the test-coin app ($ABI)"
  HOST="${HOST_FOR_PHONE:-127.0.0.1}"
  DEFINES="$(mktemp)"
  trap 'rm -f "$DEFINES"' EXIT
  # the playground's ports (crates/dex-mobile/examples/playground.rs)
  python3 - "$HOST" > "$DEFINES" <<'PY'
import json, sys
h = sys.argv[1]
net = {"coins": {"BTC": [f"{h}:29201"], "LTC": [f"{h}:29211"]}, "dexds": [f"{h}:{p}" for p in (29220, 29221, 29222)], "faucet": f"{h}:29230"}
print(json.dumps({"DEX_NETWORK": "regtest", "DEX_TEST_NET": json.dumps(net)}))
PY
  (cd "$SCRIPT_DIR" && DEX_NETWORK=regtest "$FLUTTER" build apk --release --target-platform "$FLUTTER_TARGET" "${STAMP[@]}" --dart-define-from-file="$DEFINES")
  APK="$SCRIPT_DIR/build/app/outputs/flutter-apk/dexd-mobile-testcoins-$ABI.apk"
  cp "$SCRIPT_DIR/build/app/outputs/flutter-apk/app-release.apk" "$APK"
  echo "==> APK: $APK"
  exit 0
fi

echo "==> Running Rust unit tests (dex-mobile)"
cargo test --manifest-path "$REPO_ROOT/Cargo.toml" -p dex-mobile

echo "==> Running Flutter tests"
(cd "$SCRIPT_DIR" && "$FLUTTER" test)

case "$MODE" in
  test)
    echo "==> Test mode complete."
    ;;
  debug)
    echo "==> Building Android debug APK"
    (cd "$SCRIPT_DIR" && "$FLUTTER" build apk --debug --target-platform "$FLUTTER_TARGET" "${STAMP[@]}")
    cp "$SCRIPT_DIR/build/app/outputs/flutter-apk/app-debug.apk" "$SCRIPT_DIR/build/app/outputs/flutter-apk/dexd-mobile-debug.apk"
    ls -lh "$SCRIPT_DIR/build/app/outputs/flutter-apk/dexd-mobile-debug.apk"
    echo "==> APK: $SCRIPT_DIR/build/app/outputs/flutter-apk/dexd-mobile-debug.apk"
    ;;
  release)
    echo "==> Building Android release APK (arm64-v8a)"
    (cd "$SCRIPT_DIR" && "$FLUTTER" build apk --release --target-platform "$FLUTTER_TARGET" "${STAMP[@]}")
    cp "$SCRIPT_DIR/build/app/outputs/flutter-apk/app-release.apk" "$SCRIPT_DIR/build/app/outputs/flutter-apk/dexd-mobile.apk"
    ls -lh "$SCRIPT_DIR/build/app/outputs/flutter-apk/dexd-mobile.apk"
    echo "==> APK: $SCRIPT_DIR/build/app/outputs/flutter-apk/dexd-mobile.apk"
    ;;
  *)
    echo "usage: $0 [test|debug|release|testcoins]" >&2
    exit 1
    ;;
esac
