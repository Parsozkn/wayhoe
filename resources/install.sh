#!/bin/sh
# Installs Wayhoe system-wide. Run it yourself when you want it:  sudo ./resources/install.sh
# Touches only Wayhoe files; KDE and other sessions are not changed.
set -e
cd "$(dirname "$0")/.."
[ -x target/release/wayhoe ] || { echo "build first: cargo build --release"; exit 1; }
install -Dm755 target/release/wayhoe            /usr/local/bin/wayhoe
install -Dm755 resources/wayhoe-session         /usr/local/bin/wayhoe-session
install -Dm644 resources/wayhoe.desktop         /usr/share/wayland-sessions/wayhoe.desktop
install -Dm755 target/release/wayhoe-settings   /usr/local/bin/wayhoe-settings
install -Dm644 resources/wayhoe-settings.desktop /usr/share/applications/wayhoe-settings.desktop
install -Dm755 target/release/wayhoe-quicklook  /usr/local/bin/wayhoe-quicklook
install -Dm644 resources/wayhoe-quicklook.desktop /usr/share/applications/wayhoe-quicklook.desktop
install -Dm755 target/release/wayhoe-files      /usr/local/bin/wayhoe-files
install -Dm644 resources/wayhoe-files.desktop   /usr/share/applications/wayhoe-files.desktop
install -Dm644 resources/pam.d/wayhoe           /etc/pam.d/wayhoe
install -Dm644 resources/portal/wayhoe.portal   /usr/share/xdg-desktop-portal/portals/wayhoe.portal
install -Dm644 resources/portal/wayhoe-portals.conf /usr/share/xdg-desktop-portal/wayhoe-portals.conf
echo "Installed. Pick 'Wayhoe' in your login screen, or run wayhoe-session from a TTY."
