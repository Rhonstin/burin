#!/usr/bin/env bash
# Repacks a Tauri AppImage without the bundled libwayland-* libraries.
#
# The AppImage is built on an older distro (Ubuntu 22.04) and ships its
# libwayland. On newer systems the host's Mesa EGL needs a newer libwayland,
# so WebKitWebProcess aborts with "Could not create default EGL display:
# EGL_BAD_PARAMETER". libwayland is ABI-stable and present on every desktop
# system, so the host copy is the right one to use.
#
# Usage: scripts/fix-appimage.sh path/to/App.AppImage
set -euo pipefail

appimage=$(realpath "$1")
chmod +x "$appimage"
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
cd "$work"

tool="${APPIMAGETOOL:-$work/appimagetool}"
if [[ ! -x "$tool" ]]; then
  curl -fsSL -o "$tool" \
    "https://github.com/AppImage/appimagetool/releases/download/continuous/appimagetool-x86_64.AppImage"
  chmod +x "$tool"
fi

# Neither step needs FUSE this way (CI runners don't have it).
APPIMAGE_EXTRACT_AND_RUN=1 "$appimage" --appimage-extract >/dev/null
removed=$(find squashfs-root -name 'libwayland-*.so*' -print -delete | wc -l)
echo "removed $removed bundled libwayland libraries"

ARCH=x86_64 APPIMAGE_EXTRACT_AND_RUN=1 "$tool" --no-appstream squashfs-root "$work/fixed.AppImage" >/dev/null
mv "$work/fixed.AppImage" "$appimage"
chmod +x "$appimage"
echo "repacked $appimage"
