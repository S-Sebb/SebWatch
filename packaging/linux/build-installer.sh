#!/usr/bin/env bash
# Packs SebWatch's Linux RPM and GUI binary into one self-extracting POSIX sh installer,
# SebWatch-setup-<version>-linux-x86_64.sh (#191).
#
#   packaging/linux/build-installer.sh VERSION DIR [OUT]
#
# DIR holds sebwatch-<VERSION>-1.x86_64.rpm (and optionally the sebwatch binary);
# OUT defaults to DIR/SebWatch-setup-<VERSION>-linux-x86_64.sh.
set -euo pipefail

version=${1:?usage: packaging/linux/build-installer.sh VERSION DIR [OUT]}
dir=${2:?usage: packaging/linux/build-installer.sh VERSION DIR [OUT]}
rpm_name="sebwatch-${version}-1.x86_64.rpm"
out=${3:-"$dir/SebWatch-setup-${version}-linux-x86_64.sh"}

[[ -d $dir ]] || { echo "build-installer: $dir is not a directory" >&2; exit 1; }
[[ -f $dir/$rpm_name ]] || { echo "build-installer: missing $dir/$rpm_name" >&2; exit 1; }

mkdir -p "$(dirname "$out")"
tmp=$(mktemp "${out}.XXXXXX")
stage=$(mktemp -d)
trap 'rm -rf "$tmp" "$stage"' EXIT

# Extract /usr/bin/sebwatch at build time so the graphical setup wizard needs only tar at runtime.
if [[ -f $dir/sebwatch ]]; then
  cp -- "$dir/sebwatch" "$stage/sebwatch"
elif command -v rpm2cpio >/dev/null 2>&1 && command -v cpio >/dev/null 2>&1; then
  # Through a file: cpio stops reading once it has the file, avoiding SIGPIPE on rpm2cpio.
  rpm2cpio "$dir/$rpm_name" > "$stage/payload.cpio"
  cpio -i --to-stdout --quiet ./usr/bin/sebwatch < "$stage/payload.cpio" > "$stage/sebwatch"
elif command -v bsdtar >/dev/null 2>&1; then
  bsdtar -xOf "$dir/$rpm_name" ./usr/bin/sebwatch > "$stage/sebwatch"
else
  echo "build-installer: need sebwatch binary in DIR, rpm2cpio+cpio, or bsdtar" >&2
  exit 1
fi
[[ -s $stage/sebwatch ]] || { echo "build-installer: failed to extract sebwatch from $rpm_name" >&2; exit 1; }
chmod 755 "$stage/sebwatch"

gui_sha=$(sha256sum "$stage/sebwatch" | awk '{print $1}')
rpm_sha=$(cd "$dir" && sha256sum -- "$rpm_name")
manifest=$(printf '%s\n%s  sebwatch\n' "$rpm_sha" "$gui_sha")

cat > "$tmp" <<EOF
#!/bin/sh
# SebWatch $version Linux installer (Fedora / Nobara, x86_64).
# Launches the SebChat-themed GUI setup wizard when running in a graphical session (falling back
# to terminal mode when headless or with --no-gui) and installs SebWatch's RPM.
set -eu

SEBWATCH_VERSION='$version'
SEBWATCH_RPM='$rpm_name'
SEBWATCH_GUI_SHA='$gui_sha'

usage() {
  cat <<'USAGE'
SebWatch $version Linux installer (Fedora / Nobara, x86_64)

Usage:
  sh SebWatch-setup-$version-linux-x86_64.sh
  sh SebWatch-setup-$version-linux-x86_64.sh --no-gui
  sh SebWatch-setup-$version-linux-x86_64.sh --install-rpm-only
  sh SebWatch-setup-$version-linux-x86_64.sh --help

Options:
  --no-gui             Run in terminal mode even when a graphical session is active.
  --install-rpm-only   Install only the RPM package (must run as root).
  -h, --help           Show this help and exit.
USAGE
}

mode=full
no_gui=0
case "\${1:-}" in
  '') ;;
  --no-gui) no_gui=1 ;;
  --install-rpm-only) mode=rpm ;;
  -h|--help) usage; exit 0 ;;
  *) echo "SebWatch installer: unknown option: \$1" >&2; usage >&2; exit 2 ;;
esac
[ \$# -le 1 ] || { echo "SebWatch installer: unexpected argument: \$2" >&2; exit 2; }

self=\$(readlink -f -- "\$0" 2>/dev/null || true)
if [ -z "\$self" ]; then
  case "\$0" in
    /*) self=\$0 ;;
    *) self=\$PWD/\$0 ;;
  esac
fi
[ -f "\$self" ] || { echo "SebWatch installer: cannot locate installer file (\$0)" >&2; exit 1; }

payload_line() {
  line=\$(awk '/^__SEBWATCH_PAYLOAD__\$/ { print NR + 1; exit }' "\$self")
  [ -n "\$line" ] || { echo "SebWatch installer: payload marker not found" >&2; exit 1; }
  printf '%s\n' "\$line"
}

install_rpm() {
  [ "\$(id -u)" -eq 0 ] || { echo "SebWatch installer: --install-rpm-only must run as root" >&2; exit 1; }
  line=\$(payload_line)
  tmp=\$(mktemp -d)
  chmod 700 "\$tmp"
  trap 'rm -rf "\$tmp"' EXIT
  tail -n "+\$line" "\$self" | tar -xf - -C "\$tmp"
  (
    cd "\$tmp"
    sha256sum --check --status - <<'MANIFEST'
$manifest
MANIFEST
  ) || { echo "SebWatch installer: payload checksum verification failed" >&2; exit 3; }

  dnf install -y "\$tmp/\$SEBWATCH_RPM"
}

if [ "\$mode" = rpm ]; then
  install_rpm
  exit 0
fi

if [ "\$(id -u)" -eq 0 ]; then
  install_rpm
  echo "SebWatch \$SEBWATCH_VERSION installed. Launch 'sebwatch' as your normal user."
  exit 0
fi

if [ "\$no_gui" -eq 0 ] && [ -n "\${DISPLAY:-}\${WAYLAND_DISPLAY:-}" ]; then
  line=\$(payload_line)
  gui_tmp=\$(mktemp -d)
  chmod 700 "\$gui_tmp"
  trap 'rm -rf "\$gui_tmp"' EXIT
  tail -n "+\$line" "\$self" | tar -xf - -C "\$gui_tmp" sebwatch
  printf '%s  %s\n' "\$SEBWATCH_GUI_SHA" "\$gui_tmp/sebwatch" | sha256sum --check --status - || {
    echo "SebWatch installer: GUI checksum verification failed" >&2
    exit 3
  }
  chmod 700 "\$gui_tmp/sebwatch"
  if "\$gui_tmp/sebwatch" --setup "\$self" --started-file "\$gui_tmp/started"; then
    rm -rf "\$gui_tmp"
    trap - EXIT
    exit 0
  fi
  if [ -f "\$gui_tmp/started" ]; then
    rm -rf "\$gui_tmp"
    trap - EXIT
    exit 1
  fi
  rm -rf "\$gui_tmp"
  trap - EXIT
  echo "SebWatch installer: graphical setup could not start; falling back to terminal setup." >&2
fi

was_installed=0
[ -x /usr/bin/sebwatch ] && was_installed=1

self_sha=\$(sha256sum "\$self" | awk '{print \$1}')
root_run='set -eu; d=\$(mktemp -d); trap "rm -rf \"\$d\"" EXIT; chmod 700 "\$d"; cp -- "\$1" "\$d/setup.sh"; got=\$(sha256sum "\$d/setup.sh" | cut -d" " -f1); [ "\$got" = "\$2" ] || { echo "SebWatch installer changed before elevation" >&2; exit 3; }; /bin/sh "\$d/setup.sh" --install-rpm-only'
if [ -t 0 ] && [ -t 1 ] && command -v sudo >/dev/null 2>&1; then
  sudo /bin/sh -c "\$root_run" sh "\$self" "\$self_sha"
elif command -v pkexec >/dev/null 2>&1; then
  pkexec /bin/sh -c "\$root_run" sh "\$self" "\$self_sha"
elif command -v sudo >/dev/null 2>&1; then
  sudo /bin/sh -c "\$root_run" sh "\$self" "\$self_sha"
else
  echo "SebWatch installer: neither sudo nor pkexec found; run as root with --install-rpm-only." >&2
  exit 1
fi

if [ "\$was_installed" -eq 0 ] && [ -x /usr/bin/sebwatch ]; then
  /usr/bin/sebwatch --bind-win-esc >/dev/null 2>&1 || true
fi

echo "SebWatch \$SEBWATCH_VERSION is installed. Run 'sebwatch' or press Win+Esc (KDE Plasma) to open it."
exit 0
__SEBWATCH_PAYLOAD__
EOF

tar -cf - -C "$dir" "$rpm_name" -C "$stage" sebwatch >> "$tmp"
chmod 755 "$tmp"
mv -f "$tmp" "$out"
echo "$out"
