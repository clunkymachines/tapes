mod audio_files;
mod control;
mod models;
mod session;
mod telemetry;
mod transcript;
mod tui;

use clap::{Args, Parser, Subcommand};
use serde::{Deserialize, Serialize};
use signal_hook::consts::signal::{SIGINT, SIGTERM};
use std::{
    env,
    fs::{self, File},
    io,
    path::{Path, PathBuf},
    process::{Command, ExitCode, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::Duration,
};

use control::{Active, Recorder};
use session::{Manifest, State};
use transcript::{Backend, Job};
use tui::{Dashboard, Phase};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

#[derive(Parser)]
#[command(version, about = "Record and transcribe meetings locally")]
struct Cli {
    /// Keep processing offline. With init, verify locally installed files only.
    #[arg(long, global = true)]
    offline: bool,
    #[command(subcommand)]
    command: Action,
}

#[derive(Subcommand)]
enum Action {
    /// Download or verify the pinned transcription model.
    Init(ModelArgs),
    /// Inspect locally configured transcription models.
    Models {
        #[command(subcommand)]
        command: ModelAction,
    },
    /// List PipeWire sources and sinks.
    Devices {
        #[arg(long)]
        json: bool,
    },
    /// Check PipeWire, FFmpeg and the local transcription setup.
    Doctor {
        #[arg(long)]
        json: bool,
    },
    /// Compare local ASR performance on a private audio sample.
    Benchmark(BenchmarkArgs),
    /// Capture in the foreground and transcribe after stopping.
    Record(RecordArgs),
    /// Show the active foreground session.
    Status {
        #[arg(long)]
        json: bool,
    },
    /// Stop capturing and save the active session.
    Stop,
    /// Transcribe a saved session directory or a local audio file.
    Transcribe(TranscribeArgs),
    /// Rebuild playable WAVs from an interrupted session's raw tracks.
    Recover { session: PathBuf },
    /// List sessions in the recording directory.
    Sessions {
        #[arg(long)]
        json: bool,
        #[arg(long)]
        output: Option<PathBuf>,
    },
}

#[derive(Subcommand)]
enum ModelAction {
    /// List the pinned model and its local installation status.
    List {
        #[arg(long)]
        json: bool,
    },
    /// Fetch or verify the pinned model assets.
    Fetch {
        #[arg(value_enum, default_value = "asr")]
        model: ModelKind,
        #[command(flatten)]
        args: ModelArgs,
    },
}

#[derive(Clone, Copy, clap::ValueEnum)]
enum ModelKind {
    Asr,
    Diarization,
}

#[derive(Args)]
struct ModelArgs {
    /// Directory containing the Parakeet model files.
    #[arg(long)]
    model_dir: Option<PathBuf>,
}

#[derive(Args)]
struct InferenceArgs {
    #[arg(long, value_enum, default_value_t = Backend::Auto)]
    backend: Backend,
    #[arg(long, value_parser = clap::value_parser!(u32).range(1..))]
    threads: Option<u32>,
    /// Skip identifying remote speakers on the system track.
    #[arg(long)]
    no_diarization: bool,
    #[command(flatten)]
    model: ModelArgs,
}

#[derive(Args)]
struct RecordArgs {
    #[arg(default_value = "Meeting")]
    title: String,
    /// Parent directory for the new session. Defaults to ~/Meetings.
    #[arg(long)]
    output: Option<PathBuf>,
    /// Use a specific Audio/Source node name from tapes devices.
    #[arg(long)]
    mic: Option<String>,
    /// Use a specific Audio/Sink node name from tapes devices.
    #[arg(long, conflicts_with = "mic_only")]
    sink: Option<String>,
    /// Capture only the microphone.
    #[arg(long)]
    mic_only: bool,
    /// Save the audio without loading a model.
    #[arg(long)]
    record_only: bool,
    /// Use plain terminal output.
    #[arg(long)]
    no_tui: bool,
    /// Stop after this many seconds once the streams are ready.
    #[arg(long, value_parser = clap::value_parser!(u64).range(1..))]
    seconds: Option<u64>,
    #[command(flatten)]
    inference: InferenceArgs,
}

#[derive(Args)]
struct TranscribeArgs {
    input: PathBuf,
    /// Write generated transcripts to this directory.
    #[arg(long)]
    output: Option<PathBuf>,
    /// Replace previously generated transcripts.
    #[arg(long)]
    force: bool,
    /// Use plain terminal output.
    #[arg(long)]
    no_tui: bool,
    #[command(flatten)]
    inference: InferenceArgs,
}

#[derive(Args)]
struct BenchmarkArgs {
    /// Local speech sample to benchmark. Audio is never uploaded.
    audio: PathBuf,
    #[arg(long, value_enum, default_value_t = Backend::Auto)]
    backend: Backend,
    #[arg(long, default_value_t = 3, value_parser = clap::value_parser!(u32).range(1..=10))]
    runs: u32,
    #[arg(long, value_parser = clap::value_parser!(u32).range(1..))]
    threads: Option<u32>,
    #[arg(long)]
    json: bool,
    #[command(flatten)]
    model: ModelArgs,
}

#[derive(Deserialize)]
struct BenchmarkWorkerResult {
    audio_seconds: f64,
    median_seconds: f64,
    variance_seconds_squared: f64,
    rtf: f64,
    peak_rss_kib: Option<u64>,
    open_drm_render_nodes: Vec<PathBuf>,
}

#[derive(Serialize)]
struct BackendBenchmark {
    backend: &'static str,
    threads: u32,
    audio_seconds: Option<f64>,
    median_seconds: Option<f64>,
    variance_seconds_squared: Option<f64>,
    rtf: Option<f64>,
    peak_rss_kib: Option<u64>,
    render_nodes: Vec<PathBuf>,
    error: Option<String>,
}

fn interrupt_flag() -> Result<Arc<AtomicBool>> {
    let stop = Arc::new(AtomicBool::new(false));
    signal_hook::flag::register(SIGINT, stop.clone())?;
    signal_hook::flag::register(SIGTERM, stop.clone())?;
    Ok(stop)
}

fn active(path: &Path, manifest: &Manifest) -> Active {
    Active {
        session: path.to_owned(),
        title: manifest.title.clone(),
        state: manifest.state,
    }
}

fn record(args: RecordArgs) -> Result<u8> {
    let stop = interrupt_flag()?;
    let recorder = Recorder::bind(stop.clone())?;
    let root = session::output_root(args.output.as_deref())?;
    let (path, mut manifest) = session::create(&root, args.title, args.mic_only)?;
    let _lock = session::lock(&path.join(".session.lock"))?;
    session::save(&path, &manifest)?;
    recorder.update(active(&path, &manifest));
    let mut dashboard = Dashboard::start(
        args.no_tui,
        &manifest.title,
        &path,
        Phase::Recording,
        args.record_only,
        args.mic_only,
        stop.clone(),
    );
    if dashboard.is_none() {
        eprintln!(
            "Recording to {}. Ctrl+C or tapes stop will finalize it.",
            path.display()
        );
    }
    let result = spike_audio::record(spike_audio::RecordOptions {
        output: &path.join("raw"),
        mic: args.mic.as_deref(),
        sink: args.sink.as_deref(),
        mic_only: args.mic_only,
        seconds: args.seconds,
        stop: Some(stop.clone()),
        monitor: dashboard.as_ref().map(Dashboard::capture_monitor),
    });
    if let Some(view) = &dashboard {
        view.phase(Phase::Finalizing);
    }
    manifest.state = State::Finalizing;
    recorder.update(active(&path, &manifest));
    stop.store(false, Ordering::Release);
    session::save(&path, &manifest)?;
    let audio = audio_files::finalize(&path, manifest.mic_only);
    manifest.duration_ms = audio.duration_ms;
    manifest.warnings.extend(audio.warnings);
    if let Err(error) = result {
        manifest.warnings.push(error.to_string());
    }
    let degraded =
        audio.tracks != if manifest.mic_only { 1 } else { 2 } || !manifest.warnings.is_empty();
    manifest.state = if degraded {
        State::Interrupted
    } else {
        State::Recorded
    };
    session::save(&path, &manifest)?;
    recorder.update(active(&path, &manifest));
    if degraded {
        drop(dashboard.take());
        for warning in &manifest.warnings {
            eprintln!("tapes: {warning}");
        }
        eprintln!(
            "Session preserved in {}. Run tapes recover to rebuild playable tracks if needed.",
            path.display()
        );
        println!("{}", path.display());
        return Ok(4);
    }
    let code = if args.record_only || dashboard.as_ref().is_some_and(Dashboard::save_only) {
        0
    } else {
        let output = path.clone();
        process_session(
            &path,
            &output,
            &mut manifest,
            &args.inference,
            &stop,
            false,
            Some(&recorder),
            &mut dashboard,
        )?
    };
    drop(dashboard);
    println!("{}", path.display());
    Ok(code)
}

fn recover(path: &Path) -> Result<u8> {
    let path = path.canonicalize()?;
    let _lock = session::lock(&path.join(".session.lock"))?;
    let mut manifest = session::read(&path)?;
    if matches!(
        manifest.state,
        State::Recorded | State::Complete | State::Recovered
    ) && audio_files::has_wav(&path, "microphone")
        && (manifest.mic_only || audio_files::has_wav(&path, "system"))
    {
        println!("{}", path.display());
        return Ok(0);
    }
    let old_state = manifest.state;
    let audio = audio_files::finalize(&path, manifest.mic_only);
    manifest.duration_ms = audio.duration_ms;
    if old_state != State::Recovered {
        manifest
            .warnings
            .push("Session recovered from the original PCM and its timing log".into());
    }
    for warning in audio.warnings {
        if !manifest.warnings.contains(&warning) {
            manifest.warnings.push(warning);
        }
    }
    manifest.state = if audio.tracks > 0 {
        State::Recovered
    } else {
        State::Interrupted
    };
    session::save(&path, &manifest)?;
    for warning in &manifest.warnings {
        eprintln!("tapes: {warning}");
    }
    println!("{}", path.display());
    Ok(if audio.tracks > 0 { 0 } else { 4 })
}

fn terminal_hint(path: &Path) -> String {
    format!("'{}'", path.to_string_lossy().replace('\'', "'\\''"))
}

fn process_session(
    path: &Path,
    output: &Path,
    manifest: &mut Manifest,
    args: &InferenceArgs,
    stop: &AtomicBool,
    force: bool,
    recorder: Option<&Recorder>,
    dashboard: &mut Option<Dashboard>,
) -> Result<u8> {
    let model = models::directory(args.model.model_dir.as_deref())?;
    if !models::available(&model) {
        drop(dashboard.take());
        eprintln!(
            "Model unavailable. Run tapes init --model-dir {} and then tapes transcribe {} --model-dir {}.",
            terminal_hint(&model),
            terminal_hint(path),
            terminal_hint(&model)
        );
        return Ok(3);
    }
    let worker = match transcript::worker() {
        Ok(path) => path,
        Err(error) => {
            drop(dashboard.take());
            eprintln!("tapes: {error}");
            return Ok(3);
        }
    };
    let tracks: Vec<_> = [("microphone", "mic", "You"), ("system", "system", "Remote")]
        .into_iter()
        .filter(|(name, _, _)| audio_files::has_wav(path, name))
        .map(|(name, track, speaker)| (name, track, speaker, path.join(format!("{name}.wav"))))
        .collect();
    if tracks.is_empty() {
        return Err("no finalized audio; run tapes recover first".into());
    }
    session::private_dirs(output)?;
    let _output_lock = if output.canonicalize()? != path {
        Some(session::lock(&output.join(".session.lock"))?)
    } else {
        None
    };
    transcript::check_outputs(output, force)?;
    let before = manifest.state;
    manifest.state = State::Processing;
    session::save(path, manifest)?;
    if let Some(recorder) = recorder {
        recorder.update(active(path, manifest));
    }
    let mut warnings = manifest.warnings.clone();
    if tracks.len() == 2 {
        warnings.push("Approximate cross-track alignment from PipeWire callback timing.".into());
    }
    if let Some(view) = dashboard.as_ref() {
        view.phase(Phase::Processing);
    }
    let result = transcript::export(
        Job {
            session_id: &manifest.id,
            title: &manifest.title,
            output,
            backend: args.backend,
            model: &model,
            worker: &worker,
            threads: args.threads,
            stop,
            force,
            warnings,
            dashboard: dashboard.as_ref(),
            diarization: !args.no_diarization,
        },
        &tracks,
    );
    drop(dashboard.take());
    manifest.state = if result.is_ok() {
        State::Complete
    } else if before == State::Processing {
        State::Recorded
    } else {
        before
    };
    session::save(path, manifest)?;
    if let Some(recorder) = recorder {
        recorder.update(active(path, manifest));
    }
    process_code(result, stop)
}

fn process_code(result: Result<()>, stop: &AtomicBool) -> Result<u8> {
    match result {
        Ok(()) => Ok(0),
        Err(error) if stop.load(Ordering::Acquire) => {
            eprintln!("tapes: {error}");
            Ok(130)
        }
        Err(error) => {
            eprintln!("tapes: {error}");
            Ok(1)
        }
    }
}

fn transcribe(args: TranscribeArgs) -> Result<u8> {
    let input = args.input.canonicalize()?;
    let stop = interrupt_flag()?;
    if input.is_dir() {
        let _lock = session::lock(&input.join(".session.lock"))?;
        let mut manifest = session::read(&input)?;
        if matches!(manifest.state, State::Recording | State::Finalizing) {
            return Err("raw recording requires tapes recover before transcription".into());
        }
        let output = args.output.as_deref().unwrap_or(&input);
        let mut dashboard = Dashboard::start(
            args.no_tui,
            &manifest.title,
            &input,
            Phase::Processing,
            false,
            manifest.mic_only,
            stop.clone(),
        );
        let code = process_session(
            &input,
            output,
            &mut manifest,
            &args.inference,
            &stop,
            args.force,
            None,
            &mut dashboard,
        )?;
        if code == 0 {
            println!("{}", output.join("transcript.md").display());
        }
        return Ok(code);
    }
    let model = models::directory(args.inference.model.model_dir.as_deref())?;
    if !models::available(&model) {
        eprintln!(
            "Model unavailable. Run tapes init --model-dir {}.",
            terminal_hint(&model)
        );
        return Ok(3);
    }
    let worker = match transcript::worker() {
        Ok(path) => path,
        Err(error) => {
            eprintln!("tapes: {error}");
            return Ok(3);
        }
    };
    let title = input
        .file_stem()
        .and_then(|name| name.to_str())
        .unwrap_or("Transcription");
    let output = match args.output {
        Some(output) => output,
        None => session::create(&session::output_root(None)?, title.into(), false)?.0,
    };
    session::private_dirs(&output)?;
    let _lock = session::lock(&output.join(".session.lock"))?;
    let dashboard = Dashboard::start(
        args.no_tui,
        title,
        &output,
        Phase::Processing,
        false,
        false,
        stop.clone(),
    );
    let result = transcript::export(
        Job {
            session_id: output
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("external"),
            title,
            output: &output,
            backend: args.inference.backend,
            model: &model,
            worker: &worker,
            threads: args.inference.threads,
            stop: &stop,
            force: args.force,
            warnings: Vec::new(),
            dashboard: dashboard.as_ref(),
            diarization: false,
        },
        &[("audio file", "external", "Unknown", input.clone())],
    );
    drop(dashboard);
    let code = process_code(result, &stop)?;
    if code == 0 {
        println!("{}", output.join("transcript.md").display());
    }
    Ok(code)
}

fn devices(json: bool) -> Result<()> {
    let devices = spike_audio::devices()?;
    if json {
        return print_json(&devices);
    }
    for node in devices {
        let default = if node.is_default { " (default)" } else { "" };
        println!("{}\t{}\t{}{default}", node.id, node.media_class, node.name);
    }
    Ok(())
}

fn sessions(output: Option<&Path>, json: bool) -> Result<()> {
    let root = session::output_root(output)?;
    let mut items = Vec::new();
    match fs::read_dir(root) {
        Ok(dirs) => {
            for directory in dirs {
                let directory = directory?;
                if directory.file_type()?.is_dir()
                    && let Ok(manifest) = session::read(&directory.path())
                {
                    items.push(active(&directory.path(), &manifest));
                }
            }
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    items.sort_by(|a, b| b.session.cmp(&a.session));
    if json {
        return print_json(&items);
    }
    for item in items {
        println!("{}\t{}", item.state.name(), item.session.display());
    }
    Ok(())
}

fn doctor(json: bool) -> Result<()> {
    let devices = spike_audio::devices().map_err(|error| error.to_string());
    let ffmpeg = Command::new("ffmpeg")
        .arg("-version")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success());
    let model = models::directory(None)?;
    let worker = transcript::worker().ok();
    if json {
        return print_json(
            &serde_json::json!({"pipewire": devices.is_ok(), "pipewire_error": devices.err(),
            "ffmpeg": ffmpeg, "model_path": model, "model_available": models::available(&model), "worker": worker}),
        );
    }
    match devices {
        Ok(devices) => println!("PipeWire: {} audio nodes", devices.len()),
        Err(error) => println!("PipeWire: {error}"),
    }
    println!(
        "FFmpeg: {}",
        if ffmpeg { "available" } else { "unavailable" }
    );
    println!(
        "Model: {} ({})",
        model.display(),
        if models::available(&model) {
            "available"
        } else {
            "unavailable"
        }
    );
    println!(
        "Worker: {}",
        worker.map_or_else(|| "unavailable".into(), |path| path.display().to_string())
    );
    Ok(())
}

fn list_models(json: bool) -> Result<()> {
    let asr = models::directory(None)?;
    let diarization = models::diarization_directory(None)?;
    let entries = [
        (models::MODEL_NAME, models::available(&asr), asr),
        (
            models::DIARIZATION_MODEL,
            models::diarization_available(&diarization),
            diarization,
        ),
    ];
    let status = |path: &Path, installed| {
        if installed {
            "installed"
        } else if path.exists() {
            "incomplete"
        } else {
            "not installed"
        }
    };
    if json {
        let entries: Vec<_> = entries
            .iter()
            .map(|(name, installed, path)| {
                serde_json::json!({
                    "name": name,
                    "revision": models::REVISION,
                    "status": status(path, *installed),
                    "path": path,
                })
            })
            .collect();
        return print_json(&serde_json::json!({"models": entries}));
    }
    for (name, installed, path) in entries {
        println!("{name}\t{}\t{}", status(&path, installed), path.display());
    }
    Ok(())
}

fn fetch_model(args: ModelArgs, offline: bool) -> Result<()> {
    let path = models::directory(args.model_dir.as_deref())?;
    if !models::available(&path) && !offline {
        eprintln!(
            "Preparing Parakeet TDT FP32, about 2.55 GB, from Hugging Face ({}, CC BY 4.0)",
            models::REVISION
        );
    }
    models::install(&path, offline)?;
    println!("{}", path.display());
    Ok(())
}

fn configure_vulkan(command: &mut Command) {
    if env::var_os("CUBECL_WGPU_DEFAULT_DEVICE").is_none() {
        command.env("CUBECL_WGPU_DEFAULT_DEVICE", "IntegratedGpu(0)");
    }
    let radeon_icd = "/usr/share/vulkan/icd.d/radeon_icd.x86_64.json";
    if env::var_os("VK_DRIVER_FILES").is_none()
        && Path::new(radeon_icd).is_file()
        && transcript::radeon_present()
    {
        command.env("VK_DRIVER_FILES", radeon_icd);
    }
}

fn benchmark_backend(
    backend: Backend,
    model: &Path,
    worker: &Path,
    audio: &Path,
    output: &Path,
    args: &BenchmarkArgs,
    stop: &AtomicBool,
    audio_seconds: f64,
) -> Result<BackendBenchmark> {
    let (name, deadline) = match backend {
        Backend::Cpu => ("cpu", None),
        Backend::Vulkan => (
            "vulkan",
            Some(Duration::from_secs(120 + 2 * audio_seconds.ceil() as u64)),
        ),
        Backend::Auto => return Err("benchmark requires a concrete backend".into()),
    };
    let threads = args
        .threads
        .or_else(|| env::var("RAYON_NUM_THREADS").ok()?.parse().ok())
        .unwrap_or_else(|| {
            thread::available_parallelism().map_or(1, |count| count.get().min(4) as u32)
        });
    eprintln!(
        "Benchmarking {name} with {threads} threads (warm-up plus {} timed runs)…",
        args.runs
    );
    let mut command = Command::new(worker);
    command
        .args(["asr", name])
        .arg(model)
        .arg(audio)
        .arg("--runs")
        .arg(args.runs.to_string())
        .stdout(File::create(output)?);
    command.env("RAYON_NUM_THREADS", threads.to_string());
    if backend == Backend::Vulkan {
        configure_vulkan(&mut command);
    }
    if let Err(error) =
        transcript::run_child(&mut command, stop, "benchmark inference worker", deadline)
    {
        if stop.load(Ordering::Acquire) {
            return Err(error);
        }
        return Ok(BackendBenchmark {
            backend: name,
            threads,
            audio_seconds: None,
            median_seconds: None,
            variance_seconds_squared: None,
            rtf: None,
            peak_rss_kib: None,
            render_nodes: Vec::new(),
            error: Some(error.to_string()),
        });
    }
    let measured: BenchmarkWorkerResult = serde_json::from_reader(File::open(output)?)?;
    let error = if backend == Backend::Vulkan && measured.open_drm_render_nodes.is_empty() {
        Some(
            "No hardware render node was reported; software adapters do not count as GPU acceleration."
                .into(),
        )
    } else {
        None
    };
    Ok(BackendBenchmark {
        backend: name,
        threads,
        audio_seconds: Some(measured.audio_seconds),
        median_seconds: Some(measured.median_seconds),
        variance_seconds_squared: Some(measured.variance_seconds_squared),
        rtf: Some(measured.rtf),
        peak_rss_kib: measured.peak_rss_kib,
        render_nodes: measured.open_drm_render_nodes,
        error,
    })
}

fn benchmark(args: BenchmarkArgs) -> Result<u8> {
    let model = models::directory(args.model.model_dir.as_deref())?;
    if !models::available(&model) {
        return Err(format!(
            "model is unavailable; run tapes init --model-dir {}",
            model.display()
        )
        .into());
    }
    let worker = transcript::worker()?;
    let stop = interrupt_flag()?;
    let temporary = tempfile::tempdir()?;
    let audio = temporary.path().join("benchmark.wav");
    let source = args.audio.canonicalize()?;
    transcript::run_child(
        Command::new("ffmpeg")
            .args([
                "-nostdin",
                "-v",
                "error",
                "-y",
                "-protocol_whitelist",
                "file,pipe",
                "-i",
            ])
            .arg(source)
            .args([
                "-map",
                "0:a:0",
                "-t",
                "121",
                "-ac",
                "1",
                "-ar",
                "16000",
                "-c:a",
                "pcm_s16le",
            ])
            .arg(&audio)
            .stdout(Stdio::null()),
        &stop,
        "FFmpeg",
        None,
    )?;
    let wav = hound::WavReader::open(&audio)?;
    let audio_seconds = f64::from(wav.duration()) / f64::from(wav.spec().sample_rate);
    if audio_seconds <= 0.0 || audio_seconds > 120.0 {
        return Err("benchmark audio must be longer than zero and no more than 120 seconds".into());
    }
    let backends: &[Backend] = match args.backend {
        Backend::Auto => &[Backend::Cpu, Backend::Vulkan],
        Backend::Cpu => &[Backend::Cpu],
        Backend::Vulkan => &[Backend::Vulkan],
    };
    let mut results = Vec::new();
    for backend in backends {
        let name = match backend {
            Backend::Cpu => "cpu",
            Backend::Vulkan => "vulkan",
            Backend::Auto => unreachable!(),
        };
        results.push(benchmark_backend(
            *backend,
            &model,
            &worker,
            &audio,
            &temporary.path().join(format!("{name}.json")),
            &args,
            &stop,
            audio_seconds,
        )?);
    }
    if args.json {
        print_json(&serde_json::json!({
            "schema_version": 1,
            "audio_path": args.audio,
            "audio_seconds": audio_seconds,
            "model": models::MODEL_NAME,
            "model_revision": models::REVISION,
            "timed_runs": args.runs,
            "results": results,
        }))?;
    } else {
        println!(
            "Benchmark sample: {} ({audio_seconds:.1} s)",
            args.audio.display()
        );
        println!("Backend\tThreads\tMedian\tRTF\tPeak RSS\tRender nodes\tStatus");
        for result in &results {
            let median = result
                .median_seconds
                .map_or_else(|| "—".into(), |value| format!("{value:.2} s"));
            let rtf = result
                .rtf
                .map_or_else(|| "—".into(), |value| format!("{value:.3}"));
            let rss = result.peak_rss_kib.map_or_else(
                || "—".into(),
                |value| format!("{:.0} MiB", value as f64 / 1024.0),
            );
            let nodes = result
                .render_nodes
                .iter()
                .map(|node| node.display().to_string())
                .collect::<Vec<_>>()
                .join(",");
            let status = result.error.as_deref().unwrap_or("ok");
            println!(
                "{}\t{}\t{median}\t{rtf}\t{rss}\t{}\t{status}",
                result.backend,
                result.threads.to_string(),
                if nodes.is_empty() { "—" } else { &nodes }
            );
        }
    }
    Ok(if results.iter().all(|result| result.error.is_some()) {
        1
    } else {
        0
    })
}

fn print_json(value: &impl Serialize) -> Result<()> {
    println!("{}", serde_json::to_string(value)?);
    Ok(())
}

fn run(cli: Cli) -> Result<u8> {
    match cli.command {
        Action::Init(args) => fetch_model(args, cli.offline)?,
        Action::Models { command } => match command {
            ModelAction::List { json } => list_models(json)?,
            ModelAction::Fetch {
                model: ModelKind::Asr,
                args,
            } => fetch_model(args, cli.offline)?,
            ModelAction::Fetch {
                model: ModelKind::Diarization,
                args,
            } => {
                let path = models::diarization_directory(args.model_dir.as_deref())?;
                models::install_diarization(&path, cli.offline)?;
                println!("{}", path.display());
            }
        },
        Action::Devices { json } => devices(json)?,
        Action::Doctor { json } => doctor(json)?,
        Action::Benchmark(args) => return benchmark(args),
        Action::Record(args) => return record(args),
        Action::Status { json } => {
            let status = control::request(false)?;
            if json {
                print_json(&status)?;
            } else if let Some(status) = status {
                println!("{}\t{}", status.state.name(), status.session.display());
            } else {
                println!("No active recording.");
            }
        }
        Action::Stop => {
            let active = control::request(true)?.ok_or("no active recording")?;
            if active.state != State::Recording {
                return Err("the active session is no longer recording".into());
            }
            println!("{}", active.session.display());
        }
        Action::Transcribe(args) => return transcribe(args),
        Action::Recover { session } => return recover(&session),
        Action::Sessions { json, output } => sessions(output.as_deref(), json)?,
    }
    Ok(0)
}

fn main() -> ExitCode {
    match run(Cli::parse()) {
        Ok(code) => ExitCode::from(code),
        Err(error) => {
            eprintln!("tapes: {error}");
            ExitCode::FAILURE
        }
    }
}
