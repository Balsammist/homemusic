#!/usr/bin/env bash
set -euo pipefail

if [[ $# != 1 || ! $1 =~ ^[[:alnum:]_][[:alnum:]_.@-]*$ ]]; then
    printf 'Usage: %s SSH_HOST\n' "$0" >&2
    exit 2
fi

native_dir=$(dirname -- "$(realpath -- "${BASH_SOURCE[0]}")")
port=${HOMEMUSIC_SSH_PORT:-18080}
runtime=$(mktemp -d)
socket="$runtime/hub"
cleanup() {
    ssh -S "$socket" -O exit -- "$1" >/dev/null 2>&1 || true
    rmdir "$runtime"
}
trap 'cleanup "$1"' EXIT

ssh -M -S "$socket" -o ExitOnForwardFailure=yes -fN \
    -L "127.0.0.1:$port:127.0.0.1:8080" -- "$1"

# Keep credentials and settings for the remote library in their own profile.
profile="${XDG_DATA_HOME:-$HOME/.local/share}/homemusic/ssh/$1"
(umask 077; mkdir -p "$profile/native")
HOMEMUSIC_ROOT="$profile" HOMEMUSIC_API_URL="http://127.0.0.1:$port" "$native_dir/run.sh"
