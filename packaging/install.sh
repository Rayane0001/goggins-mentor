#!/bin/bash
# Install or update Dogged for this user, from the folder of an unpacked release.
set -euo pipefail
cd "$(dirname "$0")"

missing=()
for p in bwrap espeak-ng ffmpeg git systemd-creds unzip xdg-dbus-proxy; do
  command -v "$p" >/dev/null || missing+=("$p")
done
[ ${#missing[@]} -eq 0 ] || { echo "Install these programs first: ${missing[*]}" >&2; exit 1; }
command -v agy >/dev/null || command -v claude >/dev/null ||
  { echo "Dogged works through agy or Claude Code: install one and sign in first." >&2; exit 1; }

# Replaced files stay beside the new ones as *.prev.
install -D -b -S .prev -m 755 -t ~/.local/bin dogged
install -D -b -S .prev -m 644 -t ~/.config/systemd/user dogged*.service dogged*.timer
~/.local/bin/dogged init
systemctl --user daemon-reload
systemctl --user enable dogged.service
systemctl --user restart dogged.service
systemctl --user enable --now dogged-morning.timer dogged-weekly.timer

cat <<'END'
Dogged is running on http://127.0.0.1:7717.
Pairing key for your other devices: ~/.local/bin/dogged token
END
