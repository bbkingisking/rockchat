#!/bin/sh
# Draws rockchat's icon for Linux as an icon theme folder: the SVG, and PNGs
# at the usual sizes for launchers that can't draw SVGs (the icon theme spec
# asks for at least 48x48).
#
#   scripts/render-icons.sh <folder>
#
# makes <folder>/hicolor/{scalable,16x16,...,512x512}/apps/rockchat.{svg,png},
# laid out as under /usr/share/icons or ~/.local/share/icons. Used by
# package-rpm.sh and the release workflow's Icons job. Needs rsvg-convert (Fedora:
# librsvg2-tools, Debian/Ubuntu: librsvg2-bin).
set -eu

cd "$(dirname "$0")/.."
OUT="$1/hicolor"
SVG=crates/rockchat/assets/icon.svg

mkdir -p "$OUT/scalable/apps"
cp "$SVG" "$OUT/scalable/apps/rockchat.svg"
for size in 16 24 32 48 64 128 256 512; do
    mkdir -p "$OUT/${size}x${size}/apps"
    rsvg-convert -w "$size" -h "$size" "$SVG" -o "$OUT/${size}x${size}/apps/rockchat.png"
done
