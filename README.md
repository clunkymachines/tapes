# Tapes

Tapes records the microphone and system output on two tracks and transcribes audio locally. The first CLI is usable on Fedora to record a call, stop it from another terminal, and produce a transcript.

## Build on Fedora

The project was tested on Fedora Workstation 45 x86-64 with Rust and Cargo 1.100. From the repository root, install the build dependencies and build the CLI and its inference worker. The first inference build may take several minutes.

```sh
sudo dnf install make gcc gcc-c++ glibc-devel pkgconf-pkg-config clang clang-libs pipewire-devel
make build
make run
make run doctor
```

`make build` builds the CLI and inference worker. `make run` shows help by default and builds either binary if it is missing. Run a subcommand with `make run doctor` or `make run init`. Pass options and values through `ARGS`, for example `make run init ARGS='--offline'`. After changing the code, run `make build` before `make run`.

If PipeWire headers are installed outside system paths, Make can read `.build/config.mk` to load local build settings. The `.build/` directory is ignored by Git.

Capture uses PipeWire and WirePlumber in the desktop session. FFmpeg is required for transcription, and `curl` downloads models with `tapes init`. Fedora provides `ffmpeg-free` if FFmpeg is missing. Radeon Vulkan uses `vulkan-loader` and `mesa-vulkan-drivers`. [PipeWire](https://packages.fedoraproject.org/pkgs/pipewire/), [FFmpeg](https://packages.fedoraproject.org/pkgs/ffmpeg/ffmpeg-free/), [Mesa Vulkan drivers](https://packages.fedoraproject.org/pkgs/mesa/mesa-vulkan-drivers/)

## Record your first call

```sh
./target/release/tapes doctor
./target/release/tapes devices
make run ARGS='record "Test" --record-only'
```

Stop with **Ctrl+C** or run the command below from another terminal in the same repository.

```sh
./target/release/tapes status
./target/release/tapes stop
```

The command prints the session path under `~/Meetings/`. Listen to `microphone.wav` and `system.wav` to check both tracks. `--output PATH` changes the parent directory. `--mic NODE_NAME` and `--sink NODE_NAME` select nodes listed by `devices`. `--mic-only` records only the microphone, and `--seconds 10` schedules a stop after ten seconds of capture.

The monitor records all audio sent to the selected output. Inform participants before recording a call. PCM files and timestamps are kept in `raw/`. After an abrupt stop, `./target/release/tapes recover "SESSION_PATH"` rebuilds WAV files from the available data. `./target/release/tapes sessions` lists recordings.

## Transcribe a session

```sh
make run init
./target/release/tapes transcribe "CHEMIN_DE_LA_SESSION" --offline
```

`init` verifies existing weights or downloads missing Parakeet TDT FP32 files (about 2.55 GB), then verifies their SHA-256 checksums. In this repository, the CLI reuses weights from `.m0/models/` if the XDG model is absent. `init --offline` verifies local weights only. Transcription writes `transcript.md`, `transcript.json`, and `transcript.srt` to the session. `record` starts this processing when stopped unless `--record-only` is set. If a model is missing, the recorded audio remains available.

The `auto` profile uses the CPU for this initial release. Add `--backend vulkan` to `transcribe` or `record` to use the Radeon. Add `--force` to retry a session that already has a transcript. A local audio file can also be passed directly to `transcribe`; use `--output DIRECTORY` to choose the destination.

The CLI uses simple terminal output and a separate inference worker. WAV tracks are aligned using an estimate from PipeWire callbacks. Drift measurement over a long call remains open. Transcription processes the two tracks separately and labels remote voices as `Remote`. Diarization remains available in the inference prototype.

## Component experiments

Build the standalone capture and telemetry utilities with the following commands. The `spike-inference` worker was built with the CLI in the previous section.

```sh
cargo build --locked --no-default-features --bin spike-telemetry
cargo build --locked --manifest-path spikes/audio/Cargo.toml
```

### Run telemetry

```sh
target/debug/spike-telemetry --samples 3
```

The output contains one JSON line per second. Add `--pid 1234` to monitor a specific process.

### Record two tracks with the prototype

```sh
spikes/audio/target/debug/spike-audio devices
mkdir -p .m0
spikes/audio/target/debug/spike-audio record \
  --output-dir ".m0/capture-$(date +%Y%m%d-%H%M%S)" --seconds 10
```

`devices` lists nodes and their names. `record` uses the default devices. Use `--mic NODE_NAME` and `--sink NODE_NAME` to select them. The output directory must be new. Without `--seconds`, stop with Ctrl+C.

The prototype records the microphone and all audio sent through the selected output. Inform participants before recording a call. The directory contains `microphone.f32le` and `system.f32le`, one raw PCM file per track, plus a CSV per track with format and timestamps. To test capture without using a physical microphone, follow the [private PipeWire graph test](spikes/audio/README.md#reproduce-the-synthetic-capture).

### Transcribe with the prototype

#### Prepare the Parakeet TDT model

The FP32 weights are about 2.55 GB. This step downloads them to `.m0/` and verifies their integrity; Git ignores this directory. Once installed, transcription runs offline. [Export pinned to revision 2668493](https://huggingface.co/altunenes/parakeet-rs/tree/26684938ff242cb4f7a65fad712476c6015a4477/parakeet-tdt-0.6b-v3)

```sh
(
  set -e
  model=.m0/models/parakeet-tdt-0.6b-v3
  source_url=https://huggingface.co/altunenes/parakeet-rs/resolve/26684938ff242cb4f7a65fad712476c6015a4477/parakeet-tdt-0.6b-v3
  mkdir -p "$model"
  for file in encoder-model.onnx encoder-model.onnx.data decoder_joint-model.onnx vocab.txt; do
    if [ ! -f "$model/$file" ]; then
      curl --fail --location --retry 2 --continue-at - \
        --output "$model/$file.part" "$source_url/$file"
      mv "$model/$file.part" "$model/$file"
    fi
  done
  cd "$model"
  sha256sum --check <<'SHA256'
8f72233edd8175da74950bbcec59f4fe8405455f6e038cdb2e530c54ab0d46ed  encoder-model.onnx
40c1f3a0455a376fe906eb6caab976231bf0420df1e4e70929b11fba1410ccbc  encoder-model.onnx.data
9ce45c12b84c88366e259d51701eb6061bb40a8f3caee486fb7c3fe52ac131ac  decoder_joint-model.onnx
d58544679ea4bc6ac563d1f545eb7d474bd6cfa467f0a6e2c1dc1c7d37e3c35d  vocab.txt
SHA256
)
```

#### Try the CPU and Radeon

Replace `audio.wav` with the path to a local file. The prototype accepts a 16 kHz mono WAV in 16-bit PCM or 32-bit float format. Use FFmpeg to convert other formats. On Fedora, the binary is provided by `ffmpeg-free`.

```sh
ffmpeg -i audio.wav -ac 1 -ar 16000 -c:a pcm_s16le .m0/audio-16k.wav

RAYON_NUM_THREADS=4 spikes/inference/target/release/spike-inference asr cpu \
  .m0/models/parakeet-tdt-0.6b-v3 .m0/audio-16k.wav --runs 1
```

For the Framework's integrated Radeon on Fedora x86-64, use the Radeon ICD and the integrated GPU index. The first Vulkan run may take longer than subsequent runs.

```sh
VK_DRIVER_FILES=/usr/share/vulkan/icd.d/radeon_icd.x86_64.json \
CUBECL_WGPU_DEFAULT_DEVICE='IntegratedGpu(0)' \
  spikes/inference/target/release/spike-inference asr vulkan \
  .m0/models/parakeet-tdt-0.6b-v3 .m0/audio-16k.wav --runs 1
```

Both commands write JSON containing the text, timestamps, and measurements. `--runs 1` performs a warm-up followed by one timed run. Add `> .m0/transcript.json` to save the result. If Vulkan fails, rerun the CPU command.

To test diarization separately, download `nemotron3_diar_v3.onnx` from the same revision, verify its SHA-256 against the report, and pass its path to `spike-inference diarization cpu MODEL.onnx AUDIO.wav --runs 1`. [Sortformer weights](https://huggingface.co/altunenes/parakeet-rs/tree/26684938ff242cb4f7a65fad712476c6015a4477/nemotron-3-diarization), [M0 report](docs/m0.md)

## Further reading

- [Tapes specification](spec/tapes-spec.md)
- [Implementation plan](spec/tapes-implementation-plan.md)
- [M0 measurements and procedures](docs/m0.md)
