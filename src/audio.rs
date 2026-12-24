use crate::config::Config;
use crate::util;
use std::io::Read;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Instant;

/// One warm recorder process: `pw-record`/`parec` runs from daemon startup and
/// keeps the PipeWire stream connected, so push-to-talk only marks a position
/// in the buffer instead of spawning a process in the key path.
struct WarmBuf {
    data: Vec<u8>,
    start: Option<usize>,
}

struct Warm {
    key: String,
    buf: Arc<Mutex<WarmBuf>>,
    child: Child,
    reader: Option<JoinHandle<()>>,
}

static WARM: Mutex<Option<Warm>> = Mutex::new(None);

fn lock_warm() -> std::sync::MutexGuard<'static, Option<Warm>> {
    WARM.lock().unwrap_or_else(|e| e.into_inner())
}

fn recorder_bin() -> Result<std::path::PathBuf, String> {
    if let Some(p) = util::which("pw-record") {
        Ok(p)
    } else if let Some(p) = util::which("parec") {
        Ok(p)
    } else {
        Err("no recorder found: install pipewire (pw-record) or pulseaudio (parec)".into())
    }
}

fn warm_key(bin: &std::path::Path, cfg: &Config) -> String {
    format!("{}|{}|{}", bin.display(), cfg.rate, cfg.source)
}

fn spawn_warm(bin: &std::path::Path, cfg: &Config) -> Result<Warm, String> {
    let name = bin
        .file_name()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| "pw-record".into());
    let is_pw = name == "pw-record";
    let mut cmd = Command::new(bin);
    if is_pw {
        cmd.args([
            "--raw",
            "--rate",
            &cfg.rate.to_string(),
            "--channels",
            "1",
            "--format",
            "s16",
        ]);
        if !cfg.source.is_empty() {
            cmd.args(["--target", &cfg.source]);
        }
        cmd.arg("-");
    } else {
        cmd.args([
            "--rate",
            &cfg.rate.to_string(),
            "--channels",
            "1",
            "--format",
            "s16le",
        ]);
        if !cfg.source.is_empty() {
            cmd.args(["-d", &cfg.source]);
        }
    }
    let mut child = cmd
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .stdin(Stdio::null())
        .spawn()
        .map_err(|e| format!("cannot start {}: {}", name, e))?;
    let mut stdout = child.stdout.take().ok_or("recorder has no stdout")?;
    let buf = Arc::new(Mutex::new(WarmBuf {
        data: Vec::with_capacity(16000 * 2 * 8),
        start: None,
    }));
    let buf2 = buf.clone();
    let reader = thread::spawn(move || {
        let mut chunk = [0u8; 16384];
        loop {
            match stdout.read(&mut chunk) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    let mut b = buf2.lock().unwrap_or_else(|e| e.into_inner());
                    if b.start.is_some() {
                        b.data.extend_from_slice(&chunk[..n]);
                    }
                }
            }
        }
    });
    Ok(Warm {
        key: warm_key(bin, cfg),
        buf,
        child,
        reader: Some(reader),
    })
}

fn drop_warm(warm: Warm) {
    let mut warm = warm;
    let _ = warm.child.kill();
    let _ = warm.child.wait();
    if let Some(h) = warm.reader.take() {
        let _ = h.join();
    }
}

/// Start the recorder at daemon startup so the audio stream is already
/// connected before the first push-to-talk press. Safe to call repeatedly.
pub fn prewarm(cfg: &Config) {
    let Ok(bin) = recorder_bin() else { return };
    let key = warm_key(&bin, cfg);
    let mut guard = lock_warm();
    if let Some(w) = guard.as_ref() {
        if w.key == key {
            return;
        }
    }
    if let Some(old) = guard.take() {
        drop_warm(old);
    }
    match spawn_warm(&bin, cfg) {
        Ok(w) => *guard = Some(w),
        Err(e) => util::log(&format!("audio warm-up failed: {}", e)),
    }
}

fn ensure_warm(cfg: &Config) -> Result<(), String> {
    let bin = recorder_bin()?;
    let key = warm_key(&bin, cfg);
    let mut guard = lock_warm();
    let replace = match guard.as_mut() {
        Some(w) => w.key != key || matches!(w.child.try_wait(), Ok(Some(_))),
        None => true,
    };
    if replace {
        if let Some(old) = guard.take() {
            drop_warm(old);
        }
        let w = spawn_warm(&bin, cfg)?;
        *guard = Some(w);
    }
    Ok(())
}

/// Begin a recording. Returns the start instant; any earlier idle audio is
/// dropped. The warm recorder keeps running after stop/cancel.
pub fn record_start(cfg: &Config) -> Result<Instant, String> {
    ensure_warm(cfg)?;
    let started = Instant::now();
    let guard = lock_warm();
    if let Some(w) = guard.as_ref() {
        let mut b = w.buf.lock().unwrap_or_else(|e| e.into_inner());
        b.data.clear();
        b.start = Some(0);
    }
    Ok(started)
}

/// Take the audio recorded since `record_start` and clear the buffer.
pub fn record_stop() -> Vec<u8> {
    let guard = lock_warm();
    let Some(w) = guard.as_ref() else {
        return Vec::new();
    };
    let mut b = w.buf.lock().unwrap_or_else(|e| e.into_inner());
    let out = match b.start.take() {
        Some(i) if i <= b.data.len() => b.data[i..].to_vec(),
        _ => Vec::new(),
    };
    b.data.clear();
    out
}

/// Drop the current recording without transcribing.
pub fn record_cancel() {
    let guard = lock_warm();
    if let Some(w) = guard.as_ref() {
        let mut b = w.buf.lock().unwrap_or_else(|e| e.into_inner());
        b.start = None;
        b.data.clear();
    }
}

/// Stop the warm recorder (daemon shutdown).
pub fn stop_warm() {
    let mut guard = lock_warm();
    if let Some(w) = guard.take() {
        drop_warm(w);
    }
}

/// Apply gain normalization to raw s16le PCM. No-op when silent.
pub fn normalize_pcm(pcm: &[u8]) -> Vec<u8> {
    let n = pcm.len() / 2;
    if n == 0 {
        return Vec::new();
    }
    let samples: Vec<i16> = pcm
        .chunks_exact(2)
        .map(|c| i16::from_le_bytes([c[0], c[1]]))
        .collect();
    let mut sum_sq: f64 = 0.0;
    let mut peak: f64 = 0.0;
    for &s in &samples {
        let v = s as f64;
        sum_sq += v * v;
        if v.abs() > peak {
            peak = v.abs();
        }
    }
    let rms = (sum_sq / n as f64).sqrt();
    if rms < 20.0 {
        return pcm.to_vec(); // near silence: leave it alone
    }
    let target = 0.10 * 32767.0; // about -20 dBFS
    let mut gain = target / rms;
    // Do not amplify noise floor too much, and protect against clipping.
    gain = gain.clamp(0.25, 12.0);
    if peak * gain > 32767.0 {
        gain = 32767.0 / peak;
    }
    if (gain - 1.0).abs() < 0.05 {
        return pcm.to_vec();
    }
    let mut out = Vec::with_capacity(pcm.len());
    for &s in &samples {
        let v = (s as f64 * gain).round().clamp(-32768.0, 32767.0) as i16;
        out.extend_from_slice(&v.to_le_bytes());
    }
    out
}

/// Build a canonical 44-byte WAV header for mono s16le PCM.
pub fn wav_bytes(pcm: &[u8], rate: u32) -> Vec<u8> {
    let data_len = pcm.len() as u32;
    let mut w = Vec::with_capacity(44 + pcm.len());
    w.extend_from_slice(b"RIFF");
    w.extend_from_slice(&(36 + data_len).to_le_bytes());
    w.extend_from_slice(b"WAVEfmt ");
    w.extend_from_slice(&16u32.to_le_bytes());
    w.extend_from_slice(&1u16.to_le_bytes()); // PCM
    w.extend_from_slice(&1u16.to_le_bytes()); // mono
    w.extend_from_slice(&rate.to_le_bytes());
    w.extend_from_slice(&(rate * 2).to_le_bytes());
    w.extend_from_slice(&2u16.to_le_bytes());
    w.extend_from_slice(&16u16.to_le_bytes());
    w.extend_from_slice(b"data");
    w.extend_from_slice(&data_len.to_le_bytes());
    w.extend_from_slice(pcm);
    w
}

/// Shared playback slot so a stop key can kill synth/player processes.
#[derive(Clone, Default)]
pub struct PlayerSlot(pub Arc<Mutex<Option<u32>>>);

impl PlayerSlot {
    pub fn set(&self, pid: u32) {
        *self.0.lock().unwrap_or_else(|e| e.into_inner()) = Some(pid);
    }
    pub fn clear(&self) {
        *self.0.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }
    pub fn kill(&self) {
        let pid = self.0.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(p) = pid {
            util::terminate(p);
        }
    }
}
