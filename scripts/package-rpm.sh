#!/bin/sh
# Builds rochat for this Linux machine and packages it as an RPM (Fedora and
# the like): the binary, a .desktop entry, and the icon.
#
#   scripts/package-rpm.sh
#
# Needs rpmbuild (dnf install rpm-build). The .rpm ends up in target/rpm/.
set -eu

cd "$(dirname "$0")/.."
VERSION=$(sed -n 's/^version = "\(.*\)"/\1/p' crates/rochat/Cargo.toml | head -1)
TOP="$PWD/target/rpm"

echo "==> building rochat $VERSION (release)"
cargo build --release -p rochat

echo "==> packaging"
rm -rf "$TOP"
mkdir -p "$TOP/SOURCES" "$TOP/SPECS"
cp target/release/rochat "$TOP/SOURCES/rochat"
strip "$TOP/SOURCES/rochat"
cp crates/rochat/linux/rochat.desktop "$TOP/SOURCES/"
cp crates/rochat/assets/icon.svg "$TOP/SOURCES/rochat.svg"
rpmbuild -bb \
    --define "_topdir $TOP" \
    --define "version $VERSION" \
    crates/rochat/linux/rochat.spec
find "$TOP/RPMS" -name '*.rpm' -exec mv {} "$TOP/" \;
echo "==> done: $(ls "$TOP"/*.rpm)"
