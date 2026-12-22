use crate::config::Config;
use crate::util;
use std::io::Write;
use std::process::{Command, Stdio};
use std::thread;
use std::time::Duration;

pub fn read_clipboard() -> String {
    match Command::new("wl-paste").arg("--no-newline").output() {
        Ok(o) if o.status.success() => String::from_utf8_lossy(&o.stdout).to_string(),
        _ => String::new(),
    }
}

pub fn read_selection() -> String {
    match Command::new("wl-paste").args(["--primary", "--no-newline"]).output() {
        Ok(o) if o.status.success() => String::from_utf8_lossy(&o.stdout).to_string(),
        _ => String::new(),
    }
}

fn run_stdin(bin: &str, args: &[&str], input: &[u8]) -> Result<(), String> {
    let mut child = Command::new(bin)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("cannot start {}: {}", bin, e))?;
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(input);
    }
    let status = child.wait().map_err(|e| e.to_string())?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("{} exited with {}", bin, status))
    }
}

/// Press the Enter/Return key in the focused window (auto-send after dictation).
pub fn press_enter() -> Result<(), String> {
    if util::which("wtype").is_none() {
        return Err("wtype is not installed".into());
    }
    run_stdin("wtype", &["-k", "Return"], b"")
}

/// Type text into the focused window with wtype (virtual keyboard).
pub fn type_text(text: &str) -> Result<(), String> {
    if util::which("wtype").is_none() {
        return Err("wtype is not installed".into());
    }
    run_stdin("wtype", &["-"], text.as_bytes())
}

/// Paste text through the clipboard (wl-copy + Ctrl+V), then restore the clipboard.
pub fn paste_text(text: &str) -> Result<(), String> {
    let prev = Command::new("wl-paste")
        .arg("--no-newline")
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| o.stdout);
    run_stdin("wl-copy", &[], text.as_bytes())?;
    thread::sleep(Duration::from_millis(60));
    let res = run_stdin("wtype", &["-M", "ctrl", "-k", "v", "-m", "ctrl"], b"");
    thread::sleep(Duration::from_millis(140));
    match prev {
        Some(bytes) => {
            let _ = run_stdin("wl-copy", &[], &bytes);
        }
        None => {
            let _ = Command::new("wl-copy").arg("--clear").status();
        }
    }
    res
}

/// Send dictation text to the focused app.
pub fn inject(cfg: &Config, text: &str) -> Result<&'static str, String> {
    if text.trim().is_empty() {
        return Ok("empty");
    }
    let mode = cfg.inject_mode.as_str();
    if mode == "paste" {
        paste_text(text)?;
        return Ok("paste");
    }
    match type_text(text) {
        Ok(()) => Ok("type"),
        Err(e) => {
            if cfg.paste_fallback {
                paste_text(text)?;
                Ok("paste")
            } else {
                Err(e)
            }
        }
    }
}
