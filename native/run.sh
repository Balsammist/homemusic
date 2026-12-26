#!/usr/bin/env bash
set -euo pipefail

native_dir=$(dirname -- "$(realpath -- "${BASH_SOURCE[0]}")")
export HOMEMUSIC_ROOT="${HOMEMUSIC_ROOT:-$(dirname -- "$native_dir")}"
export HOMEMUSIC_ASSETS="$native_dir/assets"
plugins="$(dirname -- "$native_dir")/cache/gstreamer/plugins"
if [[ -d "$plugins" && ":${GST_PLUGIN_PATH_1_0:-}:" != *":$plugins:"* ]]; then
    export GST_PLUGIN_PATH_1_0="$plugins${GST_PLUGIN_PATH_1_0:+:$GST_PLUGIN_PATH_1_0}"
fi
binary="${CARGO_TARGET_DIR:-$native_dir/target}/release/homemusic-native"
if [[ ! -x "$binary" ]]; then
    printf 'Build first: cargo build --release --locked --manifest-path "%s/Cargo.toml"\n' "$native_dir" >&2
    exit 1
fi
exec "$binary" "$@"
