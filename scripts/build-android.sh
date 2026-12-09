#!/usr/bin/env bash
# Build the OpenRex APK: libghostty-vt and the Rust library for each Android
# ABI, then the APK around them.
#
#   scripts/build-android.sh [debug|release]      (default: debug)
#
# Needs:
#   - the Android SDK (ANDROID_HOME) with an NDK (ANDROID_NDK_HOME, or the
#     newest one under $ANDROID_HOME/ndk), and Java 17+
#   - Zig 0.17 (for libghostty-vt)
#   - cargo-ndk:  cargo install cargo-ndk
#   - the Rust targets:  rustup target add aarch64-linux-android x86_64-linux-android
#
# ABIS="arm64-v8a" builds for phones only (x86_64 is for the emulator and
# Chromebooks). The APK lands in android/app/build/outputs/apk/<type>/.
set -euo pipefail

profile="${1:-debug}"
case "$profile" in
  debug|release) ;;
  *) echo "usage: $0 [debug|release]" >&2; exit 1 ;;
esac

root="$(cd "$(dirname "$0")/.." && pwd)"
abis="${ABIS:-arm64-v8a x86_64}"

if [[ -z "${ANDROID_NDK_HOME:-}" ]]; then
  if [[ -n "${ANDROID_HOME:-}" && -d "$ANDROID_HOME/ndk" ]]; then
    ANDROID_NDK_HOME="$(ls -d "$ANDROID_HOME"/ndk/* | sort -V | tail -1)"
  else
    echo "set ANDROID_NDK_HOME (or ANDROID_HOME with an NDK installed)" >&2
    exit 1
  fi
fi
export ANDROID_NDK_HOME

rust_target() {
  case "$1" in
    arm64-v8a)   echo aarch64-linux-android ;;
    x86_64)      echo x86_64-linux-android ;;
    armeabi-v7a) echo armv7-linux-androideabi ;;
    *) echo "unknown ABI $1" >&2; exit 1 ;;
  esac
}

ndk_args=()
for abi in $abis; do
  target="$(rust_target "$abi")"
  if [[ ! -d "$root/third_party/libghostty-vt/$target/lib" ]]; then
    "$root/scripts/build-libghostty.sh" "$target"
  fi
  ndk_args+=(-t "$abi")
done

cargo_profile=()
[[ "$profile" == release ]] && cargo_profile=(--release)

# minSdk in android/app/build.gradle.kts.
(cd "$root" && cargo ndk --platform 26 "${ndk_args[@]}" \
  -o android/app/src/main/jniLibs \
  build --locked -p openrex-android "${cargo_profile[@]}")

task="assemble${profile^}"
(cd "$root/android" && ./gradlew --no-daemon "$task")
ls -l "$root/android/app/build/outputs/apk/$profile/"
