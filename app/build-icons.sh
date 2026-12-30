#!/bin/bash
# Rebuild every app icon from app/icon.svg: `app/build-icons.sh`. Needs rsvg-convert, magick and the tauri-dev box.
set -euo pipefail
cd "$(dirname "$0")"
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT

rsvg-convert -w 1024 icon.svg -o "$tmp/icon.png"
cp "$tmp/icon.png" src-tauri/app-icon.png
distrobox enter tauri-dev -- bash -c '. ~/.local/share/tauri-dev/env.sh && cd src-tauri && cargo tauri icon --ios-color "#FFBE0B" app-icon.png'
rm src-tauri/app-icon.png
rsvg-convert -w 128 icon.svg -o src/icon.png

# Under 24 px the letters blur together: only the eyes stay.
sed -E 's|<path .*/>|<path transform="translate(46 190) scale(3)" fill="#151514" d="M0 0 64 26V46H14L0 32ZM140 0 76 26V46H126L140 32Z"/>|' icon.svg > "$tmp/eyes.svg"
for s in 16 24; do rsvg-convert -w $s "$tmp/eyes.svg" -o "$tmp/$s.png"; done
for s in 32 48 64 256; do rsvg-convert -w $s icon.svg -o "$tmp/$s.png"; done
magick "$tmp"/{16,24,32,48,64,256}.png src-tauri/icons/icon.ico

# Android masks the icon itself: the mark alone, inside the 66 dp every launcher shows.
sed -E 's|<rect[^>]*/>||; s|transform="[^"]*"|transform="translate(130 187.600) scale(1.8)"|' icon.svg > "$tmp/foreground.svg"
for root in src-tauri/icons/android src-tauri/gen/android/app/src/main/res; do
  for d in mdpi:108 hdpi:162 xhdpi:216 xxhdpi:324 xxxhdpi:432; do
    rsvg-convert -w "${d#*:}" "$tmp/foreground.svg" -o "$root/mipmap-${d%:*}/ic_launcher_foreground.png"
  done
  sed -i 's/#[0-9a-fA-F]\{6\}/#FFBE0B/' "$root/values/ic_launcher_background.xml"
done
