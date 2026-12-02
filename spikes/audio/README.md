# PipeWire audio spike

`spike-audio` opens two native PipeWire capture streams and checks the graph links before accepting audio. It resolves explicit node names or reads the selected source and sink from WirePlumber metadata. The system stream targets the sink's monitor ports. An unexpected link, lost target or changed default stops capture and leaves the files available.

Build from the Tapes root with a Rust 2024 toolchain, PipeWire and SPA development headers (`pipewire-devel` on Fedora), pkg-config, and libclang with C standard headers for bindgen.

```sh
cargo build --locked --manifest-path spikes/audio/Cargo.toml
spikes/audio/target/debug/spike-audio devices
spikes/audio/target/debug/spike-audio record --output-dir /path/to/new-directory --seconds 10
```

Add `--mic NODE_NAME` or `--sink NODE_NAME` to select a device. Omitting `--seconds` records until Ctrl+C. The selected sink monitor records every app routed to that sink. Use a private destination and inform participants before making a real recording.

Each track has one interleaved F32LE PCM file and one CSV with frame index and count, negotiated rate and channels, callback time relative to the shared start, and PipeWire graph time, ticks and delay. Graph time is a stream snapshot. Measure alignment against a known signal before treating it as sample timing. Gaps between frame indices mark blocks discarded before writing. stderr reports negotiated formats, verified node and port IDs, discarded frames and invalid blocks. The spike has bounded queues and flushes on a handled exit. Durable chunks, timing reconciliation across independent devices and recovery are work for the recorder milestone.

## Reproduce the synthetic capture

Use Bash in a new `dbus-run-session -- bash` shell. Keep every command that follows in that shell so all clients use its private socket. The WirePlumber policy profile supplies linking without hardware monitors. The two virtual sources for the experiment are a loopback fed with silence and a sink fed with a 440 Hz tone.

```bash
export XDG_RUNTIME_DIR="$(mktemp -d)"
export PIPEWIRE_RUNTIME_DIR="$XDG_RUNTIME_DIR"
export XDG_CONFIG_HOME="$XDG_RUNTIME_DIR/config"
export XDG_STATE_HOME="$XDG_RUNTIME_DIR/state"
export PIPEWIRE_REMOTE=pipewire-0
mkdir -p "$XDG_CONFIG_HOME" "$XDG_STATE_HOME"
pipewire >"$XDG_RUNTIME_DIR/pipewire.log" 2>&1 &
pipewire_pid=$!
while [ ! -S "$PIPEWIRE_RUNTIME_DIR/pipewire-0" ] && kill -0 "$pipewire_pid" 2>/dev/null; do sleep .05; done
test -S "$PIPEWIRE_RUNTIME_DIR/pipewire-0" || exit 1
wireplumber -p policy >"$XDG_RUNTIME_DIR/wireplumber.log" 2>&1 &
policy_pid=$!
pw-cli create-node adapter '{factory.name=support.null-audio-sink node.name=tapes.test.sink media.class=Audio/Sink object.linger=true audio.position=[FL FR] adapter.auto-port-config={mode=dsp monitor=true position=preserve}}'
pw-loopback --capture-props='{media.class=Audio/Sink node.name=tapes.test.mic.feed}' \
  --playback-props='{media.class=Audio/Source node.name=tapes.test.mic}' &
loopback_pid=$!
trap 'kill "$loopback_pid" "$policy_pid" "$pipewire_pid" 2>/dev/null || true' EXIT

spike=spikes/audio/target/debug/spike-audio
"$spike" devices  # Wait for the test nodes and the "default" metadata object to appear.
pw-metadata -n default 0 default.audio.sink '{"name":"tapes.test.sink"}' Spa:String:JSON
pw-metadata -n default 0 default.audio.source '{"name":"tapes.test.mic"}' Spa:String:JSON

python3 - "$XDG_RUNTIME_DIR" <<'PY'
import math, pathlib, struct, sys, wave

root = pathlib.Path(sys.argv[1])
for name, amplitude in [("tone", 12000), ("silence", 0)]:
    with wave.open(str(root / f"{name}.wav"), "wb") as file:
        file.setparams((2, 2, 48000, 0, "NONE", "uncompressed"))
        samples = (int(amplitude * math.sin(2 * math.pi * 440 * n / 48000))
                   for n in range(4 * 48000))
        file.writeframes(b"".join(struct.pack("<hh", value, value) for value in samples))
PY

pw-play --target=tapes.test.mic.feed "$XDG_RUNTIME_DIR/silence.wav" &
"$spike" record --output-dir "$XDG_RUNTIME_DIR/capture" --seconds 2 &
recorder_pid=$!
sleep .3
pw-play --target=tapes.test.sink "$XDG_RUNTIME_DIR/tone.wav" &
wait "$recorder_pid"
```

Inspect the recorder's link report and compare the files. The expected microphone peak is zero and the system peak is above 0.1. Check that the row counts and byte totals agree with the recorded frame counts and that consecutive frame indices are contiguous. To test device loss, start a new capture in a different output directory and stop `$loopback_pid` after both tracks appear in the link report.

## Results on Fedora

The Fedora host's default input and sink were resolved through the native registry without opening capture streams. In a separate PipeWire 1.6.12 graph, both synthetic tracks negotiated 48 kHz stereo and each preserved 100,352 frames with zero discarded frames or invalid blocks. The virtual mic peak was 0.0 and the sink track peaked at 0.366. Frame indices were contiguous and both tracks returned positive graph timestamps. An unknown explicit node was rejected before output creation. Removing the virtual microphone returned an error and retained both partial tracks.

The 30–60 minute call, synchronization and drift on physical devices, device profiles, and overhead measurements remain open.
