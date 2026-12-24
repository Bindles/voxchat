use crate::util;
use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;

/// Split a comma-separated wake phrase list, trimming blanks and duplicates.
/// Accept true/false, on/off, yes/no and 1/0 in the config file.
pub fn truthy(s: &str) -> bool {
    matches!(
        s.trim().to_ascii_lowercase().as_str(),
        "true" | "on" | "yes" | "1" | "enable"
    )
}

/// Split a comma-separated wake phrase list, trimming blanks and duplicates.
pub fn split_phrases(s: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for part in s.split(',') {
        let p = part.trim();
        if p.is_empty() {
            continue;
        }
        if !out.iter().any(|x| x.eq_ignore_ascii_case(p)) {
            out.push(p.to_string());
        }
    }
    out
}

/// Effective wake phrases (never empty).
pub fn wake_phrases(cfg: &Config) -> Vec<String> {
    let list = split_phrases(&cfg.wake_words.join(","));
    if !list.is_empty() {
        return list;
    }
    let w = split_phrases(&cfg.wake_word);
    if !w.is_empty() {
        let mut v = w;
        if !v.iter().any(|p| p.eq_ignore_ascii_case("buffy")) {
            v.push("buffy".into());
        }
        return v;
    }
    vec!["buffy".into()]
}

#[derive(Clone, Debug)]
pub struct Config {
    pub model: PathBuf,
    /// Speech engine: "kokoro" (default, natural) or "piper".
    pub engine: String,
    /// Voice name for the active engine (Kokoro id like af_heart, or Piper
    /// voice file name like en_US-amy-medium).
    pub voice: String,
    pub bin_dir: PathBuf,
    pub host: String,
    pub port: u16,
    pub threads: u32,
    pub language: String,
    pub source: String,
    pub rate: u32,
    pub inject_mode: String,
    /// Where dictation goes: "focused" (active window) or "freebuff" (focus the
    /// Freebuff Desktop window, type, then give focus back).
    pub inject_target: String,
    pub paste_fallback: bool,
    /// Press Enter after dictation text is typed (default false).
    pub auto_send: bool,
    pub normalize: bool,
    pub autoread: bool,
    pub muted: bool,
    /// Game mode: Caps Lock push-to-talk is off (double-tap Caps Lock toggles).
    pub game_mode: bool,
    /// Wake-word mode: always-on small KWS listens for `wake_word` on CPU.
    pub wake: bool,
    /// Primary wake phrase (first of `wake_words`; kept for old configs).
    pub wake_word: String,
    /// Wake phrases that start dictation (default pineapple, buffy).
    pub wake_words: Vec<String>,
    /// Silence after speech (ms) that ends a wake-mode utterance.
    pub wake_silence_ms: u64,
    pub notify: bool,
    pub length_scale: f32,
    pub max_record_secs: u64,
    pub use_server: bool,
    pub vad: bool,
    pub vad_model: PathBuf,
    pub watcher: PathBuf,
    pub vocab: bool,
    pub vocab_max_words: usize,
    pub learn: bool,
    pub learn_interval: u64,
}

pub const DEFAULTS: &str = "\
# VoxChat settings (key=value). Run `voxchat config set KEY VALUE` or edit by hand.
# Speech-to-text model file in ~/.local/share/voxchat/models (or a full path).
model=ggml-small.en-q5_1.bin
# Speech engine: kokoro (natural, GPU/CPU via ONNX) or piper (fast CPU).
engine=kokoro
# Voice for the active engine. Kokoro ids: af_heart, af_bella, am_michael, ...
# Piper names: en_US-amy-medium, en_US-hfc_female-medium, en_US-lessac-high, ...
# List what is installed: voxchat voices
voice=af_heart
# Recording source. Empty = default PipeWire/Pulse microphone.
source=
# Capture rate. whisper.cpp wants 16000.
rate=16000
# Language for whisper (en, auto, de, ...).
language=en
# How text reaches the app: type (wtype) or paste (clipboard + Ctrl+V).
inject_mode=type
# Where dictation goes: focused = the active window (default), freebuff = the
# Freebuff Desktop window (focus it, type, optionally Enter, then focus back).
inject_target=focused
# If typing fails, fall back to clipboard paste.
paste_fallback=true
# Press Enter right after the dictated text is typed, to send it (default off).
auto_send=false
# Normalize microphone level before transcription.
normalize=true
# Read new Freebuff Desktop replies aloud when true.
autoread=false
muted=false
# Game mode: push-to-talk (Caps Lock) is off. Double-tap Caps Lock toggles.
game_mode=false
# Wake-word mode (off by default). Small CPU keyword spotter listens for the
# wake word, then whisper transcribes until about 1 s of silence.
wake=false
# Wake phrases, comma-separated (English words the KWS BPE tokens can spell).
# Default: buffy. wake_word= stays a one-phrase alias.
wake_words=buffy
wake_word=buffy
# Silence in ms after speech that ends a wake-mode utterance.
wake_silence_ms=1000
# Desktop notifications for errors and toggles.
notify=true
# Voice speed: 1.0 normal, 0.9 faster, 1.15 slower.
length_scale=1.0
# Longest single dictation (seconds).
max_record_secs=120
# Keep whisper-server loaded for fastest replies.
use_server=true
# Voice activity detection: drops silence/noise so it never becomes text.
vad=true
vad_model=ggml-silero-v5.1.2.bin
whisper_host=127.0.0.1
whisper_port=8178
whisper_threads=6
# Personal vocabulary hint (initial prompt) for whisper: your names and terms.
vocab=true
# Cap on hint words. Keep short (120 or less) so whisper stays fast.
vocab_max_words=120
# Learn new words: from Freebuff Desktop text and from post-dictation fixes.
learn=true
# Seconds between Freebuff learning passes.
learn_interval=300
";

impl Default for Config {
    fn default() -> Self {
        let data = util::data_dir();
        let values = parse_text(DEFAULTS);
        let get = |k: &str| values.get(k).cloned().unwrap_or_default();
        let bin_dir = data.join("bin");
        let mut engine = get("engine");
        if engine.is_empty() {
            engine = "kokoro".into();
        }
        let mut voice = get("voice");
        if voice.is_empty() {
            voice = if engine == "piper" {
                "en_US-lessac-high".into()
            } else {
                "af_heart".into()
            };
        }
        Config {
            model: resolve(&data.join("models"), &get("model")),
            engine,
            voice,
            bin_dir,
            host: get("whisper_host"),
            port: get("whisper_port").parse().unwrap_or(8178),
            threads: get("whisper_threads").parse().unwrap_or(6),
            language: get("language"),
            source: get("source"),
            rate: get("rate").parse().unwrap_or(16000),
            inject_mode: get("inject_mode"),
            inject_target: {
                let t = get("inject_target").trim().to_ascii_lowercase();
                if t.is_empty() {
                    "focused".into()
                } else {
                    t
                }
            },
            paste_fallback: get("paste_fallback") != "false",
            auto_send: truthy(&get("auto_send")),
            normalize: get("normalize") != "false",
            autoread: get("autoread") == "true",
            muted: get("muted") == "true",
            game_mode: get("game_mode") == "true",
            wake: get("wake") == "true",
            wake_words: {
                let list = split_phrases(&get("wake_words"));
                if list.is_empty() {
                    vec!["buffy".into()]
                } else {
                    list
                }
            },
            wake_word: {
                let list = split_phrases(&get("wake_words"));
                list.first().cloned().unwrap_or_else(|| "buffy".into())
            },
            wake_silence_ms: get("wake_silence_ms").parse().unwrap_or(1000),
            notify: get("notify") != "false",
            length_scale: get("length_scale").parse().unwrap_or(1.0),
            max_record_secs: get("max_record_secs").parse().unwrap_or(120),
            use_server: get("use_server") != "false",
            vad: get("vad") != "false",
            vad_model: resolve(&data.join("models"), &get("vad_model")),
            watcher: data.join("freebuff-replies.cjs"),
            vocab: get("vocab") != "false",
            vocab_max_words: get("vocab_max_words").parse().unwrap_or(120),
            learn: get("learn") != "false",
            learn_interval: get("learn_interval").parse().unwrap_or(300),
        }
    }
}

fn resolve(dir: &std::path::Path, v: &str) -> PathBuf {
    if v.is_empty() {
        return PathBuf::new();
    }
    let p = util::expand_tilde(v);
    if p.is_absolute() {
        p
    } else {
        dir.join(v)
    }
}

pub fn parse_text(text: &str) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some((k, v)) = line.split_once('=') {
            let v = v.trim().trim_matches('"');
            map.insert(k.trim().to_string(), v.to_string());
        }
    }
    map
}

impl Config {
    /// Path to the active Piper voice model (`voice` may be a bare name or a path).
    pub fn piper_voice_path(&self) -> PathBuf {
        let data = util::data_dir();
        let p = resolve(&data.join("voices"), &self.voice);
        if p.extension().map(|e| e == "onnx").unwrap_or(false) {
            p
        } else {
            p.with_extension("onnx")
        }
    }

    pub fn is_kokoro(&self) -> bool {
        !matches!(self.engine.as_str(), "piper")
    }

    pub fn load() -> Config {
        let mut cfg = Config::default();
        let path = util::config_path();
        let Ok(text) = fs::read_to_string(&path) else {
            return cfg;
        };
        let map = parse_text(&text);
        let data = util::data_dir();
        let get = |k: &str| map.get(k).cloned();
        if let Some(v) = get("model") {
            cfg.model = resolve(&data.join("models"), &v);
        }
        if let Some(v) = get("engine") {
            cfg.engine = v;
        }
        if let Some(v) = get("voice") {
            cfg.voice = v;
        }
        if let Some(v) = get("source") {
            cfg.source = v;
        }
        if let Some(v) = get("rate") {
            cfg.rate = v.parse().unwrap_or(cfg.rate);
        }
        if let Some(v) = get("language") {
            cfg.language = v;
        }
        if let Some(v) = get("inject_mode") {
            cfg.inject_mode = v;
        }
        if let Some(v) = get("inject_target") {
            let t = v.trim().to_ascii_lowercase();
            cfg.inject_target = if t.is_empty() { "focused".into() } else { t };
        }
        if let Some(v) = get("paste_fallback") {
            cfg.paste_fallback = v != "false";
        }
        if let Some(v) = get("auto_send") {
            cfg.auto_send = truthy(&v);
        }
        if let Some(v) = get("normalize") {
            cfg.normalize = v != "false";
        }
        if let Some(v) = get("autoread") {
            cfg.autoread = v == "true";
        }
        if let Some(v) = get("muted") {
            cfg.muted = v == "true";
        }
        if let Some(v) = get("game_mode") {
            cfg.game_mode = v == "true";
        }
        if let Some(v) = get("wake") {
            cfg.wake = v == "true";
        }
        {
            let mut words = match get("wake_words") {
                Some(v) if !split_phrases(&v).is_empty() => split_phrases(&v),
                _ => {
                    let mut w = match get("wake_word") {
                        Some(v) if !split_phrases(&v).is_empty() => split_phrases(&v),
                        _ => vec!["buffy".to_string()],
                    };
                    // Old single-phrase configs still get the "buffy" alias.
                    if !w.iter().any(|p| p.eq_ignore_ascii_case("buffy")) {
                        w.push("buffy".into());
                    }
                    w
                }
            };
            if words.is_empty() {
                words = vec!["buffy".into()];
            }
            cfg.wake_word = words[0].clone();
            cfg.wake_words = words;
        }
        if let Some(v) = get("wake_silence_ms") {
            cfg.wake_silence_ms = v.parse().unwrap_or(cfg.wake_silence_ms);
        }
        if let Some(v) = get("notify") {
            cfg.notify = v != "false";
        }
        if let Some(v) = get("length_scale") {
            cfg.length_scale = v.parse().unwrap_or(cfg.length_scale);
        }
        if let Some(v) = get("max_record_secs") {
            cfg.max_record_secs = v.parse().unwrap_or(cfg.max_record_secs);
        }
        if let Some(v) = get("use_server") {
            cfg.use_server = v != "false";
        }
        if let Some(v) = get("vad") {
            cfg.vad = v != "false";
        }
        if let Some(v) = get("vad_model") {
            cfg.vad_model = resolve(&data.join("models"), &v);
        }
        if let Some(v) = get("whisper_host") {
            cfg.host = v;
        }
        if let Some(v) = get("whisper_port") {
            cfg.port = v.parse().unwrap_or(cfg.port);
        }
        if let Some(v) = get("whisper_threads") {
            cfg.threads = v.parse().unwrap_or(cfg.threads);
        }
        if let Some(v) = get("vocab") {
            cfg.vocab = v != "false";
        }
        if let Some(v) = get("vocab_max_words") {
            cfg.vocab_max_words = v.parse().unwrap_or(cfg.vocab_max_words);
        }
        if let Some(v) = get("learn") {
            cfg.learn = v != "false";
        }
        if let Some(v) = get("learn_interval") {
            cfg.learn_interval = v.parse().unwrap_or(cfg.learn_interval);
        }
        cfg
    }

    /// Write the default config file if it does not exist yet.
    pub fn ensure_file() {
        let path = util::config_path();
        if !path.exists() {
            util::ensure_dir(&util::config_dir());
            let _ = fs::write(&path, DEFAULTS);
        }
    }

    /// Change one key in the config file, appending it when missing.
    pub fn set_key(key: &str, value: &str) -> Result<(), String> {
        Config::ensure_file();
        let path = util::config_path();
        let text = fs::read_to_string(&path).map_err(|e| e.to_string())?;
        let mut out = String::new();
        let mut found = false;
        for line in text.lines() {
            let t = line.trim();
            if !t.starts_with('#') {
                if let Some((k, _)) = t.split_once('=') {
                    if k.trim() == key {
                        out.push_str(&format!("{}={}\n", key, value));
                        found = true;
                        continue;
                    }
                }
            }
            out.push_str(line);
            out.push('\n');
        }
        if !found {
            out.push_str(&format!("{}={}\n", key, value));
        }
        fs::write(&path, out).map_err(|e| e.to_string())
    }
}
