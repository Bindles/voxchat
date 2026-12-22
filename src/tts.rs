use crate::audio::PlayerSlot;
use crate::config::Config;
use crate::util;
use std::fs;
use std::io::Write;
use std::process::{Command, Stdio};

/// Turn markdown-ish assistant text into clean prose for speech.
pub fn clean_for_speech(input: &str) -> String {
    let mut out_lines: Vec<String> = Vec::new();
    let mut in_code = false;
    for raw_line in input.lines() {
        let line = raw_line.trim_end();
        let trimmed = line.trim();
        if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            if !in_code {
                in_code = true;
                out_lines.push("(code block)".into());
            } else {
                in_code = false;
            }
            continue;
        }
        if in_code {
            continue;
        }
        if trimmed.is_empty() {
            continue;
        }
        // Horizontal rules and table separators.
        let only_rule_chars = trimmed
            .chars()
            .all(|c| matches!(c, '-' | '*' | '_' | '=' | '|' | ':' | ' '));
        if only_rule_chars && trimmed.chars().any(|c| matches!(c, '-' | '=' | '_')) {
            continue;
        }
        // Headings, quotes, list markers.
        let mut s = trimmed.to_string();
        while s.starts_with('#') {
            s.remove(0);
        }
        s = s.trim().to_string();
        while s.starts_with('>') {
            s.remove(0);
            s = s.trim().to_string();
        }
        if s.starts_with("- ") || s.starts_with("* ") || s.starts_with("+ ") {
            s = s[2..].trim().to_string();
        } else {
            // Ordered list "12. text"
            let digits: String = s.chars().take_while(|c| c.is_ascii_digit()).collect();
            if !digits.is_empty() {
                let rest = &s[digits.len()..];
                if let Some(r) = rest.strip_prefix(". ").or_else(|| rest.strip_prefix(") ")) {
                    s = r.trim().to_string();
                }
            }
        }
        if s.is_empty() {
            continue;
        }
        let s = strip_inline(&s);
        let s = s.trim().trim_start_matches('|').trim_end_matches('|').replace('|', ", ");
        let s = collapse_spaces(&s);
        if !s.is_empty() {
            out_lines.push(s);
        }
    }
    out_lines.join("\n")
}

fn strip_inline(s: &str) -> String {
    // Markdown links and images: [text](url) -> text, ![alt](url) -> alt
    let chars: Vec<char> = s.chars().collect();
    let mut out = String::with_capacity(s.len());
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '[' {
            // find closing ] then (
            let mut j = i + 1;
            let mut depth = 1;
            while j < chars.len() {
                if chars[j] == '[' {
                    depth += 1;
                } else if chars[j] == ']' {
                    depth -= 1;
                    if depth == 0 {
                        break;
                    }
                }
                j += 1;
            }
            if j < chars.len() && j + 1 < chars.len() && chars[j + 1] == '(' {
                let mut k = j + 2;
                let mut pd = 1;
                while k < chars.len() {
                    if chars[k] == '(' {
                        pd += 1;
                    } else if chars[k] == ')' {
                        pd -= 1;
                        if pd == 0 {
                            break;
                        }
                    }
                    k += 1;
                }
                if k < chars.len() {
                    let text: String = chars[i + 1..j].iter().collect();
                    out.push_str(&strip_inline(&text));
                    i = k + 1;
                    continue;
                }
            }
        }
        if chars[i] == '<' {
            // Drop simple HTML tags.
            if let Some(end) = chars[i..].iter().position(|&c| c == '>') {
                let inner: String = chars[i + 1..i + end].iter().collect();
                if !inner.is_empty()
                    && inner
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '/' | '=' | '"' | '\'' | ' ' | '-' | '_' | '#' | ':' | '.'))
                    && inner.chars().next().map(|c| c.is_ascii_alphabetic() || c == '/').unwrap_or(false)
                {
                    i += end + 1;
                    continue;
                }
            }
        }
        out.push(chars[i]);
        i += 1;
    }
    let mut s = out;
    for ch in ['*', '`', '~', '_', '^'] {
        s = s.replace(ch, "");
    }
    s = s.replace("&amp;", "and");
    s = s.replace("&lt;", "less than");
    s = s.replace("&gt;", "greater than");
    s = s.replace("&quot;", "\"");
    s = s.replace("&#39;", "'");
    s = s.replace("e.g.", "for example");
    s = s.replace("E.g.", "For example");
    s = s.replace("i.e.", "that is");
    s = s.replace("I.e.", "That is");
    s = s.replace("etc.", "etcetera");
    s = s.replace("->", " to ");
    s = s.replace("=>", " to ");
    s = s.replace('→', " to ");
    s = s.replace("&", " and ");
    s = s.replace('%', " percent");
    s
}

fn collapse_spaces(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut space = false;
    for ch in s.chars() {
        if ch == ' ' || ch == '\t' {
            if !space && !out.is_empty() {
                out.push(' ');
            }
            space = true;
        } else {
            space = false;
            out.push(ch);
        }
    }
    out.trim().to_string()
}

/// Split cleaned text into speakable chunks (lower latency, easy barge-in).
pub fn chunks(text: &str) -> Vec<String> {
    let mut pieces: Vec<String> = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let mut cur = String::new();
        for ch in line.chars() {
            cur.push(ch);
            let end_sentence = matches!(ch, '.' | '!' | '?' | ';' | ':' | '…');
            if end_sentence && cur.chars().count() >= 20 {
                pieces.push(cur.trim().to_string());
                cur.clear();
            }
        }
        if !cur.trim().is_empty() {
            pieces.push(cur.trim().to_string());
        }
    }
    // Merge very short pieces, split very long ones at spaces.
    let mut out: Vec<String> = Vec::new();
    let mut cur = String::new();
    for p in pieces {
        if !cur.is_empty() {
            cur.push(' ');
        }
        cur.push_str(&p);
        if cur.chars().count() >= 220 {
            split_long(&cur, &mut out);
            cur.clear();
        }
    }
    if !cur.trim().is_empty() {
        out.push(cur.trim().to_string());
    }
    out
}

fn split_long(s: &str, out: &mut Vec<String>) {
    let mut rest = s.trim();
    while rest.chars().count() > 320 {
        // find a break near 300 chars
        let mut cut = 0;
        let mut count = 0;
        for (idx, ch) in rest.char_indices() {
            count += 1;
            if count > 300 && (ch == ' ' || ch == ',' || ch == '.' || ch == ';') {
                cut = idx;
                break;
            }
            if count > 380 {
                cut = idx;
                break;
            }
        }
        if cut == 0 {
            break;
        }
        out.push(rest[..cut].trim().to_string());
        rest = rest[cut..].trim();
    }
    if !rest.is_empty() {
        out.push(rest.to_string());
    }
}

pub fn piper_bin(cfg: &Config) -> Option<std::path::PathBuf> {
    let local = cfg.bin_dir.join("piper");
    if local.exists() {
        Some(local)
    } else {
        util::which("piper")
    }
}

/// Synthesize one chunk to a WAV file with Piper.
pub fn synth(cfg: &Config, text: &str, wav: &std::path::Path, slot: &PlayerSlot) -> Result<(), String> {
    if cfg.is_kokoro() {
        return synth_kokoro(cfg, text, wav, slot);
    }
    synth_piper(cfg, text, wav, slot)
}

pub fn kokoro_python(_cfg: &Config) -> Option<std::path::PathBuf> {
    let p = util::data_dir()
        .join("tools")
        .join("kokoro")
        .join("bin")
        .join("python");
    if p.exists() { Some(p) } else { None }
}

pub fn kokoro_script(cfg: &Config) -> std::path::PathBuf {
    let _ = cfg;
    let data = util::data_dir();
    let installed = data.join("kokoro-tts.py");
    if installed.exists() {
        return installed;
    }
    let repo = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("lib")
        .join("kokoro-tts.py");
    repo
}

pub fn kokoro_model_dir(cfg: &Config) -> std::path::PathBuf {
    let _ = cfg;
    util::data_dir().join("models").join("kokoro")
}

/// Extra shared-library paths for the NVIDIA wheel packages inside the Kokoro
/// tool venv (CUDA 13 onnxruntime-gpu). Empty when the CPU wheel is installed.
fn kokoro_cuda_lib_dirs(cfg: &Config) -> Vec<std::path::PathBuf> {
    let _ = cfg;
    let tools = util::data_dir().join("tools").join("kokoro");
    let lib = tools.join("lib");
    let mut dirs = Vec::new();
    let Ok(entries) = fs::read_dir(&lib) else {
        return dirs;
    };
    for e in entries.flatten() {
        let name = e.file_name();
        let name = name.to_string_lossy();
        if !name.starts_with("python") {
            continue;
        }
        let nvidia = e.path().join("site-packages").join("nvidia");
        let Ok(pkgs) = fs::read_dir(&nvidia) else { continue };
        for p in pkgs.flatten() {
            let d = p.path().join("lib");
            if d.is_dir() {
                dirs.push(d);
            }
            if p.file_name() == "cudnn" {
                let d2 = p.path().join("lib");
                if d2.is_dir() && !dirs.contains(&d2) {
                    dirs.push(d2);
                }
            }
        }
    }
    dirs
}

struct KokoroWorker {
    child: std::process::Child,
    stdin: std::process::ChildStdin,
    stdout: std::io::BufReader<std::process::ChildStdout>,
}

static KOKORO_WORKER: std::sync::Mutex<Option<KokoroWorker>> = std::sync::Mutex::new(None);

fn spawn_kokoro(cfg: &Config) -> Result<KokoroWorker, String> {
    use std::io::BufRead;
    let python = kokoro_python(cfg).ok_or("kokoro runtime not installed (run install.sh)")?;
    let script = kokoro_script(cfg);
    if !script.exists() {
        return Err(format!("kokoro worker script missing at {}", script.display()));
    }
    let model = kokoro_model_dir(cfg).join("kokoro-v1.0.onnx");
    let voices = kokoro_model_dir(cfg).join("voices-v1.0.bin");
    if !model.exists() || !voices.exists() {
        return Err(format!(
            "kokoro models missing in {} (run install.sh)",
            kokoro_model_dir(cfg).display()
        ));
    }
    let mut cmd = Command::new(&python);
    cmd.args([
        script.to_string_lossy().as_ref(),
        "--serve",
        "--model",
        model.to_string_lossy().as_ref(),
        "--voices",
        voices.to_string_lossy().as_ref(),
    ])
    .stdin(Stdio::piped())
    .stdout(Stdio::piped())
    .stderr(Stdio::null());
    let dirs = kokoro_cuda_lib_dirs(cfg);
    if !dirs.is_empty() {
        let extra = dirs
            .iter()
            .map(|d| d.to_string_lossy().to_string())
            .collect::<Vec<_>>()
            .join(":");
        let old = std::env::var("LD_LIBRARY_PATH").unwrap_or_default();
        let joined = if old.is_empty() {
            extra
        } else {
            format!("{}:{}", extra, old)
        };
        cmd.env("LD_LIBRARY_PATH", joined);
    }
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("cannot start kokoro worker: {}", e))?;
    let stdin = child.stdin.take().ok_or("kokoro worker has no stdin")?;
    let stdout = child.stdout.take().ok_or("kokoro worker has no stdout")?;
    let mut reader = std::io::BufReader::new(stdout);
    let mut line = String::new();
    match reader.read_line(&mut line) {
        Ok(n) if n > 0 && line.contains("\"ready\"") => {}
        _ => {
            let _ = child.kill();
            let _ = child.wait();
            return Err(format!("kokoro worker failed to start: {}", line.trim()));
        }
    }
    Ok(KokoroWorker {
        child,
        stdin,
        stdout: reader,
    })
}

fn json_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 8);
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out
}

fn synth_kokoro(cfg: &Config, text: &str, wav: &std::path::Path, _slot: &PlayerSlot) -> Result<(), String> {
    use std::io::BufRead;
    let speed = if cfg.length_scale > 0.0 {
        (1.0 / cfg.length_scale).clamp(0.5, 2.0)
    } else {
        1.0
    };
    let job = format!(
        "{{\"text\":\"{}\",\"voice\":\"{}\",\"speed\":{:.2},\"out\":\"{}\"}}\n",
        json_escape(text),
        json_escape(&cfg.voice),
        speed,
        json_escape(&wav.to_string_lossy()),
    );
    let mut guard = KOKORO_WORKER.lock().unwrap_or_else(|e| e.into_inner());
    for attempt in 0..2 {
        if guard.is_none() {
            match spawn_kokoro(cfg) {
                Ok(w) => *guard = Some(w),
                Err(e) => return Err(e),
            }
        }
        let w = guard.as_mut().unwrap();
        let write_ok = w
            .stdin
            .write_all(job.as_bytes())
            .and_then(|_| w.stdin.flush());
        let mut reply = String::new();
        let read_res = if write_ok.is_ok() {
            w.stdout.read_line(&mut reply)
        } else {
            Ok(0)
        };
        match read_res {
            Ok(n) if n > 0 => {
                if reply.contains("\"ok\": true") {
                    if wav.exists() {
                        return Ok(());
                    }
                    return Err("kokoro wrote no audio".into());
                }
                // Model/voice errors are real errors; do not respawn for those.
                if reply.contains("\"ok\": false") && !reply.contains("load failed") {
                    return Err(format!("kokoro failed: {}", reply.trim()));
                }
                // Worker failed to load or died: drop it and retry once.
            }
            _ => {}
        }
        if let Some(mut w) = guard.take() {
            let _ = w.child.kill();
            let _ = w.child.wait();
        }
        if attempt == 1 {
            return Err(format!("kokoro worker failed: {}", reply.trim()));
        }
    }
    Err("kokoro worker failed".into())
}

fn synth_piper(cfg: &Config, text: &str, wav: &std::path::Path, slot: &PlayerSlot) -> Result<(), String> {
    let bin = piper_bin(cfg).ok_or("piper is not installed")?;
    let voice = cfg.piper_voice_path();
    if !voice.exists() {
        return Err(format!("voice model not found at {}", voice.display()));
    }
    let mut child = Command::new(&bin)
        .args([
            "-m",
            &voice.to_string_lossy(),
            "-f",
            &wav.to_string_lossy(),
            "--length-scale",
            &format!("{:.2}", cfg.length_scale),
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("cannot start piper: {}", e))?;
    slot.set(child.id());
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(text.as_bytes());
        let _ = stdin.write_all(b"\n");
    }
    let status = child.wait().map_err(|e| e.to_string())?;
    slot.clear();
    if !status.success() {
        return Err(format!("piper failed: {}", status));
    }
    if !wav.exists() {
        return Err("piper wrote no audio".into());
    }
    Ok(())
}

/// Play a WAV file to the default output.
pub fn play(cfg: &Config, wav: &std::path::Path, slot: &PlayerSlot) -> Result<(), String> {
    let player = if util::which("paplay").is_some() {
        "paplay"
    } else if util::which("pw-play").is_some() {
        "pw-play"
    } else {
        return Err("no audio player (paplay/pw-play) found".into());
    };
    let _ = cfg;
    let mut child = Command::new(player)
        .arg(wav)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("cannot start {}: {}", player, e))?;
    slot.set(child.id());
    let _ = child.wait();
    slot.clear();
    Ok(())
}

/// Load the Kokoro worker (and warm CUDA kernels) at daemon start so the
/// first reply does not pay model load time.
pub fn warmup(cfg: &Config) {
    if !cfg.is_kokoro() {
        return;
    }
    let wav = util::runtime_dir().join("kokoro-warmup.wav");
    let slot = PlayerSlot::default();
    match synth_kokoro(cfg, "Ready.", &wav, &slot) {
        Ok(()) => {
            util::log("kokoro worker ready");
            remove_quiet(&wav);
        }
        Err(e) => util::log(&format!("kokoro warmup failed: {}", e)),
    }
}

pub fn temp_wav(counter: u64) -> std::path::PathBuf {
    let dir = util::runtime_dir();
    util::ensure_dir(&dir);
    dir.join(format!("tts-{}-{}.wav", std::process::id(), counter))
}

pub fn remove_quiet(p: &std::path::Path) {
    let _ = fs::remove_file(p);
}
