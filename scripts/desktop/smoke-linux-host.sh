#!/bin/sh
# One distro's leg of `cargo xtask smoke-linux` (xtask/src/smoke.rs): packages in /pkg, results in /out.
set -eu

: "${VERSION:?}" "${DEB:?}" "${RPM:?}" "${AUR:?}" "${PACKAGE:?}" "${LIB_DIR:?}" "${BIN:?}" "${COMPAT_BIN:?}" "${IDENTIFIER:?}"

fail() { echo "FAIL $*"; exit 1; }

# check_installed <install-source>
check_installed() {
  version="$("$LIB_DIR/hyprlayer-server" --version)" || fail "the installed server does not run"
  echo "server --version: $version"
  for link in "/usr/bin/$BIN" "/usr/bin/$COMPAT_BIN"; do
    [ "$(readlink -f "$link")" = "$LIB_DIR/$BIN" ] || fail "$link does not lead to $LIB_DIR/$BIN"
  done
  echo "PASS /usr/bin/$BIN and /usr/bin/$COMPAT_BIN lead to the app"
  for bin in "$LIB_DIR/$BIN" "$LIB_DIR/hyprlayer-server"; do
    missing="$(ldd "$bin" | grep 'not found' || true)"
    [ -z "$missing" ] || fail "unresolved libraries in $bin: $missing"
  done
  echo "PASS every library resolves"
  [ "$(sha256sum <"$LIB_DIR/hyprlayer-server")" = "$(sha256sum </pkg/hyprlayer-server-x86_64-unknown-linux-gnu)" ] \
    || fail "installed server differs from the release asset"
  echo "PASS installed server matches the release asset"
  [ "$(cat "$LIB_DIR/install-source")" = "$1" ] \
    || fail "install-source reads $(cat "$LIB_DIR/install-source"), not $1, so updates would be wrong"
  echo "PASS install-source reads $1"
}

case "$1" in
  deb)
    export DEBIAN_FRONTEND=noninteractive
    apt-get update -qq >/dev/null
    apt-get install -y -qq "/pkg/$DEB" >/tmp/install.log 2>&1 || { tail -30 /tmp/install.log; fail "apt install"; }
    . /etc/os-release
    echo "PASS installed $(dpkg-query -W -f='${Package} ${Version}' "$PACKAGE") on $PRETTY_NAME"
    check_installed deb ;;
  rpm)
    dnf install -y -q "/pkg/$RPM" >/tmp/install.log 2>&1 || { tail -30 /tmp/install.log; fail "dnf install"; }
    . /etc/os-release
    echo "PASS installed $(rpm -q "$PACKAGE") on $PRETTY_NAME"
    check_installed rpm ;;
  zypper)
    zypper -n install --recommends --allow-unsigned-rpm "/pkg/$RPM" >/tmp/install.log 2>&1 || { tail -30 /tmp/install.log; fail "zypper install"; }
    . /etc/os-release
    echo "PASS installed $(rpm -q "$PACKAGE") on $PRETTY_NAME"
    check_installed rpm ;;
  aur)
    # Rosetta rejects the x86_64 seccomp filter pacman's download sandbox installs.
    sed -i 's/^#DisableSandboxSyscalls/DisableSandboxSyscalls/' /etc/pacman.conf
    pacman -Syu --noconfirm --needed sudo dbus xorg-server-xvfb xorg-xwd imagemagick ttf-dejavu vulkan-swrast \
      >/tmp/pacman.log 2>&1 || { tail -30 /tmp/pacman.log; fail "pacman"; }
    useradd -m tester && echo 'tester ALL=(ALL) NOPASSWD: ALL' >/etc/sudoers.d/tester
    cp -r "/pkg/aur/$AUR" /home/tester/aur
    # A local file named like the PKGBUILD's source skips the download but not the sha256 check.
    cp "/pkg/$DEB" /home/tester/aur/
    chown -R tester: /home/tester/aur
    su tester -c 'cd ~/aur && makepkg -si --noconfirm' >/tmp/install.log 2>&1 || { tail -40 /tmp/install.log; fail "makepkg"; }
    echo "PASS makepkg verified the deb against the PKGBUILD and installed $(pacman -Q "$AUR")"
    check_installed aur-rc
    log="/home/tester/.local/share/$IDENTIFIER/logs/hyprlayer-native.log"
    su tester -c "
      export XDG_RUNTIME_DIR=/tmp/xdg-tester DISPLAY=:99
      mkdir -p -m 700 \$XDG_RUNTIME_DIR
      Xvfb :99 -screen 0 1440x900x24 >/dev/null 2>&1 &
      sleep 2
      eval \"\$(dbus-launch --sh-syntax)\"
      /usr/bin/$BIN >/tmp/app.log 2>&1 &
      i=0
      while [ \$i -lt 90 ] && ! grep -qs 'connected to this machine' $log; do sleep 2; i=\$((i + 1)); done
      sleep 5
      xwd -root -silent | magick xwd:- /out/arch-screenshot.png
    "
    trouble() { tail -20 /tmp/app.log; tail -20 "$log" 2>/dev/null || true; fail "$@"; }
    # Under Rosetta the process name is rosetta, so match the command line.
    pgrep -f "/usr/bin/$BIN" >/dev/null || trouble "the app exited"
    grep -q 'connected to this machine' "$log" || trouble "the app never reached its server"
    echo "PASS the app launched, started its server and connected: $(grep -o 'connected to this machine[^:]*: server [^,]*' "$log" | head -n1)" ;;
  *) echo "unknown mode $1" >&2; exit 1 ;;
esac
