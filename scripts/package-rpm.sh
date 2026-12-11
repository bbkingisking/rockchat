#!/bin/sh
# Builds rockchat for this Linux machine and packages it as an RPM (Fedora and
# the like): the binary, a .desktop entry, and the icon (see render-icons.sh).
# The same stripped
# binary is also put on its own in a .tar.gz, for other distributions.
#
#   scripts/package-rpm.sh
#
# Needs rpmbuild and rsvg-convert (dnf install rpm-build librsvg2-tools).
# The .rpm and the .tar.gz end up in target/rpm/.
set -eu

cd "$(dirname "$0")/.."
VERSION=$(sed -n 's/^version = "\(.*\)"/\1/p' crates/rockchat/Cargo.toml | head -1)
ARCH=$(uname -m)
TOP="$PWD/target/rpm"

echo "==> building rockchat $VERSION (release)"
cargo build --release -p rockchat

echo "==> packaging"
rm -rf "$TOP"
mkdir -p "$TOP/SOURCES" "$TOP/SPECS"
cp "${CARGO_TARGET_DIR:-target}/release/rockchat" "$TOP/SOURCES/rockchat"
strip "$TOP/SOURCES/rockchat"
cp crates/rockchat/linux/rockchat.desktop "$TOP/SOURCES/"
scripts/render-icons.sh "$TOP/SOURCES"
rpmbuild -bb \
    --define "_topdir $TOP" \
    --define "version $VERSION" \
    crates/rockchat/linux/rockchat.spec
find "$TOP/RPMS" -name '*.rpm' -exec mv {} "$TOP/" \;
# A tarball rather than the bare file, so it keeps its executable bit.
tar -czf "$TOP/rockchat-$VERSION-linux-$ARCH.tar.gz" -C "$TOP/SOURCES" rockchat
echo "==> done: $(ls "$TOP"/*.rpm "$TOP"/*.tar.gz)"
