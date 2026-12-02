use clap::ValueEnum;
use serde::{Deserialize, Serialize};
use std::{
    env, fs,
    fs::File,
    io::Write,
    os::unix::process::CommandExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::atomic::{AtomicBool, Ordering},
    thread,
    time::{Duration, Instant},
};

use crate::{Result, models};

#[derive(Clone, Copy, ValueEnum)]
pub enum Backend {
    Auto,
    Cpu,
    Vulkan,
}

impl Backend {
    pub fn engine(self) -> &'static str {
        match self {
            Self::Auto | Self::Cpu => "cpu",
            Self::Vulkan => "vulkan",
        }
    }
}

#[derive(Deserialize)]
struct WorkerResult {
    audio_seconds: f64,
    open_drm_render_nodes: Vec<PathBuf>,
    segments: Vec<WorkerSegment>,
}

#[derive(Deserialize)]
struct WorkerSegment {
    start_seconds: f64,
    end_seconds: f64,
    text: String,
}

#[derive(Serialize)]
struct Segment {
    id: String,
    start_ms: u64,
    end_ms: u64,
    track: &'static str,
    speaker: &'static str,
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

fn run_child(
    command: &mut Command,
    stop: &AtomicBool,
    name: &str,
    deadline: Option<Duration>,
) -> Result<()> {
    if stop.load(Ordering::Acquire) {
        return Err("processing cancelled".into());
    }
    let mut child = command
        .process_group(0)
        .spawn()
        .map_err(|error| format!("cannot start {name}: {error}"))?;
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

fn transcribe_track(job: &Job<'_>, source: &Path, temp: &Path) -> Result<WorkerResult> {
    let wav = temp.join("audio.wav");
    let output = temp.join("worker.json");
    if !fs::metadata(source)?.is_file() {
        return Err("audio input must be a regular file".into());
    }
    run_child(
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
            .arg(&wav)
            .stdout(Stdio::null()),
        job.stop,
        "FFmpeg",
        None,
    )?;
    let backend = job.backend.engine();
    eprintln!("Transcribing {} ({backend})…", source.display());
    let mut command = Command::new(job.worker);
    command
        .args(["asr", backend])
        .arg(job.model)
        .arg(&wav)
        .arg("--windowed")
        .stdout(File::create(&output)?);
    if let Some(threads) = job.threads {
        command.env("RAYON_NUM_THREADS", threads.to_string());
    } else if env::var_os("RAYON_NUM_THREADS").is_none() {
        let threads = thread::available_parallelism().map_or(1, |count| count.get().min(4));
        command.env("RAYON_NUM_THREADS", threads.to_string());
    }
    let deadline = if backend == "vulkan" {
        if env::var_os("CUBECL_WGPU_DEFAULT_DEVICE").is_none() {
            command.env("CUBECL_WGPU_DEFAULT_DEVICE", "IntegratedGpu(0)");
        }
        let radeon = "/usr/share/vulkan/icd.d/radeon_icd.x86_64.json";
        if env::var_os("VK_DRIVER_FILES").is_none()
            && Path::new(radeon).is_file()
            && radeon_present()
        {
            command.env("VK_DRIVER_FILES", radeon);
        }
        let measured_seconds = fs::metadata(&wav)?.len() / 32_000;
        Some(Duration::from_secs(120 + 2 * measured_seconds))
    } else {
        None
    };
    run_child(&mut command, job.stop, "inference worker", deadline)?;
    let result: WorkerResult = serde_json::from_reader(File::open(output)?)?;
    if backend == "vulkan" && result.open_drm_render_nodes.is_empty() {
        return Err("the worker did not report a hardware render node; try --backend cpu".into());
    }
    Ok(result)
}

fn radeon_present() -> bool {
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

pub fn export(job: Job<'_>, tracks: &[(&str, &'static str, &'static str, PathBuf)]) -> Result<()> {
    check_outputs(job.output, job.force)?;
    let temporary = tempfile::tempdir_in(job.output)?;
    let mut trans = Transcript {
        schema_version: 1,
        session_id: job.session_id,
        time_unit: "ms",
        duration_ms: 0,
        backend: job.backend.engine(),
        model: models::MODEL_NAME,
        model_revision: models::REVISION,
        segments: Vec::new(),
        warnings: job.warnings.clone(),
    };
    for (label, track, speaker, path) in tracks {
        eprintln!("Processing {label}…");
        let result = transcribe_track(&job, path, temporary.path())?;
        let duration_ms = millis(result.audio_seconds);
        trans.duration_ms = trans.duration_ms.max(duration_ms);
        for item in result.segments {
            let start_ms = millis(item.start_seconds).min(duration_ms);
            let end_ms = millis(item.end_seconds).clamp(start_ms, duration_ms);
            trans.segments.push(Segment {
                id: String::new(),
                start_ms,
                end_ms,
                track,
                speaker,
                text: item.text,
            });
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
