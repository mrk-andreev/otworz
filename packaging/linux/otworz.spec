Name:           otworz
Version:        %{version}
Release:        1%{?dist}
Summary:        Fast desktop text editor for files of any size
License:        MIT
URL:            https://github.com/mrk-andreev/otworz
Requires:       fontconfig
Requires:       libxkbcommon
Requires:       libxkbcommon-x11
Requires:       libxcb
Requires:       vulkan-loader

%description
Otworz is a fast, open-source, cross-platform desktop text editor built in Rust
and GPUI. It opens files of any size with bounded memory and byte-exact saves.

%install
install -Dm755 %{_sourcedir}/otworz %{buildroot}/usr/bin/otworz
install -Dm644 %{_sourcedir}/otworz.desktop %{buildroot}/usr/share/applications/otworz.desktop
install -Dm644 %{_sourcedir}/otworz.png %{buildroot}/usr/share/icons/hicolor/512x512/apps/otworz.png

%files
/usr/bin/otworz
/usr/share/applications/otworz.desktop
/usr/share/icons/hicolor/512x512/apps/otworz.png
