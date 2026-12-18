#!/bin/bash
# Keep the dedicated model warm for the lifetime of this hyprdrv process.
set -eu

if [[ ${1:-} == --earlybird ]]; then
    if [[ $# -lt 3 || $2 != /* || ! -x "$2/venv/bin/python" || ! -f "$2/model/earlybird.safetensors" ]]; then
        echo "Usage: voice-fast.sh --earlybird <absolute eaRS Earlybird directory> <hyprdrv> [args...]" >&2
        exit 2
    fi
    export EARS_EARLYBIRD_MODEL="$2/model" EARS_EARLYBIRD_PYTHON="$2/venv/bin/python"
    engine=(--engine earlybird)
    pad=0
    shift 2
else
    if [[ $# -lt 2 || ! -f $1/streaming_config.json ]]; then
        echo "Usage: voice-fast.sh <local Moonshine streaming model directory> <hyprdrv> [args...]" >&2
        exit 2
    fi
    engine=(--engine moonshine --moonshine-model "$1")
    pad=120
    shift
fi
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
    "${HYPRDRV_EARS_BIN:-ears-server}" "${engine[@]}" \
    --max-sessions 1 --bind "127.0.0.1:$port" >&2 &
server=$!

# An occupied port must never route voice to an unrelated server.
for ((i = 0; i < 300; ++i)); do
    kill -0 "$server" 2>/dev/null || break
    if /usr/sbin/lsof -nP -a -p "$server" -iTCP@"127.0.0.1:$port" -sTCP:LISTEN >/dev/null; then
        HYPRDRV_EARS_PORT="$port" HYPRDRV_EARS_PAD_MS=${HYPRDRV_EARS_PAD_MS-$pad} "$@"
        exit 0
    fi
    sleep 0.1
done
echo "Dedicated eaRS failed to listen on 127.0.0.1:$port" >&2
exit 1
