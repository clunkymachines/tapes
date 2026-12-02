use chrono::Utc;
use serde::{Deserialize, Serialize};
use std::{
    env, fs,
    fs::{DirBuilder, File, OpenOptions},
    io::{self, Write},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::{Path, PathBuf},
};
use tempfile::{Builder, NamedTempFile};

use crate::Result;

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    Recording,
    Finalizing,
    Recorded,
    Interrupted,
    Recovered,
    Processing,
    Complete,
}

impl State {
    pub fn name(self) -> &'static str {
        match self {
            Self::Recording => "recording",
            Self::Finalizing => "finalizing",
            Self::Recorded => "recorded",
            Self::Interrupted => "interrupted",
            Self::Recovered => "recovered",
            Self::Processing => "processing",
            Self::Complete => "complete",
        }
    }
}

#[derive(Serialize, Deserialize)]
pub struct Manifest {
    pub schema_version: u32,
    pub id: String,
    pub title: String,
    pub started_at: String,
    pub state: State,
    pub duration_ms: u64,
    pub mic_only: bool,
    pub warnings: Vec<String>,
}

pub fn home() -> Result<PathBuf> {
    env::var_os("HOME")
        .map(PathBuf::from)
        .ok_or_else(|| "HOME is not set".into())
}

pub fn output_root(path: Option<&Path>) -> Result<PathBuf> {
    Ok(match path {
        Some(path) => path.to_owned(),
        None => home()?.join("Meetings"),
    })
}

pub fn private_dirs(path: &Path) -> io::Result<()> {
    DirBuilder::new().mode(0o700).recursive(true).create(path)
}

pub fn lock(path: &Path) -> Result<File> {
    let file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)?;
    file.try_lock()
        .map_err(|error| format!("cannot lock {}: {error}", path.display()))?;
    Ok(file)
}

pub fn create(root: &Path, title: String, mic_only: bool) -> Result<(PathBuf, Manifest)> {
    private_dirs(root)?;
    let now = Utc::now();
    let slug = title
        .chars()
        .take(64)
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect::<String>();
    let slug = slug
        .split('-')
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join("-");
    let prefix = format!(
        "{}-{}-",
        now.format("%Y-%m-%dT%H%M%SZ"),
        if slug.is_empty() { "meeting" } else { &slug }
    );
    let path = Builder::new()
        .prefix(&prefix)
        .tempdir_in(root.canonicalize()?)?
        .keep();
    let id = path.file_name().unwrap().to_string_lossy().into_owned();
    let manifest = Manifest {
        schema_version: 1,
        id,
        title,
        started_at: now.to_rfc3339(),
        state: State::Recording,
        duration_ms: 0,
        mic_only,
        warnings: Vec::new(),
    };
    Ok((path, manifest))
}

pub fn read(path: &Path) -> Result<Manifest> {
    let manifest: Manifest = toml::from_str(&fs::read_to_string(path.join("meeting.toml"))?)?;
    if manifest.schema_version != 1 {
        return Err(format!("unsupported session schema {}", manifest.schema_version).into());
    }
    Ok(manifest)
}

pub fn save(path: &Path, manifest: &Manifest) -> Result<()> {
    atomic_write(
        &path.join("meeting.toml"),
        toml::to_string_pretty(manifest)?.as_bytes(),
    )
}

pub fn atomic_write(path: &Path, contents: &[u8]) -> Result<()> {
    let parent = path.parent().ok_or("output has no parent directory")?;
    let mut temporary = NamedTempFile::new_in(parent)?;
    temporary.write_all(contents)?;
    temporary.as_file().sync_all()?;
    temporary.persist(path)?;
    File::open(parent)?.sync_all()?;
    Ok(())
}
