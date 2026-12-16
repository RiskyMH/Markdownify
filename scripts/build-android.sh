#!/bin/sh
# Build the Rust core for Android into jniLibs.
#
#   scripts/build-android.sh                 # arm64-v8a + x86_64 (device + emulator)
#   scripts/build-android.sh --all-abis      # also armeabi-v7a + x86
#   scripts/build-android.sh --abis arm64-v8a -- --target-dir /tmp/t
#   scripts/build-android.sh --debug         # debug profile
#
# Release is the default; --debug builds the core .so files with the debug
# cargo profile.
#
# The Android deliverable is the GUI app: there is no CLI/terminal package
# for Android, so only the core .so files are built here.
#
# SQLite (.db) conversion stays unsupported on Android: the NDK sysroot
# ships no libsqlite3 stub to link (see core/src/convert/sqlite.rs).
#
# Requires: Android NDK (ANDROID_NDK_HOME or ANDROID_HOME/ndk/<ver>),
#           cargo-ndk (`cargo install cargo-ndk`), rustup targets (added here).
set -eu
cd "$(dirname "$0")/.."
ROOT=$(pwd -P)

ALL_ABIS=0
PROFILE=release
PROFILE_ARG=--release
ABIS=
while [ $# -gt 0 ]; do
  case "$1" in
    --all-abis) ALL_ABIS=1; shift ;;
    --abis)
      [ $# -ge 2 ] || { echo "--abis needs a comma-separated list" >&2; exit 2; }
      ABIS=$2; shift 2 ;;
    --debug) PROFILE=debug; PROFILE_ARG=; shift ;;
    --) shift; break ;;          # remaining args go to cargo
    -*) echo "unknown option: $1 (use -- to pass cargo args)" >&2; exit 2 ;;
    *) break ;;
  esac
done

if ! command -v cargo-ndk >/dev/null 2>&1; then
  echo "cargo-ndk not found: cargo install cargo-ndk" >&2
  exit 1
fi

if [ "$ALL_ABIS" = 1 ]; then ABIS="arm64-v8a armeabi-v7a x86 x86_64"; fi
[ -n "$ABIS" ] || ABIS="arm64-v8a x86_64"
ABIS=$(printf '%s' "$ABIS" | tr ',' ' ')

NDK_ARGS=
for abi in $ABIS; do
  case "$abi" in
    arm64-v8a)   target=aarch64-linux-android ;;
    armeabi-v7a) target=armv7-linux-androideabi ;;
    x86)         target=i686-linux-android ;;
    x86_64)      target=x86_64-linux-android ;;
    *) echo "unknown ABI: $abi (want arm64-v8a, armeabi-v7a, x86, x86_64)" >&2; exit 2 ;;
  esac
  rustup target add "$target" >/dev/null 2>&1 || true
  NDK_ARGS="$NDK_ARGS -t $abi"
done

OUT=apps/android/app/src/main/jniLibs
mkdir -p "$OUT"
# cargo-ndk keeps an existing output if it is newer than the profile just
# built (e.g. a debug .so copied over a release one), so clear the selected
# ABIs first to make the copied profile deterministic.
for abi in $ABIS; do rm -f "$OUT/$abi/libmarkdownify_core.so"; done
# shellcheck disable=SC2086  # NDK_ARGS is a list of simple flags
cargo ndk $NDK_ARGS -o "$OUT" build -p markdownify-core $PROFILE_ARG "$@"

size_of() {
  if [ -d "$1" ]; then du -sk "$1" | awk '{print $1 * 1024}'
  else wc -c < "$1" | tr -d ' '; fi
}
human() {
  awk -v b="$1" 'BEGIN {
    split("B K M G", u, " "); i = 1
    while (b >= 1024 && i < 4) { b /= 1024; i++ }
    printf (i == 1 ? "%d%s" : "%.1f%s"), b, u[i]
  }'
}
report() {
  label=$1 path=$2 arch=$3
  case "$path" in /*) abs=$path ;; *) abs=$ROOT/$path ;; esac
  if [ ! -e "$abs" ]; then
    printf '  %-22s %-9s %8s  %s (MISSING)\n' "$label" "$arch" - "$abs"
  else
    printf '  %-22s %-9s %8s  %s\n' "$label" "$arch" "$(human "$(size_of "$abs")")" "$abs"
  fi
}

echo
printf '%-22s %-9s %8s  %s\n' ARTIFACT ARCH SIZE PATH
built=0
for abi in $ABIS; do
  case "$abi" in
    arm64-v8a) arch=arm64 ;; armeabi-v7a) arch=armv7 ;;
    x86) arch=x86 ;; x86_64) arch=x86_64 ;;
  esac
  report "core .so ($abi)" "$OUT/$abi/libmarkdownify_core.so" "$arch"
  if [ -f "$ROOT/$OUT/$abi/libmarkdownify_core.so" ]; then built=$((built + 1)); fi
done
echo
echo "Summary: $built Android core libraries ($PROFILE profile) in $ROOT/$OUT"
echo "Next:   cd apps/android && ./gradlew installDebug   (device or emulator running)"
