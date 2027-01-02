#!/usr/bin/env bash
# Give each binary a private profile, display (started by the test), bus and loopback.
set -euo pipefail
umask 077
cd "$(dirname "$0")/.."
binary=$(realpath "$1")
shift
profile=$(mktemp -d /tmp/hm-gtk.XXXXXXXX)
trap 'rm -rf -- "$profile"' EXIT
mkdir "$profile"/{evidence,runtime,home}
x11=$PWD/cache/x11/root/usr
display=$x11/bin/Xvfb
if [[ ! -x "$display" ]]; then display=$(command -v Xvfb); fi
env -i PATH="$x11/bin:/usr/bin" LD_LIBRARY_PATH="$x11/lib" \
    HOME="$profile/home" XDG_RUNTIME_DIR="$profile/runtime" HOMEMUSIC_ROOT="$profile" \
    HOMEMUSIC_VERIFY_BINARY="$binary" HOMEMUSIC_ASSETS="$PWD/native/assets" \
    HOMEMUSIC_VERIFY_XVFB="$display" HOMEMUSIC_VERIFY_PRIVATE_BUS=1 \
    GTK_A11Y=none XDG_CURRENT_DESKTOP=Xvfb GIO_USE_PORTALS=0 \
    GST_PLUGIN_PATH_1_0="$PWD/cache/gstreamer/plugins" PYTHONPATH="$PWD/native" \
    PYTHONHASHSEED=0 LANG=C.UTF-8 TZ=UTC \
    unshare -Urn sh -ec 'ip link set lo up; exec dbus-run-session -- "$@"' sh "$@"
