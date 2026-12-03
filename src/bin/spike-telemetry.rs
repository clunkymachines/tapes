use clap::Parser;
use std::{fs, path::PathBuf, thread, time::Duration};

#[path = "../telemetry.rs"]
mod telemetry;
use telemetry::{gpus, kib, percent, sample};

#[derive(Parser)]
#[command(about = "Sample Linux CPU, memory and DRM counters for M0")]
struct Args {
    /// Process to observe. Defaults to this sampler.
    #[arg(long)]
    pid: Option<u32>,
    #[arg(long, default_value_t = 3, value_parser = clap::value_parser!(u32).range(1..))]
    samples: u32,
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args = Args::parse();
    let pid = args.pid.unwrap_or_else(std::process::id);
    let process = PathBuf::from(format!("/proc/{pid}"));
    let mut before = sample(&process)?;
    for _ in 0..args.samples {
        thread::sleep(Duration::from_secs(1));
        let after = sample(&process)?;
        let interval = after.at.duration_since(before.at).as_secs_f64();
        let total = after.system.total.saturating_sub(before.system.total);
        let busy = after
            .system
            .idle
            .checked_sub(before.system.idle)
            .and_then(|idle| total.checked_sub(idle));
        let process_delta = before
            .process
            .zip(after.process)
            .filter(|(old, new)| old.start == new.start)
            .and_then(|(old, new)| new.ticks.checked_sub(old.ticks));
        let status = fs::read_to_string(process.join("status")).unwrap_or_default();
        let memory = fs::read_to_string("/proc/meminfo")?;
        let engines: Vec<_> = after.engines.iter().filter_map(|(key @ (device, client, engine), current)| {
            let delta = current.checked_sub(*before.engines.get(key)?)?;
            Some(serde_json::json!({"pci_device": device, "client_id": client, "engine": engine, "busy_percent": delta as f64 / (interval * 1.0e7)}))
        }).collect();
        println!(
            "{}",
            serde_json::json!({
                "interval_seconds": interval, "pid": pid,
                "system_cpu_percent": percent(busy, total), "process_cpu_percent": percent(process_delta, total),
                "system_ram_total_kib": kib(&memory, "MemTotal"), "system_ram_available_kib": kib(&memory, "MemAvailable"),
                "process_rss_kib": kib(&status, "VmRSS"), "gpus": gpus(), "process_drm_engines": engines,
            })
        );
        before = after;
    }
    Ok(())
}
