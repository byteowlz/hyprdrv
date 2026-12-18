#!/bin/bash
# Keep the dedicated model warm for the lifetime of this hyprdrv process.
set -eu

if [[ $# -lt 2 || ! -f $1/streaming_config.json ]]; then
    echo "Usage: voice-fast.sh <local Moonshine streaming model directory> <hyprdrv> [args...]" >&2
    exit 2
fi
model=$1
shift
port=${HYPRDRV_EARS_PORT-18767}
if [[ ! $port =~ ^[1-9][0-9]{0,4}$ ]] || ((port > 65535)); then
    echo "Invalid HYPRDRV_EARS_PORT" >&2
    exit 2
fi

scratch=$(mktemp -d "${TMPDIR:-/tmp}/hyprdrv-voice.XXXXXXXX")
cleanup() {
    if [[ -n ${server:-} && $(jobs -p) == "$server" ]]; then
        kill "$server" 2>/dev/null || true
        wait "$server" 2>/dev/null || true
    fi
    rm -rf -- "$scratch"
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM HUP

XDG_CONFIG_HOME="$scratch/config" XDG_STATE_HOME="$scratch/state" \
    EARS_MANAGEMENT_ENABLED=false HF_HUB_OFFLINE=1 \
    ears-server --engine moonshine --moonshine-model "$model" \
    --max-sessions 1 --bind "127.0.0.1:$port" >&2 &
server=$!

# An occupied port must never route voice to an unrelated server.
for ((i = 0; i < 100; ++i)); do
    kill -0 "$server" 2>/dev/null || break
    if /usr/sbin/lsof -nP -a -p "$server" -iTCP@"127.0.0.1:$port" -sTCP:LISTEN >/dev/null; then
        HYPRDRV_EARS_PORT="$port" HYPRDRV_EARS_PAD_MS=${HYPRDRV_EARS_PAD_MS-120} "$@"
        exit 0
    fi
    sleep 0.1
done
echo "Dedicated eaRS failed to listen on 127.0.0.1:$port" >&2
exit 1
