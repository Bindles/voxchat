use crate::config::Config;
use crate::util;
use crate::vocab;
use std::fs;
use std::io::{Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::process::{Child, Command, Stdio};
use std::time::Duration;

/// Short speech clip (0.68 s, 16 kHz mono PCM16) used once at startup to compile
/// the Vulkan pipeline, and as a fallback heartbeat when `voxchat-gpuheat` is
/// not installed. The first inference after GPU idle pays a clock-ramp penalty.
pub const WARMUP_WAV: &[u8] = include_bytes!("../samples/warmup.wav");

/// Send the warm-up clip to whisper-server. Errors are ignored: this is only a
/// latency trick and must never affect dictation.
pub fn warmup(cfg: &Config) {
    if !cfg.use_server {
        return;
    }
    let _ = transcribe_server(cfg, WARMUP_WAV);
}

fn server_bin(cfg: &Config) -> std::path::PathBuf {
    cfg.bin_dir.join("whisper-server")
}

fn cli_bin(cfg: &Config) -> std::path::PathBuf {
    cfg.bin_dir.join("whisper-cli")
}

pub fn start_server(cfg: &Config) -> Result<Child, String> {
    let bin = server_bin(cfg);
    if !bin.exists() {
        return Err(format!("whisper-server not found at {}", bin.display()));
    }
    if !cfg.model.exists() {
        return Err(format!(
            "whisper model not found at {}",
            cfg.model.display()
        ));
    }
    util::ensure_dir(&util::state_dir());
    let log_path = util::state_dir().join("whisper-server.log");
    let log = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log_path)
        .map_err(|e| e.to_string())?;
    let log2 = log.try_clone().map_err(|e| e.to_string())?;
    let mut cmd = Command::new(&bin);
    cmd.args([
        "-m",
        &cfg.model.to_string_lossy(),
        "--host",
        &cfg.host,
        "--port",
        &cfg.port.to_string(),
        "-t",
        &cfg.threads.to_string(),
    ])
    .stdin(Stdio::null())
    .stdout(Stdio::from(log))
    .stderr(Stdio::from(log2));
    if cfg.vad && cfg.vad_model.exists() {
        cmd.args(["--vad", "-vm", &cfg.vad_model.to_string_lossy()]);
    }
    if let Some(dir) = bin.parent() {
        cmd.env("LD_LIBRARY_PATH", dir);
    }
    cmd.spawn()
        .map_err(|e| format!("cannot start whisper-server: {}", e))
}

pub fn server_ready(cfg: &Config) -> bool {
    let addr = format!("{}:{}", cfg.host, cfg.port);
    let Ok(mut stream) = TcpStream::connect_timeout(
        &match addr.to_socket_addrs().ok().and_then(|mut it| it.next()) {
            Some(a) => a,
            None => return false,
        },
        Duration::from_millis(250),
    ) else {
        return false;
    };
    let _ = stream.set_read_timeout(Some(Duration::from_millis(500)));
    let _ = stream.set_write_timeout(Some(Duration::from_millis(500)));
    let req = format!(
        "GET / HTTP/1.1\r\nHost: {}\r\nConnection: close\r\n\r\n",
        addr
    );
    if stream.write_all(req.as_bytes()).is_err() {
        return false;
    }
    let mut buf = [0u8; 64];
    match stream.read(&mut buf) {
        Ok(n) if n > 0 => {
            String::from_utf8_lossy(&buf[..n]).starts_with("HTTP/1.1 200")
                || String::from_utf8_lossy(&buf[..n]).starts_with("HTTP/1.0 200")
        }
        _ => false,
    }
}

pub fn wait_ready(cfg: &Config, secs: u64) -> bool {
    let start = std::time::Instant::now();
    while start.elapsed() < Duration::from_secs(secs) {
        if server_ready(cfg) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(150));
    }
    false
}

fn json_unescape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('n') => out.push('\n'),
            Some('t') => out.push('\t'),
            Some('r') => out.push('\r'),
            Some('b') => out.push('\u{0008}'),
            Some('f') => out.push('\u{000c}'),
            Some('"') => out.push('"'),
            Some('\\') => out.push('\\'),
            Some('/') => out.push('/'),
            Some('u') => {
                let hex: String = chars.by_ref().take(4).collect();
                if let Ok(v) = u32::from_str_radix(&hex, 16) {
                    if let Some(ch) = char::from_u32(v) {
                        out.push(ch);
                    }
                }
            }
            Some(other) => out.push(other),
            None => break,
        }
    }
    out
}

/// Extract the "text" string from whisper-server's JSON response.
pub fn parse_text_field(body: &str) -> Option<String> {
    let bytes = body.as_bytes();
    let needle = b"\"text\"";
    let pos = body.find(std::str::from_utf8(needle).ok()?)?;
    let mut i = pos + needle.len();
    while i < bytes.len() && (bytes[i] as char).is_ascii_whitespace() {
        i += 1;
    }
    if i >= bytes.len() || bytes[i] != b':' {
        return None;
    }
    i += 1;
    while i < bytes.len() && (bytes[i] as char).is_ascii_whitespace() {
        i += 1;
    }
    if i >= bytes.len() || bytes[i] != b'"' {
        if body[i..].starts_with("null") {
            return Some(String::new());
        }
        return None;
    }
    i += 1;
    let start = i;
    let mut escaped = false;
    while i < bytes.len() {
        let b = bytes[i];
        if escaped {
            escaped = false;
        } else if b == b'\\' {
            escaped = true;
        } else if b == b'"' {
            let raw = &body[start..i];
            return Some(json_unescape(raw));
        }
        i += 1;
    }
    None
}

fn form_field(body: &mut Vec<u8>, boundary: &str, name: &str, value: &str) {
    body.extend_from_slice(
        format!(
            "--{}\r\nContent-Disposition: form-data; name=\"{}\"\r\n\r\n{}\r\n",
            boundary, name, value
        )
        .as_bytes(),
    );
}

/// POST a WAV file to whisper-server /inference and return the transcript.
pub fn transcribe_server(cfg: &Config, wav: &[u8]) -> Result<String, String> {
    let addr = format!("{}:{}", cfg.host, cfg.port);
    let sock = addr
        .to_socket_addrs()
        .map_err(|e| e.to_string())?
        .next()
        .ok_or("cannot resolve whisper server address")?;
    let mut stream = TcpStream::connect_timeout(&sock, Duration::from_millis(800))
        .map_err(|e| format!("whisper-server not reachable: {}", e))?;
    let _ = stream.set_read_timeout(Some(Duration::from_secs(120)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(20)));

    let boundary = "----voxchatBoundary7d91";
    let mut body: Vec<u8> = Vec::with_capacity(wav.len() + 1024);
    body.extend_from_slice(
        format!(
            "--{}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"audio.wav\"\r\nContent-Type: audio/wav\r\n\r\n",
            boundary
        )
        .as_bytes(),
    );
    body.extend_from_slice(wav);
    body.extend_from_slice(b"\r\n");
    form_field(&mut body, boundary, "response_format", "json");
    form_field(&mut body, boundary, "temperature", "0.0");
    form_field(&mut body, boundary, "temperature_inc", "0.0");
    form_field(&mut body, boundary, "no_timestamps", "true");
    if !cfg.language.is_empty() {
        form_field(&mut body, boundary, "language", &cfg.language);
    }
    let prompt = vocab::build_prompt(cfg);
    if !prompt.is_empty() {
        form_field(&mut body, boundary, "prompt", &prompt);
    }
    body.extend_from_slice(format!("--{}--\r\n", boundary).as_bytes());

    let head = format!(
        "POST /inference HTTP/1.1\r\nHost: {}\r\nContent-Type: multipart/form-data; boundary={}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        addr,
        boundary,
        body.len()
    );
    stream
        .write_all(head.as_bytes())
        .map_err(|e| e.to_string())?;
    stream.write_all(&body).map_err(|e| e.to_string())?;
    let _ = stream.flush();

    let mut resp = Vec::new();
    stream.read_to_end(&mut resp).map_err(|e| e.to_string())?;
    let text = String::from_utf8_lossy(&resp);
    let (headers, body) = text.split_once("\r\n\r\n").ok_or_else(|| {
        format!(
            "bad whisper-server response: {}",
            text.chars().take(160).collect::<String>()
        )
    })?;
    if !headers.starts_with("HTTP/1.1 200") && !headers.starts_with("HTTP/1.0 200") {
        return Err(format!(
            "whisper-server error: {}",
            body.chars().take(200).collect::<String>()
        ));
    }
    parse_text_field(body).ok_or_else(|| {
        format!(
            "no text in whisper-server reply: {}",
            body.chars().take(200).collect::<String>()
        )
    })
}

/// Fallback: one-shot whisper-cli on a temporary WAV file.
pub fn transcribe_cli(cfg: &Config, wav: &[u8]) -> Result<String, String> {
    let bin = cli_bin(cfg);
    if !bin.exists() {
        return Err(format!("whisper-cli not found at {}", bin.display()));
    }
    util::ensure_dir(&util::runtime_dir());
    let wav_path = util::runtime_dir().join(format!("stt-{}.wav", std::process::id()));
    fs::write(&wav_path, wav).map_err(|e| e.to_string())?;
    let mut cmd = Command::new(&bin);
    cmd.args([
        "-m",
        &cfg.model.to_string_lossy(),
        "-f",
        &wav_path.to_string_lossy(),
        "-nt",
        "-np",
        "-t",
        &cfg.threads.to_string(),
    ]);
    if !cfg.language.is_empty() {
        cmd.args(["-l", &cfg.language]);
    }
    if cfg.vad && cfg.vad_model.exists() {
        cmd.args(["--vad", "-vm", &cfg.vad_model.to_string_lossy()]);
    }
    let prompt = vocab::build_prompt(cfg);
    if !prompt.is_empty() {
        cmd.args(["--prompt", &prompt]);
    }
    if let Some(dir) = bin.parent() {
        cmd.env("LD_LIBRARY_PATH", dir);
    }
    let out = cmd.output();
    let _ = fs::remove_file(&wav_path);
    let out = out.map_err(|e| format!("cannot run whisper-cli: {}", e))?;
    if !out.status.success() {
        return Err(format!(
            "whisper-cli failed: {}",
            String::from_utf8_lossy(&out.stderr)
                .chars()
                .take(200)
                .collect::<String>()
        ));
    }
    let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
    Ok(text)
}
