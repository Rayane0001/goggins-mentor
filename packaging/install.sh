#!/bin/bash
# Install or update goggins for this user, from the folder of an unpacked release.
set -euo pipefail
cd "$(dirname "$0")"

missing=()
for p in bwrap espeak-ng ffmpeg git systemd-creds unzip xdg-dbus-proxy; do
  command -v "$p" >/dev/null || missing+=("$p")
done
[ ${#missing[@]} -eq 0 ] || { echo "Install these programs first: ${missing[*]}" >&2; exit 1; }
command -v agy >/dev/null || command -v claude >/dev/null ||
  { echo "goggins works through agy or Claude Code: install one and sign in first." >&2; exit 1; }

# Replaced files stay beside the new ones as *.prev.
install -D -b -S .prev -m 755 -t ~/.local/bin goggins
install -D -b -S .prev -m 644 -t ~/.config/systemd/user goggins*.service goggins*.timer
~/.local/bin/goggins init
systemctl --user daemon-reload
systemctl --user enable goggins.service
systemctl --user restart goggins.service
systemctl --user enable --now goggins-morning.timer goggins-weekly.timer

cat <<'END'
goggins is running on http://127.0.0.1:7717.
Pairing key for your other devices: ~/.local/bin/goggins token
END
