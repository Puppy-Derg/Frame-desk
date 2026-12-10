#!/bin/sh
# Push and install the Frame Desk headset app on a Steam Frame over SSH.
#   ./deploy-frame.sh user@frame-host [path/to/frame-desk-headset-aarch64-linux.tar.gz]
# Works over Wi-Fi/LAN, or over USB if the Frame shows up as a network interface
# (then use its USB link address as the host). Needs ssh + scp, and SSH enabled on the Frame.
set -eu
[ $# -ge 1 ] || { sed -n '2,6p' "$0"; exit 1; }
TARGET=$1
HERE=$(cd "$(dirname "$0")" && pwd)
TARBALL=${2:-}
if [ -z "$TARBALL" ]; then
  for c in "$HERE"/frame-desk-headset-aarch64-linux.tar.gz "$HERE"/../release-artifacts/frame-desk-headset-aarch64-linux.tar.gz; do
    [ -f "$c" ] && TARBALL=$c && break
  done
fi
[ -f "${TARBALL:-}" ] || { echo "headset tarball not found; pass its path as the 2nd argument" >&2; exit 1; }

NAME=$(basename "$TARBALL" .tar.gz)
echo "Uploading $(basename "$TARBALL") to $TARGET ..."
scp -q "$TARBALL" "$TARGET:/tmp/$NAME.tar.gz"
ssh "$TARGET" "set -e; cd /tmp && rm -rf $NAME && tar -xzf $NAME.tar.gz && cd $NAME && ./install.sh && rm -rf /tmp/$NAME /tmp/$NAME.tar.gz"
echo "Installed. On the Frame run: frame-desk-headset --help"
