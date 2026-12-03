# Tapes — Local-first meeting recorder and transcription CLI

**Status:** implementation specification, v0.1.0 draft  
**Project:** Tapes  
**CLI executable:** `tapes`  
**Primary platform:** Linux desktop, x86-64, PipeWire/WirePlumber  
**Language:** Rust, edition 2024  
**Reference machine:** Framework Laptop 13 AMD, Ryzen 7 7840U, Radeon 780M, 32 GiB RAM, Fedora Linux  
**Last updated:** 2026-12-02

## 1. Product and design principles

A small Unix-style tool to record a meeting, transcribe it locally, distinguish speakers, and export useful files. No meeting assistant platform, browser UI, account, cloud service, or Python environment.

```sh
tapes record "Architecture review"
# Ctrl+C: finish recording, then process locally
tapes status
tapes transcribe ~/Meetings/2026-12-02-architecture-review-abc123
```

The primary differentiators are:

- Reliable, low-overhead recording of the microphone and system output on separate synchronized tracks.
- Local multilingual transcription, including French and English, with speaker diarization.
- Hardware acceleration on ordinary laptops, especially AMD and Intel integrated GPUs, with a CPU fallback and an empirical backend selector.
- Transparent CPU/GPU/memory use, audio levels and inference progress in a lightweight terminal interface.
- Simple installation: one application executable per supported target, no Python, no Node.js, no separate ML server, no user-installed GPU SDK. Native system libraries and GPU drivers may be required.
- Plain files as the source of truth. Outputs can be piped into other tools, including local or remote LLMs chosen by the user.

**Non-goals for v0.1:** summaries and chat, calendar integrations, automatic meeting detection, bots that join conferences, speaker identity recognition across meetings, cloud synchronization, browser extensions, persistent daemon, live transcription, audio playback UI, Windows/macOS support, NPU support. Live transcription and portability are future work, not architectural blockers.

## 2. Scope and implementation order

| Priority | Feature |
|---|---|
| P0 | Native PipeWire input and sink monitor discovery, dual-track recording, synchronized time base |
| P0 | Foreground TUI and non-interactive CLI, visible audio health and explicit save/stop |
| P0 | Crash-safe recording and recoverable sessions |
| P0 | Hardware probing, CPU and Vulkan ASR backend, benchmark and fallback |
| P0 | Offline multilingual transcription with timestamps; remote speaker diarization |
| P0 | Markdown, JSON and SRT output; explicit model setup and offline execution |
| P0 | Hardware telemetry: process/system CPU and RAM, GPU identity/backend, GPU utilization where exposed |
| P0 | Fedora reference machine and clean-install validation |
| P1 | Background recording using the same executable as an on-demand worker; `tapes stop` from another terminal |
| P1 | Device hotplug and default-route change recovery, FLAC archival, Intel/NVIDIA expanded validation |
| P1 | Low-power inference profile, additional per-engine/power/thermal telemetry |
| P2 | Streaming ASR, alternate capture implementations, ARM64 distribution, Apple Metal, Windows, NPUs |

P1 device recovery improves continuity; P0 must already detect and report a lost device and never silently substitute a wrong input. Recordings must remain recoverable in every case.

## 3. User journeys and CLI contract

### Commands

```text
tapes init [--backend auto|cpu|vulkan]       Download and verify default models
tapes models list                           List installed / available models
tapes models fetch [PROFILE]                Download pinned model assets
tapes devices [--json]                      Enumerate sources and sinks
tapes doctor [--json]                       Diagnose audio, drivers, model cache and inference
tapes benchmark AUDIO [--backend auto|cpu|vulkan] [--runs N] Compare local CPU/Vulkan ASR (max 120 s; never uploaded)
tapes record [TITLE] [OPTIONS]              Record in foreground, then process by default
tapes status [--json]                       Inspect active recording or processing session
tapes stop                                  Ask an active foreground session to finalize
tapes transcribe SESSION_OR_AUDIO [OPTIONS] Transcribe saved session or external audio file
tapes recover SESSION                       Repair/finalize interrupted recording
tapes sessions [--json]                     List existing sessions
```

Common recording and processing flags:

```text
--backend auto|cpu|vulkan     Default: auto
--device DEVICE_ID           Select inference adapter where supported
--threads N                  Override CPU thread limit
--language auto|fr|en|...    Default: auto; optional hint if supported by model
--profile balanced|fast|eco  Default: balanced
--output PATH                Override output directory
--no-tui                     Plain terminal progress (automatic when not a TTY)
--json                       Structured command output, where applicable
--quiet                      No progress, errors still go to stderr
--offline                    Prohibit all network requests
--no-diarization             Skip speaker separation
--force                      Replace generated outputs, never raw recording
```

Recording-only flags:

```text
--mic NODE_NAME              Default: PipeWire default source
--sink NODE_NAME             Default: PipeWire default sink monitor
--mic-only                   Explicit single-track mode
--record-only                Finalize raw audio without loading ML models
--background                 P1: start a detached worker, no permanently running daemon
```

- `record` opens capture promptly. Do not initialize inference libraries or load weights during recording.
- Missing models must not prevent recording. At finalization, leave a usable session and print the exact command to install models and resume; never start an implicit network download.
- `Ctrl+C` or `stop` finalizes the recording and starts processing unless `--record-only` was specified. During processing, Ctrl+C cancels the job safely, preserving inputs and checkpoints. Repeated interrupt may force termination.
- Interactive mode writes the TUI to stderr; stdout is reserved for machine-readable results or final paths. Non-interactive progress also goes to stderr. No ANSI codes in JSON output.
- Reject unsupported flags explicitly (e.g. forced language on a model with automatic detection only). Never silently ignore a user override.
- Exit codes: `0` success, `1` runtime error, `2` argument/configuration error, `3` dependency/model unavailable, `4` capture degraded or interrupted, `130` cancelled. A failed transcription does not erase the recording.
- Only one recorder per user by default; other sessions can be processed explicitly when resources permit. A per-session lock prevents concurrent writes.

## 4. Architecture

Prefer one Cargo package with library modules and a small CLI binary initially. Split into workspace crates only when useful (e.g. FFI backend or independent integration tests).

```text
src/
  main.rs
  cli.rs
  config.rs
  session.rs                 # manifest, locking, state transitions
  control.rs                 # local control socket, status, stop
  audio/
    mod.rs                   # capture abstraction, audio blocks
    pipewire.rs              # registry, nodes, streams, timestamps
    ring.rs                  # bounded preallocated SPSC queues
    writer.rs                # recoverable PCM chunks
    resample.rs              # offline normalization and alignment
  inference/
    mod.rs                   # ASR and diarization interfaces
    parakeet.rs              # initial implementation
    ggml.rs                  # optional alternate backend, after evaluation
    models.rs                # model registry, validation, cache
    hardware.rs              # adapter enumeration and probes
    benchmark.rs             # measurement and selection
    worker.rs                # inference subprocess entry point
  pipeline/
    mod.rs                   # recording -> processing -> outputs
    segmentation.rs
    speakers.rs
    merge.rs
  telemetry/
    mod.rs
    cpu.rs
    drm.rs                   # AMD/Intel GPU telemetry
    nvml.rs                  # optional NVIDIA adapter
    sensors.rs
  export/
    mod.rs
    markdown.rs
    json.rs
    srt.rs
  tui/
    mod.rs
    recording.rs
    processing.rs
```

```mermaid
flowchart TD
  PW[PipeWire] --> MIC[Microphone stream]
  PW --> SYS[Sink monitor stream]
  MIC --> Q1[Bounded SPSC queue]
  SYS --> Q2[Bounded SPSC queue]
  Q1 --> WR[Recording writer]
  Q2 --> WR
  WR --> RAW[Timestamped PCM chunks + manifest]
  RAW --> ALIGN[Offline alignment and resampling]
  ALIGN --> ASR1[Local-track ASR]
  ALIGN --> ASR2[Remote-track ASR]
  ALIGN --> DIA[Remote diarization]
  ASR1 --> MERGE[Timeline merge]
  ASR2 --> MERGE
  DIA --> MERGE
  MERGE --> OUT[Markdown / JSON / SRT]
  HW[Hardware probes and benchmark] --> WORKER[Inference worker]
  WORKER -. executes .-> ASR1
  WORKER -. executes .-> ASR2
  WORKER -. executes .-> DIA
  TEL[Telemetry sampler] --> TUI[CLI / TUI]
  WR --> TUI
  WORKER --> TUI
```

Use a normal synchronous CLI and dedicated threads for audio, disk I/O, control and telemetry. Async runtime only if justified (e.g. model fetching). Do not require Tokio in the real-time audio path.

### State machine

```text
Created -> Recording -> Finalizing -> Recorded -> Processing -> Complete
              |              |                        |
              +--------------+-> Interrupted          +-> Failed / Cancelled
                                     |                          |
                                     +-> Recovered -> Recorded <-+
```

Persist state transitions atomically. A status client connects through a Unix domain socket under `$XDG_RUNTIME_DIR/tapes/` with user-only permissions. Validate stale sockets and locks safely. A process ID by itself is not a reliable ownership check. No TCP listener and no privileged service.

## 5. Audio capture and reliability

### Native PipeWire

Use `pipewire-rs` / SPA; rely on the existing desktop audio graph. Discover `Audio/Source` and `Audio/Sink` nodes and resolve the current default source/sink from session metadata. Capture the selected sink's monitor using the PipeWire stream target and capture-sink properties. Verify actual links; do not assume success from `connect()` alone.

- Two independent input streams, one microphone and one output monitor. Never mix them at capture time.
- Do not create a replacement virtual sound card, reconfigure default devices, change graph quantum, force device sample rates, or route microphone into the output sink.
- Prefer native negotiated PCM (typically 48 kHz), preserving actual sample rate, channel count, format and positions. Convert/resample offline to mono 16 kHz for ASR. Preserve stereo system audio where available.
- Explicitly show selected devices, mute/silence status, sample rate and dropped frames. Warn that the system monitor records **all** sounds on that sink, not just the meeting app.
- Default routing changes: P0 detect, record a discontinuity and warn. P1 reconnect automatically to the new default, if following defaults; explicit target selection must not silently switch to another physical device.
- Support common USB, analog and Bluetooth headsets; validate separately. Bluetooth profile changes can renegotiate formats or expose different devices.

### Real-time safety

PipeWire callbacks must not allocate, lock a contended mutex, perform disk/network I/O, log, resample, call ML inference, or block on a queue. Copy into a bounded preallocated SPSC ring. A writer thread drains each queue. Overflow increments lost-frame counters and produces timestamped gap metadata. The recorder must signal degraded audio rather than pretend it was lossless.

Use a common monotonic clock and stream timing / SPA metadata where available. Each block needs a frame index and a timestamp in the same time domain. Callback arrival time is a last-resort estimate, marked as such, not sample-accurate timing. Record stream discontinuities, clock changes, queue drops and format changes. Map independent device clocks onto the session timeline, estimating drift from timestamp/frame observations; avoid compressing time when frames are lost. Preserve wall-clock UTC separately for display and file naming.

### Durable storage

For P0, use append-only bounded raw PCM chunks (e.g. 10–30 s) with sidecar metadata and explicit format, rather than relying on a single WAV file with a header that may not be finalized. A chunk header/metadata records stream ID, frame range, timestamps and format. The writer commits via temporary file and atomic rename, fsyncs at configurable intervals, and publishes completed chunk metadata only after the audio is durable. Recovery validates partial tails; salvage complete frames and explicitly mark uncertainty/gaps. Aim for at most 5 s of uncommitted data loss on power failure; test this separately from process-kill recovery.

Finalized sessions produce WAV (or FLAC after P1) for human use. Keep raw chunks until final exports are validated and an explicit cleanup action or documented retention policy removes them. Support RF64 or segmented WAV for very long sessions. Estimate space before starting (48 kHz mono + stereo, 16-bit PCM = about 1.04 GB/hour uncompressed); warn on low disk and stop cleanly on ENOSPC. Never delete earlier user recordings to make room.

## 6. Inference: ordinary laptop first

### 6.1 Candidate engines and decision gate

**Do not hard-wire the product to an inference runtime before benchmarking the reference laptop.**

| Candidate | CPU | GPU | Notes |
|---|---|---|---|
| `parakeet-rs` 0.4.x + Burn | Burn CPU | wgpu (Vulkan on Linux) | Preferred first spike; Rust API, TDT and Sortformer support; Burn backend is relatively new |
| `parakeet-rs` + ONNX Runtime | ORT CPU | Provider-dependent | Baseline; native ORT library is acceptable if shipped or linked without user setup |
| `transcribe.cpp` + Rust bindings | ggml CPU | Vulkan/Metal/CUDA | Alternative ASR implementation with GGUF models; test build size, accuracy, packaging, diarization separately |

`transcribe.cpp`'s Parakeet TDT backend does not itself provide speaker diarization; the project has separate diarization models. Evaluate an independent diarization backend in this case. Do not assume GPU support for all operators, models, quantizations or hardware just because an adapter is available.

Default model candidate: NVIDIA `parakeet-tdt-0.6b-v3` (multilingual, offline, automatic language detection). Diarization candidate: Nemotron-3 Sortformer v3. Pin exact model revisions and verify model licenses, redistribution terms and the converted assets before release. No gated account-dependent default. `fr` and `en` must work in the released default configuration.

### 6.2 Backend abstraction

Illustrative interfaces, not an instruction to mirror unstable upstream APIs:

```rust
pub enum Backend { Cpu, Vulkan }
pub struct DeviceId(pub String);
pub struct EngineConfig {
    pub backend: Backend,
    pub device: Option<DeviceId>,
    pub threads: Option<usize>,
}

pub trait AsrEngine {
    fn info(&self) -> EngineInfo;
    fn transcribe(&mut self, audio: &Audio16k, opts: &AsrOptions,
                  control: &JobControl) -> Result<Vec<WordOrSegment>, InferenceError>;
}

pub trait Diarizer {
    fn info(&self) -> EngineInfo;
    fn diarize(&mut self, audio: &Audio16k, control: &JobControl)
        -> Result<Vec<SpeakerInterval>, InferenceError>;
}
```

`Audio16k` is mono PCM with a start offset and a bounded working buffer. `JobControl` carries cancellation and progress reporting; implement chunk-boundary cancellation if an upstream call is not interruptible. Backend initialization and operations need not be `Send`/`Sync`; instantiate within the owning worker. Actual progress must be derived from completed audio regions, never a timer animation masquerading as progress.

### 6.3 Hardware probing and automatic selection

Use Vulkan/wgpu as the first cross-vendor GPU path on Linux. Target normal Mesa and proprietary GPU drivers, not ROCm/CUDA SDK installation. Enumerate available adapters (name, vendor/device IDs, driver, supported features and limits). Reject software rendering adapters such as llvmpipe/lavapipe as hardware candidates, unless explicitly requested for debugging.

Selection flow:

1. Enumerate CPU features and GPU adapters; never infer GPU suitability from vendor alone.
2. Load a short pinned test sample and verify each candidate actually performs the requested model inference with correct output, finite scores where relevant, and no fatal errors. Check whether the runtime is using the intended adapter and report unknown operator placement honestly.
3. Run a small warmup, then time representative ASR and diarization work independently. CPU may beat an iGPU, and GPU ASR does not imply GPU diarization is best.
4. Store the winning compatible profiles in a local cache keyed by app build, backend/runtime version, model revision/quantization, device/driver and relevant settings.
5. In `auto`, prefer a stable measured profile. Until a benchmark profile is cached, try Vulkan on the saved audio and require a hardware render node; if acceleration cannot be confirmed, retry that stage on CPU. Never block capture on probing.
6. If GPU initialization, device loss, allocation, or inference fails, retry the current unfinished stage on CPU. Keep completed stages intact; never duplicate segments or silently drop audio. Log and expose the reason. Forced `--backend vulkan` fails clearly rather than silently switching; offer an explicit retry with `auto` or `cpu`.

Inference runs in a subprocess of the same executable (hidden worker subcommand), enabling recovery from native library crashes and GPU initialization failures, as well as controlled cancellation. Use versioned structured progress over IPC; capture worker logs separately. Cap restart attempts. A worker crash must never kill or corrupt the recorder.

### 6.4 Benchmark contract

`tapes benchmark` uses a small redistributable or user-provided 60–120 s audio sample with speech (French and English fixtures separately for accuracy regression). Do not upload it. Download only explicitly requested assets. Benchmark CPU thread configurations (e.g. 2, 4, 8, logical-core count where appropriate) and available hardware adapters, using the same model/precision where comparable. Test ASR and diarization independently; measure cold load and warm inference, at least 3 timed runs for an explicit full benchmark. Cache only successful runs and report median/variance. A lightweight automatic probe may use fewer runs and must be labeled accordingly.

Metrics: wall time, audio duration, real-time factor (`RTF = processing_seconds / audio_seconds`, lower is better), speed (`1 / RTF`, higher is better), peak RSS, GPU memory where meaningful, initialization time, CPU/GPU activity and energy if measurable. Include model, precision, runtime, device, driver, threads, fixture hash and power profile. Validate transcript/diarization quality separately from speed. Do not rank incompatible models on speed alone.

Profiles: `balanced` prefers stable measured speed with sensible memory use; `fast` selects fastest validated configuration; `eco` limits CPU threads and chooses lower measured energy when reliable (otherwise clearly labeled heuristics). Record whether laptop is on AC or battery. Never change OS-wide power policy.

### 6.5 Resource control

- Default offline inference begins only once capture is finalized; ASR and diarization initially run sequentially to bound memory, especially on shared-memory iGPUs.
- Use bounded windows for long meetings. Verify model context and overlap requirements experimentally. Do not feed multi-hour audio as one tensor or load all PCM into RAM.
- Use model-aware segmentation (silence or VAD with conservative padding), overlap and timestamp reconciliation. Persist stage checkpoints by input/model/config hash so interrupted jobs can resume without duplicating text.
- Start with conservative CPU threads; benchmark rather than using all cores by default. Keep UI responsive with 2–5 Hz progress refresh. Do not claim that a GPU backend guarantees low CPU use.

## 7. Diarization and transcript semantics

Microphone track is labeled `You` (configurable alias), remote audio track contains `Speaker 1`, `Speaker 2`, etc. This is a channel-based attribution, not biometric identity. Local microphone may also contain remote voices from loudspeakers and nearby people; speaker attribution is best-effort.

Run ASR independently on each aligned track and diarization on the remote track. Assign words/segments to speaker intervals by temporal overlap. If word timestamps are unavailable, assign segment-level attribution and expose timestamp granularity. For ambiguous overlaps, keep an unknown or multi-speaker marker rather than inventing a confident label. Speaker IDs must be stable within the session; handle window-to-window association explicitly or use the model's supported whole-session strategy after checking memory limits. Do not reset speaker numbering for every ASR chunk.

Merge local and remote segments by common session time, preserving overlaps. Detect obvious acoustic echo duplicates conservatively using temporal proximity and text/audio similarity; P0 mark suspected duplicates without deleting raw evidence. Do not apply generic noise suppression or automatic gain to archived audio. Record quality warnings for echo, clipping, low signal, missing track, drops, uncertain clock mapping, unsupported language or unavailable diarization.

Do not invent confidence scores. If diarization fails, export the ASR with `Remote` or `Unknown` plus a warning; the command must distinguish degraded output from complete diarization. Allow rerunning only failed stages. Keep model outputs local, do not persist speaker embeddings across sessions.

## 8. TUI and hardware telemetry

Use `ratatui` + `crossterm`. One responsive screen (minimum target 80x24), no animation that makes reading difficult, no mouse dependency, ASCII fallback and no-color mode. Always restore terminal raw mode/alternate screen on exit and recoverable panic. Support Ctrl+C and keyboard-only interaction.

Example recording screen (illustrative values, not measured):

```text
 tapes v0.1.0   REC 00:42:18   Architecture review
 ───────────────────────────────────────────────────────────────
 AUDIO                                  INPUT     HEALTH
 Mic     USB headset       [########--------] -22 dBFS  OK
 System  Default sink      [############----] -12 dBFS  OK
 Dropped frames: mic 0 / system 0    Buffer: 4%    Disk: 840 MB
 HARDWARE                  SYSTEM             TAPES (process tree)
 CPU Ryzen 7 7840U          12%               0.8%
 RAM                       8.1 / 32 GiB       42 MiB RSS
 GPU Radeon 780M            15%                idle / N/A
 GPU memory                shared iGPU        N/A
 Battery                   76% (discharging)   --
 Inference: deferred | Planned backend: Vulkan (cached benchmark)
 [S] Stop & process  [R] Save only  [D] Devices  [Q] Finish safely
```

Example processing screen (illustrative values, not measured):

```text
 tapes v0.1.0   PROCESSING    Architecture review (48m32s)
 ───────────────────────────────────────────────────────────────
 CPU                        system 18%           tapes 9%
 GPU Radeon 780M            gfx 76%              tapes gfx 61%
 RAM                        7.8 / 32 GiB         worker RSS 1.4 GiB
 GPU allocation             shared/VRAM metrics as available
 Backend (ASR)              Vulkan / RADV / Radeon 780M
 Model                      Parakeet TDT 0.6B v3
 Speed                      12.4x realtime       RTF 0.081
 [done] Capture             48m32s
 [done] Normalize           2 tracks
 [#######---] Remote ASR    70%   34m / 48m   ETA ~1m10s
 [pending] Local ASR
 [pending] Diarization      planned CPU (benchmark)
 [pending] Export
 [L] Logs   [Q] Cancel processing (keep recording)
```

Only offer supported keys/actions. During processing, show actual backend per stage and any fallback. Display an ETA only after enough completed work; label it as an estimate. Progress across stages need not pretend to be a linear percentage of the total job.

### Sampling and interpretation

| Signal | Linux source | Interpretation |
|---|---|---|
| System CPU | `/proc/stat` deltas or `sysinfo` | 0–100% across all logical cores |
| App CPU | `/proc/<pid>/stat` deltas, include owned workers | Normalize by logical CPU count for comparison; optional core-equivalent display |
| System RAM / app memory | `/proc/meminfo`, process RSS or `sysinfo` | Show available/total; process-tree RSS can double count shared pages, label as estimate or use PSS when cheap |
| GPU identity and actual backend | Runtime adapter info, DRM render-node mapping | Track selected physical adapter, not simply the first DRM card |
| AMD GPU global busy | `gpu_busy_percent` in device sysfs when exposed | Driver-specific aggregate, not a standardized compute percentage |
| AMD/Intel per-client GPU | `/proc/<pid>/fdinfo/<fd>` DRM client usage stats | Delta of supported engine counters over sample interval; deduplicate by device/client ID and include worker PIDs |
| Intel GPU global busy | Driver-specific exposed engine/PMU interfaces, if accessible | Optional; do not require elevated privileges |
| NVIDIA GPU | NVML via optional dynamically loaded `nvml-wrapper` | Device load, memory, process information only where supported |
| GPU memory | DRM fdinfo regions, AMD sysfs, NVML | Disambiguate dedicated VRAM, GTT/shared allocations and resident bytes; never interpret iGPU allocation as dedicated VRAM |
| Temperatures / power | hwmon, powercap/RAPL, driver-specific counters | Label sensor and scope; do not attribute package power to app without evidence |
| Battery | `/sys/class/power_supply` | Charge, AC status, optional discharge power |
| NPU | none in P0 | Show not used / unsupported only if useful; do not claim device support |

Sample telemetry outside the audio and inference threads, roughly every 500–1000 ms, render at <=5 Hz. Use actual monotonic sample intervals. A GPU engine time counter divided by interval estimates engine activity, not occupancy or fraction of peak compute. Do not add independent engine percentages and display the result as a single 0–100% GPU load. Handle device/client counter resets, disappeared workers, permissions and missing counters; use `N/A`, never fabricated zero. Global busy and per-client engine busy are distinct quantities and may not be directly comparable. Avoid requiring root or installing external monitoring binaries.

Expose a structured snapshot with metric name, unit, scope (system/process/device), source, timestamp, and optional value. Record peak and median metrics in benchmark results; telemetry failures must not stop audio capture or inference.

## 9. Storage and output format

Use XDG conventions:

- `$XDG_CONFIG_HOME/tapes/config.toml` (default `~/.config/tapes/`)
- `$XDG_DATA_HOME/tapes/models/` for intentionally installed, versioned models
- `$XDG_CACHE_HOME/tapes/benchmarks/` for disposable hardware benchmark results
- `$XDG_RUNTIME_DIR/tapes/` for socket/active state
- `~/Meetings/` for user-visible recordings, configurable

```text
~/Meetings/2026-12-02T143800-architecture-review-abc123/
  meeting.toml                # versioned manifest, state and provenance
  raw/
    microphone/               # recoverable timestamped chunks
    system/
  microphone.wav              # finalized track, FLAC optional later
  system.wav
  transcript.md
  transcript.json
  transcript.srt
  processing.log              # bounded, no transcript or raw audio in logs
  .work/                      # checkpoint / intermediate files
```

Use sanitized slugs plus random/session ID to avoid collisions and traversal. Create directories/files with owner-only permissions (0700/0600), respect configured locations, and do not follow unsafe symlinks for writes. Generated outputs use temporary files + atomic rename. Mark final session complete only after required outputs are committed. Inputs are immutable after finalization. No automatic deletion of originals in P0.

Manifest example (illustrative):

```toml
schema_version = 1
id = "abc123"
title = "Architecture review"
started_at = "2026-12-02T13:38:00Z"
duration_ms = 2912000
state = "complete"

[recording]
clock = "monotonic"
mic_node = "alsa_input.example"
sink_node = "alsa_output.example"
mic_dropped_frames = 0
system_dropped_frames = 0

[inference.asr]
model = "parakeet-tdt-0.6b-v3"
model_revision = "<pinned revision>"
backend = "vulkan"
device = "AMD Radeon 780M"

[inference.diarization]
model = "nemotron3_diar_v3"
backend = "cpu"
```

### JSON (canonical transcript format)

```json
{
  "schema_version": 1,
  "session_id": "abc123",
  "time_unit": "ms",
  "duration_ms": 2912000,
  "backend": "auto",
  "segments": [
    {"id":"s1","start_ms":1200,"end_ms":3400,"track":"mic","speaker":"You","backend":"vulkan","text":"Bonjour à tous."},
    {"id":"s2","start_ms":3100,"end_ms":5800,"track":"system","speaker":"Speaker 1","backend":"cpu","text":"Oui, on peut commencer."}
  ],
  "warnings": []
}
```

Optional fields: language, words with timestamps, attribution candidates, confidence only if actually produced and meaningful, model/backend provenance per stage. Integer millisecond timestamps relative to recording start; start <= end <= duration. Keep stable ordering and IDs for the same completed processing result. Allow overlapping segments. Unknown fields must be tolerated by readers; version incompatible schema changes.

### Markdown

```markdown
# Architecture review

2026-12-02 · 48m32s · local transcription

**[00:00:01] You:** Bonjour à tous.

**[00:00:03] Speaker 1:** Oui, on peut commencer.
```

Include degradation warnings near the top. Escape control characters and problematic Markdown from external content. Markdown is for humans/agents; JSON retains overlap and provenance. SRT must use valid `HH:MM:SS,mmm` timestamps, with a documented serialization strategy for overlapping speakers (e.g. split/combined cues), without altering canonical JSON timestamps.

## 10. Configuration and model management

```toml
schema_version = 1
output_dir = "~/Meetings"

[audio]
follow_default_devices = true
mic_alias = "You"
flush_interval_seconds = 5

[inference]
backend = "auto"
profile = "balanced"
language = "auto"
model = "parakeet-tdt-0.6b-v3"
diarization = true

[ui]
refresh_hz = 4
color = "auto"
```

CLI overrides configuration, which overrides defaults. Validate unknown config keys with useful diagnostics; no remote config. Expand `~` deliberately, not by invoking a shell. No network use during capture, processing, doctor, or normal startup. `tapes init` / `models fetch` explicitly downloads model assets over HTTPS. Show download size, required disk space, source, model revision and license before fetching. Validate integrity with pinned SHA-256 hashes, write atomically, support resumable downloads if practical. Never execute arbitrary repository scripts or remote model code. `--offline` forbids download even through dependencies; add an integration test in a network-isolated environment.

## 11. Rust dependencies and distribution

Candidate dependencies (validate compatibility and licenses in milestone M0; pin in `Cargo.lock`):

| Purpose | Candidate |
|---|---|
| CLI/config | `clap`, `serde`, `toml`, `serde_json` |
| Errors/logs | `thiserror`, `anyhow`, `tracing` |
| Terminal | `ratatui`, `crossterm` |
| Capture | `pipewire`, `libspa` (pipewire-rs) |
| Ring buffer | `rtrb` or a tested bounded SPSC implementation |
| Audio files | `hound` (WAV), `flacenc` (optional archival), `symphonia` (external input formats) |
| Resampling | `rubato` |
| Inference | `parakeet-rs`, Burn/wgpu, optional ORT or transcribe.cpp bindings |
| GPU | `wgpu`/backend adapter API, optional `nvml-wrapper` |
| Telemetry | `sysinfo`, direct procfs/sysfs parsers |
| OS/files | `directories`, `rustix` or `nix`, `uuid`, `tempfile` |
| Fetch/integrity | minimal TLS HTTP client, `sha2`; model registry kept in repository |

Avoid duplicate incompatible wgpu/Burn versions when using backend adapter types; use the engine's actual adapter API or isolate dependencies. Cargo feature choices are subject to compile/run validation, especially whether one build supports both GPU and CPU runtime selection. A native C/C++ library is acceptable internally if it does not complicate end-user setup.

Release goal: one `tapes` binary for Linux x86-64 with generic baseline CPU instructions and runtime SIMD dispatch where supported; model weights separate. PipeWire bindings normally depend on `libpipewire-0.3` and the platform C runtime; Vulkan may need a loader and driver ICD. Build tools/headers are developer-only dependencies. Do not advertise a fully static binary if these libraries remain dynamic. Use `ldd`/ELF inspection and a clean test machine to document exact runtime dependencies. GPU runtime loading must not break CPU-only execution on systems without a Vulkan loader. If an engine cannot satisfy this, choose a compatible build strategy or explicitly ship a CPU-only fallback artifact; one executable remains the preferred goal, not an unverified claim.

Release artifacts: compressed binary archive + SHA-256 + license notices, optionally RPM/deb after validation. `cargo install` is useful for developers but not the primary end-user installation path. Test current Fedora and a supported Ubuntu LTS; expand ARM64 later. Choose project license before public release; MIT or Apache-2.0 are candidates, subject to dependency/model audit. Do not bundle third-party models until redistribution rights are confirmed.

## 12. Security and privacy

- Explicit recording indication at all times. No automatic or hidden recording in P0. User is responsible for informing participants and obtaining any required consent; documentation should state this clearly.
- Recording and inference are local. No analytics, telemetry upload, background network connection, or cloud fallback. Hardware telemetry is local-only.
- Files contain potentially confidential conversations. Owner-only defaults; do not write to `/tmp` without secure per-user handling. Do not imply encryption at rest beyond the host filesystem; recommend disk encryption for sensitive meetings.
- Do not place spoken text, credentials, or raw audio in diagnostic logs. `doctor --json` may contain local hardware/device names; review before sharing.
- Treat imported audio and model artifacts as untrusted input. Bound decoded sizes, avoid path traversal, pin model revisions, check hashes, and keep native dependencies patched. No model execution code fetched at runtime.

## 13. Test plan and acceptance criteria

The numbers below are **engineering targets, not measured performance claims**. Establish the baseline in M0 and adjust targets only with documented evidence. Measure idle host baseline and recorder overhead separately; run on AC and battery where practical.

| Area | P0 acceptance test |
|---|---|
| Recording | Record 60 min mic + sink monitor while a real browser/Teams/Zoom call runs; no audible interruption attributable to recorder, no silent dropped frames |
| Load | Aim for recorder process-tree CPU <2% normalized across all logical cores on reference machine, RSS <100 MiB, no ML/GPU compute initiated by recorder |
| Synchronization | Synthetic markers at start/end of 60 min recording; aim for <=100 ms residual cross-track offset including drift; report actual measured error and gaps |
| Recovery | SIGKILL recorder during write; recover committed chunks and salvage valid tail; test ENOSPC and interrupted finalization; no loss of prior committed chunks |
| Devices | Default mic/sink, USB headset, Bluetooth headset; wrong target and device removal yield a clear warning/error and preserve recording |
| ASR | French and English fixtures, punctuation and timestamp checks; compare WER to chosen engine's baseline on the same fixtures, document exact model and precision |
| Diarization | Fixture with local mic and at least 3 remote speakers, including overlap; evaluate DER on labeled remote audio and stable speaker IDs across windows; compare to model baseline |
| Speed | Aim for CPU >=2x realtime ASR and Radeon 780M >=5x realtime ASR on representative speech, with GPU selected only if it actually improves chosen profile; report full pipeline separately |
| Memory | Aim for total inference worker RSS <4 GiB on reference machine (GPU allocations reported separately, avoid double counting); process 2 h input with bounded memory |
| GPU | Vulkan works on reference AMD laptop; Intel iGPU tested when available; missing loader/driver, software adapter and forced GPU failure tested; auto CPU fallback succeeds |
| Telemetry | Compare AMD device busy to an independent tool (e.g. amdgpu_top); validate CPU normalization, DRM client dedup, unavailable metrics and process exit handling |
| Output | JSON schema/ordering/timestamps, overlaps, Markdown escaping, SRT syntax, resume without duplicate segments |
| Offline/install | Clean supported Linux install with no Python/ML SDK; explicit model download; subsequent recording and inference succeed with network blocked |
| TUI | 80x24 terminal, resize, non-TTY, no-color, Ctrl+C in capture/inference; terminal restored after failures |

Tests: unit tests for format parsers, timeline alignment, gap handling, merge, model cache keys, state machine and export; integration tests with synthetic audio and PipeWire virtual test graph isolated from normal devices; opt-in real hardware/audio/ML tests; performance fixtures versioned with source, license, checksum and expected baseline. Never commit private recordings. CI should exercise CPU fallback even on machines without hardware GPU access. Hardware results must identify system/driver/model and should not be inferred from CI.

## 14. Implementation milestones

### M0 — Risk-reduction spikes (start here)

1. Create a Rust 2024 repository. Write `spike-inference` to run a fixed local 16 kHz mono WAV through parakeet-rs/Burn CPU and wgpu Vulkan, and optionally ORT/ggml for comparison. Verify that French and English actually transcribe. Repeat for Sortformer. Measure speed, memory, device, initialization and quality.
2. Verify dynamic adapter selection, Vulkan loader absent behavior, CPU fallback, and release artifact dependencies. Decide the initial engine(s), document the decision in `docs/adr/0001-inference.md`.
3. Write `spike-audio` capturing mic and selected sink monitor simultaneously through PipeWire, with actual graph links, timestamps and drop counters. Record a 30–60 min call with the reference hardware.
4. Write `spike-telemetry` for `/proc`, AMD sysfs and DRM fdinfo. Verify global vs process metrics during CPU/Vulkan inference. Do not block on unavailable sensors.

**Gate:** do not spend time on full TUI polish until two-track audio is reliable and at least one local CPU and GPU ASR configuration has actually been run on the reference laptop. If GPU acceleration is slower, document it and use CPU by default while investigating.

### M1 — Recorder

- Session state, control socket, output directories, two streams, ring buffers, durable chunks, final WAV exports, basic recording TUI, `devices`, `status`, `stop`, `doctor`, `recover`.
- Validate real call, crash recovery, disk space and clock alignment before adding ML.

### M2 — Inference and hardware selection

- Model registry/download, worker process, independent ASR per track, benchmark cache, auto selection/fallback, processing telemetry, checkpointing and normalized audio pipeline.
- Release-quality CPU fallback and reference Radeon 780M support are mandatory.

### M3 — Speakers and outputs

- Remote diarization, speaker attribution, stable labels, merge, Markdown/JSON/SRT, quality warnings, tests on French and English conversations.

### M4 — Packaging and hardening

- Clean installation, documented system requirements, network-isolation tests, release checksums and licenses, integration tests, user documentation, hardware benchmark report.

### P1 backlog

Background worker, hotplug auto-recovery, FLAC and cleanup policy, Intel/NVIDIA hardware matrix, improved echo detection, power profiles. Consider live mode only when profiling demonstrates capture and conferencing remain unaffected.

## 15. Open decisions and known risks

- Project license and package-name availability remain open.
- Burn/wgpu is the preferred first experiment, not yet selected for production. A single binary with both CPU and Vulkan and no implicit driver requirements must be proven. GGML/ORT are legitimate alternatives.
- Diarization runtime, exact model versions and licenses are not yet locked. Evaluate overlapping speech and speaker consistency before release.
- PipeWire clock mapping and Bluetooth routing changes require hardware tests; timestamp metadata availability can vary. Do not claim perfect synchronization or voice identity.
- Per-process GPU telemetry is driver/kernel-dependent. The TUI must degrade gracefully. Shared-memory GPU metrics can be misleading.
- No NPU support promised. No ROCm/CUDA SDK dependency in the MVP. Native system audio and graphics libraries are expected.
- Performance thresholds and memory targets above are initial acceptance goals; none has been measured on the reference Framework laptop as part of this specification.

## 16. Technical references

Checked 2026-12-02; upstream interfaces and release status can change. Pin actual versions during M0.

- [parakeet-rs source and README](https://github.com/altunenes/parakeet-rs)
- [parakeet-rs releases — 0.4 Burn/wgpu support](https://github.com/altunenes/parakeet-rs/releases)
- [parakeet-rs API documentation](https://docs.rs/parakeet-rs/latest/parakeet_rs/)
- [transcribe.cpp — GGML, Vulkan, Rust bindings](https://github.com/handy-computer/transcribe.cpp)
- [transcribe.cpp Parakeet model support and limitations](https://github.com/handy-computer/transcribe.cpp/blob/main/docs/models/parakeet.md)
- [PipeWire stream keys](https://docs.pipewire.org/group__pw__keys.html)
- [pipewire-rs stream keys](https://pipewire.pages.freedesktop.org/pipewire-rs/pipewire/keys/index.html)
- [PipeWire properties and target selection](https://github.com/PipeWire/pipewire/blob/master/doc/dox/config/pipewire-props.7.md)
- [Linux kernel DRM client usage statistics](https://docs.kernel.org/gpu/drm-usage-stats.html)
- [Ratatui](https://ratatui.rs/)

---

**Implementation rule for contributors and coding agents:** start with M0, implement and test in small commits, do not add a GUI, cloud integration, Python service, or persistent daemon. Prefer boring, observable code. Do not substitute theoretical GPU capability for measured inference. Keep every recording recoverable independently of the success of the transcription pipeline.
