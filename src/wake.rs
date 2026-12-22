//! Paths and helpers for the wake-word worker (sherpa-onnx KWS + Silero VAD).
use crate::config::Config;
use crate::util;
use std::path::{Path, PathBuf};

pub const KWS_DIR_NAME: &str = "sherpa-onnx-kws-zipformer-gigaspeech-3.3M-2024-01-01";

pub fn model_dir(_cfg: &Config) -> PathBuf {
    util::data_dir().join("models").join("wake")
}

pub fn python(_cfg: &Config) -> Option<PathBuf> {
    let p = util::data_dir()
        .join("tools")
        .join("wake")
        .join("bin")
        .join("python");
    if p.exists() { Some(p) } else { None }
}

pub fn script(_cfg: &Config) -> PathBuf {
    let data = util::data_dir();
    let installed = data.join("wake-worker.py");
    if installed.exists() {
        return installed;
    }
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("lib")
        .join("wake-worker.py")
}

pub fn kws_dir(cfg: &Config) -> Option<PathBuf> {
    let dir = model_dir(cfg).join(KWS_DIR_NAME);
    if dir.join("tokens.txt").exists() {
        Some(dir)
    } else {
        None
    }
}

pub fn vad_model(cfg: &Config) -> PathBuf {
    model_dir(cfg).join("silero_vad.onnx")
}

pub fn missing_reason(cfg: &Config) -> Option<String> {
    if python(cfg).is_none() {
        return Some("wake runtime missing (run install.sh)".into());
    }
    if !script(cfg).exists() {
        return Some(format!(
            "wake worker missing at {}",
            script(cfg).display()
        ));
    }
    if kws_dir(cfg).is_none() {
        return Some(format!(
            "wake KWS model missing in {} (run install.sh)",
            model_dir(cfg).display()
        ));
    }
    if !Path::new(&vad_model(cfg)).is_file() {
        return Some(format!(
            "wake Silero VAD missing at {}",
            vad_model(cfg).display()
        ));
    }
    None
}
