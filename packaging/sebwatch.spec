# Binary package from a built checkout: scripts/package rpm builds the release binary first and
# passes the version from the workspace Cargo.toml and the checkout as the source folder.
%global debug_package %{nil}

Name:           sebwatch
Version:        %{pkg_version}
Release:        1
Summary:        See what each app uses: CPU, memory, GPU, disk and network
License:        Apache-2.0
URL:            https://github.com/S-Sebb/SebWatch
ExclusiveArch:  x86_64

# Loaded at run time, so rpm's ELF scan doesn't find them: the windowing system (Wayland or X11),
# keyboard layouts and GL through EGL or GLX; fontconfig is linked and found. NVML comes with the NVIDIA driver and is
# optional.
Requires:       libwayland-client.so.0()(64bit)
Requires:       libwayland-cursor.so.0()(64bit)
Requires:       libwayland-egl.so.1()(64bit)
Requires:       libxkbcommon.so.0()(64bit)
Requires:       libxkbcommon-x11.so.0()(64bit)
Requires:       libX11.so.6()(64bit)
Requires:       libX11-xcb.so.1()(64bit)
Requires:       libXcursor.so.1()(64bit)
Requires:       libXi.so.6()(64bit)
Requires:       libXrandr.so.2()(64bit)
Requires:       libEGL.so.1()(64bit)
Requires:       libGL.so.1()(64bit)
Requires:       hicolor-icon-theme

%description
SebWatch shows how much RAM, swap, CPU, disk, network, GPU and VRAM each app uses, with the parts
adding up to the totals.

%install
cd %{_sourcedir}
install -Dm755 target/release/sebwatch %{buildroot}%{_bindir}/sebwatch
install -Dm644 packaging/sebwatch.desktop %{buildroot}%{_datadir}/applications/sebwatch.desktop
# The network helper (Download and Upload): started by its socket when SebWatch connects.
install -Dm755 target/release/sebwatch-net %{buildroot}%{_libexecdir}/sebwatch-net
install -Dm644 packaging/sebwatch-net.service %{buildroot}/usr/lib/systemd/system/sebwatch-net.service
install -Dm644 packaging/sebwatch-net.socket %{buildroot}/usr/lib/systemd/system/sebwatch-net.socket
for icon in art/icons/hicolor/*/apps/sebwatch.png; do
    install -Dm644 "$icon" "%{buildroot}%{_datadir}/icons/${icon#art/icons/}"
done
install -Dm644 LICENSE %{buildroot}%{_datadir}/licenses/%{name}/LICENSE

# An upgrade from a release without the network helper enables it like a first install: the
# marker says its socket unit is new.
%pre
if [ $1 -gt 1 ] && [ ! -e /usr/lib/systemd/system/sebwatch-net.socket ]; then
    mkdir -p %{_localstatedir}/lib/rpm-state/sebwatch && touch %{_localstatedir}/lib/rpm-state/sebwatch/net-new
fi

# Win+Esc opens SebWatch instead of System Monitor for whoever ran `sudo dnf install`, in their
# running Plasma session, and goes back to System Monitor on removal. Without one (dnf from
# Discover, no Plasma) nothing changes: `sebwatch --bind-win-esc` binds it by hand.
%post
# The package owns the helper now: a copy the AppImage's Enable installed (in /usr/local and
# /etc, which would override these units and never update) goes.
if [ -e /etc/systemd/system/sebwatch-net.socket ]; then
    systemctl disable --now sebwatch-net.socket >/dev/null 2>&1 || :
    systemctl stop sebwatch-net.service >/dev/null 2>&1 || :
    rm -f /etc/systemd/system/sebwatch-net.socket /etc/systemd/system/sebwatch-net.service \
        /usr/local/libexec/sebwatch-net
fi
# The network helper's socket listens from now on (no systemd, as in a container: nothing).
systemctl daemon-reload >/dev/null 2>&1 || :
if [ $1 -eq 1 ] || [ -e %{_localstatedir}/lib/rpm-state/sebwatch/net-new ]; then
    systemctl enable --now sebwatch-net.socket >/dev/null 2>&1 || :
    rm -rf %{_localstatedir}/lib/rpm-state/sebwatch
else
    # A running older helper makes way; the next connection starts this one.
    systemctl stop sebwatch-net.service >/dev/null 2>&1 || :
fi
if [ $1 -eq 1 ] && [ -n "${SUDO_USER:-}" ]; then
    runuser -u "$SUDO_USER" -- env DBUS_SESSION_BUS_ADDRESS="unix:path=/run/user/$(id -u "$SUDO_USER")/bus" \
        %{_bindir}/sebwatch --bind-win-esc >/dev/null 2>&1 || :
fi

%preun
if [ $1 -eq 0 ]; then
    systemctl disable --now sebwatch-net.socket >/dev/null 2>&1 || :
    systemctl stop sebwatch-net.service >/dev/null 2>&1 || :
    # Its programs stay attached (pinned) until unpinned.
    %{_libexecdir}/sebwatch-net --detach >/dev/null 2>&1 || :
fi
if [ $1 -eq 0 ] && [ -n "${SUDO_USER:-}" ]; then
    runuser -u "$SUDO_USER" -- env DBUS_SESSION_BUS_ADDRESS="unix:path=/run/user/$(id -u "$SUDO_USER")/bus" \
        %{_bindir}/sebwatch --unbind-win-esc >/dev/null 2>&1 || :
fi

%files
%dir %{_datadir}/licenses/%{name}
%license %{_datadir}/licenses/%{name}/LICENSE
%{_bindir}/sebwatch
%{_libexecdir}/sebwatch-net
/usr/lib/systemd/system/sebwatch-net.service
/usr/lib/systemd/system/sebwatch-net.socket
%{_datadir}/applications/sebwatch.desktop
%{_datadir}/icons/hicolor/*/apps/sebwatch.png
