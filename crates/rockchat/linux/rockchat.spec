# Packages an already built rockchat (see scripts/package-rpm.sh): the binary,
# its .desktop entry and its icon. Nothing is compiled here.
Name:           rockchat
Version:        %{version}
Release:        1%{?dist}
Summary:        A Rocket.Chat client
License:        Proprietary
Source0:        rockchat
Source1:        rockchat.desktop
Source2:        rockchat.svg

%description
A desktop client for Rocket.Chat servers.

# A prebuilt Rust binary: no debug package, and no stripping by rpmbuild.
%global debug_package %{nil}
%global __strip /bin/true

%install
install -Dm755 %{SOURCE0} %{buildroot}%{_bindir}/rockchat
install -Dm644 %{SOURCE1} %{buildroot}%{_datadir}/applications/rockchat.desktop
install -Dm644 %{SOURCE2} %{buildroot}%{_datadir}/icons/hicolor/scalable/apps/rockchat.svg

%files
%{_bindir}/rockchat
%{_datadir}/applications/rockchat.desktop
%{_datadir}/icons/hicolor/scalable/apps/rockchat.svg
