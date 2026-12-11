# Packages an already built rockchat (see scripts/package-rpm.sh): the binary,
# its .desktop entry and its icon. Nothing is compiled here.
Name:           rockchat
Version:        %{version}
Release:        1%{?dist}
Summary:        A Rocket.Chat client
License:        Proprietary
Source0:        rockchat
Source1:        rockchat.desktop

%description
A desktop client for Rocket.Chat servers.

# A prebuilt Rust binary: no debug package, and no stripping by rpmbuild.
%global debug_package %{nil}
%global __strip /bin/true

%install
install -Dm755 %{SOURCE0} %{buildroot}%{_bindir}/rockchat
install -Dm644 %{SOURCE1} %{buildroot}%{_datadir}/applications/rockchat.desktop
# The icon, as SVG and PNGs (scripts/render-icons.sh drew them).
mkdir -p %{buildroot}%{_datadir}/icons
cp -r %{_sourcedir}/hicolor %{buildroot}%{_datadir}/icons/
# Tells rockchat a package manager looks after it, so it doesn't update
# itself (src/updates/install.rs looks for it, next to the binary's folder).
# Its text is shown in rockchat's settings.
mkdir -p %{buildroot}%{_prefix}/lib/rockchat
echo "Updates are managed by your package manager." > %{buildroot}%{_prefix}/lib/rockchat/package-manager

%files
%{_bindir}/rockchat
%{_datadir}/applications/rockchat.desktop
%{_datadir}/icons/hicolor/*/apps/rockchat.*
%dir %{_prefix}/lib/rockchat
%{_prefix}/lib/rockchat/package-manager
