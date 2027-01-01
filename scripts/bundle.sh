#!/bin/sh
set -eu

root=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
cd "$root"

export MACOSX_DEPLOYMENT_TARGET=14.0
build="$root/target"
app="$build/LagDot.app"

cargo build --locked --release --target-dir "$build"
mkdir -p "$app/Contents/MacOS"
install -m 755 "$build/release/lagdot" "$app/Contents/MacOS/lagdot"
install -m 644 "$root/macos/Info.plist" "$app/Contents/Info.plist"
codesign --force --sign - "$app"
echo "$app"
