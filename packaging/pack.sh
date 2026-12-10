#!/bin/sh
# Build release tarballs (with installer) into release-artifacts/. Run from repo root after building.
set -eu
cd "$(dirname "$0")/.."
R=$PWD/release-artifacts; rm -rf "$R"; mkdir -p "$R/stage"
pack() { # name, then binaries; app ids chosen by binary
  n=$1; shift; d=$R/stage/$n; mkdir -p "$d/share"
  cp LICENSE packaging/install.sh packaging/deploy-frame.sh "$d/"
  for f in "$@"; do cp "$f" "$d/"
    case $(basename "$f") in
      frame-desk-host) id=Host ;; frame-desk-headset) id=Headset ;; *) continue ;; esac
    cp packaging/org.framedesk.$id.desktop packaging/org.framedesk.$id.svg packaging/org.framedesk.$id.metainfo.xml "$d/share/"
  done
  tar -C "$R/stage" -czf "$R/$n.tar.gz" "$n"
}
pack frame-desk-x86_64-linux target/release/frame-desk-host target/release/frame-desk-steamvr
pack frame-desk-headset-aarch64-linux target/aarch64-unknown-linux-gnu/release/frame-desk-headset
rm -rf "$R/stage"; (cd "$R" && sha256sum *.tar.gz > SHA256SUMS && ls -lh)
