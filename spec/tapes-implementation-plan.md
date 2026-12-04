# Tapes implementation plan

Implement Tapes v0.1, a Rust 2024 CLI for Linux x86-64 that records the microphone and system output on two synchronized tracks, then transcribes and exports the meeting locally. The P0 workflow covers `tapes init` → `tapes record` → `tapes status` / `tapes stop` → reviewing exports and resuming with `tapes transcribe` or `tapes recover`. The [product specification](tapes-spec.md) defines the expected behavior.

Execute one milestone at a time, starting with M0. The Codex model settings below can be selected with `/model` in the CLI. Break each milestone into small, testable changes and record validation commands, results, and cases that still need hardware testing. Keep a single Cargo package with a library and the `tapes` binary while that structure remains sufficient. Build the recorder and processing pipeline so they can be validated independently. Preserve raw data through interruptions, recovery, and device removal.

## M0 — Validate technical risks

**Recommended Codex model.** GPT‑6.2 Astra at `xhigh` for PipeWire and CPU/Vulkan experiments, analysis of measurements on the Framework, and selection of the inference engine.

1. Initialize the Rust 2024 Cargo repository and verification commands (`cargo fmt --check`, `cargo clippy --all-targets`, `cargo test`). Create French/English audio fixtures and an annotated diarization fixture. Document their provenance, licenses, checksums, and reference results. Use only synthetic or redistributable fixtures.
2. **Capture.** Write `spike-audio`. Enumerate PipeWire sources and outputs, identify defaults, and verify actual graph links. Capture the microphone and output monitor simultaneously; log the negotiated format, frame index, timestamps, and dropped frames. Measure track offset at the beginning and end. Record a 30–60 minute call on the reference AMD Framework and check route changes or device loss.
3. **Inference.** Write `spike-inference`. Run a local 16 kHz mono WAV in French and English with Parakeet TDT, first using Parakeet/Burn CPU and wgpu/Vulkan, then evaluate Sortformer separately. Test ORT and/or ggml if early experiments reveal quality, stability, or distribution issues. Measure load time, RTF, memory, accuracy, and the actual adapter. Verify adapter selection and CPU operation without the Vulkan loader. Check revisions, licenses, and redistribution terms for converted weights.
4. **Telemetry.** Write `spike-telemetry` for `/proc`, AMD sysfs, and DRM `fdinfo`. Verify system and process measurements during CPU/Vulkan inference, mapping to the DRM node, and behavior when counters are absent.
5. **Decision.** Document the engine/model pair, CPU and Vulkan modes actually run, native dependency costs, and distribution options in `docs/adr/0001-inference.md`. Record audio results and measurement conditions. Choose CPU by default if measurements show it better suits the reference profile.

**Validation.** Both tracks capture reliably, and a local ASR model has run on CPU and Vulkan on the reference Framework. If the machine is unavailable, continue independent tasks, record the hardware experiments still needed, and keep M0 validation open. Wait for this validation before polishing the TUI.

## M1 — Deliver a standalone, recoverable recorder

**Recommended Codex model.** GPT‑6.2 Astra at `high` for real-time capture, track alignment, and crash recovery. GPT‑6.2 Sol at `high` is suitable for CLI wiring and the TUI once those contracts are established.

1. **CLI and sessions.** Define arguments and exit codes from the spec, precedence between CLI/config/default settings, and `tapes` XDG paths. Create the versioned manifest, private permissions, atomic state transitions, per-session locking, and one-recorder-per-user rule. Implement `sessions`, `status`, and `stop` with a private Unix socket. Check concurrent requests and recovery after abrupt termination with a stale lock or socket.
2. **Two PipeWire streams.** Implement `devices [--json]`, `--mic`, `--sink`, and `--mic-only`. Verify connection to the intended nodes. Transfer native PCM into bounded, preallocated SPSC queues. Measure drops and emit discontinuity intervals on queue overflow, format or route changes, or device loss. The writer thread handles I/O. Callbacks remain bounded and non-blocking.
3. **Persistence and recovery.** Write PCM chunks and metadata to disk with periodic syncing and atomic publication. Preserve format, frame positions, and monotonic time, marking estimated timestamps. Implement `recover` to validate chunks, save complete frames, and report gaps. Produce WAVs, using RF64 or segmentation for long sessions. Preserve originals in all cases and test interruption during finalization and ENOSPC.
4. **Recording workflow.** Wire up `record --record-only`, no-TUI mode, and a minimal TUI. Show state, devices, levels, drops, and disk space. Route Ctrl+C, `stop`, and TUI actions through the same finalization path. Keep results on stdout and progress on stderr. Add audio checks to `doctor`, then test TTY, non-TTY, resizing, and terminal restoration.

**Validation.** Run a real 60-minute dual-track call and test mono, USB, and Bluetooth cases. Check explicit routes, device loss, SIGKILL, ENOSPC, and recovery without losing already committed chunks. On the reference machine, target ≤100 ms residual track offset, <2% normalized CPU, and <100 MiB RSS while recording. Measure power-loss durability separately from SIGKILL recovery. Do not start inference during capture.

## M2 — Transcribe locally and select the backend

**Recommended Codex model.** GPT‑6.2 Astra at `high` for the worker, checkpoints, and CPU fallback. Move to `xhigh` if a Vulkan failure requires correlating driver, engine, and worker results.

1. **Audio for inference.** Convert each track's chunks to mono 16 kHz windows aligned to the session timeline. Estimate drift, preserve gap duration, and distinguish estimated timestamps. Add external audio import with decode bounds. Validate using fixtures with different sample rates, formats, and drift rates.
2. **Models and offline operation.** Implement `init`, `models list`, and `models fetch` with a local registry of pinned models and revisions, sizes, licenses, and SHA-256 checksums. Download only on explicit request, verify before publication, and preserve an installed version if a download fails. If models are missing when `record` ends, provide `tapes init` and `tapes transcribe <session>` commands and leave the session usable. Cover `--offline` and complete `doctor`.
3. **Worker and resumption.** Put inference behind an internal subcommand of the same executable. Version the progress protocol, control shutdown, and limit retries. Produce timestamped ASR for each track in bounded windows. Reconcile overlaps and record completed stages with a key derived from inputs, model, and configuration. Connect `transcribe` and post-`record` processing, cancellation, and `--force` for generated outputs.
4. **Hardware and benchmark.** Integrate the engine selected in M0. Run an inference test per adapter, exclude software adapters from auto-selection, and report the adapter actually used. `benchmark` compares stages, thread counts, and adapters on the same audio and model, with warm-up, three timed runs, median, and variance. Cache results by application and engine versions, model, hardware, driver, and relevant settings. Apply `balanced`, `fast`, and a documented minimal `eco` profile. Test CPU fallback in `auto` after Vulkan failure, resuming at the interrupted stage. In forced Vulkan mode, return the error and explain retry options.
5. **Progress and telemetry.** Show progress from completed windows, backend per stage, fallbacks, and an ETA when calculable. Sample system and process CPU/RAM, selected GPU, and available counters outside critical threads. Account for workers, deduplicate DRM counters, and show `N/A` when a measurement is unavailable.

**Validation.** Check French/English transcripts, CPU mode without Vulkan, GPU mode on Radeon 780M, forced-mode errors, abrupt worker termination, duplicate-free resumption, and a two-hour input with bounded memory. Compare results with the reference engine under identical conditions; target ≥2× real time on CPU, ≥5× on Radeon 780M, and <4 GiB worker RSS. Report full-pipeline measurements and GPU resources separately.

## M3 — Attribute speakers and produce exports

**Recommended Codex model.** GPT‑6.2 Sol at `high` for merging, exports, and their tests. Use GPT‑6.2 Astra at `high` if diarization remains unstable across windows or overlapping speech.

1. **Model setup.** Add `tapes models fetch diarization` and list the model in `tapes models list`. Pin the Nemotron-3 ONNX asset and validate its SHA-256 before installation. Enable speaker detection when the model is available. If it is missing, keep the audio and transcript usable and point users to the install command.
2. **System-track diarization.** Run Nemotron-3 locally on the saved system track. Start with the validated CPU path, independently of the ASR backend. Keep one set of anonymous IDs across the recording, and associate timestamped words with speech intervals. Keep the microphone label `You` and mark ambiguous attribution. Support `--no-diarization` and save a separate checkpoint. Use Slack exports only as optional references in evaluation.
3. **Timeline merge.** Sort segments from both tracks with deterministic tie-breaking, preserve overlaps, and flag suspected echo, clipping, missing tracks, or gaps. If diarization fails, export text under a generic label and record the warning. Preserve valid stages for resumption.
4. **Atomic exports.** Implement canonical versioned JSON with millisecond timestamps, escaped Markdown with visible warnings, and SRT with a documented overlap rule. Record provenance for each stage. Validate and publish files atomically, then mark the session complete once required outputs are validated. Check repeatable ordering and IDs, plus `--force` behavior when exports already exist.
5. **Dashboard.** Show overall ASR progress across tracks and identify the track currently being processed. Show speaker detection and export as separate stages.

**Validation.** Check a French and an English conversation, including a fixture with a local microphone, at least three remote voices, and overlapping speech. Compare WER and DER with documented references. Test exports when diarization is unavailable, resumption from checkpoints, and JSON/Markdown/SRT conformance.

## M4 — Validate and distribute v0.1

**Recommended Codex model.** GPT‑6.2 Sol at `high` for CI, packaging, documentation, and running the validation matrix.

1. **Integration and CI.** Automate tests for CLI/JSON contracts, configuration, state transitions, recovery, normalization, and exports. Test with an isolated PipeWire graph to protect normal devices. Provide opt-in hardware and ML tests, and exercise CPU fallback in CI. Test explicit model installation, then run startup, `doctor`, recording, and inference with the network blocked.
2. **Hardware validation and compatibility.** Repeat the spec's P0 matrix on the Framework under Fedora, on AC power and battery when available. Compare AMD telemetry with an independent tool and test missing counters. Test software adapters, missing drivers/loaders, CPU/Vulkan, and the x86-64 binary on clean Fedora and Ubuntu LTS installations. Check the 80×24 interface, colors, non-TTY mode, and Ctrl+C during capture and processing.
3. **Distribution and documentation.** License Tapes under AGPLv3. Build the first Linux x86-64 archive on Ubuntu 24.04 with the CLI and its companion inference worker. Include SHA-256, license notices, and ELF runtime dependencies. Models are downloaded separately. Smoke-test the archive on Ubuntu and Fedora, then publish when a pushed tag matches the application version. Document installation, recovery, privacy, capture of all output from the selected sink, inference modes, and measurement results. RPM/deb packages are optional.

**Validation.** The P0 workflow works on a clean installation with only the documented dependencies, and recording and inference work offline after `tapes init`. The validation report distinguishes measured results, gaps against targets, and hardware cases still open. Release claims match tested behavior.

## Decisions to record during implementation

- **Stop from another terminal.** The CLI contract and M1 milestone place `tapes stop` for a foreground session in P0. Follow this interpretation and deliver its detached-worker extension in P1.
- **Exit codes.** Propose `4` for degraded or interrupted capture, `3` when a required model is missing, `130` for cancellation, and `1` when requested diarization fails after degraded transcription has been exported. Lock down the last case with an M3 contract test. Explicit `--no-diarization` allows success if the rest of processing succeeds.
- **Profiles.** Implement all three CLI profiles in P0, with an explicit `eco` heuristic if energy cannot be measured. Refine energy-based selection and telemetry in P1.
- **Distribution.** Prefer one CPU/Vulkan executable. Consider a separate CPU artifact only if M0 shows the combined binary cannot run without the Vulkan loader. Document consequences in the architecture decision.

## After v0.1

- **P1.** Detached worker and `--background`, reconnect to default routes after device changes, FLAC and retention policy, Intel/NVIDIA coverage, energy measurement, and improved echo detection.
- **P2.** Evaluate streaming ASR after profiling its impact on recording and video calls. Treat other capture systems, ARM64, Metal, Windows, and NPUs as separate work.
