#!/usr/bin/env bash
set -euo pipefail

if [[ $# != 1 ]]; then
    echo "Usage: dbus-run-session -- bash scripts/smoke-capture.sh /path/to/tapes" >&2
    exit 2
fi
tapes=$(realpath "$1")
test_dir=$(mktemp -d)
processes=()
cleanup() {
    if [[ ${#processes[@]} != 0 ]]; then
        kill "${processes[@]}" 2>/dev/null || true
        wait "${processes[@]}" 2>/dev/null || true
    fi
    rm -rf -- "$test_dir"
}
trap cleanup EXIT
trap 'cat "$test_dir"/pipewire.log "$test_dir"/wireplumber.log >&2 || true' ERR

export XDG_RUNTIME_DIR="$test_dir/run"
export PIPEWIRE_RUNTIME_DIR="$XDG_RUNTIME_DIR"
export XDG_CONFIG_HOME="$test_dir/config"
export XDG_STATE_HOME="$test_dir/state"
export PIPEWIRE_REMOTE=pipewire-0
mkdir -m 700 "$XDG_RUNTIME_DIR"
pipewire >"$test_dir/pipewire.log" 2>&1 &
processes+=("$!")
for attempt in {1..100}; do
    [[ -S "$XDG_RUNTIME_DIR/pipewire-0" ]] && break
    sleep 0.1
done
test -S "$XDG_RUNTIME_DIR/pipewire-0"

wireplumber >"$test_dir/wireplumber.log" 2>&1 &
processes+=("$!")
pw-cli create-node adapter '{factory.name=support.null-audio-sink node.name=tapes.test.sink media.class=Audio/Sink object.linger=true audio.position=[FL FR] adapter.auto-port-config={mode=dsp monitor=true position=preserve}}'
pw-loopback --capture-props='{media.class=Audio/Sink node.name=tapes.test.mic.feed}' \
    --playback-props='{media.class=Audio/Source node.name=tapes.test.mic}' &
processes+=("$!")
ready=false
for attempt in {1..50}; do
    if "$tapes" devices --json >"$test_dir/devices.json" &&
        python3 -c 'import json, sys; nodes = {n["name"] for n in json.load(sys.stdin)}; sys.exit(not {"tapes.test.mic", "tapes.test.sink"} <= nodes)' <"$test_dir/devices.json"; then
        ready=true
        break
    fi
    sleep 0.1
done
test "$ready" = true

ffmpeg -v error -f lavfi -i 'sine=frequency=440:sample_rate=48000' -t 10 -ac 2 "$test_dir/tone.wav"
pw-play --target=tapes.test.mic.feed "$test_dir/tone.wav" &
processes+=("$!")
pw-play --target=tapes.test.sink "$test_dir/tone.wav" &
processes+=("$!")
session=$("$tapes" --offline record "CI synthetic test" --no-tui --record-only --seconds 2 \
    --mic tapes.test.mic --sink tapes.test.sink --output "$test_dir/meetings")
python3 - "$session" <<'PY'
import pathlib
import sys
import tomllib

session = pathlib.Path(sys.argv[1])
manifest = tomllib.loads((session / "meeting.toml").read_text())
assert manifest["state"] == "recorded", manifest
assert manifest["duration_ms"] >= 1900, manifest
for name in ("microphone.wav", "system.wav"):
    assert (session / name).stat().st_size > 44, name
PY
(
    cd "$session"
    sha256sum microphone.wav system.wav > "$test_dir/wav.sha256"
    rm -- microphone.wav system.wav
)
"$tapes" recover "$session"
(
    cd "$session"
    sha256sum -c "$test_dir/wav.sha256"
)
