#!/bin/sh
# Cross-build frame-desk-headset for aarch64 using the sysroot in .sysroot/root
cd "$(dirname "$0")"
S=$PWD/.sysroot/root
export PKG_CONFIG_ALLOW_CROSS=1 PKG_CONFIG_SYSROOT_DIR=$S
export PKG_CONFIG_PATH=$S/usr/lib/pkgconfig:$S/usr/share/pkgconfig PKG_CONFIG_LIBDIR=$PKG_CONFIG_PATH
exec cargo build --release --target aarch64-unknown-linux-gnu -p frame-desk-headset "$@"
