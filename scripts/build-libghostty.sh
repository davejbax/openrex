#!/usr/bin/env bash
# Build libghostty-vt from pinned Ghostty sources with Zig, for one Rust
# target, into third_party/libghostty-vt/<rust-target>/{lib,include}.
#
#   scripts/build-libghostty.sh [rust-target]
#
# Needs Zig (see GHOSTTY_ZIG_VERSION) on PATH, or ZIG=/path/to/zig.
# Android targets also need the NDK: ANDROID_NDK_HOME, or ANDROID_HOME with
# an NDK installed under it.
# GHOSTTY_SRC=/path/to/ghostty uses an existing checkout instead of cloning.
set -euo pipefail

GHOSTTY_REF="${GHOSTTY_REF:-vt-1.0.2}"
GHOSTTY_ZIG_VERSION="0.17"
ZIG="${ZIG:-zig}"

root="$(cd "$(dirname "$0")/.." && pwd)"
target="${1:-$(rustc -vV | sed -n 's/^host: //p')}"

case "$target" in
  x86_64-pc-windows-gnu|x86_64-pc-windows-gnullvm) zig_target=x86_64-windows-gnu ;;
  aarch64-pc-windows-gnullvm)                      zig_target=aarch64-windows-gnu ;;
  x86_64-pc-windows-msvc)                          zig_target=x86_64-windows-msvc ;;
  aarch64-pc-windows-msvc)                         zig_target=aarch64-windows-msvc ;;
  x86_64-unknown-linux-gnu)                        zig_target=x86_64-linux-gnu ;;
  aarch64-unknown-linux-gnu)                       zig_target=aarch64-linux-gnu ;;
  x86_64-apple-darwin)                             zig_target=x86_64-macos ;;
  aarch64-apple-darwin)                            zig_target=aarch64-macos ;;
  aarch64-linux-android)                           zig_target=aarch64-linux-android ;;
  x86_64-linux-android)                            zig_target=x86_64-linux-android ;;
  armv7-linux-androideabi)                         zig_target=arm-linux-androideabi ;;
  *) echo "don't know the Zig target for $target" >&2; exit 1 ;;
esac

if ! "$ZIG" version | grep -q "^${GHOSTTY_ZIG_VERSION}\."; then
  echo "warning: Ghostty ${GHOSTTY_REF} wants Zig ${GHOSTTY_ZIG_VERSION}.x, found $("$ZIG" version)" >&2
fi

src="${GHOSTTY_SRC:-$root/third_party/ghostty-src}"
if [[ -z "${GHOSTTY_SRC:-}" ]]; then
  if [[ ! -d "$src/.git" ]]; then
    git clone --quiet --depth 1 --branch "$GHOSTTY_REF" https://github.com/ghostty-org/ghostty.git "$src"
  else
    git -C "$src" fetch --quiet --depth 1 origin tag "$GHOSTTY_REF"
    git -C "$src" checkout --quiet "$GHOSTTY_REF"
  fi
fi

out="$root/third_party/libghostty-vt/$target"
rm -rf "$out"
echo "building libghostty-vt ($GHOSTTY_REF) for $zig_target -> $out" >&2
(cd "$src" && "$ZIG" build -Demit-lib-vt -Doptimize=ReleaseFast -Dtarget="$zig_target" --prefix "$out")
ls -l "$out/lib"
