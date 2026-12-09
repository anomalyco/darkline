#!/bin/sh
# The Android app's native library: lib<LIB>.so (crates/ffi, its JNI shim on) for arm64-v8a
# (devices), built by cargo with the NDK's clang as the linker (no cargo-ndk), 16 KB pages (Play
# requires them of updates from 2027-02-01), the mobile profile (fat LTO, one codegen unit,
# stripped). Into target/android/jniLibs/<abi>/, for Gradle's jniLibs (release builds: devices only).
# --dev: also x86_64 (the emulators), the mobile-dev profile (thin LTO, sixteen codegen units: a
# core change relinks far faster), into target/android/jniLibs-dev/ (Gradle's debug builds).
#   scripts/build-android-libs.sh [--dev]
# ANDROID_NDK_HOME, else the newest NDK under $ANDROID_HOME (or ~/Android/Sdk)/ndk.
set -eu
cd "$(dirname "$0")/.."
ROOT=$PWD
. scripts/brand.sh
SDK=${ANDROID_HOME:-$HOME/Android/Sdk}
NDK=${ANDROID_NDK_HOME:-$(ls -d "$SDK"/ndk/* 2>/dev/null | sort -V | tail -1)}
[ -d "$NDK" ] || { echo "no Android NDK (set ANDROID_NDK_HOME)" >&2; exit 2; }
case "$(uname -s)-$(uname -m)" in
  Linux-x86_64) host=linux-x86_64 ;;
  Darwin-*) host=darwin-x86_64 ;;
  *) echo "no NDK toolchain for this machine" >&2; exit 2 ;;
esac
BIN=$NDK/toolchains/llvm/prebuilt/$host/bin
# The app's minSdk: the oldest Android the library links against.
API=29
PROFILE=mobile OUT=target/android/jniLibs PAIRS=arm64-v8a:aarch64-linux-android
[ "${1:-}" = --dev ] && PROFILE=mobile-dev OUT=target/android/jniLibs-dev PAIRS="$PAIRS x86_64:x86_64-linux-android"
# No ABI left behind that isn't built any more (an older release's x86_64): Gradle would pack it.
for d in "$OUT"/*; do
  [ -d "$d" ] || continue
  case " $PAIRS" in *" $(basename "$d"):"*) ;; *) rm -rf "$d" ;; esac
done
for pair in $PAIRS; do
  abi=${pair%%:*}; triple=${pair#*:}
  rustup target add "$triple" >/dev/null 2>&1 || true
  var=$(echo "$triple" | tr 'a-z-' 'A-Z_')
  uvar=$(echo "$triple" | tr '-' '_')
  env "CARGO_TARGET_${var}_LINKER=$BIN/$triple$API-clang" \
      "CARGO_TARGET_${var}_RUSTFLAGS=-C link-arg=-Wl,-z,max-page-size=16384" \
      "CC_${uvar}=$BIN/$triple$API-clang" \
      "AR_${uvar}=$BIN/llvm-ar" \
      cargo build -q --profile "$PROFILE" --locked -p "$FFI" --features jni --target "$triple"
  mkdir -p "$OUT/$abi"
  cp "$TARGET/$triple/$PROFILE/lib$LIB.so" "$OUT/$abi/"
  align=$("$BIN/llvm-readelf" -lW "$OUT/$abi/lib$LIB.so" | awk '$1 == "LOAD" { print $NF; exit }')
  echo "$OUT/$abi/lib$LIB.so: $(wc -c < "$OUT/$abi/lib$LIB.so") bytes, LOAD alignment $align"
done
