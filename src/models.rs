use std::{
    env, fs,
    fs::File,
    io,
    path::{Path, PathBuf},
    process::Command,
};

use sha2::{Digest, Sha256};

use crate::{Result, session};

pub const MODEL_NAME: &str = "parakeet-tdt-0.6b-v3";
pub const REVISION: &str = "26684938ff242cb4f7a65fad712476c6015a4477";
pub const DIARIZATION_MODEL: &str = "nemotron-3-diarization";
pub const DIARIZATION_FILE: &str = "nemotron3_diar_v3.onnx";
const DIARIZATION_ASSETS: [(&str, &str); 1] = [(
    DIARIZATION_FILE,
    "c32d6056f1ca52bdd50a74e1e7c66d91e5147bc29f19ffa4c39cbe5452397d15",
)];
const ASSETS: [(&str, &str); 4] = [
    (
        "encoder-model.onnx",
        "8f72233edd8175da74950bbcec59f4fe8405455f6e038cdb2e530c54ab0d46ed",
    ),
    (
        "encoder-model.onnx.data",
        "40c1f3a0455a376fe906eb6caab976231bf0420df1e4e70929b11fba1410ccbc",
    ),
    (
        "decoder_joint-model.onnx",
        "9ce45c12b84c88366e259d51701eb6061bb40a8f3caee486fb7c3fe52ac131ac",
    ),
    (
        "vocab.txt",
        "d58544679ea4bc6ac563d1f545eb7d474bd6cfa467f0a6e2c1dc1c7d37e3c35d",
    ),
];

pub fn directory(explicit: Option<&Path>) -> Result<PathBuf> {
    model_directory(explicit, "TAPES_MODEL_DIR", MODEL_NAME, &ASSETS)
}

pub fn diarization_directory(explicit: Option<&Path>) -> Result<PathBuf> {
    model_directory(
        explicit,
        "TAPES_DIARIZATION_MODEL_DIR",
        DIARIZATION_MODEL,
        &DIARIZATION_ASSETS,
    )
}

fn model_directory(
    explicit: Option<&Path>,
    variable: &str,
    model: &str,
    assets: &[(&str, &str)],
) -> Result<PathBuf> {
    if let Some(path) = explicit {
        return Ok(path.to_owned());
    }
    if let Some(path) = env::var_os(variable).filter(|path| !path.is_empty()) {
        return Ok(PathBuf::from(path));
    }
    let data = match env::var_os("XDG_DATA_HOME").filter(|path| !path.is_empty()) {
        Some(path) => PathBuf::from(path),
        None => session::home()?.join(".local/share"),
    };
    let installed = data.join("tapes/models").join(model);
    let spike = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join(".m0/models")
        .join(model);
    Ok(if !installed.exists() && assets_available(&spike, assets) {
        spike
    } else {
        installed
    })
}

pub fn available(path: &Path) -> bool {
    assets_available(path, &ASSETS)
}

pub fn diarization_available(path: &Path) -> bool {
    assets_available(path, &DIARIZATION_ASSETS)
}

fn assets_available(path: &Path, assets: &[(&str, &str)]) -> bool {
    assets.iter().all(|(name, _)| {
        path.join(name)
            .metadata()
            .is_ok_and(|meta| meta.is_file() && meta.len() > 0)
    })
}

pub fn install(path: &Path, offline: bool) -> Result<()> {
    install_assets(path, offline, MODEL_NAME, &ASSETS)
}

pub fn install_diarization(path: &Path, offline: bool) -> Result<()> {
    install_assets(path, offline, DIARIZATION_MODEL, &DIARIZATION_ASSETS)
}

fn install_assets(path: &Path, offline: bool, model: &str, assets: &[(&str, &str)]) -> Result<()> {
    if !offline {
        session::private_dirs(path)?;
    }
    for &(name, expected) in assets {
        let destination = path.join(name);
        if destination.exists() {
            verify(&destination, expected)?;
            continue;
        }
        if offline {
            return Err(format!("missing {}", destination.display()).into());
        }
        let mut temporary = tempfile::NamedTempFile::new_in(path)?;
        let url = format!(
            "https://huggingface.co/altunenes/parakeet-rs/resolve/{REVISION}/{model}/{name}"
        );
        eprintln!("Downloading {name}");
        let status = Command::new("curl")
            .args(["--fail", "--location", "--retry", "2", "--output"])
            .arg(temporary.path())
            .arg(url)
            .status()?;
        if !status.success() {
            return Err(format!("download of {name} failed ({status})").into());
        }
        verify(temporary.path(), expected)?;
        temporary.as_file_mut().sync_all()?;
        temporary.persist_noclobber(destination)?;
    }
    File::open(path)?.sync_all()?;
    Ok(())
}

fn verify(path: &Path, expected: &str) -> Result<()> {
    let mut sha = Sha256::new();
    io::copy(&mut fs::File::open(path)?, &mut sha)?;
    if format!("{:x}", sha.finalize()) != expected {
        return Err(format!("SHA-256 mismatch: {}", path.display()).into());
    }
    Ok(())
}
