#!/bin/sh
# Download the latest Frame Desk headset release and install it on a Steam Frame over SSH.
#
#   ./deploy-frame.sh                      tries steamos@frame, asks for the Frame's IP if that fails
#   ./deploy-frame.sh [user@]host          use a specific address (e.g. the Frame's USB/Wi-Fi IP)
#   ./deploy-frame.sh [user@]host FILE     deploy a local tarball instead of downloading
#
# Requires Developer Mode on the Frame (the SSH password is the one set there).
# You'll be asked for that password once.
# Env: FRAME_DESK_REPO overrides the GitHub repo (default Puppy-Derg/Frame-desk).
set -eu

REPO=${FRAME_DESK_REPO:-Puppy-Derg/Frame-desk}
ASSET=frame-desk-headset-aarch64-linux.tar.gz
BASE=https://github.com/$REPO/releases/latest/download
WORK=$(mktemp -d)
SOCK=$WORK/ssh.sock
trap 'ssh -O exit -o ControlPath="$SOCK" x >/dev/null 2>&1 || true; rm -rf "$WORK"' EXIT

TARGET=${1:-}
TARBALL=${2:-}

# --- pick the SSH target -------------------------------------------------
reachable() { # reachable = anything other than a network-level failure
  out=$(ssh -o BatchMode=yes -o ConnectTimeout=5 -o StrictHostKeyChecking=accept-new "$1" true 2>&1) && return 0
  case $out in
    *"Could not resolve"*|*"timed out"*|*"refused"*|*"No route"*|*"unreachable"*) return 1 ;;
    *) return 0 ;; # e.g. "Permission denied": the host is there, it just wants a password
  esac
}
if [ -z "$TARGET" ]; then
  echo "Looking for the Frame at steamos@frame ..."
  if reachable steamos@frame; then
    TARGET=steamos@frame
  else
    echo "Couldn't reach steamos@frame."
    printf "Enter the Frame's IP address or hostname: "
    read -r ip
    [ -n "$ip" ] || { echo "no address given" >&2; exit 1; }
    TARGET=steamos@$ip
    reachable "$TARGET" || { echo "Couldn't reach $TARGET. Is Developer Mode on and the Frame awake?" >&2; exit 1; }
  fi
else
  case $TARGET in *@*) ;; *) TARGET=steamos@$TARGET ;; esac
fi
echo "Using $TARGET"

# --- get the release -----------------------------------------------------
if [ -z "$TARBALL" ]; then
  echo "Downloading the latest release from github.com/$REPO ..."
  curl -fsSL -o "$WORK/$ASSET" "$BASE/$ASSET" || { echo "download failed (is there a published release with $ASSET?)" >&2; exit 1; }
  if curl -fsSL -o "$WORK/SHA256SUMS" "$BASE/SHA256SUMS"; then
    (cd "$WORK" && grep " $ASSET\$" SHA256SUMS | sha256sum -c -) || { echo "checksum mismatch, aborting" >&2; exit 1; }
  else
    echo "warning: no SHA256SUMS in the release; skipping checksum" >&2
  fi
  TARBALL=$WORK/$ASSET
fi
[ -f "$TARBALL" ] || { echo "tarball not found: $TARBALL" >&2; exit 1; }
NAME=$(basename "$TARBALL" .tar.gz)

# --- deploy (one connection, so the password is asked once) --------------
SSHO="-o ControlMaster=auto -o ControlPath=$SOCK -o ControlPersist=120"
ssh $SSHO -o StrictHostKeyChecking=accept-new "$TARGET" true   # prompts for the password
scp -q $SSHO "$TARBALL" "$TARGET:/tmp/$NAME.tar.gz"
ssh $SSHO "$TARGET" "set -e; cd /tmp && rm -rf $NAME && tar -xzf $NAME.tar.gz && cd $NAME && ./install.sh && cd /tmp && rm -rf $NAME $NAME.tar.gz"
echo "Installed on the Frame. Run: ssh $TARGET frame-desk-headset --help"
