use clap::{Parser, ValueEnum};
use parakeet_rs::{
    ExecutionConfig, ExecutionProvider, ParakeetTDT, TimestampMode, Transcriber,
    TranscriptionResult,
    sortformer::{DiarizationConfig, Sortformer, SpeakerSegment, StreamingProfile},
};
use serde_json::{Value, json};
use std::{
    env,
    error::Error,
    fs,
    path::{Path, PathBuf},
    time::Instant,
};

const SAMPLE_RATE: u32 = 16_000;
type Result<T> = std::result::Result<T, Box<dyn Error>>;

#[derive(Clone, Copy, ValueEnum)]
enum Backend {
    Cpu,
    Vulkan,
}

#[derive(Clone, Copy, ValueEnum)]
enum Stage {
    Asr,
    Diarization,
}

#[derive(Parser)]
#[command(about = "Measure local Parakeet ASR or Sortformer on a 16 kHz mono WAV")]
struct Args {
    #[arg(value_enum)]
    stage: Stage,
    #[arg(value_enum)]
    backend: Backend,
    model: PathBuf,
    audio: PathBuf,
    #[arg(long, default_value_t = 3, value_parser = clap::value_parser!(u32).range(1..))]
    runs: u32,
    /// Process consecutive 30-second windows with one loaded ASR model.
    #[arg(long, conflicts_with = "runs")]
    windowed: bool,
    /// Run speaker diarization once and emit the intervals as JSON.
    #[arg(long, conflicts_with_all = ["runs", "windowed"])]
    intervals: bool,
}

fn read_audio(path: &Path) -> Result<Vec<f32>> {
    let mut wav = hound::WavReader::open(path)?;
    let audio = read_samples(&mut wav, usize::MAX)?;
    if audio.is_empty() {
        return Err("expected nonempty audio".into());
    }
    Ok(audio)
}

fn read_samples<R: std::io::Read>(wav: &mut hound::WavReader<R>, count: usize) -> Result<Vec<f32>> {
    let spec = wav.spec();
    if spec.channels != 1 || spec.sample_rate != SAMPLE_RATE {
        return Err("expected a mono WAV at 16 kHz".into());
    }
    let samples = match (spec.sample_format, spec.bits_per_sample) {
        (hound::SampleFormat::Int, 16) => wav
            .samples::<i16>()
            .take(count)
            .map(|sample| sample.map(|value| f32::from(value) / 32_768.0))
            .collect::<std::result::Result<Vec<_>, _>>()?,
        (hound::SampleFormat::Float, 32) => wav
            .samples::<f32>()
            .take(count)
            .collect::<std::result::Result<Vec<_>, _>>()?,
        _ => return Err("expected 16-bit PCM or 32-bit float samples".into()),
    };
    if samples.iter().any(|sample| !sample.is_finite()) {
        return Err("expected finite audio samples".into());
    }
    Ok(samples)
}

fn transcribe_windows(args: &Args, backend: &str, provider: ExecutionProvider) -> Result<()> {
    if !matches!(args.stage, Stage::Asr) {
        return Err("windowed processing is only available for ASR".into());
    }
    let mut wav = hound::WavReader::open(&args.audio)?;
    let total_samples = u64::from(wav.duration());
    let total_windows = (total_samples as usize).div_ceil(SAMPLE_RATE as usize * 30);
    let progress = env::var_os("TAPES_WORKER_PROGRESS_FILE").map(PathBuf::from);
    let mut samples = read_samples(&mut wav, SAMPLE_RATE as usize * 30)?;
    if samples.is_empty() {
        return Err("expected nonempty audio".into());
    }
    report_progress(progress.as_deref(), total_samples, 0);
    let config = ExecutionConfig::new().with_execution_provider(provider);
    let mut model = ParakeetTDT::from_pretrained(&args.model, Some(config))?;
    let mut segments = Vec::new();
    let mut offset = 0.0;
    let mut completed_windows = 0;
    let mut completed_samples = 0;
    while !samples.is_empty() {
        completed_windows += 1;
        completed_samples += samples.len() as u64;
        let duration = samples.len() as f64 / f64::from(SAMPLE_RATE);
        if samples.iter().any(|sample| sample.abs() > 0.0001) {
            let output =
                model.transcribe_samples(samples, SAMPLE_RATE, 1, Some(TimestampMode::Words))?;
            let text = output.text.trim();
            if !text.is_empty() {
                let begin = output
                    .tokens
                    .first()
                    .map_or(0.0, |token| f64::from(token.start))
                    .clamp(0.0, duration);
                let end = output
                    .tokens
                    .last()
                    .map_or(duration, |token| f64::from(token.end))
                    .clamp(begin, duration);
                let words: Vec<_> = output.tokens.iter().map(|word| {
                    let start = f64::from(word.start).clamp(0.0, duration);
                    let end = f64::from(word.end).clamp(start, duration);
                    json!({"start_seconds": offset + start, "end_seconds": offset + end, "text": word.text})
                }).collect();
                segments.push(json!({"start_seconds": offset + begin, "end_seconds": offset + end, "text": text, "words": words}));
            }
        }
        offset += duration;
        report_progress(progress.as_deref(), total_samples, completed_samples);
        eprintln!(
            "Inference progress: {completed_windows}/{total_windows} windows ({:.0}%)",
            completed_windows as f64 / total_windows as f64 * 100.0
        );
        samples = read_samples(&mut wav, SAMPLE_RATE as usize * 30)?;
    }
    println!(
        "{}",
        serde_json::to_string(
            &json!({"requested_backend": backend, "audio_seconds": offset, "open_drm_render_nodes": open_render_nodes(), "segments": segments})
        )?
    );
    Ok(())
}

fn report_progress(path: Option<&Path>, total_samples: u64, completed_samples: u64) {
    let Some(path) = path else { return };
    let temporary = path.with_extension("tmp");
    let progress = json!({
        "version": 1,
        "total_samples": total_samples,
        "completed_samples": completed_samples,
    });
    if let Err(error) =
        fs::write(&temporary, progress.to_string()).and_then(|_| fs::rename(&temporary, path))
    {
        eprintln!("Could not report inference progress ({error})");
    }
}

enum Engine {
    Asr(Box<ParakeetTDT>),
    Diarization(Box<Sortformer>),
}

enum Output {
    Asr(TranscriptionResult),
    Diarization(Vec<SpeakerSegment>),
}

impl Engine {
    fn run(&mut self, audio: Vec<f32>) -> Result<Output> {
        match self {
            Self::Asr(model) => Ok(Output::Asr(model.transcribe_samples(
                audio,
                SAMPLE_RATE,
                1,
                Some(TimestampMode::Words),
            )?)),
            Self::Diarization(model) => {
                Ok(Output::Diarization(model.diarize(audio, SAMPLE_RATE, 1)?))
            }
        }
    }
}

impl Output {
    fn into_json(self) -> Value {
        match self {
            Self::Asr(result) => {
                let words: Vec<_> = result.tokens.into_iter().map(|word| {
                    json!({"text": word.text, "start_seconds": word.start, "end_seconds": word.end})
                }).collect();
                json!({"text": result.text, "words": words})
            }
            Self::Diarization(intervals) => {
                let intervals: Vec<_> = intervals
                    .into_iter()
                    .map(|interval| {
                        json!({"speaker_id": interval.speaker_id, "start_sample": interval.start,
                        "end_sample": interval.end})
                    })
                    .collect();
                json!({"sample_rate_hz": SAMPLE_RATE, "intervals": intervals})
            }
        }
    }
}

fn open_render_nodes() -> Vec<PathBuf> {
    let mut nodes: Vec<_> = fs::read_dir("/proc/self/fd")
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| fs::read_link(entry.path()).ok())
        .filter(|target| {
            target.parent() == Some(Path::new("/dev/dri"))
                && target
                    .file_name()
                    .is_some_and(|name| name.to_string_lossy().starts_with("renderD"))
        })
        .collect();
    nodes.sort();
    nodes.dedup();
    nodes
}

fn main() -> Result<()> {
    let args = Args::parse();
    let (backend, provider) = match args.backend {
        Backend::Cpu => ("cpu", ExecutionProvider::BurnCpu),
        #[cfg(feature = "vulkan")]
        Backend::Vulkan => ("vulkan", ExecutionProvider::BurnWgpu),
        #[cfg(not(feature = "vulkan"))]
        Backend::Vulkan => return Err("this spike was built without the vulkan feature".into()),
    };
    if args.windowed {
        return transcribe_windows(&args, backend, provider);
    }
    if args.intervals && !matches!(args.stage, Stage::Diarization) {
        return Err("--intervals requires the diarization stage".into());
    }
    let audio = read_audio(&args.audio)?;
    let duration = audio.len() as f64 / f64::from(SAMPLE_RATE);
    let config = ExecutionConfig::new().with_execution_provider(provider);
    let started = Instant::now();
    let mut engine = match args.stage {
        Stage::Asr => Engine::Asr(Box::new(ParakeetTDT::from_pretrained(
            &args.model,
            Some(config),
        )?)),
        Stage::Diarization => {
            let mut diarizer =
                Sortformer::with_config(&args.model, Some(config), DiarizationConfig::default())?;
            diarizer.set_profile(StreamingProfile::offline())?;
            Engine::Diarization(Box::new(diarizer))
        }
    };
    if args.intervals {
        println!(
            "{}",
            serde_json::to_string(&engine.run(audio)?.into_json())?
        );
        return Ok(());
    }
    let load_seconds = started.elapsed().as_secs_f64();
    let started = Instant::now();
    let mut output = engine.run(audio.clone())?;
    let warmup_seconds = started.elapsed().as_secs_f64();
    let mut measurements = Vec::new();
    for _ in 0..args.runs {
        let samples = audio.clone();
        let started = Instant::now();
        output = engine.run(samples)?;
        measurements.push(started.elapsed().as_secs_f64());
    }
    let mut ordered = measurements.clone();
    ordered.sort_by(f64::total_cmp);
    let median = (ordered[(ordered.len() - 1) / 2] + ordered[ordered.len() / 2]) / 2.0;
    let mean = measurements.iter().sum::<f64>() / f64::from(args.runs);
    let variance = measurements
        .iter()
        .map(|value| (value - mean).powi(2))
        .sum::<f64>()
        / f64::from(args.runs);
    let peak_rss_kib = fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|status| {
            status.lines().find_map(|line| {
                line.strip_prefix("VmHWM:")?
                    .split_whitespace()
                    .next()?
                    .parse::<u64>()
                    .ok()
            })
        });
    println!(
        "{}",
        serde_json::to_string_pretty(&json!({
            "stage": match args.stage { Stage::Asr => "asr", Stage::Diarization => "diarization" },
            "requested_backend": backend, "open_drm_render_nodes": open_render_nodes(),
            "engine": "parakeet-rs 0.4.4 / Burn", "model_path": args.model, "audio_path": args.audio,
            "audio_seconds": duration, "load_seconds": load_seconds, "first_run_seconds": warmup_seconds,
            "run_seconds": measurements, "median_seconds": median, "variance_seconds_squared": variance,
            "rtf": median / duration, "peak_rss_kib": peak_rss_kib, "result": output.into_json(),
        }))?
    );
    Ok(())
}
