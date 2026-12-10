#!/bin/sh
# Frame Desk installer. Run from the extracted release folder.
#   ./install.sh                 per-user install into ~/.local (no root needed)
#   ./install.sh --system        install into /usr/local (run with sudo)
#   ./install.sh --install-deps  also install GStreamer plugins via your package manager (uses sudo)
#   ./install.sh --uninstall     remove what this script installed
#   ./install.sh --frame [host]  download the latest release and install it on a Steam Frame over SSH
set -eu

HERE=$(cd "$(dirname "$0")" && pwd)
[ "${1:-}" = "--frame" ] && { shift; exec sh "$HERE/deploy-frame.sh" "$@"; }
PREFIX="$HOME/.local"
DEPS=0
UNINSTALL=0
for a in "$@"; do
  case $a in
    --system) PREFIX=/usr/local ;;
    --prefix=*) PREFIX=${a#--prefix=} ;;
    --install-deps) DEPS=1 ;;
    --uninstall) UNINSTALL=1 ;;
    -h|--help) sed -n '2,7p' "$0"; exit 0 ;;
    *) echo "unknown option: $a" >&2; exit 1 ;;
  esac
done

BIN="$PREFIX/bin"
APPS="$PREFIX/share/applications"
ICONS="$PREFIX/share/icons/hicolor/scalable/apps"
META="$PREFIX/share/metainfo"

# app-id : binary : desktop Exec arguments
APPLIST="org.framedesk.Host:frame-desk-host:serve --pair
org.framedesk.Headset:frame-desk-headset:--help"

if [ "$UNINSTALL" = 1 ]; then
  echo "$APPLIST" | while IFS=: read -r id bin _; do
    rm -fv "$BIN/$bin" "$APPS/$id.desktop" "$ICONS/$id.svg" "$META/$id.metainfo.xml"
  done
  rm -fv "$BIN/frame-desk-steamvr"
  echo "Uninstalled. Pairing data and config in your user config dir were left alone."
  exit 0
fi

install_deps() {
  if command -v pacman >/dev/null; then
    sudo pacman -S --needed gstreamer gst-plugins-base gst-plugins-good gst-plugins-bad gst-plugins-ugly gst-plugin-pipewire gst-libav
  elif command -v apt-get >/dev/null; then
    sudo apt-get install -y gstreamer1.0-tools gstreamer1.0-plugins-base gstreamer1.0-plugins-good gstreamer1.0-plugins-bad gstreamer1.0-plugins-ugly gstreamer1.0-pipewire gstreamer1.0-libav
  elif command -v dnf >/dev/null; then
    sudo dnf install -y gstreamer1-plugins-base gstreamer1-plugins-good gstreamer1-plugins-bad-free gstreamer1-plugins-ugly-free pipewire-gstreamer gstreamer1-libav
  else
    echo "No supported package manager found; install GStreamer base/good/bad/ugly and the PipeWire plugin manually." >&2
    return 1
  fi
}
[ "$DEPS" = 1 ] && install_deps

# Dependency check (warn only)
if command -v gst-inspect-1.0 >/dev/null; then
  missing=""
  for el in videoconvert h264parse rtph264pay udpsink pipewiresrc x264enc; do
    gst-inspect-1.0 "$el" >/dev/null 2>&1 || missing="$missing $el"
  done
  [ -n "$missing" ] && echo "warning: missing GStreamer elements:$missing (re-run with --install-deps, or install the plugin packages)" >&2
else
  echo "warning: GStreamer not found (gst-inspect-1.0). Re-run with --install-deps." >&2
fi

mkdir -p "$BIN" "$APPS" "$ICONS" "$META"
found=0
for b in frame-desk-host frame-desk-steamvr frame-desk-headset; do
  if [ -f "$HERE/$b" ]; then install -Dm755 "$HERE/$b" "$BIN/$b"; echo "installed $BIN/$b"; found=1; fi
done
[ "$found" = 1 ] || { echo "no frame-desk binaries next to install.sh" >&2; exit 1; }

echo "$APPLIST" | while IFS=: read -r id bin args; do
  [ -f "$HERE/$bin" ] || continue
  sed "s|^Exec=.*|Exec=$BIN/$bin $args|" "$HERE/share/$id.desktop" > "$APPS/$id.desktop"
  install -Dm644 "$HERE/share/$id.svg" "$ICONS/$id.svg"
  install -Dm644 "$HERE/share/$id.metainfo.xml" "$META/$id.metainfo.xml"
done
command -v update-desktop-database >/dev/null && update-desktop-database "$APPS" 2>/dev/null || true

case ":$PATH:" in *":$BIN:"*) ;; *) echo "note: $BIN is not on your PATH; add it to use the commands directly." ;; esac
echo "Done. Start the host with: frame-desk-host serve --pair"
