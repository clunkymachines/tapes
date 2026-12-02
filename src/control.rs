use std::{
    env, fs,
    fs::File,
    io::{self, Read, Write},
    os::unix::{
        fs::{FileTypeExt, PermissionsExt},
        net::{UnixListener, UnixStream},
    },
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
    time::Duration,
};

use serde::{Deserialize, Serialize};

use crate::{
    Result,
    session::{self, State},
};

#[derive(Clone, Serialize, Deserialize)]
pub struct Active {
    pub session: PathBuf,
    pub title: String,
    pub state: State,
}

pub struct Recorder {
    _lock: File,
    path: PathBuf,
    active: Arc<Mutex<Option<Active>>>,
    done: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

fn directory() -> Result<PathBuf> {
    let path = match env::var_os("XDG_RUNTIME_DIR") {
        Some(path) if !path.is_empty() => PathBuf::from(path).join("tapes"),
        _ => session::home()?.join(".cache/tapes/runtime"),
    };
    Ok(path)
}

impl Recorder {
    pub fn bind(stop: Arc<AtomicBool>) -> Result<Self> {
        let dir = directory()?;
        session::private_dirs(&dir)?;
        let metadata = fs::symlink_metadata(&dir)?;
        if !metadata.is_dir() || metadata.permissions().mode() & 0o077 != 0 {
            return Err(format!("recorder directory must be private: {}", dir.display()).into());
        }
        let lock = session::lock(&dir.join("recorder.lock"))?;
        let path = dir.join("active.sock");
        match fs::symlink_metadata(&path) {
            Ok(metadata) if metadata.file_type().is_socket() => fs::remove_file(&path)?,
            Ok(_) => return Err(format!("expected a socket at {}", path.display()).into()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
        let listener = UnixListener::bind(&path)?;
        listener.set_nonblocking(true)?;
        let active = Arc::new(Mutex::new(None::<Active>));
        let done = Arc::new(AtomicBool::new(false));
        let thread = thread::spawn({
            let active = active.clone();
            let done = done.clone();
            move || {
                while !done.load(Ordering::Acquire) {
                    match listener.accept() {
                        Ok((mut client, _)) => {
                            let _ = client.set_read_timeout(Some(Duration::from_millis(200)));
                            let _ = client.set_write_timeout(Some(Duration::from_millis(200)));
                            let mut command = [0];
                            if client.read_exact(&mut command).is_ok() {
                                let snapshot = {
                                    let active = active.lock().unwrap();
                                    if command == *b"!"
                                        && active
                                            .as_ref()
                                            .is_some_and(|item| item.state == State::Recording)
                                    {
                                        stop.store(true, Ordering::Release);
                                    }
                                    active.clone()
                                };
                                let _ = serde_json::to_writer(&mut client, &snapshot);
                                let _ = client.write_all(b"\n");
                            }
                        }
                        Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                            thread::sleep(Duration::from_millis(20))
                        }
                        Err(_) => break,
                    }
                }
            }
        });
        Ok(Self {
            _lock: lock,
            path,
            active,
            done,
            thread: Some(thread),
        })
    }

    pub fn update(&self, active: Active) {
        *self.active.lock().unwrap() = Some(active);
    }
}

impl Drop for Recorder {
    fn drop(&mut self) {
        self.done.store(true, Ordering::Release);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
        let _ = fs::remove_file(&self.path);
    }
}

pub fn request(stop: bool) -> Result<Option<Active>> {
    let path = directory()?.join("active.sock");
    let mut client = match UnixStream::connect(path) {
        Ok(client) => client,
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused
            ) =>
        {
            return Ok(None);
        }
        Err(error) => return Err(error.into()),
    };
    client.set_read_timeout(Some(Duration::from_secs(2)))?;
    client.write_all(if stop { b"!" } else { b"?" })?;
    Ok(serde_json::from_reader(client)?)
}
