use serde::Serialize;
use std::{collections::BTreeMap, fs, io, path::Path, time::Instant};

#[derive(Clone, Copy)]
pub struct Cpu {
    pub total: u64,
    pub idle: u64,
}

#[derive(Clone, Copy)]
pub struct ProcessCpu {
    pub ticks: u64,
    pub start: u64,
}

#[derive(Serialize)]
pub struct Gpu {
    pub render_node: String,
    pub pci_device: Option<String>,
    vendor: Option<String>,
    pub amd_global_busy_percent: Option<u32>,
}

type Engine = (String, u64, String);

pub struct Sample {
    pub at: Instant,
    pub system: Cpu,
    pub process: Option<ProcessCpu>,
    pub engines: BTreeMap<Engine, u64>,
}

fn value(text: &str, key: &str) -> Option<String> {
    text.lines().find_map(|line| {
        let (name, value) = line.split_once(':')?;
        (name == key).then(|| value.trim().to_owned())
    })
}

pub fn kib(text: &str, key: &str) -> Option<u64> {
    value(text, key)?.split_whitespace().next()?.parse().ok()
}

fn cpu(text: &str) -> Option<Cpu> {
    let mut fields = text.lines().next()?.split_whitespace();
    if fields.next()? != "cpu" {
        return None;
    }
    let fields = fields
        .take(8)
        .map(str::parse::<u64>)
        .collect::<Result<Vec<_>, _>>()
        .ok()?;
    let idle = fields.get(3)? + fields.get(4).copied().unwrap_or_default();
    Some(Cpu {
        total: fields.iter().sum(),
        idle,
    })
}

fn process_cpu(text: &str) -> Option<ProcessCpu> {
    let (_, stat) = text.rsplit_once(')')?;
    let fields: Vec<_> = stat.split_whitespace().collect();
    Some(ProcessCpu {
        ticks: fields.get(11)?.parse::<u64>().ok()? + fields.get(12)?.parse::<u64>().ok()?,
        start: fields.get(19)?.parse().ok()?,
    })
}

fn engine_counters(process: &Path) -> BTreeMap<Engine, u64> {
    let mut counters = BTreeMap::<Engine, u64>::new();
    let Ok(fds) = fs::read_dir(process.join("fdinfo")) else {
        return counters;
    };
    for fd in fds.flatten() {
        let Ok(text) = fs::read_to_string(fd.path()) else {
            continue;
        };
        let (Some(device), Some(client)) = (
            value(&text, "drm-pdev"),
            value(&text, "drm-client-id").and_then(|id| id.parse().ok()),
        ) else {
            continue;
        };
        for line in text.lines() {
            let Some((name, data)) = line
                .strip_prefix("drm-engine-")
                .and_then(|line| line.split_once(':'))
            else {
                continue;
            };
            let mut fields = data.split_whitespace();
            let Some(count) = fields.next().and_then(|field| field.parse::<u64>().ok()) else {
                continue;
            };
            if fields.next() != Some("ns") {
                continue;
            }
            // Duplicated file descriptors may expose the same DRM client.
            let sample = counters
                .entry((device.clone(), client, name.to_owned()))
                .or_default();
            *sample = (*sample).max(count);
        }
    }
    counters
}

pub fn gpus() -> Vec<Gpu> {
    let Ok(entries) = fs::read_dir("/sys/class/drm") else {
        return Vec::new();
    };
    let mut nodes: Vec<_> = entries
        .flatten()
        .filter(|entry| entry.file_name().to_string_lossy().starts_with("renderD"))
        .collect();
    nodes.sort_by_key(|entry| entry.file_name());
    nodes
        .into_iter()
        .map(|entry| {
            let device = entry.path().join("device");
            let vendor = fs::read_to_string(device.join("vendor"))
                .ok()
                .map(|value| value.trim().to_owned());
            let amd_global_busy_percent = vendor
                .as_deref()
                .filter(|vendor| *vendor == "0x1002")
                .and_then(|_| {
                    fs::read_to_string(device.join("gpu_busy_percent"))
                        .ok()?
                        .trim()
                        .parse::<u32>()
                        .ok()
                        .filter(|value| *value <= 100)
                });
            Gpu {
                render_node: entry.file_name().to_string_lossy().into_owned(),
                pci_device: fs::read_link(device).ok().and_then(|path| {
                    path.file_name()
                        .map(|name| name.to_string_lossy().into_owned())
                }),
                vendor,
                amd_global_busy_percent,
            }
        })
        .collect()
}

pub fn sample(process: &Path) -> io::Result<Sample> {
    let at = Instant::now();
    let system = cpu(&fs::read_to_string("/proc/stat")?)
        .ok_or_else(|| io::Error::other("invalid /proc/stat"))?;
    let process_cpu = fs::read_to_string(process.join("stat"))
        .ok()
        .and_then(|text| process_cpu(&text));
    Ok(Sample {
        at,
        system,
        process: process_cpu,
        engines: engine_counters(process),
    })
}

pub fn percent(delta: Option<u64>, total: u64) -> Option<f64> {
    delta
        .filter(|&value| value <= total && total > 0)
        .map(|value| 100.0 * value as f64 / total as f64)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ignores_guest_ticks_already_in_user_ticks() {
        let sample = cpu("cpu 100 2 0 400 12 0 0 0 20 1").unwrap();
        assert_eq!(sample.total, 514);
        assert_eq!(sample.idle, 412);
    }

    #[test]
    fn parses_process_names_containing_parentheses() {
        let sample = process_cpu("9 (a ) b) R 1 1 1 0 0 0 0 0 0 0 15 10 0 0 0 0 1 0 548").unwrap();
        assert_eq!(sample.ticks, 25);
        assert_eq!(sample.start, 548);
    }
}
