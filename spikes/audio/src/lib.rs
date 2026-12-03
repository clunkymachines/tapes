use pipewire as pw;
use pw::properties::properties;
use pw::spa::{
    param::{
        ParamType,
        audio::{AudioFormat, AudioInfoRaw},
    },
    pod::{Object, Pod, Value, serialize::PodSerializer},
    utils::{Direction, SpaTypes},
};
use rtrb::{Consumer, Producer, RingBuffer};
use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet};
use std::error::Error;
use std::fs::{DirBuilder, File, OpenOptions};
use std::io::{BufWriter, Cursor, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::Path;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::thread;
use std::time::{Duration, Instant};

type Result<T> = std::result::Result<T, Box<dyn Error>>;
const LINK_TIMEOUT: Duration = Duration::from_secs(5);
const BLOCK_SIZE: usize = 64 * 1024;
const BLOCK_COUNT: usize = 64;

/// Options for foreground capture into an output directory that does not exist yet.
pub struct RecordOptions<'a> {
    pub output: &'a Path,
    pub mic: Option<&'a str>,
    pub sink: Option<&'a str>,
    pub mic_only: bool,
    pub seconds: Option<u64>,
    pub stop: Option<Arc<AtomicBool>>,
    pub monitor: Option<CaptureMonitor>,
}

pub type CaptureMonitor = Arc<dyn Fn(TrackSnapshot<'_>) + Send + Sync>;

pub struct TrackSnapshot<'a> {
    pub name: &'static str,
    pub device: &'a str,
    pub sample_rate: Option<u32>,
    pub peak: Option<f32>,
    pub dropped_frames: u64,
    pub invalid_blocks: u64,
    pub ready: bool,
}

#[derive(serde::Serialize)]
pub struct DeviceInfo {
    pub id: u32,
    pub serial: String,
    pub name: String,
    pub media_class: &'static str,
    pub is_default: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Track {
    Mic,
    System,
}

impl Track {
    fn name(self) -> &'static str {
        match self {
            Self::Mic => "microphone",
            Self::System => "system",
        }
    }

    fn media_class(self) -> &'static str {
        match self {
            Self::Mic => "Audio/Source",
            Self::System => "Audio/Sink",
        }
    }
}

#[derive(Clone)]
struct Device {
    id: u32,
    serial: String,
    name: String,
    track: Track,
}

struct Link {
    from: u32,
    to: u32,
    output_port: u32,
}

#[derive(Default)]
struct Graph {
    nodes: BTreeMap<u32, Device>,
    links: BTreeMap<u32, Link>,
    monitors: BTreeSet<u32>,
    default_mic: Option<String>,
    default_sink: Option<String>,
}

impl Graph {
    fn default_name(&self, track: Track) -> Option<&str> {
        match track {
            Track::Mic => self.default_mic.as_deref(),
            Track::System => self.default_sink.as_deref(),
        }
    }

    fn device(&self, track: Track, name: Option<&str>) -> Result<Device> {
        let name = name
            .or_else(|| self.default_name(track))
            .ok_or_else(|| format!("no default {} in PipeWire metadata", track.media_class()))?;
        self.nodes
            .values()
            .find(|node| node.track == track && node.name == name)
            .cloned()
            .ok_or_else(|| format!("{} node {name:?} is absent", track.media_class()).into())
    }

    fn verified(&self, target: &Device, stream_id: u32) -> bool {
        if self
            .nodes
            .get(&target.id)
            .is_none_or(|node| node.serial != target.serial)
        {
            return false;
        }
        let mut incoming = self
            .links
            .values()
            .filter(|link| link.to == stream_id)
            .peekable();
        incoming.peek().is_some()
            && incoming.all(|link| {
                link.from == target.id
                    && (target.track == Track::Mic || self.monitors.contains(&link.output_port))
            })
    }

    fn observe(&mut self, obj: &pw::registry::GlobalObject<&pw::spa::utils::dict::DictRef>) {
        use pw::types::ObjectType;
        let Some(props) = obj.props else { return };
        match obj.type_ {
            ObjectType::Node => {
                let track = match props.get("media.class") {
                    Some("Audio/Source") => Track::Mic,
                    Some("Audio/Sink") => Track::System,
                    _ => return,
                };
                if let (Some(name), Some(serial)) =
                    (props.get("node.name"), props.get("object.serial"))
                {
                    self.nodes.insert(
                        obj.id,
                        Device {
                            id: obj.id,
                            serial: serial.to_owned(),
                            name: name.to_owned(),
                            track,
                        },
                    );
                }
            }
            ObjectType::Link => {
                let property = |key| props.get(key).and_then(|value| value.parse::<u32>().ok());
                if let (Some(from), Some(to), Some(output_port)) = (
                    property("link.output.node"),
                    property("link.input.node"),
                    property("link.output.port"),
                ) {
                    self.links.insert(
                        obj.id,
                        Link {
                            from,
                            to,
                            output_port,
                        },
                    );
                }
            }
            ObjectType::Port if props.get("port.monitor") == Some("true") => {
                self.monitors.insert(obj.id);
            }
            _ => {}
        }
    }

    fn remove(&mut self, id: u32) {
        self.nodes.remove(&id);
        self.links.remove(&id);
        self.monitors.remove(&id);
    }

    fn default_changed(&mut self, subject: u32, key: Option<&str>, value: Option<&str>) {
        if subject != pw::core::PW_ID_CORE {
            return;
        }
        let slot = match key {
            Some("default.audio.source") => &mut self.default_mic,
            Some("default.audio.sink") => &mut self.default_sink,
            None => {
                self.default_mic = None;
                self.default_sink = None;
                return;
            }
            _ => return,
        };
        *slot = value.and_then(|json| {
            let metadata: serde_json::Value = serde_json::from_str(json).ok()?;
            Some(metadata.get("name")?.as_str()?.to_owned())
        });
    }
}

fn roundtrip(core: &pw::core::Core, mainloop: &pw::main_loop::MainLoopRc) -> Result<()> {
    let pending = core.sync(0)?;
    let done = Rc::new(Cell::new(false));
    let failure = Rc::new(RefCell::new(None));
    let _listener = core
        .add_listener_local()
        .done({
            let mainloop = mainloop.clone();
            let done = done.clone();
            move |id, seq| {
                if id == pw::core::PW_ID_CORE && seq == pending {
                    done.set(true);
                    mainloop.quit();
                }
            }
        })
        .error({
            let mainloop = mainloop.clone();
            let failure = failure.clone();
            move |id, _, code, text| {
                if id == pw::core::PW_ID_CORE {
                    *failure.borrow_mut() = Some(format!("PipeWire: {text} ({code})"));
                    mainloop.quit();
                }
            }
        })
        .register();
    let timeout = mainloop.loop_().add_timer({
        let mainloop = mainloop.clone();
        move |_| mainloop.quit()
    });
    timeout
        .update_timer(Some(LINK_TIMEOUT), None)
        .into_sync_result()?;
    mainloop.run();
    if let Some(message) = failure.take() {
        return Err(message.into());
    }
    if !done.get() {
        return Err("PipeWire discovery timed out".into());
    }
    Ok(())
}

#[derive(Clone, Copy)]
struct BlockInfo {
    frame_index: u64,
    frames: u64,
    rate: u32,
    channels: u32,
    callback_ns: u128,
    graph_ns: i64,
    graph_ticks: u64,
    graph_delay: i64,
    graph_rate_num: u32,
    graph_rate_denom: u32,
}

struct Packet {
    info: Option<BlockInfo>,
    data: Vec<u8>,
}

struct Writer {
    data: Consumer<Packet>,
    free: Producer<Packet>,
    pcm: BufWriter<File>,
    timings: BufWriter<File>,
    first_sync: bool,
    meter: Option<Arc<AtomicU32>>,
}

impl Writer {
    fn drain(&mut self) -> std::io::Result<bool> {
        let mut wrote = false;
        while let Ok(mut packet) = self.data.pop() {
            if let Some(info) = packet.info.take() {
                if let Some(meter) = &self.meter {
                    let peak = packet
                        .data
                        .as_chunks::<4>()
                        .0
                        .iter()
                        .map(|bytes| f32::from_le_bytes(*bytes).abs())
                        .filter(|value| value.is_finite())
                        .fold(0.0_f32, f32::max);
                    meter.fetch_max(peak.to_bits(), Ordering::Relaxed);
                }
                self.pcm.write_all(&packet.data)?;
                writeln!(
                    self.timings,
                    "{},{},{},{},{},{},{},{},{},{}",
                    info.frame_index,
                    info.frames,
                    info.rate,
                    info.channels,
                    info.callback_ns,
                    info.graph_ns,
                    info.graph_ticks,
                    info.graph_delay,
                    info.graph_rate_num,
                    info.graph_rate_denom,
                )?;
                if self.first_sync {
                    self.sync()?;
                    self.first_sync = false;
                }
            }
            let _ = self.free.push(packet);
            wrote = true;
        }
        Ok(wrote)
    }

    fn sync(&mut self) -> std::io::Result<()> {
        self.pcm.flush()?;
        self.pcm.get_ref().sync_data()?;
        self.timings.flush()?;
        self.timings.get_ref().sync_data()
    }
}

#[derive(Default)]
struct Status {
    format: Option<AudioInfoRaw>,
    linked: bool,
    saw_audio: bool,
    frames: u64,
    dropped_frames: u64,
    invalid_blocks: u64,
    error: Option<String>,
}

struct Capture {
    status: Rc<RefCell<Status>>,
    graph: Rc<RefCell<Graph>>,
    target: Device,
    start: Instant,
    data: Producer<Packet>,
    free: Consumer<Packet>,
}

impl Capture {
    fn process(&mut self, stream: &pw::stream::Stream) {
        let callback_ns = self.start.elapsed().as_nanos();
        let mut status = self.status.borrow_mut();
        if status.error.is_some() {
            return;
        }
        let Some(format) = status.format else { return };
        // The PipeWire timing structure contains only integer fields.
        let mut time: pipewire_sys::pw_time = unsafe { std::mem::zeroed() };
        // The stream and writable pw_time are valid for the duration of this call.
        let graph_time_valid = unsafe {
            pipewire_sys::pw_stream_get_time_n(
                stream.as_raw_ptr(),
                &mut time,
                size_of::<pipewire_sys::pw_time>(),
            )
        } >= 0;

        while let Some(mut buffer) = stream.dequeue_buffer() {
            let [data] = buffer.datas_mut() else {
                status.invalid_blocks += 1;
                continue;
            };
            let bytes = data.chunk().size() as usize;
            if bytes == 0 {
                continue;
            }
            let offset = data.chunk().offset() as usize;
            let corrupted = data
                .chunk()
                .flags()
                .contains(pw::spa::buffer::ChunkFlags::CORRUPTED);
            let frame_bytes = format.channels() as usize * size_of::<f32>();
            let frames = (bytes / frame_bytes) as u64;
            let frame_index = status.frames;
            status.frames += frames;

            let samples = data.data().and_then(|samples| {
                let offset = offset.checked_rem(samples.len())?;
                samples.get(offset..offset + bytes)
            });
            let Some(samples) = samples
                .filter(|_| !corrupted && bytes <= BLOCK_SIZE && bytes.is_multiple_of(frame_bytes))
            else {
                status.dropped_frames += frames;
                status.invalid_blocks += 1;
                continue;
            };
            if !self.graph.borrow().verified(&self.target, stream.node_id()) {
                status.dropped_frames += frames;
                continue;
            }
            let Ok(mut packet) = self.free.pop() else {
                status.dropped_frames += frames;
                continue;
            };

            packet.data.clear();
            packet.data.extend_from_slice(samples);
            packet.info = Some(BlockInfo {
                frame_index,
                frames,
                rate: format.rate(),
                channels: format.channels(),
                callback_ns,
                graph_ns: if graph_time_valid { time.now } else { -1 },
                graph_ticks: time.ticks,
                graph_delay: time.delay,
                graph_rate_num: time.rate.num,
                graph_rate_denom: time.rate.denom,
            });
            // Every packet originated in the fixed-size pool. A packet taken from the
            // pool guarantees space in the output ring, which has the same capacity.
            if self.data.push(packet).is_ok() {
                status.saw_audio = true;
            } else {
                status.dropped_frames += frames;
            }
        }
    }
}

struct Stream {
    _listener: pw::stream::StreamListener<Capture>,
    stream: pw::stream::StreamRc,
    status: Rc<RefCell<Status>>,
    target: Device,
    follow_default: bool,
    meter: Option<Arc<AtomicU32>>,
}

impl Stream {
    fn check(&self, graph: &Graph, quiet: bool) -> Result<bool> {
        let target = &self.target;
        let name = target.track.name();
        let mut status = self.status.borrow_mut();
        if let Some(message) = status.error.as_ref() {
            return Err(format!("{name}: {message}").into());
        }
        if self.follow_default && graph.default_name(target.track) != Some(target.name.as_str()) {
            return Err(format!("{name}: default route changed").into());
        }
        if graph
            .nodes
            .get(&target.id)
            .is_none_or(|node| node.serial != target.serial)
        {
            return Err(format!("{name}: target disappeared").into());
        }
        if graph.verified(target, self.stream.node_id()) {
            if !status.linked {
                if !quiet {
                    let links: Vec<_> = graph
                        .links
                        .iter()
                        .filter(|(_, link)| link.to == self.stream.node_id())
                        .map(|(id, link)| (*id, link.output_port))
                        .collect();
                    eprintln!(
                        "{name}: verified node {} → stream {}, links/ports {links:?}",
                        target.id,
                        self.stream.node_id()
                    );
                }
                status.linked = true;
            }
        } else if status.linked {
            return Err(format!("{name}: verified target link was lost or replaced").into());
        }
        Ok(status.linked && status.saw_audio)
    }

    fn report(&self, quiet: bool) -> bool {
        let status = self.status.borrow();
        if !quiet {
            eprintln!(
                "{}: {} frames seen, {} discarded, {} invalid blocks",
                self.target.track.name(),
                status.frames,
                status.dropped_frames,
                status.invalid_blocks
            );
        }
        status.saw_audio && status.dropped_frames == 0 && status.invalid_blocks == 0
    }
}

fn stream(
    core: &pw::core::CoreRc,
    graph: Rc<RefCell<Graph>>,
    target: Device,
    follow_default: bool,
    output: &Path,
    start: Instant,
    quiet: bool,
) -> Result<(Stream, Writer)> {
    let name = target.track.name();
    let stream_name = format!("tapes-spike-{}-{name}", std::process::id());
    let mut props = properties! {
        *pw::keys::MEDIA_TYPE => "Audio",
        *pw::keys::MEDIA_CATEGORY => "Capture",
        *pw::keys::MEDIA_ROLE => "Communication",
        *pw::keys::NODE_NAME => stream_name.as_str(),
        *pw::keys::TARGET_OBJECT => target.serial.as_str(),
        "node.dont-fallback" => "true",
        "node.dont-reconnect" => "true",
    };
    if target.track == Track::System {
        props.insert(*pw::keys::STREAM_CAPTURE_SINK, "true");
    }
    let stream = pw::stream::StreamRc::new(core.clone(), &stream_name, props)?;
    let status = Rc::new(RefCell::new(Status::default()));
    let (producer, consumer) = RingBuffer::new(BLOCK_COUNT);
    let (mut free_producer, free_consumer) = RingBuffer::new(BLOCK_COUNT);
    for _ in 0..BLOCK_COUNT {
        assert!(
            free_producer
                .push(Packet {
                    data: Vec::with_capacity(BLOCK_SIZE),
                    info: None
                })
                .is_ok()
        );
    }
    let capture = Capture {
        status: status.clone(),
        graph,
        target: target.clone(),
        start,
        data: producer,
        free: free_consumer,
    };
    let listener = stream
        .add_local_listener_with_user_data(capture)
        .state_changed(|_, capture, old, new| {
            use pw::stream::StreamState;
            let mut status = capture.status.borrow_mut();
            if let StreamState::Error(message) = new {
                status.error = Some(message);
            } else if new == StreamState::Unconnected && old != StreamState::Unconnected {
                status.error = Some("stream disconnected".into());
            }
        })
        .param_changed(move |_, capture, id, pod| {
            if id != ParamType::Format.as_raw() {
                return;
            }
            let mut status = capture.status.borrow_mut();
            let Some(pod) = pod else {
                if status.format.is_some() {
                    status.error = Some("negotiated audio format was removed".into());
                }
                return;
            };
            let mut format = AudioInfoRaw::new();
            if format.parse(pod).is_err()
                || format.format() != AudioFormat::F32LE
                || !(1..=64).contains(&format.channels())
                || format.rate() == 0
            {
                status.error = Some("unsupported negotiated PCM format".into());
                return;
            }
            if let Some(previous) = status.format {
                if previous.rate() != format.rate()
                    || previous.channels() != format.channels()
                    || previous.position() != format.position()
                {
                    status.error = Some("negotiated audio format changed".into());
                }
            } else {
                if !quiet {
                    eprintln!(
                        "{name}: negotiated F32LE, {} Hz, {} channels, positions {:?}",
                        format.rate(),
                        format.channels(),
                        &format.position()[..format.channels() as usize]
                    );
                }
                status.format = Some(format);
            }
        })
        .process(|stream, capture| capture.process(stream))
        .register()?;

    let mut format = AudioInfoRaw::new();
    format.set_format(AudioFormat::F32LE);
    let parameter = Value::Object(Object {
        type_: SpaTypes::ObjectParamFormat.as_raw(),
        id: ParamType::EnumFormat.as_raw(),
        properties: format.into(),
    });
    let encoded = PodSerializer::serialize(Cursor::new(Vec::new()), &parameter)?
        .0
        .into_inner();
    let pod = Pod::from_bytes(&encoded).ok_or("could not encode raw audio format")?;

    let file = |suffix: &str| {
        OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(output.join(format!("{name}.{suffix}")))
            .map(BufWriter::new)
    };
    let meter = quiet.then(|| Arc::new(AtomicU32::new(0)));
    let mut writer = Writer {
        data: consumer,
        free: free_producer,
        pcm: file("f32le")?,
        timings: file("csv")?,
        first_sync: true,
        meter: meter.clone(),
    };
    writeln!(
        writer.timings,
        "frame_index,frames,sample_rate,channels,callback_elapsed_ns,graph_monotonic_ns,graph_ticks,graph_delay_ticks,graph_rate_num,graph_rate_denom"
    )?;

    // Process notifications are dispatched on the main event loop for this spike.
    // The listener accesses only loop-local state and preallocated PCM queues.
    stream.connect(
        Direction::Input,
        None,
        pw::stream::StreamFlags::AUTOCONNECT | pw::stream::StreamFlags::MAP_BUFFERS,
        &mut [pod],
    )?;
    Ok((
        Stream {
            stream,
            _listener: listener,
            status,
            target,
            follow_default,
            meter,
        },
        writer,
    ))
}

fn capture(
    core: &pw::core::CoreRc,
    mainloop: &pw::main_loop::MainLoopRc,
    graph: Rc<RefCell<Graph>>,
    options: RecordOptions<'_>,
) -> Result<()> {
    let RecordOptions {
        output,
        mic,
        sink,
        mic_only,
        seconds,
        stop,
        monitor,
    } = options;
    let quiet = monitor.is_some();
    let mut targets = vec![(graph.borrow().device(Track::Mic, mic)?, mic.is_none())];
    if !mic_only {
        targets.push((graph.borrow().device(Track::System, sink)?, sink.is_none()));
    }
    DirBuilder::new().mode(0o700).create(output)?;
    let start = Instant::now();
    let mut streams = Vec::new();
    let mut writers = Vec::new();
    for (target, follow_default) in targets {
        if !quiet {
            eprintln!(
                "{}: {} (node {}, serial {})",
                target.track.name(),
                target.name,
                target.id,
                target.serial
            );
        }
        let (stream, writer) = stream(
            core,
            graph.clone(),
            target,
            follow_default,
            output,
            start,
            quiet,
        )?;
        streams.push(stream);
        writers.push(writer);
    }
    File::open(output)?.sync_all()?;
    if let Some(parent) = output
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        File::open(parent)?.sync_all()?;
    }
    if !quiet {
        if mic_only {
            eprintln!("Capturing the microphone.");
        } else {
            eprintln!("Capturing microphone and all audio on the selected sink.");
        }
    }
    let streams = Rc::new(streams);
    let failure = Rc::new(RefCell::new(None));
    let duration = seconds.map(Duration::from_secs);
    let running = AtomicBool::new(true);
    let writer_failed = Arc::new(AtomicBool::new(false));
    let interval = Duration::from_millis(50);
    let ready_since = Cell::new(None::<Instant>);
    let _signals = stop.is_none().then(|| {
        [pw::loop_::Signal::SIGINT, pw::loop_::Signal::SIGTERM].map(|signal| {
            mainloop.loop_().add_signal_local(signal, {
                let mainloop = mainloop.clone();
                move || mainloop.quit()
            })
        })
    });
    thread::scope(|scope| -> Result<()> {
        let running = &running;
        let failed_in_writer = writer_failed.clone();
        let writer = scope.spawn(move || {
            let result = (|| {
                let mut last_sync = Instant::now();
                while running.load(Ordering::Acquire) {
                    let sync_due = last_sync.elapsed() >= Duration::from_secs(5);
                    for writer in &mut writers {
                        writer.drain()?;
                        if sync_due {
                            writer.sync()?;
                        }
                    }
                    if sync_due {
                        last_sync = Instant::now();
                    }
                    thread::sleep(Duration::from_millis(4));
                }
                for writer in &mut writers {
                    writer.drain()?;
                    writer.sync()?;
                }
                Ok::<_, std::io::Error>(())
            })();
            if result.is_err() {
                failed_in_writer.store(true, Ordering::Release);
            }
            result
        });

        // The timer is local to this loop. Use an owned flag for the callback.
        let timer = mainloop.loop_().add_timer({
            let mainloop = mainloop.clone();
            let streams = streams.clone();
            let failure = failure.clone();
            let last_update = Cell::new(Instant::now());
            move |_| {
                if writer_failed.load(Ordering::Acquire)
                    || stop
                        .as_ref()
                        .is_some_and(|flag| flag.load(Ordering::Acquire))
                {
                    mainloop.quit();
                    return;
                }
                let state = graph.borrow();
                let mut ready = true;
                for stream in streams.iter() {
                    match stream.check(&state, quiet) {
                        Ok(stream_ready) => ready &= stream_ready,
                        Err(err) => {
                            *failure.borrow_mut() = Some(err.to_string());
                            mainloop.quit();
                            return;
                        }
                    }
                }
                if let Some(monitor) = &monitor
                    && last_update.get().elapsed() >= Duration::from_millis(200)
                {
                    last_update.set(Instant::now());
                    for stream in streams.iter() {
                        let status = stream.status.borrow();
                        let peak = stream
                            .meter
                            .as_ref()
                            .map(|meter| f32::from_bits(meter.swap(0, Ordering::Relaxed)));
                        monitor(TrackSnapshot {
                            name: stream.target.track.name(),
                            device: &stream.target.name,
                            sample_rate: status.format.map(|format| format.rate()),
                            peak: peak.filter(|_| status.saw_audio),
                            dropped_frames: status.dropped_frames,
                            invalid_blocks: status.invalid_blocks,
                            ready: status.linked && status.saw_audio,
                        });
                    }
                }
                if ready {
                    let since = ready_since.get().unwrap_or_else(Instant::now);
                    ready_since.set(Some(since));
                    if duration.is_some_and(|duration| since.elapsed() >= duration) {
                        mainloop.quit();
                    }
                } else if start.elapsed() >= LINK_TIMEOUT {
                    *failure.borrow_mut() = Some(
                        "verified capture streams did not deliver audio within 5 seconds".into(),
                    );
                    mainloop.quit();
                }
            }
        });
        let timer_result = timer
            .update_timer(Some(interval), Some(interval))
            .into_sync_result();
        if timer_result.is_ok() {
            mainloop.run();
        }
        running.store(false, Ordering::Release);
        writer.join().map_err(|_| "audio writer panicked")??;
        timer_result?;
        Ok(())
    })?;
    let clean = streams
        .iter()
        .map(|stream| stream.report(quiet))
        .fold(true, |clean, item| clean & item);
    if let Some(message) = failure.take() {
        return Err(message.into());
    }
    if !clean {
        return Err("capture was degraded; inspect the track timing logs".into());
    }
    Ok(())
}

fn with_graph<T>(
    action: impl FnOnce(&pw::core::CoreRc, &pw::main_loop::MainLoopRc, Rc<RefCell<Graph>>) -> Result<T>,
) -> Result<T> {
    pw::init();
    let mainloop = pw::main_loop::MainLoopRc::new(None)?;
    let context = pw::context::ContextRc::new(&mainloop, None)?;
    let core = context.connect_rc(None)?;
    let registry = core.get_registry_rc()?;
    let graph = Rc::new(RefCell::new(Graph::default()));
    let default_metadata = Rc::new(RefCell::new(None));
    let _registry_listener = registry
        .add_listener_local()
        .global({
            let graph = graph.clone();
            let default_metadata = default_metadata.clone();
            let registry = registry.clone();
            move |object| {
                if object.type_ == pw::types::ObjectType::Metadata
                    && object.props.and_then(|props| props.get("metadata.name")) == Some("default")
                    && let Ok(metadata) = registry.bind::<pw::metadata::Metadata, _>(object)
                {
                    let listener = metadata
                        .add_listener_local()
                        .property({
                            let graph = graph.clone();
                            move |subject, key, _, value| {
                                graph.borrow_mut().default_changed(subject, key, value);
                                0
                            }
                        })
                        .register();
                    *default_metadata.borrow_mut() = Some((listener, metadata));
                } else {
                    graph.borrow_mut().observe(object);
                }
            }
        })
        .global_remove({
            let graph = graph.clone();
            move |id| graph.borrow_mut().remove(id)
        })
        .register();
    // Metadata is bound during the first roundtrip. The second delivers its initial values.
    roundtrip(&core, &mainloop)?;
    roundtrip(&core, &mainloop)?;
    action(&core, &mainloop, graph)
}

pub fn devices() -> Result<Vec<DeviceInfo>> {
    with_graph(|_, _, graph| {
        let graph = graph.borrow();
        Ok(graph
            .nodes
            .values()
            .map(|node| DeviceInfo {
                id: node.id,
                serial: node.serial.clone(),
                name: node.name.clone(),
                media_class: node.track.media_class(),
                is_default: graph.default_name(node.track) == Some(node.name.as_str()),
            })
            .collect())
    })
}

pub fn record(options: RecordOptions<'_>) -> Result<()> {
    with_graph(|core, mainloop, graph| capture(core, mainloop, graph, options))
}
