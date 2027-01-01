#!/bin/sh
set -eu

root=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
cd "$root"

export MACOSX_DEPLOYMENT_TARGET=14.0
build="$root/target"
app="$build/LagDot.app"

cargo build --locked --release --target-dir "$build"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
install -m 755 "$build/release/lagdot" "$app/Contents/MacOS/lagdot"
install -m 644 "$root/macos/Info.plist" "$app/Contents/Info.plist"
install -m 644 "$root/LICENSE" "$app/Contents/Resources/LICENSE.txt"
if [ "$#" -gt 0 ]; then
    install -m 644 "$1" "$app/Contents/Resources/THIRD-PARTY-NOTICES.txt"
fi
codesign --force --sign - "$app"
echo "$app"
