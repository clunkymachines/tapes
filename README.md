<p align="center">
  <img src="logo.png" alt="Tapes — local meeting recording and transcription" width="720">
</p>

<h1 align="center">Tapes</h1>

<p align="center"><strong>Your meetings stay yours.</strong><br>
Record your microphone and system audio on separate tracks. Get a transcript on your Linux machine, without sending your meeting to a cloud service.</p>

Tapes is a local-first meeting recorder and transcription CLI for Linux desktops using PipeWire. It captures the microphone and the audio sent to a selected output, then creates searchable transcript files on your computer.

## Why Tapes

- **Private by design:** recordings and transcription stay on your machine. Model files are downloaded only when you explicitly run setup.
- **Both sides of the conversation:** microphone and system audio are saved as separate tracks, so you can keep or inspect them independently.
- **Useful files, not a locked workspace:** sessions include WAV audio and transcripts in Markdown, JSON, and SRT formats.
- **Recoverable recordings:** raw audio is retained so WAV tracks can be rebuilt after an interrupted session.
- **No account or hosted service:** Tapes runs as a command-line application in your Linux desktop session.

> **Early preview:** Tapes is under active development. The current CLI supports foreground recording and local transcription. Long-call synchronization and speaker identification are still being validated.

## Install and get started

Download the Linux x86-64 archive and its SHA-256 file from [GitHub Releases](https://github.com/clunkymachines/tapes/releases). Keep `tapes` and `spike-inference` in the same directory so Tapes can find its inference worker. If a release archive is unavailable, see [Build from source](#build-from-source).

For version 0.1.0, run the following in the download directory.

```sh
sha256sum -c tapes-v0.1.0-linux-x86_64.tar.gz.sha256 &&
  tar -xzf tapes-v0.1.0-linux-x86_64.tar.gz
./tapes-v0.1.0-linux-x86_64/tapes doctor
```

To run `tapes` from any directory, install both files into a directory on your `PATH`, such as `~/.local/bin`.

```sh
install -Dm755 tapes-v0.1.0-linux-x86_64/tapes ~/.local/bin/tapes
install -Dm755 tapes-v0.1.0-linux-x86_64/spike-inference ~/.local/bin/spike-inference
```

### Requirements

- Linux x86-64 with glibc 2.39 or newer, `libgcc_s.so.1`, and the PipeWire client library `libpipewire-0.3.so.0`.
- A desktop session running PipeWire and WirePlumber for recording.
- FFmpeg for audio conversion and transcription.
- `curl` for the one-time model download.
- About 2.6 GB of free space for the transcription model, plus space for recordings.

By default, Tapes tries Vulkan inference and checks that a hardware render device is actually used. If Vulkan setup or inference fails, it retries that track on CPU. Use `--backend cpu` to force CPU, or `--backend vulkan` to require Vulkan without fallback.

### Prepare Tapes

```sh
tapes doctor
tapes models list
tapes init
```

`doctor` checks the local audio and transcription setup. `models list` shows the pinned model and whether it is installed. `init` or `models fetch` downloads and verifies its files. The download is explicit; once the model is installed, transcription can run offline.

### Record and transcribe a meeting

```sh
tapes record "Project sync"
```

The recording runs in the foreground. In an interactive terminal, Tapes shows live audio levels, the selected devices, dropped frames, disk space, and available CPU, RAM, and GPU metrics.

<img src="docs/images/recording.png" alt="Tapes recording dashboard showing microphone and system audio levels and hardware usage" width="720">

Press **S**, **Q**, or **Ctrl+C** to finish recording and start transcription. Press **R** to save the audio and skip transcription, or run `tapes stop` from another terminal to finish with the original recording options. Tapes saves the session under `~/Meetings/`.

During transcription, a single progress bar covers all audio tracks. The dashboard identifies the active track and its backend. Speaker detection and export appear as separate stages. Press **Q** or **Ctrl+C** to cancel transcription and keep the recording. Use `--no-tui` on `record` or `transcribe` for plain text, or set `NO_COLOR=1` for a dashboard without colors. Tapes uses plain text automatically when output is redirected.

<img src="docs/images/transcription.png" alt="Tapes transcription dashboard showing progress and hardware usage" width="720">

To label remote speakers, install the optional Nemotron-3 diarization model (about 400 MB).

```sh
tapes models fetch diarization
tapes transcribe /path/to/meeting --force
```

Tapes detects remote speakers locally on the system track once the model is installed. It keeps the microphone labeled `You` and uses anonymous labels such as `Speaker 1` for remote voices. Use `--no-diarization` to skip this step. If the model is missing or fails, the transcript uses the shared `Remote` label and records a warning.

To capture audio without starting transcription automatically, add `--record-only`:

```sh
tapes record "Project sync" --record-only
```

To choose devices, first list available PipeWire nodes, then pass the node names to `record`:

```sh
tapes devices
tapes record "Project sync" --mic "Microphone node" --sink "Output node"
```

Use `--mic-only` to record only the microphone. The system track captures all audio routed to the selected output, so let participants know before recording.

### Find your files

Each session contains separate `microphone.wav` and `system.wav` files, raw recoverable audio, and—after transcription—`transcript.md`, `transcript.json`, and `transcript.srt`.

```sh
tapes sessions
tapes status
tapes transcribe /path/to/session --offline
```

For GPU inference on a supported Vulkan system, pass `--backend vulkan` to `record` or `transcribe`. To rebuild WAV files after an interrupted recording, use `tapes recover /path/to/session`.

Compare local CPU and Vulkan transcription speed with a short speech sample (up to 120 seconds):

```sh
tapes benchmark /path/to/speech.wav --runs 3
```

The sample is processed locally and never uploaded. Use `--backend cpu` or `--backend vulkan` to measure one backend, and `--json` for machine-readable results.

## Developers

### Build from source

Install Rust and Cargo, Make, a C/C++ toolchain, pkg-config, Clang/libclang, and the PipeWire and SPA development headers using your Linux distribution's package manager. FFmpeg and `curl` are runtime tools for transcription and model setup. Vulkan loader and driver packages are optional and only needed for GPU inference.

Then, from the repository root:

```sh
make build
make run
make run doctor
```

`make build` compiles the CLI and inference worker in release mode. `make run` displays help by default and builds the binaries if they are missing. Run a subcommand directly, for example `make run init` or `make run devices`. For nested commands, pass the full command through `ARGS`, for example `make run ARGS='models list'`. Pass options and values through `ARGS`, for example `make run init ARGS='--offline'`. Re-run `make build` after changing source code.

Run the ASR benchmark from a developer checkout with `make run benchmark ARGS='/path/to/speech.wav --runs 3'`.

If PipeWire headers are installed outside standard system paths, use `.build/config.mk` for local build settings. The `.build/` directory is ignored by Git.

### Package a release

`make package` builds an archive and its SHA-256 file in `dist/`. The GitHub Actions workflow builds on Ubuntu 24.04 and checks the archive on clean Ubuntu and Fedora containers. Its publish job runs after those checks pass when a pushed tag matches the Cargo version, for example `v0.1.0`.

Run the workflow manually with `offline_inference` enabled to test model setup and CPU fallback with the network disabled. The model download takes place before the offline test.

The archive links to system libraries and includes the two executables, dependency notices, and a list of ELF runtime dependencies. It leaves GPU drivers to the host and model downloads to `tapes init` and `tapes models fetch diarization`. Local archives use the build host's glibc baseline.

### Project layout and experiments

- [`spec/tapes-spec.md`](spec/tapes-spec.md) — product and implementation specification.
- [`spec/tapes-implementation-plan.md`](spec/tapes-implementation-plan.md) — milestone plan.
- [`docs/m0.md`](docs/m0.md) — prototype measurements and reproduction notes.
- [`docs/adr/0001-inference.md`](docs/adr/0001-inference.md) — inference engine decision.
- [`spikes/audio/README.md`](spikes/audio/README.md) — standalone PipeWire capture experiment.

Build the standalone capture and telemetry prototypes with:

```sh
cargo build --locked --no-default-features --bin spike-telemetry
cargo build --locked --manifest-path spikes/audio/Cargo.toml
cargo build --locked --release --manifest-path spikes/inference/Cargo.toml
```

The audio prototype can be exercised on a private synthetic PipeWire graph without opening a physical microphone. See its [reproduction guide](spikes/audio/README.md#reproduce-the-synthetic-capture). Inference benchmark fixtures and detailed results are documented in the [M0 report](docs/m0.md).

## License

Tapes source code is licensed under the [GNU Affero General Public License v3.0](LICENSE). Runtime dependencies and separately downloaded models have their own licenses.
