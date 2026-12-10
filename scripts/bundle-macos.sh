#!/bin/sh
# Wraps a release build of rochat into rochat.app, and optionally a .dmg.
#
#   scripts/bundle-macos.sh [--dmg] [--universal]
#
# The app ends up in target/bundle/rochat.app (the .dmg next to it).
# --universal builds for Apple silicon and Intel and joins the two.
#
# The icon is made here from crates/rochat/macos/icon.svg, with rsvg-convert
# (brew install librsvg) or Inkscape, whichever is installed. That file is
# local only, not in git (its artwork may not be published): without it, the
# app gets macOS's default icon.
#
# Signing: with a code-signing certificate named in $SIGN_IDENTITY (default
# "rochat dev", the self-signed one used for development) it's signed with
# that, so the Keychain keeps trusting the app from one build to the next;
# without one, ad hoc ("-"), which runs fine but is a stranger to the
# Keychain after each build.
set -eu

cd "$(dirname "$0")/.."
DMG=no
UNIVERSAL=no
for arg in "$@"; do
    case "$arg" in
        --dmg) DMG=yes ;;
        --universal) UNIVERSAL=yes ;;
        *) echo "unknown option: $arg" >&2; exit 2 ;;
    esac
done

VERSION=$(sed -n 's/^version = "\(.*\)"/\1/p' crates/rochat/Cargo.toml | head -1)
OUT=target/bundle
APP="$OUT/rochat.app"
SIGN_IDENTITY="${SIGN_IDENTITY:-rochat dev}"

echo "==> building rochat $VERSION (release)"
if [ "$UNIVERSAL" = yes ]; then
    rustup target add aarch64-apple-darwin x86_64-apple-darwin >/dev/null
    cargo build --release -p rochat --target aarch64-apple-darwin
    cargo build --release -p rochat --target x86_64-apple-darwin
    BIN="$OUT/rochat-universal"
    mkdir -p "$OUT"
    lipo -create -output "$BIN" \
        target/aarch64-apple-darwin/release/rochat target/x86_64-apple-darwin/release/rochat
else
    cargo build --release -p rochat
    BIN=target/release/rochat
fi

echo "==> assembling $APP"
rm -rf "$APP"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
cp "$BIN" "$APP/Contents/MacOS/rochat"
sed "s/@VERSION@/$VERSION/g" crates/rochat/macos/Info.plist > "$APP/Contents/Info.plist"
printf 'APPL????' > "$APP/Contents/PkgInfo"

ICON_SVG=crates/rochat/macos/icon.svg
if [ -f "$ICON_SVG" ]; then
echo "==> making the icon"
ICONSET="$OUT/AppIcon.iconset"
rm -rf "$ICONSET"
mkdir -p "$ICONSET"
render() { # size, output
    if command -v rsvg-convert >/dev/null; then
        rsvg-convert -w "$1" -h "$1" "$ICON_SVG" -o "$2"
    elif command -v inkscape >/dev/null; then
        inkscape "$ICON_SVG" -o "$2" -w "$1" -h "$1" 2>/dev/null
    else
        echo "no SVG renderer: brew install librsvg (or Inkscape)" >&2; exit 1
    fi
}
for size in 16 32 128 256 512; do
    render "$size" "$ICONSET/icon_${size}x${size}.png"
    render $((size * 2)) "$ICONSET/icon_${size}x${size}@2x.png"
done
iconutil -c icns "$ICONSET" -o "$APP/Contents/Resources/AppIcon.icns"
rm -rf "$ICONSET"
else
    echo "==> no $ICON_SVG (it's local only): the default icon"
fi

if security find-certificate -c "$SIGN_IDENTITY" >/dev/null 2>&1; then
    echo "==> signing with \"$SIGN_IDENTITY\""
    codesign --force --deep --sign "$SIGN_IDENTITY" "$APP"
else
    echo "==> signing ad hoc (no \"$SIGN_IDENTITY\" certificate)"
    codesign --force --deep --sign - "$APP"
fi

if [ "$DMG" = yes ]; then
    DMG_FILE="$OUT/rochat-$VERSION.dmg"
    echo "==> making $DMG_FILE"
    STAGE="$OUT/dmg"
    rm -rf "$STAGE" "$DMG_FILE"
    mkdir -p "$STAGE"
    cp -R "$APP" "$STAGE/"
    ln -s /Applications "$STAGE/Applications"   # drag the app onto it to install
    hdiutil create -volname "rochat $VERSION" -srcfolder "$STAGE" -ov -format UDZO "$DMG_FILE" >/dev/null
    rm -rf "$STAGE"
fi
echo "==> done: $APP"
