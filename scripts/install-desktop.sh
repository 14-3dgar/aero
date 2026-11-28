#!/usr/bin/env bash
# Installs a desktop entry for Aero, so launchers list it and it can be the
# system's web browser. Links opened from other programs then go to the
# running window as new tabs (see crates/aero/src/desktop/instance.rs).
#
#   bash scripts/install-desktop.sh [--default] [path/to/aero]
#
# The binary defaults to target/fast/aero (built with the desktop and
# script features). --default also makes Aero the default web browser
# through xdg-settings.
set -euo pipefail

make_default=false
binary=""
for arg in "$@"; do
  case "$arg" in
    --default) make_default=true ;;
    -h|--help) sed -n '2,11p' "$0"; exit 0 ;;
    *) binary="$arg" ;;
  esac
done
root="$(cd "$(dirname "$0")/.." && pwd)"
binary="${binary:-$root/target/fast/aero}"
if [[ ! -x "$binary" ]]; then
  echo "no aero binary at $binary; build it with:" >&2
  echo "  bash scripts/cargo.sh build --profile fast -p aero --features 'desktop script'" >&2
  exit 1
fi
binary="$(cd "$(dirname "$binary")" && pwd)/$(basename "$binary")"

applications="${XDG_DATA_HOME:-$HOME/.local/share}/applications"
mkdir -p "$applications"
entry="$applications/aero.desktop"
# Exec arguments are quoted per the Desktop Entry spec.
quoted="\"$(printf '%s' "$binary" | sed 's/[\\"`$]/\\&/g')\""
cat > "$entry" <<EOF
[Desktop Entry]
Type=Application
Version=1.5
Name=Aero
GenericName=Web Browser
Comment=Browse the web
Exec=$quoted open %u
Icon=web-browser
Terminal=false
StartupNotify=true
StartupWMClass=aero
Categories=Network;WebBrowser;
MimeType=text/html;application/xhtml+xml;x-scheme-handler/http;x-scheme-handler/https;
Actions=new-window;

[Desktop Action new-window]
Name=New Tab
Exec=$quoted open about:blank
EOF
echo "wrote $entry"
if command -v update-desktop-database >/dev/null; then
  update-desktop-database "$applications" || true
fi
if $make_default; then
  xdg-settings set default-web-browser aero.desktop
  echo "Aero is now the default web browser"
fi
