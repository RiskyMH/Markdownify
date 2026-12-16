#!/bin/sh
# Build the GTK4/libadwaita Linux GUI and the CLI.
#
#   scripts/build-linux.sh                  # host arch, release
#   scripts/build-linux.sh aarch64          # only on an arm64 Linux host
#   scripts/build-linux.sh --debug          # debug profile
#   scripts/build-linux.sh x86_64 -- --target-dir /tmp/t
#
# Release is the default; --debug builds the Rust GUI/CLI with the debug cargo
# profile. (Apple: --debug or CONFIGURATION=debug; Android: --debug;
# Windows: -Profile debug.)
#
# The GUI links the host's GTK/libadwaita and libsqlite3, so this never
# cross-compiles: build each arch on a native Linux host (CI runners are
# fine). On a non-Linux host it still compiles the GTK app for a check, but
# the result is a host binary, not a Linux deliverable.
#
# Needs GTK >= 4.14 + libadwaita >= 1.7 dev packages (Fedora: gtk4-devel
# libadwaita-devel; Debian/Ubuntu: libgtk-4-dev libadwaita-1-dev) and the
# sqlite3 dev package (sqlite-devel / libsqlite3-dev): the core links the
# system libsqlite3 for .db conversion (see core/src/convert/sqlite.rs).
set -eu
cd "$(dirname "$0")/.."
ROOT=$(pwd -P)

ARCH=
DEBUG=0
while [ $# -gt 0 ]; do
  case "$1" in
    x86_64|amd64) ARCH=x86_64; shift ;;
    aarch64|arm64) ARCH=aarch64; shift ;;
    --debug) DEBUG=1; shift ;;
    --) shift; break ;;
    -*) echo "unknown option: $1 (use -- to pass cargo args)" >&2; exit 2 ;;
    *) break ;;
  esac
done
PROFILE=release
PROFILE_ARG=--release
if [ "$DEBUG" = 1 ]; then PROFILE=debug; PROFILE_ARG=; fi

HOST_OS=$(uname -s)
HOST_ARCH=$(uname -m)
case "$HOST_ARCH" in
  x86_64|amd64) HOST_ARCH=x86_64 ;;
  arm64|aarch64) HOST_ARCH=aarch64 ;;
esac
[ -n "$ARCH" ] || ARCH=$HOST_ARCH

if [ "$ARCH" != "$HOST_ARCH" ]; then
  echo "Refusing to build $ARCH: host is $HOST_ARCH." >&2
  echo "The GTK app links the host's GTK/libadwaita; build on a native $ARCH" >&2
  echo "Linux host (e.g. a CI runner) instead of faking a cross-compile." >&2
  exit 1
fi

if [ "$HOST_OS" != Linux ]; then
  echo "WARNING: host is $HOST_OS $HOST_ARCH, not Linux." >&2
  echo "         This is a compile check: the binary is a $HOST_OS-host GTK app, NOT a Linux deliverable." >&2
fi

cargo build -p markdownify-linux $PROFILE_ARG "$@"
cargo build -p markdownify-cli $PROFILE_ARG "$@"

if [ "$HOST_OS" = Linux ]; then
  # Install the hicolor icon + desktop entry so the app shows up in launchers.
  DATA_HOME=${XDG_DATA_HOME:-$HOME/.local/share}
  mkdir -p "$DATA_HOME/icons/hicolor" "$DATA_HOME/applications"
  cp -R apps/linux/icons/hicolor/* "$DATA_HOME/icons/hicolor/"
  # GTK skips a theme dir without index.theme and falls back to the system
  # hicolor, never seeing our icon, so seed it from the system copy.
  if [ ! -f "$DATA_HOME/icons/hicolor/index.theme" ] && [ -f /usr/share/icons/hicolor/index.theme ]; then
    cp /usr/share/icons/hicolor/index.theme "$DATA_HOME/icons/hicolor/"
  fi
  cp apps/linux/com.riskymh.Markdownify.desktop "$DATA_HOME/applications/"
  command -v gtk-update-icon-cache >/dev/null 2>&1 \
    && gtk-update-icon-cache -f -t "$DATA_HOME/icons/hicolor" >/dev/null 2>&1 || true
  command -v update-desktop-database >/dev/null 2>&1 \
    && update-desktop-database "$DATA_HOME/applications" >/dev/null 2>&1 || true
  echo "Installed icon + desktop entry under $DATA_HOME"
else
  echo "Skipping icon/desktop install: only meaningful on Linux."
fi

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

GUI_LABEL="Linux GUI (GTK)"
[ "$HOST_OS" = Linux ] || GUI_LABEL="GTK app (host check)"
OUT_DIR=target/$PROFILE
echo
printf '%-22s %-9s %8s  %s\n' ARTIFACT ARCH SIZE PATH
report "$GUI_LABEL" "$OUT_DIR/markdownify-linux" "$ARCH"
report "CLI" "$OUT_DIR/markdownify" "$ARCH"
echo
if [ "$HOST_OS" = Linux ]; then
  echo "Summary: Linux $ARCH $PROFILE GUI + CLI built; run ./$OUT_DIR/markdownify-linux"
else
  echo "Summary: $HOST_OS $ARCH $PROFILE compile check passed (GTK GUI + CLI); no Linux binary produced"
fi
