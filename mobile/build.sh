#!/usr/bin/env bash
set -euo pipefail

# Build script for the Android-first Flutter mobile wallet (`mobile/`).
# Usage: ./mobile/build.sh [test|debug|release]

MODE="${1:-debug}"
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"
FLUTTER="${FLUTTER:-/home/richard/bin/flutter/bin/flutter}"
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

TOOLCHAIN="$NDK_DIR/toolchains/llvm/prebuilt/linux-x86_64/bin"
CLANG="$TOOLCHAIN/aarch64-linux-android24-clang"
AR="$TOOLCHAIN/llvm-ar"

echo "==> Building libdex_mobile.so (aarch64-linux-android, release)"
CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER="$CLANG" \
CC_aarch64_linux_android="$CLANG" \
AR_aarch64_linux_android="$AR" \
  cargo build --manifest-path "$REPO_ROOT/Cargo.toml" -p dex-mobile --target aarch64-linux-android --release

OUT_DIR="$SCRIPT_DIR/android/app/src/main/jniLibs/arm64-v8a"
mkdir -p "$OUT_DIR"
cp "$REPO_ROOT/target/aarch64-linux-android/release/libdex_mobile.so" "$OUT_DIR/libdex_mobile.so"
ls -lh "$OUT_DIR/libdex_mobile.so"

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
    (cd "$SCRIPT_DIR" && "$FLUTTER" build apk --debug --target-platform android-arm64)
    cp "$SCRIPT_DIR/build/app/outputs/flutter-apk/app-debug.apk" "$SCRIPT_DIR/build/app/outputs/flutter-apk/dexd-mobile-debug.apk"
    ls -lh "$SCRIPT_DIR/build/app/outputs/flutter-apk/dexd-mobile-debug.apk"
    echo "==> APK: $SCRIPT_DIR/build/app/outputs/flutter-apk/dexd-mobile-debug.apk"
    ;;
  release)
    echo "==> Building Android release APK (arm64-v8a)"
    (cd "$SCRIPT_DIR" && "$FLUTTER" build apk --release --target-platform android-arm64)
    cp "$SCRIPT_DIR/build/app/outputs/flutter-apk/app-release.apk" "$SCRIPT_DIR/build/app/outputs/flutter-apk/dexd-mobile.apk"
    ls -lh "$SCRIPT_DIR/build/app/outputs/flutter-apk/dexd-mobile.apk"
    echo "==> APK: $SCRIPT_DIR/build/app/outputs/flutter-apk/dexd-mobile.apk"
    ;;
  *)
    echo "usage: $0 [test|debug|release]" >&2
    exit 1
    ;;
esac
