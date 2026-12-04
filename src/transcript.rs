use clap::ValueEnum;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    env, fs,
    fs::File,
    io::{Read, Seek, Write},
    os::unix::process::CommandExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::atomic::{AtomicBool, Ordering},
    thread,
    time::{Duration, Instant, UNIX_EPOCH},
};

use crate::{Result, models, session, tui::Dashboard};

#[derive(Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum Backend {
    Auto,
    Cpu,
    Vulkan,
}

impl Backend {
    pub fn name(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Cpu => "cpu",
            Self::Vulkan => "vulkan",
        }
    }
}

#[derive(Deserialize, Serialize)]
struct WorkerResult {
    audio_seconds: f64,
    open_drm_render_nodes: Vec<PathBuf>,
    segments: Vec<WorkerSegment>,
}

#[derive(Clone, Deserialize, Serialize)]
struct WorkerSegment {
    start_seconds: f64,
    end_seconds: f64,
    text: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    words: Vec<TimedWord>,
}

#[derive(Clone, Deserialize, Serialize)]
struct TimedWord {
    start_seconds: f64,
    end_seconds: f64,
    text: String,
}

#[derive(Deserialize, Serialize)]
struct Diarization {
    sample_rate_hz: u32,
    intervals: Vec<SpeakerInterval>,
}

#[derive(Deserialize, Serialize)]
struct DiarizationCheckpoint {
    key: String,
    result: Diarization,
}

#[derive(Deserialize, Serialize)]
struct SpeakerInterval {
    start_sample: u64,
    end_sample: u64,
    speaker_id: usize,
}

#[derive(Deserialize, Serialize)]
struct Checkpoint {
    version: u32,
    key: String,
    backend: String,
    fallback_reason: Option<String>,
    result: WorkerResult,
}

#[derive(Serialize)]
struct Segment {
    id: String,
    start_ms: u64,
    end_ms: u64,
    track: &'static str,
    speaker: String,
    backend: String,
    text: String,
}

#[derive(Serialize)]
struct Transcript<'a> {
    schema_version: u32,
    session_id: &'a str,
    time_unit: &'static str,
    duration_ms: u64,
    backend: &'static str,
    model: &'static str,
    model_revision: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    diarization_model: Option<&'static str>,
    segments: Vec<Segment>,
    warnings: Vec<String>,
}

pub struct Job<'a> {
    pub session_id: &'a str,
    pub title: &'a str,
    pub output: &'a Path,
    pub backend: Backend,
    pub model: &'a Path,
    pub worker: &'a Path,
    pub threads: Option<u32>,
    pub stop: &'a AtomicBool,
    pub force: bool,
    pub warnings: Vec<String>,
    pub dashboard: Option<&'a Dashboard>,
    pub diarization: bool,
}

pub fn worker() -> Result<PathBuf> {
    if let Some(path) = env::var_os("TAPES_INFERENCE_WORKER").filter(|path| !path.is_empty()) {
        return Ok(PathBuf::from(path).canonicalize()?);
    }
    let sibling = env::current_exe()?.with_file_name("spike-inference");
    if sibling.is_file() {
        return Ok(sibling);
    }
    let development = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("spikes/inference/target/release/spike-inference");
    if development.is_file() {
        return Ok(development);
    }
    Err("inference worker unavailable; build it with cargo build --locked --release --manifest-path spikes/inference/Cargo.toml".into())
}

pub(crate) fn run_child(
    command: &mut Command,
    stop: &AtomicBool,
    name: &str,
    deadline: Option<Duration>,
) -> Result<()> {
    run_job_child(command, stop, name, deadline, None)
}

fn run_job_child(
    command: &mut Command,
    stop: &AtomicBool,
    name: &str,
    deadline: Option<Duration>,
    dashboard: Option<&Dashboard>,
) -> Result<()> {
    if stop.load(Ordering::Acquire) {
        return Err("processing cancelled".into());
    }
    let mut child = command
        .process_group(0)
        .spawn()
        .map_err(|error| format!("cannot start {name}: {error}"))?;
    if let Some(view) = dashboard {
        view.worker(Some(child.id()));
    }
    let result = wait_for_child(&mut child, stop, name, deadline);
    if let Some(view) = dashboard {
        view.worker(None);
    }
    result
}

fn wait_for_child(
    child: &mut std::process::Child,
    stop: &AtomicBool,
    name: &str,
    deadline: Option<Duration>,
) -> Result<()> {
    let started = Instant::now();
    loop {
        if let Some(status) = child.try_wait()? {
            return if status.success() {
                Ok(())
            } else {
                Err(format!("{name} failed ({status})").into())
            };
        }
        if stop.load(Ordering::Acquire) || deadline.is_some_and(|limit| started.elapsed() >= limit)
        {
            let _ = child.kill();
            child.wait()?;
            return Err(if stop.load(Ordering::Acquire) {
                "processing cancelled".into()
            } else {
                format!("{name} timed out; try --backend cpu").into()
            });
        }
        thread::sleep(Duration::from_millis(50));
    }
}

fn transcribe_track(
    job: &Job<'_>,
    label: &str,
    source: &Path,
    temp: &Path,
) -> Result<(WorkerResult, &'static str, Option<String>)> {
    let wav = temp.join("audio.wav");
    if let Some(view) = job.dashboard {
        view.stage(format!("Preparing {label}"), None);
    }
    normalize_audio(job, source, &wav)?;
    let output = temp.join("worker.json");
    let preferred = match job.backend {
        Backend::Auto | Backend::Vulkan => "vulkan",
        Backend::Cpu => "cpu",
    };
    match transcribe_backend(job, label, &wav, &output, preferred) {
        Ok(result) => Ok((result, preferred, None)),
        Err(error) if matches!(job.backend, Backend::Auto) => {
            if job.stop.load(Ordering::Acquire) {
                return Err(error);
            }
            let reason = error.to_string();
            if let Some(view) = job.dashboard {
                view.note(format!("Vulkan failed on {label}. Retrying on CPU."));
            } else {
                eprintln!("Vulkan unavailable for this track ({reason}); retrying on CPU.");
            }
            transcribe_backend(job, label, &wav, &output, "cpu")
                .map(|result| (result, "cpu", Some(reason)))
        }
        Err(error) => Err(error),
    }
}

fn normalize_audio(job: &Job<'_>, source: &Path, wav: &Path) -> Result<()> {
    if !fs::metadata(source)?.is_file() {
        return Err("audio input must be a regular file".into());
    }
    run_logged(
        job,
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
            .arg(source.canonicalize()?)
            .args([
                "-map",
                "0:a:0",
                "-ac",
                "1",
                "-ar",
                "16000",
                "-c:a",
                "pcm_s16le",
            ])
            .arg(wav)
            .stdout(Stdio::null()),
        &wav.with_extension("ffmpeg.log"),
        "FFmpeg",
        None,
    )
}

fn transcribe_backend(
    job: &Job<'_>,
    label: &str,
    wav: &Path,
    output: &Path,
    backend: &'static str,
) -> Result<WorkerResult> {
    let mut command = Command::new(job.worker);
    command
        .args(["asr", backend])
        .arg(job.model)
        .arg(wav)
        .arg("--windowed")
        .stdout(File::create(output)?);
    if let Some(view) = job.dashboard {
        let progress = output.with_file_name("progress.json");
        match fs::remove_file(&progress) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
        command.env("TAPES_WORKER_PROGRESS_FILE", &progress);
        view.stage(format!("Transcribing {label} ({backend})"), Some(progress));
    } else {
        eprintln!("Transcribing audio ({backend})…");
    }
    if let Some(threads) = job.threads {
        command.env("RAYON_NUM_THREADS", threads.to_string());
    } else if env::var_os("RAYON_NUM_THREADS").is_none() {
        let threads = thread::available_parallelism().map_or(1, |count| count.get().min(4));
        command.env("RAYON_NUM_THREADS", threads.to_string());
    }
    let deadline = if backend == "vulkan" {
        configure_vulkan(&mut command);
        let measured_seconds = fs::metadata(wav)?.len() / 32_000;
        Some(Duration::from_secs(120 + 2 * measured_seconds))
    } else {
        None
    };
    run_logged(
        job,
        &mut command,
        &output.with_extension("log"),
        "inference worker",
        deadline,
    )?;
    let result: WorkerResult = serde_json::from_reader(File::open(output)?)?;
    if backend == "vulkan" && result.open_drm_render_nodes.is_empty() {
        return Err("the worker did not report a hardware render node; try --backend cpu".into());
    }
    Ok(result)
}

fn run_logged(
    job: &Job<'_>,
    command: &mut Command,
    log: &Path,
    name: &str,
    deadline: Option<Duration>,
) -> Result<()> {
    if job.dashboard.is_some() {
        command.stderr(File::create(log)?);
    }
    run_job_child(command, job.stop, name, deadline, job.dashboard).map_err(|error| {
        if job.dashboard.is_none() || job.stop.load(Ordering::Acquire) {
            return error;
        }
        match last_log_line(log) {
            Some(detail) => format!("{error}: {detail}").into(),
            None => error,
        }
    })
}

fn last_log_line(log: &Path) -> Option<String> {
    let mut file = File::open(log).ok()?;
    let start = file.metadata().ok()?.len().saturating_sub(1024);
    file.seek(std::io::SeekFrom::Start(start)).ok()?;
    let mut bytes = Vec::new();
    file.take(1024).read_to_end(&mut bytes).ok()?;
    let text = String::from_utf8_lossy(&bytes);
    let line = text
        .lines()
        .rev()
        .map(str::trim)
        .find(|line| !line.is_empty())?;
    Some(line.chars().filter(|ch| !ch.is_control()).collect())
}

fn configure_vulkan(command: &mut Command) {
    if env::var_os("CUBECL_WGPU_DEFAULT_DEVICE").is_none() {
        command.env("CUBECL_WGPU_DEFAULT_DEVICE", "IntegratedGpu(0)");
    }
    let radeon = "/usr/share/vulkan/icd.d/radeon_icd.x86_64.json";
    if env::var_os("VK_DRIVER_FILES").is_none() && Path::new(radeon).is_file() && radeon_present() {
        command.env("VK_DRIVER_FILES", radeon);
    }
}

fn checkpoint_key(job: &Job<'_>, track: &str, source: &Path) -> Result<String> {
    let mut hash = Sha256::new();
    hash.update(b"tapes-transcript-checkpoint-v1\0");
    hash.update(env!("CARGO_PKG_VERSION").as_bytes());
    hash.update(track.as_bytes());
    hash.update(models::MODEL_NAME.as_bytes());
    hash.update(models::REVISION.as_bytes());
    hash.update(job.backend.name().as_bytes());
    hash.update(job.threads.unwrap_or(0).to_le_bytes());
    hash.update(job.model.canonicalize()?.to_string_lossy().as_bytes());
    let worker = job.worker.canonicalize()?;
    hash.update(worker.to_string_lossy().as_bytes());
    hash_file_stamp(&mut hash, &worker)?;
    let executable = env::current_exe()?;
    hash.update(executable.to_string_lossy().as_bytes());
    hash_file_stamp(&mut hash, &executable)?;
    for name in [
        "RAYON_NUM_THREADS",
        "CUBECL_WGPU_DEFAULT_DEVICE",
        "VK_DRIVER_FILES",
    ] {
        hash.update(name.as_bytes());
        hash.update([0]);
        if let Some(value) = env::var_os(name) {
            hash.update(value.to_string_lossy().as_bytes());
        }
        hash.update([0]);
    }
    let mut render_nodes = fs::read_dir("/sys/class/drm")
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| entry.file_name().to_string_lossy().starts_with("renderD"))
        .collect::<Vec<_>>();
    render_nodes.sort_by_key(|entry| entry.file_name());
    for node in render_nodes {
        hash.update(node.file_name().to_string_lossy().as_bytes());
        for attribute in ["vendor", "device"] {
            if let Ok(value) = fs::read_to_string(node.path().join("device").join(attribute)) {
                hash.update(value.trim().as_bytes());
            }
            hash.update([0]);
        }
        if let Ok(driver) = fs::read_link(node.path().join("device/driver")) {
            hash.update(driver.to_string_lossy().as_bytes());
        }
        hash.update([0]);
    }
    let mut input = File::open(source)?;
    let mut buffer = [0; 64 * 1024];
    loop {
        let count = input.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        hash.update(&buffer[..count]);
    }
    Ok(format!("{:x}", hash.finalize()))
}

fn hash_file_stamp(hash: &mut Sha256, path: &Path) -> Result<()> {
    let metadata = fs::metadata(path)?;
    hash.update(metadata.len().to_le_bytes());
    let modified = metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |time| time.as_nanos());
    hash.update(modified.to_le_bytes());
    Ok(())
}

fn load_checkpoint(
    path: &Path,
    key: &str,
    quiet: bool,
) -> Result<Option<(WorkerResult, String, Option<String>)>> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    if !metadata.file_type().is_file() {
        if !quiet {
            eprintln!(
                "Ignoring non-regular transcription checkpoint {}",
                path.display()
            );
        }
        return Ok(None);
    }
    let bytes = fs::read(path)?;
    match serde_json::from_slice::<Checkpoint>(&bytes) {
        Ok(checkpoint) if checkpoint.version == 2 && checkpoint.key == key => Ok(Some((
            checkpoint.result,
            checkpoint.backend,
            checkpoint.fallback_reason,
        ))),
        _ => {
            if !quiet {
                eprintln!(
                    "Ignoring stale or invalid transcription checkpoint {}",
                    path.display()
                );
            }
            Ok(None)
        }
    }
}

fn save_checkpoint(
    path: &Path,
    key: String,
    backend: &str,
    fallback_reason: Option<String>,
    result: &WorkerResult,
) -> Result<()> {
    let bytes = serde_json::to_vec(&Checkpoint {
        version: 2,
        key,
        backend: backend.to_owned(),
        fallback_reason,
        result: WorkerResult {
            audio_seconds: result.audio_seconds,
            open_drm_render_nodes: result.open_drm_render_nodes.clone(),
            segments: result.segments.clone(),
        },
    })?;
    session::atomic_write(path, &bytes)
}

pub(crate) fn radeon_present() -> bool {
    fs::read_dir("/sys/class/drm")
        .into_iter()
        .flatten()
        .flatten()
        .any(|entry| {
            entry.file_name().to_string_lossy().starts_with("renderD")
                && fs::read_to_string(entry.path().join("device/vendor"))
                    .is_ok_and(|value| value.trim() == "0x1002")
        })
}

pub fn check_outputs(output: &Path, force: bool) -> Result<()> {
    if !force
        && ["transcript.json", "transcript.md", "transcript.srt"]
            .iter()
            .any(|name| fs::symlink_metadata(output.join(name)).is_ok())
    {
        return Err(format!(
            "transcript already exists in {}; pass --force to replace it",
            output.display()
        )
        .into());
    }
    Ok(())
}

fn diarize_system(
    job: &Job<'_>,
    source: &Path,
    temp: &Path,
    checkpoints: &Path,
    audio_key: &str,
) -> Result<Diarization> {
    let model_dir = models::diarization_directory(None)?;
    if !models::diarization_available(&model_dir) {
        return Err("model unavailable; run tapes models fetch diarization".into());
    }
    let model = model_dir.join(models::DIARIZATION_FILE).canonicalize()?;
    let mut hash = Sha256::new();
    hash.update(audio_key);
    hash.update(models::REVISION);
    hash.update(model.as_os_str().as_encoded_bytes());
    hash_file_stamp(&mut hash, &model)?;
    let key = format!("{:x}", hash.finalize());
    let cache = checkpoints.join("diarization.json");
    if let Ok(bytes) = fs::read(&cache)
        && let Ok(cached) = serde_json::from_slice::<DiarizationCheckpoint>(&bytes)
        && cached.key == key
    {
        return Ok(cached.result);
    }
    let wav = temp.join("diarization.wav");
    normalize_audio(job, source, &wav)?;
    let output = temp.join("diarization.json");
    let mut command = Command::new(job.worker);
    command
        .args(["diarization", "cpu"])
        .arg(model)
        .arg(&wav)
        .arg("--intervals")
        .stdout(File::create(&output)?);
    let threads = job.threads.map_or_else(
        || thread::available_parallelism().map_or(1, |n| n.get().min(4)),
        |threads| threads as usize,
    );
    command.env("RAYON_NUM_THREADS", threads.to_string());
    run_logged(
        job,
        &mut command,
        &output.with_extension("log"),
        "speaker detection",
        None,
    )?;
    let result: Diarization = serde_json::from_reader(File::open(output)?)?;
    if result.sample_rate_hz != 16_000
        || result.intervals.iter().any(|interval| {
            interval.end_sample <= interval.start_sample || interval.speaker_id >= 8
        })
    {
        return Err("invalid speaker intervals returned by the worker".into());
    }
    let cached = DiarizationCheckpoint { key, result };
    session::atomic_write(&cache, &serde_json::to_vec(&cached)?)?;
    Ok(cached.result)
}

fn attribute_words(
    segment: WorkerSegment,
    diarization: &Diarization,
) -> Vec<(f64, f64, String, String)> {
    let Some(spans) = word_spans(&segment) else {
        return vec![(
            segment.start_seconds,
            segment.end_seconds,
            "Remote (uncertain)".into(),
            segment.text,
        )];
    };
    let mut parts: Vec<(f64, f64, String, std::ops::Range<usize>)> = Vec::new();
    for (word, span) in spans {
        let middle = ((word.start_seconds + word.end_seconds)
            * 0.5
            * f64::from(diarization.sample_rate_hz)) as u64;
        let mut active = diarization
            .intervals
            .iter()
            .filter(|interval| interval.start_sample <= middle && middle < interval.end_sample);
        let speaker = match active.next() {
            Some(first) if active.all(|interval| interval.speaker_id == first.speaker_id) => {
                format!("Speaker {}", first.speaker_id + 1)
            }
            _ => "Remote (uncertain)".into(),
        };
        if let Some((_, end, previous, combined)) = parts.last_mut()
            && (*previous == speaker || combined.end == span.start)
        {
            *end = end.max(word.end_seconds);
            combined.end = span.end;
        } else {
            parts.push((word.start_seconds, word.end_seconds, speaker, span));
        }
    }
    parts
        .into_iter()
        .map(|(start, end, speaker, span)| (start, end, speaker, segment.text[span].to_owned()))
        .collect()
}

fn word_spans(segment: &WorkerSegment) -> Option<Vec<(&TimedWord, std::ops::Range<usize>)>> {
    // Parakeet can report a timestamp for punctuation attached to a word.
    // Map tokens back to the original text so speaker boundaries preserve spacing.
    let mut letters = segment
        .text
        .char_indices()
        .filter(|(_, c)| !c.is_whitespace())
        .peekable();
    let mut spans = Vec::new();
    for word in &segment.words {
        let mut token = word.text.chars().filter(|c| !c.is_whitespace()).peekable();
        if token.peek().is_none() {
            continue;
        }
        let start = letters.peek()?.0;
        let mut end = start;
        for expected in token {
            let (index, actual) = letters.next()?;
            if expected != actual {
                return None;
            }
            end = index + actual.len_utf8();
        }
        spans.push((word, start..end));
    }
    (letters.next().is_none() && !spans.is_empty()).then_some(spans)
}

pub fn export(job: Job<'_>, tracks: &[(&str, &'static str, &'static str, PathBuf)]) -> Result<()> {
    check_outputs(job.output, job.force)?;
    let temporary = tempfile::tempdir_in(job.output)?;
    let checkpoint_dir = job.output.join(".tapes-checkpoints");
    session::private_dirs(&checkpoint_dir)?;
    if !fs::symlink_metadata(&checkpoint_dir)?.file_type().is_dir() {
        return Err(format!(
            "checkpoint path is not a directory: {}",
            checkpoint_dir.display()
        )
        .into());
    }
    let mut trans = Transcript {
        schema_version: 1,
        session_id: job.session_id,
        time_unit: "ms",
        duration_ms: 0,
        backend: job.backend.name(),
        model: models::MODEL_NAME,
        model_revision: models::REVISION,
        diarization_model: None,
        segments: Vec::new(),
        warnings: job.warnings.clone(),
    };
    for (index, (label, track, speaker, path)) in tracks.iter().enumerate() {
        if let Some(view) = job.dashboard {
            view.audio_track(index, tracks.len(), label);
        }
        let checkpoint_path = checkpoint_dir.join(format!("{track}.json"));
        let key = checkpoint_key(&job, track, path)?;
        let (result, backend, fallback_reason) = if let Some(cached) =
            load_checkpoint(&checkpoint_path, &key, job.dashboard.is_some())?
        {
            if let Some(view) = job.dashboard {
                view.stage(format!("Reusing {label} ({})", cached.1), None);
            } else {
                eprintln!("Reusing completed transcription for {label}.");
            }
            cached
        } else {
            if job.dashboard.is_none() {
                eprintln!("Processing {label}…");
            }
            let (result, backend, fallback_reason) =
                transcribe_track(&job, label, path, temporary.path())?;
            save_checkpoint(
                &checkpoint_path,
                key.clone(),
                backend,
                fallback_reason.clone(),
                &result,
            )?;
            (result, backend.to_owned(), fallback_reason)
        };
        if let Some(reason) = fallback_reason {
            trans.warnings.push(format!(
                "{label}: Vulkan failed; transcription used CPU instead ({reason})"
            ));
        }
        let duration_ms = millis(result.audio_seconds);
        trans.duration_ms = trans.duration_ms.max(duration_ms);
        let diarization = if job.diarization && *track == "system" {
            if let Some(view) = job.dashboard {
                view.finishing_stage("Detecting remote speakers (CPU)");
            } else {
                eprintln!("Detecting remote speakers (CPU)…");
            }
            match diarize_system(&job, path, temporary.path(), &checkpoint_dir, &key) {
                Ok(result) => {
                    trans.diarization_model = Some(models::DIARIZATION_MODEL);
                    Some(result)
                }
                Err(error) if job.stop.load(Ordering::Acquire) => return Err(error),
                Err(error) => {
                    let warning = format!("Remote speakers share one label: {error}");
                    if let Some(view) = job.dashboard {
                        view.note(warning.clone());
                    } else {
                        eprintln!("tapes: {warning}");
                    }
                    trans.warnings.push(warning);
                    None
                }
            }
        } else {
            None
        };
        for item in result.segments {
            let parts = match &diarization {
                Some(voices) => attribute_words(item, voices),
                None => vec![(
                    item.start_seconds,
                    item.end_seconds,
                    (*speaker).into(),
                    item.text,
                )],
            };
            for (start, end, speaker, text) in parts {
                let start_ms = millis(start).min(duration_ms);
                let end_ms = millis(end).clamp(start_ms, duration_ms);
                trans.segments.push(Segment {
                    id: String::new(),
                    start_ms,
                    end_ms,
                    track,
                    speaker,
                    backend: backend.clone(),
                    text,
                });
            }
        }
    }
    trans
        .segments
        .sort_by_key(|item| (item.start_ms, item.end_ms, item.track));
    for (index, item) in trans.segments.iter_mut().enumerate() {
        item.id = format!("s{}", index + 1);
    }
    if job.stop.load(Ordering::Acquire) {
        return Err("processing cancelled".into());
    }
    if let Some(view) = job.dashboard {
        view.finishing_stage("Saving transcripts");
    }
    let outputs = [
        ("transcript.md", markdown(job.title, &trans).into_bytes()),
        ("transcript.srt", subtitles(&trans.segments).into_bytes()),
        ("transcript.json", serde_json::to_vec_pretty(&trans)?),
    ];
    let mut staged = Vec::new();
    for (name, contents) in outputs {
        let mut file = tempfile::NamedTempFile::new_in(job.output)?;
        file.write_all(&contents)?;
        file.as_file().sync_all()?;
        staged.push((job.output.join(name), file));
    }
    for (path, file) in staged {
        if job.force {
            file.persist(path)?;
        } else {
            file.persist_noclobber(path)?;
        }
    }
    File::open(job.output)?.sync_all()?;
    Ok(())
}

fn millis(seconds: f64) -> u64 {
    (seconds * 1000.0).round() as u64
}

fn stamp(time: u64) -> String {
    format!(
        "{:02}:{:02}:{:02}",
        time / 3_600_000,
        time / 60_000 % 60,
        time / 1000 % 60
    )
}

fn markdown_escape(text: &str) -> String {
    let mut escaped = String::new();
    for character in text.chars() {
        if character.is_control() {
            escaped.push(' ');
        } else {
            if "\\`*_{}[]<>()#+-.!|&>".contains(character) {
                escaped.push('\\');
            }
            escaped.push(character);
        }
    }
    escaped
}

fn markdown(title: &str, trans: &Transcript<'_>) -> String {
    let mut body = format!("# {}\n\n", markdown_escape(title));
    for warning in &trans.warnings {
        body.push_str(&format!("> {}\n\n", markdown_escape(warning)));
    }
    for item in &trans.segments {
        body.push_str(&format!(
            "**[{}] {}:** {}\n\n",
            stamp(item.start_ms),
            item.speaker,
            markdown_escape(&item.text)
        ));
    }
    body
}

fn subtitles(segments: &[Segment]) -> String {
    let mut points: Vec<_> = segments
        .iter()
        .filter(|item| item.start_ms < item.end_ms)
        .flat_map(|item| [item.start_ms, item.end_ms])
        .collect();
    points.sort_unstable();
    points.dedup();
    let mut output = String::new();
    let mut index = 0;
    for interval in points.windows(2) {
        let [start, end] = [interval[0], interval[1]];
        let mut active = segments
            .iter()
            .filter(|item| item.start_ms < end && item.end_ms > start)
            .peekable();
        if active.peek().is_none() {
            continue;
        }
        index += 1;
        output.push_str(&format!(
            "{index}\n{},{:03} --> {},{:03}\n",
            stamp(start),
            start % 1000,
            stamp(end),
            end % 1000
        ));
        for item in active {
            let text: String = item
                .text
                .chars()
                .map(|c| if c.is_control() { ' ' } else { c })
                .collect();
            let text = text
                .replace('&', "&amp;")
                .replace('<', "&lt;")
                .replace('>', "&gt;");
            output.push_str(&format!("{}: {text}\n", item.speaker));
        }
        output.push('\n');
    }
    output
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checkpoint_is_reused_only_for_matching_key() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("mic.json");
        let result = WorkerResult {
            audio_seconds: 4.5,
            open_drm_render_nodes: vec![PathBuf::from("/dev/dri/renderD128")],
            segments: vec![WorkerSegment {
                start_seconds: 0.25,
                end_seconds: 1.5,
                text: "A completed segment".into(),
                words: Vec::new(),
            }],
        };

        save_checkpoint(
            &path,
            "input-a".into(),
            "cpu",
            Some("Vulkan initialization failed".into()),
            &result,
        )
        .unwrap();
        let (cached, backend, fallback) =
            load_checkpoint(&path, "input-a", false).unwrap().unwrap();
        assert_eq!(cached.audio_seconds, 4.5);
        assert_eq!(cached.segments[0].text, "A completed segment");
        assert_eq!(backend, "cpu");
        assert_eq!(fallback.as_deref(), Some("Vulkan initialization failed"));
        assert!(load_checkpoint(&path, "input-b", false).unwrap().is_none());
    }
}
