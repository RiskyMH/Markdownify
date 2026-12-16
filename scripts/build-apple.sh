#!/bin/sh
# Build the Apple deliverables: the Rust core XCFramework (macOS + iOS),
# the macOS GUI + CLI, and optionally the iOS app.
#
#   scripts/build-apple.sh                    # macOS app + CLI, iOS simulator app
#   scripts/build-apple.sh macos              # macOS only
#   scripts/build-apple.sh ios-sim            # iOS simulator only
#   scripts/build-apple.sh ios-device         # iOS device app (unsigned unless a
#                                            # device + signing identity exist)
#   IOS_DEVICE="My iPhone" scripts/build-apple.sh ios-device   # signed device app
#   scripts/build-apple.sh all --ipa          # + IPA (installability needs signing)
#   scripts/build-apple.sh --debug            # debug cargo profile + Debug GUI
#   CONFIGURATION=debug scripts/build-apple.sh   # same, via the environment
#
# ios-device without IOS_DEVICE (or without a signing identity) builds an
# unsigned arm64 app with xcodebuild against generic/platform=iOS - no
# connected device is needed. That .app is ad-hoc signed and NOT
# installable; it is meant for inspection and CI artifacts.
#
# Release is the default; --debug (or CONFIGURATION=debug) switches both the
# Rust core/CLI and the Swift GUI to debug. Exception: the iOS core slices stay
# release because the iOS debug cdylib currently fails to link (zstd's
# ___chkstk_darwin stack-probe symbol); there is no iOS CLI anyway.
#
# Targets: macos, ios-sim, ios-device (ios is an alias), all.
# The CLI is macOS-only; iOS has no CLI/terminal deliverable.
#
# swift-bundler v3.1 has no IPA bundler (--bundler is darwinApp, linux*,
# windows* or androidAPK), so --ipa zips the device .app as
# Payload/Markdownify.app itself. A simulator .app is never packaged. With a
# signing identity the IPA is installable; without one it is written as
# Markdownify-unsigned.ipa (re-sign with AltStore/Sideloadly/Xcode first).
#
# Requires: Xcode, Swift Bundler, the iOS device and simulator rustup targets
# (added here).
set -eu
cd "$(dirname "$0")/.."
ROOT=$(pwd -P)

[ "$(uname -s)" = Darwin ] || { echo "build-apple.sh requires macOS (Darwin)" >&2; exit 1; }

TARGETS=
IPA=0
CONFIGURATION=${CONFIGURATION:-release}
for arg in "$@"; do
  case "$arg" in
    macos|mac) TARGETS="$TARGETS macos" ;;
    ios-sim|ios-simulator) TARGETS="$TARGETS ios-sim" ;;
    ios|ios-device) TARGETS="$TARGETS ios-device" ;;
    all) TARGETS="$TARGETS macos ios-sim ios-device" ;;
    --ipa) IPA=1 ;;
    --debug) CONFIGURATION=debug ;;
    --release) CONFIGURATION=release ;;
    -h|--help) awk 'NR > 1 && /^#/ { sub(/^# ?/, ""); print; next } NR > 1 { exit }' "$0"; exit 0 ;;
    *) echo "unknown argument: $arg (want macos, ios-sim, ios-device, all, --ipa or --debug)" >&2; exit 2 ;;
  esac
done
[ -n "$TARGETS" ] || TARGETS=" macos ios-sim"
want() { case " $TARGETS " in *" $1 "*) return 0 ;; esac; return 1; }

case "$CONFIGURATION" in
  release) CARGO_FLAG=--release; CARGO_DIR=release ;;
  debug) CARGO_FLAG=; CARGO_DIR=debug ;;
  *) echo "CONFIGURATION must be release or debug (got: $CONFIGURATION)" >&2; exit 2 ;;
esac
# The iOS debug cdylib does not link (see the header); keep those slices release.
IOS_CARGO_FLAG=--release
IOS_CARGO_DIR=release
if [ "$CONFIGURATION" = release ]; then
  IOS_CARGO_FLAG=$CARGO_FLAG
  IOS_CARGO_DIR=$CARGO_DIR
else
  echo "Note: iOS core slices stay release (the iOS debug cdylib does not link); macOS core/CLI and GUI are debug." >&2
fi

# One version source: VERSION at the repo root (+ HEAD in dev builds).
# swift-bundler has no env/template substitution in Bundler.toml, so
# generate the config it consumes with the composed version injected.
VERSION=$("$ROOT/scripts/version.sh")
BUNDLER_CONFIG="$ROOT/build/apple/Bundler.generated.toml"
mkdir -p "$(dirname "$BUNDLER_CONFIG")"
sed "s/^version = .*/version = '$VERSION'/" "$ROOT/apps/apple/Bundler.toml" > "$BUNDLER_CONFIG"

HOST_ARCH=$(uname -m)
case "$HOST_ARCH" in
  arm64)  SIM_TARGET=aarch64-apple-ios-sim; SIM_ARCH=arm64 ;;
  x86_64) SIM_TARGET=x86_64-apple-ios;     SIM_ARCH=x86_64 ;;
  *) echo "unsupported macOS host arch: $HOST_ARCH" >&2; exit 1 ;;
esac
IOS_TARGET=aarch64-apple-ios
IOS_SIM_DEVICE=${IOS_SIM_DEVICE:-"iPhone 17 Pro"}

# The XCFramework is the integration point for every app target, so it
# holds exactly the slices the requested targets link against.
SLICES=
if want macos; then SLICES="$SLICES mac"; fi
if want ios-device; then SLICES="$SLICES ios"; fi
if want ios-sim; then SLICES="$SLICES sim"; fi
[ -n "$SLICES" ] || SLICES=" mac"

if want ios-device || want ios-sim; then
  for t in "$SIM_TARGET" "$IOS_TARGET"; do
    rustup target add "$t" >/dev/null 2>&1 || true
  done
fi
if want macos; then cargo build -p markdownify-core $CARGO_FLAG; fi
if want ios-device; then cargo build -p markdownify-core $IOS_CARGO_FLAG --target "$IOS_TARGET"; fi
if want ios-sim; then cargo build -p markdownify-core $IOS_CARGO_FLAG --target "$SIM_TARGET"; fi

mkdir -p build/apple/include apps/apple/Frameworks
# Single source of truth: the canonical core header, never a hand-maintained
# copy under apps/apple.
cp core/include/markdownify.h core/include/module.modulemap build/apple/include/
if want macos; then
  mkdir -p build/apple/mac
  cp "target/$CARGO_DIR/libmarkdownify_core.a" build/apple/mac/libMarkdownifyCore.a
fi
if want ios-device; then
  mkdir -p build/apple/ios
  cp "target/$IOS_TARGET/$IOS_CARGO_DIR/libmarkdownify_core.a" build/apple/ios/libMarkdownifyCore.a
fi
if want ios-sim; then
  mkdir -p build/apple/sim
  cp "target/$SIM_TARGET/$IOS_CARGO_DIR/libmarkdownify_core.a" build/apple/sim/libMarkdownifyCore.a
fi

rm -rf apps/apple/Frameworks/MarkdownifyCore.xcframework
set --
for slice in $SLICES; do
  set -- "$@" -library "$ROOT/build/apple/$slice/libMarkdownifyCore.a" \
            -headers "$ROOT/build/apple/include"
done
xcodebuild -create-xcframework "$@" \
  -output "$ROOT/apps/apple/Frameworks/MarkdownifyCore.xcframework"

BUNDLE_APP="$ROOT/apps/apple/.build/bundler/apps/Markdownify/Markdownify.app"
STASH_APP="$ROOT/build/apple/stashed-app"
stash_app() {
  rm -rf "$STASH_APP"
  [ -d "$BUNDLE_APP" ] && mv "$BUNDLE_APP" "$STASH_APP"
  return 0
}
unstash_app() {
  if [ -d "$STASH_APP" ]; then
    rm -rf "$BUNDLE_APP"
    mv "$STASH_APP" "$BUNDLE_APP"
  fi
}

# The generated Bundler config already carries VERSION; rewrite the
# plist too so the built bundle is authoritative even if a bundler
# version ignores the config value.
set_bundle_version() {
  plist=$1
  [ -f "$plist" ] || return 0
  plutil -replace CFBundleShortVersionString -string "$VERSION" "$plist" 2>/dev/null \
    || plutil -insert CFBundleShortVersionString -string "$VERSION" "$plist"
}

MAC_OK=0
SIM_OK=0
DEVICE_OK=0
DEVICE_SIGNED=0
IPA_OK=0

if want macos; then
  cargo build -p markdownify-cli $CARGO_FLAG
  ( cd apps/apple && swift-bundler bundle -c "$CONFIGURATION" --config-file "$BUNDLER_CONFIG" )

  PLIST="$BUNDLE_APP/Contents/Info.plist"
  set_bundle_version "$PLIST"
  # Swift Bundler auto-adds NSSpeechRecognitionUsageDescription when the
  # Speech framework is linked; insert-or-replace keeps this idempotent
  # across bundler versions, then re-sign ad-hoc (dev builds).
  plutil -insert NSSpeechRecognitionUsageDescription \
    -string "Markdownify transcribes audio files you choose, on-device." \
    "$PLIST" 2>/dev/null \
    || plutil -replace NSSpeechRecognitionUsageDescription \
    -string "Markdownify transcribes audio files you choose, on-device." \
    "$PLIST"

  # Vision helper for CLI document-OCR parity (optional at runtime: the CLI
  # falls back to the classic engine when it is absent).
  if ( cd apps/apple && swiftc -O -sdk "$(xcrun --sdk macosx --show-sdk-path)" \
      VisionHelper/main.swift Sources/Markdownify/DocumentOCR.swift \
      -o "$ROOT/build/apple/markdownify-vision-helper" ); then
    :
  else
    echo "WARNING: Vision helper failed to build (CLI OCR falls back)" >&2
  fi

  # Layered Liquid Glass icon: compile Resources/AppIcon.icon and drop
  # Assets.car into the bundle (macOS 26 renders it dynamically; the
  # Bundler.toml .icns stays as the pre-26 fallback). Non-fatal.
  ICON_OUT="$ROOT/build/apple/icon"
  mkdir -p "$ICON_OUT"
  if actool "$ROOT/apps/apple/Resources/AppIcon.icon" --app-icon AppIcon \
      --compile "$ICON_OUT" \
      --output-partial-info-plist "$ICON_OUT/gen.plist" \
      --minimum-deployment-target 11.0 --platform macosx --target-device mac \
      >/dev/null 2>&1; then
    cp "$ICON_OUT/AppIcon.icns" "$BUNDLE_APP/Contents/Resources/AppIcon.icns"
    cp "$ICON_OUT/Assets.car" "$BUNDLE_APP/Contents/Resources/Assets.car"
    echo "Layered icon: macOS Assets.car installed"
  fi

  codesign --force --deep -s - "$BUNDLE_APP"
  MAC_OK=1
fi

inject_ios_icon() {
  app=$1
  icon_out="$ROOT/build/apple/icon-ios"
  mkdir -p "$icon_out"
  if actool "$ROOT/apps/apple/Resources/AppIcon.icon" --app-icon AppIcon \
      --compile "$icon_out" \
      --output-partial-info-plist "$icon_out/gen.plist" \
      --minimum-deployment-target 13.0 --platform iphoneos \
      --target-device iphone --target-device ipad >/dev/null 2>&1; then
    cp "$icon_out/Assets.car" "$app/"
    for png in "$icon_out"/AppIcon*.png; do
      [ -f "$png" ] && cp "$png" "$app/"
    done
    /usr/libexec/PlistBuddy -c "Merge $icon_out/gen.plist" "$app/Info.plist" 2>/dev/null || true
    codesign --force --deep -s - "$app" >/dev/null 2>&1 || true
    echo "Layered icon: iOS Assets.car installed"
  fi
}

SIM_APP="$ROOT/build/apple/ios-sim-app-Markdownify.app"
if want ios-sim; then
  stash_app
  if ( cd apps/apple && swift-bundler bundle -p iOSSimulator -c "$CONFIGURATION" \
        --bundler darwinApp --device "$IOS_SIM_DEVICE" --config-file "$BUNDLER_CONFIG" ); then
    set_bundle_version "$BUNDLE_APP/Info.plist"
    inject_ios_icon "$BUNDLE_APP"
    rm -rf "$SIM_APP"
    cp -R "$BUNDLE_APP" "$SIM_APP"
    SIM_OK=1
  else
    echo "WARNING: iOS simulator bundle FAILED; no new iOS app was kept" >&2
  fi
  unstash_app
fi

DEVICE_APP="$ROOT/build/apple/ios-device-app-Markdownify.app"

has_signing_identity() {
  command -v security >/dev/null 2>&1 || return 1
  security find-identity -v -p codesigning 2>/dev/null | grep -Eq '^ *[0-9]+\) '
}

# Fallback metadata for the unsigned device app when there is no simulator
# bundle to copy: compose a device-shaped Info.plist from the generated
# bundler config (its shape is fixed by apps/apple/Bundler.toml).
make_device_plist() {
  plist=$1 exe=$2
  cat > "$plist" <<'PLIST'
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict/></plist>
PLIST
  identifier=$(sed -n "s/^identifier = '\(.*\)'/\1/p" "$BUNDLER_CONFIG" | head -n 1)
  product=$(sed -n "s/^product = '\(.*\)'/\1/p" "$BUNDLER_CONFIG" | head -n 1)
  minos=$(otool -l "$exe" 2>/dev/null | awk '/LC_BUILD_VERSION/{f=1} f && /^ *minos /{print $2; exit}')
  [ -n "$minos" ] || minos=26.0
  plutil -insert CFBundleDevelopmentRegion -string en "$plist"
  plutil -insert CFBundleExecutable -string "${product:-Markdownify}" "$plist"
  plutil -insert CFBundleIdentifier -string "${identifier:-com.riskymh.Markdownify}" "$plist"
  plutil -insert CFBundleInfoDictionaryVersion -string 6.0 "$plist"
  plutil -insert CFBundleName -string "${product:-Markdownify}" "$plist"
  plutil -insert CFBundlePackageType -string APPL "$plist"
  plutil -insert CFBundleShortVersionString -string "$VERSION" "$plist"
  plutil -insert CFBundleVersion -string "$VERSION" "$plist"
  plutil -insert CFBundleSupportedPlatforms -json '["iPhoneOS"]' "$plist"
  plutil -insert MinimumOSVersion -string "$minos" "$plist"
  plutil -insert UIDeviceFamily -json '[1,2]' "$plist"
  plutil -insert UILaunchScreen -dictionary "$plist"
  # Extra keys from [apps.Markdownify.plist] (strings and booleans).
  awk '/^\[apps\.Markdownify\.plist\]/{f=1; next} /^\[/{f=0} f' "$BUNDLER_CONFIG" |
  while IFS= read -r line; do
    key=$(printf '%s\n' "$line" | sed -n 's/^\([A-Za-z0-9_]*\) *=.*/\1/p')
    [ -n "$key" ] || continue
    value=$(printf '%s\n' "$line" | sed 's/^[^=]*= *//')
    case "$value" in
      true|false) plutil -insert "$key" -bool "$value" "$plist" ;;
      *) plutil -insert "$key" -string \
           "$(printf '%s' "$value" | sed 's/^["'"'"']//; s/["'"'"']$//')" "$plist" ;;
    esac
  done
}

# Unsigned generic-device build: xcodebuild needs no connected device and no
# signing identity. The .app is assembled from the simulator bundle's
# device-shaped metadata (or the config) plus the real arm64 executable.
build_unsigned_device_app() {
  case "$CONFIGURATION" in
    release) xcode_config=Release ;;
    *) xcode_config=Debug ;;
  esac
  device_exe="$ROOT/apps/apple/.build-ios-device-xcode/Build/Products/$xcode_config-iphoneos/Markdownify"
  if ! ( cd apps/apple && xcodebuild -scheme Markdownify \
        -destination 'generic/platform=iOS' -configuration "$xcode_config" \
        -derivedDataPath .build-ios-device-xcode \
        CODE_SIGNING_ALLOWED=NO CODE_SIGNING_REQUIRED=NO build ); then
    echo "WARNING: unsigned iOS device build FAILED (xcodebuild generic/platform=iOS)" >&2
    return 1
  fi
  if [ ! -f "$device_exe" ]; then
    echo "WARNING: xcodebuild succeeded but $device_exe is missing" >&2
    return 1
  fi

  rm -rf "$DEVICE_APP"
  if [ -d "$SIM_APP" ]; then
    cp -R "$SIM_APP" "$DEVICE_APP"
  else
    echo "Note: no simulator bundle to copy metadata from; generating Info.plist from the bundler config" >&2
    mkdir -p "$DEVICE_APP"
    make_device_plist "$DEVICE_APP/Info.plist" "$device_exe"
    printf 'APPL????' > "$DEVICE_APP/PkgInfo"
  fi
  cp "$device_exe" "$DEVICE_APP/Markdownify"
  # The copied metadata can predate a config change (e.g. a bundle-id
  # rename): always apply the configured identifier.
  identifier=$(sed -n "s/^identifier = '\(.*\)'/\1/p" "$BUNDLER_CONFIG" | head -n 1)
  if [ -n "$identifier" ]; then
    plutil -replace CFBundleIdentifier -string "$identifier" "$DEVICE_APP/Info.plist"
  fi
  set_bundle_version "$DEVICE_APP/Info.plist"
  inject_ios_icon "$DEVICE_APP"
  rm -rf "$DEVICE_APP/_CodeSignature"
  codesign --force --deep -s - "$DEVICE_APP" >/dev/null 2>&1
}

if want ios-device; then
  # Signed path only with a device name and a signing identity; otherwise (or
  # if it fails) fall back to the unsigned generic-device build.
  if [ -n "${IOS_DEVICE:-}" ] && has_signing_identity; then
    stash_app
    if ( cd apps/apple && swift-bundler bundle -p iOS -c "$CONFIGURATION" \
          --bundler darwinApp --device "$IOS_DEVICE" --config-file "$BUNDLER_CONFIG" ); then
      set_bundle_version "$BUNDLE_APP/Info.plist"
      inject_ios_icon "$BUNDLE_APP"
      rm -rf "$DEVICE_APP"
      cp -R "$BUNDLE_APP" "$DEVICE_APP"
      DEVICE_OK=1
      DEVICE_SIGNED=1
    else
      echo "WARNING: signed iOS device bundle FAILED; falling back to the unsigned build" >&2
    fi
    unstash_app
  fi

  if [ "$DEVICE_OK" != 1 ]; then
    if [ -n "${IOS_DEVICE:-}" ]; then
      echo "WARNING: no usable signing identity/device; building unsigned instead (not installable)" >&2
    else
      echo "Note: IOS_DEVICE is not set; building an unsigned iOS device app (not installable without a signing identity)" >&2
    fi
    if build_unsigned_device_app; then
      DEVICE_OK=1
    fi
  fi
fi

IPA_PATH="$ROOT/build/apple/Markdownify.ipa"
IPA_UNSIGNED=0
if [ "$IPA" = 1 ]; then
  if [ "$DEVICE_OK" != 1 ]; then
    echo "WARNING: --ipa needs the ios-device target (no device app was built); skipping" >&2
  else
    # An IPA is just Payload/<app>.app zipped. An unsigned one cannot be
    # installed as-is, but sideloading tools (AltStore, Sideloadly,
    # Xcode's Devices window) re-sign it, so it is still a useful
    # deliverable - named apart from a signed one.
    if [ "$DEVICE_SIGNED" != 1 ]; then
      IPA_PATH="$ROOT/build/apple/Markdownify-unsigned.ipa"
      IPA_UNSIGNED=1
      echo "Note: unsigned IPA - re-sign it (AltStore/Sideloadly/Xcode) before installing." >&2
    fi
    rm -rf "$ROOT/build/apple/ipa"
    mkdir -p "$ROOT/build/apple/ipa/Payload"
    # The payload bundle must be named like a normal app (Markdownify.app,
    # matching CFBundleExecutable) - sideloading tools derive the executable
    # name from the .app name, not from CFBundleExecutable.
    cp -R "$DEVICE_APP" "$ROOT/build/apple/ipa/Payload/Markdownify.app"
    ( cd "$ROOT/build/apple/ipa" && zip -qry "$IPA_PATH" Payload )
    IPA_OK=1
  fi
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
    printf '  %-28s %-10s %8s  %s (MISSING)\n' "$label" "$arch" - "$abs"
  else
    printf '  %-28s %-10s %8s  %s\n' "$label" "$arch" "$(human "$(size_of "$abs")")" "$abs"
  fi
}

echo
printf '%-28s %-10s %8s  %s\n' ARTIFACT ARCH SIZE PATH
report "XCFramework" apps/apple/Frameworks/MarkdownifyCore.xcframework "multi"
for slice in "$ROOT/apps/apple/Frameworks/MarkdownifyCore.xcframework"/*/; do
  [ -d "$slice" ] || continue
  name=$(basename "$slice")
  case "$name" in
    *macos*) arch=$HOST_ARCH ;;
    *simulator*) arch="$SIM_ARCH-sim" ;;
    *) arch=arm64 ;;
  esac
  report "slice $name" "$slice/libMarkdownifyCore.a" "$arch"
done
if want macos; then
  report "macOS app" "$BUNDLE_APP" "$HOST_ARCH"
  report "macOS CLI" "target/$CARGO_DIR/markdownify" "$HOST_ARCH"
  report "Vision helper" build/apple/markdownify-vision-helper "$HOST_ARCH"
fi
if [ "$SIM_OK" = 1 ]; then report "iOS simulator app" "$SIM_APP" "$SIM_ARCH-sim"; fi
if [ "$DEVICE_OK" = 1 ]; then
  if [ "$DEVICE_SIGNED" = 1 ]; then
    report "iOS device app" "$DEVICE_APP" arm64
  else
    report "iOS device app (unsigned)" "$DEVICE_APP" arm64
  fi
fi
if [ "$IPA_OK" = 1 ]; then
  if [ "$IPA_UNSIGNED" = 1 ]; then
    report "IPA (unsigned)" "$IPA_PATH" arm64
  else
    report "IPA" "$IPA_PATH" arm64
  fi
fi

summary="Apple $CONFIGURATION build:"
if [ "$MAC_OK" = 1 ]; then summary="$summary macOS $HOST_ARCH GUI+CLI;"; fi
if [ "$SIM_OK" = 1 ]; then summary="$summary iOS-sim GUI;"; fi
if [ "$DEVICE_OK" = 1 ]; then
  if [ "$DEVICE_SIGNED" = 1 ]; then
    summary="$summary iOS-device GUI;"
  else
    summary="$summary iOS-device GUI (unsigned);"
  fi
fi
if [ "$IPA_OK" = 1 ]; then
  if [ "$IPA_UNSIGNED" = 1 ]; then summary="$summary IPA (unsigned);"; else summary="$summary IPA;"; fi
fi
echo
echo "Summary: $summary XCFramework in apps/apple/Frameworks/"
if [ "$DEVICE_OK" = 1 ] && [ "$DEVICE_SIGNED" != 1 ]; then
  echo "Note: the iOS device app is ad-hoc signed only; it is not installable without a signing identity."
fi
if [ "$SIM_OK" = 1 ]; then
  echo "Run iOS simulator: cd apps/apple && swift-bundler run --simulator \"$IOS_SIM_DEVICE\" -c $CONFIGURATION"
fi
