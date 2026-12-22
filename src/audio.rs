use crate::config::Config;
use crate::util;
use std::io::Read;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Instant;

pub struct Recording {
    pub child: Child,
    pub reader: Option<thread::JoinHandle<Vec<u8>>>,
    pub started: Instant,
}

/// Start recording from the configured (or default) PulseAudio/PipeWire source.
/// Audio is raw signed 16-bit little-endian mono PCM at cfg.rate.
pub fn start(cfg: &Config) -> Result<Recording, String> {
    let rec_bin = if util::which("pw-record").is_some() {
        "pw-record"
    } else if util::which("parec").is_some() {
        "parec"
    } else {
        return Err("no recorder found: install pipewire (pw-record) or pulseaudio (parec)".into());
    };

    let mut cmd = Command::new(rec_bin);
    if rec_bin == "pw-record" {
        // --raw is required when writing to stdout ("-"). Without it pw-record
        // writes a wrapped/corrupt stream that whisper's VAD rejects as silence.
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
        .map_err(|e| format!("cannot start {}: {}", rec_bin, e))?;

    let mut stdout = child.stdout.take().ok_or("recorder has no stdout")?;
    let reader = thread::spawn(move || {
        let mut buf = Vec::with_capacity(16000 * 2 * 8);
        let mut chunk = [0u8; 8192];
        loop {
            match stdout.read(&mut chunk) {
                Ok(0) | Err(_) => break,
                Ok(n) => buf.extend_from_slice(&chunk[..n]),
            }
        }
        buf
    });

    Ok(Recording {
        child,
        reader: Some(reader),
        started: Instant::now(),
    })
}

impl Recording {
    /// Stop the recorder and return raw PCM bytes.
    pub fn stop(mut self) -> Vec<u8> {
        let _ = self.child.kill();
        let _ = self.child.wait();
        match self.reader.take() {
            Some(h) => h.join().unwrap_or_default(),
            None => Vec::new(),
        }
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
