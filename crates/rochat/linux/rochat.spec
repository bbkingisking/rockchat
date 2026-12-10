# Packages an already built rochat (see scripts/package-rpm.sh): the binary,
# its .desktop entry and its icon. Nothing is compiled here.
Name:           rochat
Version:        %{version}
Release:        1%{?dist}
Summary:        A Rocket.Chat client
License:        Proprietary
Source0:        rochat
Source1:        rochat.desktop
Source2:        rochat.svg

%description
A desktop client for Rocket.Chat servers.

# A prebuilt Rust binary: no debug package, and no stripping by rpmbuild.
%global debug_package %{nil}
%global __strip /bin/true

%install
install -Dm755 %{SOURCE0} %{buildroot}%{_bindir}/rochat
install -Dm644 %{SOURCE1} %{buildroot}%{_datadir}/applications/rochat.desktop
install -Dm644 %{SOURCE2} %{buildroot}%{_datadir}/icons/hicolor/scalable/apps/rochat.svg

%files
%{_bindir}/rochat
%{_datadir}/applications/rochat.desktop
%{_datadir}/icons/hicolor/scalable/apps/rochat.svg
