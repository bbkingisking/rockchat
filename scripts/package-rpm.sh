#!/bin/sh
# Builds rockchat for this Linux machine and packages it as an RPM (Fedora and
# the like): the binary, a .desktop entry, and the icon.
#
#   scripts/package-rpm.sh
#
# Needs rpmbuild (dnf install rpm-build). The .rpm ends up in target/rpm/.
set -eu

cd "$(dirname "$0")/.."
VERSION=$(sed -n 's/^version = "\(.*\)"/\1/p' crates/rockchat/Cargo.toml | head -1)
TOP="$PWD/target/rpm"

echo "==> building rockchat $VERSION (release)"
cargo build --release -p rockchat

echo "==> packaging"
rm -rf "$TOP"
mkdir -p "$TOP/SOURCES" "$TOP/SPECS"
cp target/release/rockchat "$TOP/SOURCES/rockchat"
strip "$TOP/SOURCES/rockchat"
cp crates/rockchat/linux/rockchat.desktop "$TOP/SOURCES/"
cp crates/rockchat/assets/icon.svg "$TOP/SOURCES/rockchat.svg"
rpmbuild -bb \
    --define "_topdir $TOP" \
    --define "version $VERSION" \
    crates/rockchat/linux/rockchat.spec
find "$TOP/RPMS" -name '*.rpm' -exec mv {} "$TOP/" \;
echo "==> done: $(ls "$TOP"/*.rpm)"
