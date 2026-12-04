use std::{
    env,
    ffi::CString,
    fs,
    io::{self, IsTerminal, Stderr},
    mem::MaybeUninit,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use crossterm::{
    cursor::MoveTo,
    event::{self, Event, KeyCode, KeyEventKind, KeyModifiers},
    execute,
    terminal::{self, Clear, ClearType, EnterAlternateScreen, LeaveAlternateScreen},
};
use ratatui::{
    Frame, Terminal,
    backend::CrosstermBackend,
    layout::{Constraint, Layout},
    style::{Color, Style},
    text::Line,
    widgets::{Block, BorderType, Borders, Gauge, Paragraph, Wrap},
};
use serde::Deserialize;

use crate::telemetry::{self, Sample};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    Recording,
    Finalizing,
    Processing,
}

#[derive(Clone, Default)]
struct Track {
    device: String,
    sample_rate: Option<u32>,
    peak: Option<f32>,
    dropped_frames: u64,
    invalid_blocks: u64,
    ready: bool,
}

#[derive(Clone)]
struct View {
    phase: Phase,
    tracks: [Track; 2],
    stage: String,
    note: String,
    worker: Option<u32>,
    progress: Option<(PathBuf, Instant)>,
    audio_tracks: Option<(usize, usize, String)>,
}

#[derive(Deserialize)]
struct Progress {
    version: u32,
    total_samples: u64,
    completed_samples: u64,
}

pub struct Dashboard {
    view: Arc<Mutex<View>>,
    save_only: Arc<AtomicBool>,
    done: Arc<AtomicBool>,
    thread: Option<JoinHandle<io::Result<()>>>,
}

impl Dashboard {
    pub fn start(
        disabled: bool,
        title: &str,
        output: &Path,
        phase: Phase,
        record_only: bool,
        mic_only: bool,
        stop: Arc<AtomicBool>,
    ) -> Option<Self> {
        if disabled
            || !io::stdin().is_terminal()
            || !io::stdout().is_terminal()
            || !io::stderr().is_terminal()
            || env::var_os("TERM").is_some_and(|term| term == "dumb")
        {
            return None;
        }
        let screen = match Screen::open() {
            Ok(screen) => screen,
            Err(error) => {
                eprintln!("tapes: terminal dashboard unavailable ({error})");
                return None;
            }
        };
        let view = Arc::new(Mutex::new(View {
            phase,
            tracks: Default::default(),
            stage: String::new(),
            note: String::new(),
            worker: None,
            progress: None,
            audio_tracks: None,
        }));
        let save_only = Arc::new(AtomicBool::new(record_only));
        let done = Arc::new(AtomicBool::new(false));
        let mut renderer = Renderer {
            title: title.into(),
            disk_path: CString::new(output.as_os_str().as_encoded_bytes()).ok(),
            mic_only,
            color: env::var_os("NO_COLOR").is_none(),
            unicode: ["LC_ALL", "LC_CTYPE", "LANG"]
                .into_iter()
                .find_map(|name| env::var(name).ok().filter(|value| !value.is_empty()))
                .is_some_and(|locale| {
                    let locale = locale.to_ascii_lowercase();
                    locale.contains("utf-8") || locale.contains("utf8")
                }),
            started: Instant::now(),
            hardware: Hardware::default(),
            last_sample: None,
        };
        let thread = thread::spawn({
            let view = view.clone();
            let save_only = save_only.clone();
            let done = done.clone();
            move || {
                let mut screen = screen;
                let interval = Duration::from_millis(200);
                while !done.load(Ordering::Acquire) {
                    let frame_started = Instant::now();
                    let snapshot = view.lock().unwrap().clone();
                    renderer.sample(&snapshot);
                    screen
                        .0
                        .draw(|frame| renderer.draw(frame, &snapshot, record_only))?;
                    while let Some(remaining) = interval.checked_sub(frame_started.elapsed()) {
                        if !event::poll(remaining)? {
                            break;
                        }
                        if let Event::Key(key) = event::read()?
                            && key.kind == KeyEventKind::Press
                        {
                            let phase = view.lock().unwrap();
                            let interrupt = key.code == KeyCode::Char('c')
                                && key.modifiers.contains(KeyModifiers::CONTROL);
                            match phase.phase {
                                Phase::Recording if key.code == KeyCode::Char('r') => {
                                    save_only.store(true, Ordering::Release);
                                    stop.store(true, Ordering::Release);
                                }
                                Phase::Recording
                                    if interrupt
                                        || matches!(key.code, KeyCode::Char('s' | 'q')) =>
                                {
                                    stop.store(true, Ordering::Release);
                                }
                                Phase::Processing
                                    if interrupt || key.code == KeyCode::Char('q') =>
                                {
                                    stop.store(true, Ordering::Release);
                                }
                                _ => {}
                            }
                        }
                    }
                }
                Ok(())
            }
        });
        Some(Self {
            view,
            save_only,
            done,
            thread: Some(thread),
        })
    }

    pub fn capture_monitor(&self) -> spike_audio::CaptureMonitor {
        let view = self.view.clone();
        Arc::new(move |sample| {
            if let Ok(mut view) = view.try_lock() {
                let track = &mut view.tracks[usize::from(sample.name == "system")];
                if track.device != sample.device {
                    track.device = sample.device.into();
                }
                track.sample_rate = sample.sample_rate;
                track.peak = sample.peak;
                track.dropped_frames = sample.dropped_frames;
                track.invalid_blocks = sample.invalid_blocks;
                track.ready = sample.ready;
            }
        })
    }

    pub fn save_only(&self) -> bool {
        self.save_only.load(Ordering::Acquire)
    }

    pub fn phase(&self, phase: Phase) {
        let mut view = self.view.lock().unwrap();
        view.phase = phase;
        view.progress = None;
    }

    pub fn stage(&self, text: String, progress: Option<PathBuf>) {
        let mut view = self.view.lock().unwrap();
        view.stage = text;
        view.progress = progress.map(|path| (path, Instant::now()));
    }

    pub fn audio_track(&self, index: usize, total: usize, label: &str) {
        let mut view = self.view.lock().unwrap();
        view.stage = format!("Checking {label}");
        view.progress = None;
        view.note.clear();
        view.audio_tracks = Some((index, total, label.to_owned()));
    }

    pub fn finishing_stage(&self, text: &str) {
        let mut view = self.view.lock().unwrap();
        view.stage = text.to_owned();
        view.progress = None;
        view.audio_tracks = None;
    }

    pub fn note(&self, message: String) {
        self.view.lock().unwrap().note = message;
    }

    pub fn worker(&self, pid: Option<u32>) {
        self.view.lock().unwrap().worker = pid;
    }
}

impl Drop for Dashboard {
    fn drop(&mut self) {
        self.done.store(true, Ordering::Release);
        if let Some(thread) = self.thread.take() {
            match thread.join() {
                Ok(Err(error)) => eprintln!("tapes: terminal dashboard stopped ({error})"),
                Err(_) => eprintln!("tapes: terminal dashboard stopped unexpectedly"),
                Ok(Ok(())) => {}
            }
        }
    }
}

struct Screen(Terminal<CrosstermBackend<Stderr>>);

impl Screen {
    fn open() -> io::Result<Self> {
        let terminal = Terminal::new(CrosstermBackend::new(io::stderr()))?;
        terminal::enable_raw_mode()?;
        let mut screen = Self(terminal);
        execute!(
            screen.0.backend_mut(),
            EnterAlternateScreen,
            Clear(ClearType::All),
            MoveTo(0, 0)
        )?;
        Ok(screen)
    }
}

impl Drop for Screen {
    fn drop(&mut self) {
        let _ = self.0.show_cursor();
        let _ = execute!(self.0.backend_mut(), LeaveAlternateScreen);
        let _ = terminal::disable_raw_mode();
    }
}

#[derive(Default)]
struct Hardware {
    previous: Option<(Sample, Option<(u32, Sample)>)>,
    cpu: String,
    ram: String,
    gpu: String,
    disk: String,
}

impl Hardware {
    fn sample(&mut self, pid: Option<u32>, disk: Option<&CString>) {
        let own_path = PathBuf::from("/proc/self");
        let worker_path = pid.map(|pid| PathBuf::from(format!("/proc/{pid}")));
        let worker = pid.zip(
            worker_path
                .as_deref()
                .and_then(|path| telemetry::sample(path).ok()),
        );
        let current = telemetry::sample(&own_path).ok();
        let mut system_cpu = None;
        let mut app_cpu = None;
        if let Some((before, old_worker)) = &self.previous
            && let Some(after) = &current
            && let Some(total) = after.system.total.checked_sub(before.system.total)
        {
            let idle = after.system.idle.checked_sub(before.system.idle);
            system_cpu = telemetry::percent(idle.and_then(|idle| total.checked_sub(idle)), total);
            let delta = |old: &Sample, new: &Sample| {
                old.process
                    .zip(new.process)
                    .filter(|(old, new)| old.start == new.start)
                    .and_then(|(old, new)| new.ticks.checked_sub(old.ticks))
            };
            let worker_delta = match (&worker, old_worker) {
                (Some((pid, sample)), Some((old_pid, old))) if pid == old_pid => delta(old, sample),
                (None, None) if worker_path.is_none() => Some(0),
                _ => None,
            };
            app_cpu = telemetry::percent(
                delta(before, after)
                    .zip(worker_delta)
                    .and_then(|(a, b)| a.checked_add(b)),
                total,
            );
        }
        let percentage = |value: Option<f64>| value.map_or("N/A".into(), |n| format!("{n:.1}%"));
        self.cpu = format!(
            "CPU    System {}   Tapes {}",
            percentage(system_cpu),
            percentage(app_cpu)
        );
        let memory = fs::read_to_string("/proc/meminfo").unwrap_or_default();
        let used = telemetry::kib(&memory, "MemTotal")
            .zip(telemetry::kib(&memory, "MemAvailable"))
            .map(|(total, free)| {
                format!(
                    "{:.1}/{:.1} GiB",
                    total.saturating_sub(free) as f64 / 1048576.0,
                    total as f64 / 1048576.0
                )
            });
        let rss =
            |path: &Path| telemetry::kib(&fs::read_to_string(path.join("status")).ok()?, "VmRSS");
        let app_rss = rss(&own_path).and_then(|own| {
            worker_path
                .as_deref()
                .map_or(Some(own), |path| own.checked_add(rss(path)?))
        });
        self.ram = format!(
            "RAM    System {}   Tapes RSS {}",
            used.as_deref().unwrap_or("N/A"),
            app_rss.map_or("N/A".into(), |n| format!("{:.0} MiB", n as f64 / 1024.0))
        );
        let mut adapters = telemetry::gpus();
        let render_nodes = worker_path
            .as_ref()
            .and_then(|path| fs::read_dir(path.join("fd")).ok())
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|fd| fs::read_link(fd.path()).ok())
            .filter(|path| path.parent() == Some(Path::new("/dev/dri")))
            .collect::<Vec<_>>();
        if worker_path.is_some() {
            adapters.retain(|adapter| {
                render_nodes.iter().any(|path| {
                    path.file_name()
                        .is_some_and(|name| name == adapter.render_node.as_str())
                })
            });
        }
        self.gpu = "GPU    N/A".into();
        if let [adapter] = adapters.as_slice() {
            let busy = adapter
                .amd_global_busy_percent
                .map_or("N/A".into(), |n| format!("{n}%"));
            let process = self.previous.as_ref().and_then(|(_, previous)| {
                let ((pid, current), (previous_pid, previous)) =
                    worker.as_ref().zip(previous.as_ref())?;
                if pid != previous_pid {
                    return None;
                }
                let interval = current.at.duration_since(previous.at).as_secs_f64();
                let device = adapter.pci_device.as_ref()?;
                current
                    .engines
                    .iter()
                    .filter_map(|(key, value)| {
                        (&key.0 == device && key.2 == "gfx")
                            .then(|| value.checked_sub(*previous.engines.get(key)?))
                            .flatten()
                    })
                    .max()
                    .map(|delta| percentage(Some(delta as f64 / (interval * 1.0e7))))
            });
            self.gpu = format!(
                "GPU    {}   Device busy {busy}   Worker gfx {}",
                adapter.render_node,
                process.as_deref().unwrap_or("N/A")
            );
        }
        self.previous = current.map(|sample| (sample, worker));
        self.disk = disk.and_then(disk_free).map_or("N/A".into(), |bytes| {
            format!("{:.1} GiB free", bytes as f64 / 1073741824.0)
        });
    }
}

fn disk_free(path: &CString) -> Option<u64> {
    let mut buffer = MaybeUninit::<libc::statvfs>::uninit();
    // statvfs initializes the output structure on success.
    if unsafe { libc::statvfs(path.as_ptr(), buffer.as_mut_ptr()) } != 0 {
        return None;
    }
    let stats = unsafe { buffer.assume_init() };
    stats.f_bavail.checked_mul(stats.f_frsize)
}

struct Renderer {
    title: String,
    disk_path: Option<CString>,
    mic_only: bool,
    color: bool,
    unicode: bool,
    started: Instant,
    hardware: Hardware,
    last_sample: Option<Instant>,
}

impl Renderer {
    fn sample(&mut self, view: &View) {
        if self
            .last_sample
            .is_none_or(|last| last.elapsed() >= Duration::from_secs(1))
        {
            self.hardware.sample(view.worker, self.disk_path.as_ref());
            self.last_sample = Some(Instant::now());
        }
    }

    fn draw(&self, frame: &mut Frame<'_>, view: &View, record_only: bool) {
        let area = frame.area();
        let accent = |color| {
            if self.color {
                Style::default().fg(color)
            } else {
                Style::default()
            }
        };
        let panel = |title| {
            let block = Block::default()
                .title(title)
                .borders(Borders::ALL)
                .border_type(BorderType::Rounded)
                .border_style(accent(Color::Cyan));
            if self.unicode {
                block
            } else {
                block.border_set(ratatui::symbols::border::Set {
                    top_left: "+",
                    top_right: "+",
                    bottom_left: "+",
                    bottom_right: "+",
                    vertical_left: "|",
                    vertical_right: "|",
                    horizontal_top: "-",
                    horizontal_bottom: "-",
                })
            }
        };
        let elapsed = clock(self.started.elapsed().as_secs());
        let (heading, footer) = match view.phase {
            Phase::Recording if record_only => ("REC", "S / Q / Ctrl+C  Save recording"),
            Phase::Recording => (
                "REC",
                "S / Q / Ctrl+C  Stop and transcribe    R  Save audio only",
            ),
            Phase::Finalizing => ("SAVING", "Writing WAV tracks"),
            Phase::Processing => ("TRANSCRIBING", "Q / Ctrl+C  Cancel transcription"),
        };
        let show_hardware = area.height >= 20;
        let [header, body, hardware, keys] = Layout::vertical([
            Constraint::Length(3),
            Constraint::Min(1),
            Constraint::Length(if show_hardware { 6 } else { 0 }),
            Constraint::Length(1),
        ])
        .areas(area);
        frame.render_widget(
            Paragraph::new(format!("{heading}  {elapsed}   {}", self.title))
                .block(panel(" Tapes "))
                .style(accent(if view.phase == Phase::Recording {
                    Color::LightRed
                } else {
                    Color::LightCyan
                })),
            header,
        );
        if view.phase == Phase::Processing {
            let block = panel(" Transcription ");
            let inner = block.inner(body);
            frame.render_widget(block, body);
            let [details, bar, note] = Layout::vertical([
                Constraint::Length(2),
                Constraint::Length(1),
                Constraint::Min(0),
            ])
            .areas(inner);
            frame.render_widget(
                Paragraph::new(vec![
                    Line::from(view.stage.as_str()),
                    Line::from(view.audio_tracks.as_ref().map_or_else(
                        String::new,
                        |(index, total, label)| {
                            format!("Audio track {}/{total} · {label}", index + 1)
                        },
                    )),
                ]),
                details,
            );
            if let Some((index, total, _)) = view.audio_tracks.as_ref() {
                let progress = view
                    .progress
                    .as_ref()
                    .and_then(|(path, started)| {
                        let progress: Progress =
                            serde_json::from_slice(&fs::read(path).ok()?).ok()?;
                        (progress.version == 1
                            && progress.total_samples > 0
                            && progress.completed_samples <= progress.total_samples)
                            .then(|| {
                                let ratio = progress.completed_samples as f64
                                    / progress.total_samples as f64;
                                let eta = (ratio < 1.0 && progress.completed_samples >= 960_000)
                                    .then(|| {
                                        clock(
                                            (started.elapsed().as_secs_f64() * (1.0 - ratio)
                                                / ratio)
                                                as u64,
                                        )
                                    });
                                (ratio, eta)
                            })
                    })
                    .unwrap_or((0.0, None));
                let (track_ratio, eta) = progress;
                let ratio = (*index as f64 + track_ratio) / *total as f64;
                let percent = format!("Audio {:.0}%", ratio * 100.0);
                let label = eta.map_or_else(
                    || percent.clone(),
                    |eta| format!("{percent}  Track ETA ~{eta}"),
                );
                if self.unicode {
                    frame.render_widget(
                        Gauge::default()
                            .ratio(ratio)
                            .label(label)
                            .gauge_style(accent(Color::LightCyan))
                            .use_unicode(true),
                        bar,
                    );
                } else {
                    let filled = (ratio * 20.0).round() as usize;
                    frame.render_widget(
                        Paragraph::new(format!(
                            "[{}{}]  {label}",
                            "#".repeat(filled),
                            "-".repeat(20 - filled)
                        )),
                        bar,
                    );
                }
            }
            frame.render_widget(
                Paragraph::new(view.note.as_str()).wrap(Wrap { trim: true }),
                note,
            );
        } else {
            let mut audio = Vec::new();
            for (name, track) in ["Microphone", "System"]
                .into_iter()
                .zip(&view.tracks)
                .take(if self.mic_only { 1 } else { 2 })
            {
                let device = if track.device.is_empty() {
                    "Waiting for PipeWire"
                } else {
                    &track.device
                };
                let rate = track
                    .sample_rate
                    .map_or(String::new(), |hz| format!("  {hz} Hz"));
                audio.push(Line::from(format!("{name:<10}  {device}{rate}")));
                let meter = track.peak.map_or("N/A".into(), |peak| {
                    let db = 20.0 * peak.log10();
                    let filled = ((db.clamp(-60.0, 0.0) + 60.0) / 60.0 * 20.0).round() as usize;
                    let label = if peak == 0.0 {
                        "silent".into()
                    } else {
                        format!("{db:.0} dBFS")
                    };
                    let (on, off) = if self.unicode {
                        ("━", "─")
                    } else {
                        ("#", "-")
                    };
                    format!("{}{}  {label}", on.repeat(filled), off.repeat(20 - filled))
                });
                let health = if !track.ready {
                    "Connecting"
                } else if track.invalid_blocks > 0 || track.dropped_frames > 0 {
                    "Degraded"
                } else if track.peak.is_some_and(|peak| peak >= 1.0) {
                    "Clipping"
                } else {
                    "OK"
                };
                audio.push(Line::styled(
                    format!("  {meter}   {health}   Drops: {}", track.dropped_frames),
                    accent(if health == "Degraded" || health == "Clipping" {
                        Color::LightRed
                    } else {
                        Color::LightGreen
                    }),
                ));
            }
            if !self.mic_only {
                audio.push(Line::from(
                    "The system track captures all audio sent to the selected output.",
                ));
            }
            frame.render_widget(Paragraph::new(audio).block(panel(" Audio capture ")), body);
        }
        if show_hardware {
            let lines = vec![
                Line::from(self.hardware.cpu.as_str()),
                Line::from(self.hardware.ram.as_str()),
                Line::from(self.hardware.gpu.as_str()),
                Line::from(format!("Disk   {}", self.hardware.disk)),
            ];
            frame.render_widget(Paragraph::new(lines).block(panel(" Hardware ")), hardware);
        }
        frame.render_widget(Paragraph::new(footer).style(accent(Color::LightCyan)), keys);
    }
}

fn clock(seconds: u64) -> String {
    format!(
        "{:02}:{:02}:{:02}",
        seconds / 3600,
        seconds / 60 % 60,
        seconds % 60
    )
}
