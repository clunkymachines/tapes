# Local inference engine for Tapes

Status — decision for the v0.1 prototype. Distribution, `auto` mode, and meeting-quality validation remain open.

## Decision

Integrate Parakeet TDT 0.6B v3 with `parakeet-rs` 0.4.4 and Burn as the first ASR engine. CPU and wgpu/Vulkan are available in the same executable. Keep Nemotron-3 Sortformer as a diarization candidate behind a separate interface. Select the backend independently for each stage.

On the Ryzen 7 7840U and Radeon 780M, both backends transcribed French and English. On 62.5 seconds of human speech, the median of three runs after warm-up was 10.33 seconds on CPU and 3.60 seconds on Vulkan. Both backends reproduced all 167 reference words after normalization. Vulkan took 4.00 seconds to load and 33.66 seconds on the first run in this invocation, compared with 0.14 and 13.36 seconds on CPU. Measurements from a single invocation do not establish a universal switching threshold.

Sortformer kept three stable speaker IDs across nine human speech turns and returned no overlapping intervals for the test mix. Overlap evaluation on a speech-annotated fixture and quality on an actual meeting remain validation criteria for this candidate. [Measurement and fixture details](../m0.md)

## Implementation consequences

- In `auto`, try Vulkan on saved audio and require a hardware render node. If initialization, device selection, or inference fails, retry the unfinished track on CPU and report the reason. A future benchmark cache can choose CPU on machines where Vulkan does not benefit the full pipeline.
- Run each inference stage in a process of the same binary, with a startup deadline and progress monitoring. A test without a Vulkan ICD was stopped by the watchdog after 30 seconds. In `auto` mode, a rejection, crash, or GPU timeout triggers one CPU retry of the interrupted stage. When Vulkan is explicitly requested, report the failure instead of switching backends.
- Verify the effective API and physical device ID before counting a Vulkan result. The BurnWgpu path in `parakeet-rs` requests an automatic wgpu backend. CubeCL can select by type and index, but may consider OpenGL or a software adapter when Vulkan is unavailable. The product must require Vulkan and exclude software adapters from this path. Check whether an upstream API accepts a pinned device, then assess the required adaptation before stabilizing `--device`.
- Keep GPU loading optional. The same binary ran CPU ASR without GPU access and with the Vulkan loader hidden. The prototype dynamically loads `libc`, `libm`, and `libgcc_s`. Repeat this check on the release artifact before distribution.
- Pin the reviewed weights and audit redistribution rights before publishing. Keep ORT or ggml as implementation alternatives if Burn's quality, stability, or packaging does not hold on supported configurations.
