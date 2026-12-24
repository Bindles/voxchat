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
    match Command::new("wl-paste")
        .args(["--primary", "--no-newline"])
        .output()
    {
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

fn hyprctl(args: &[&str]) -> Option<String> {
    let out = Command::new("hyprctl").args(args).output().ok()?;
    if !out.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&out.stdout).to_string())
}

fn json_string_field(body: &str, field: &str) -> Option<String> {
    let needle = format!("\"{}\"", field);
    let pos = body.find(&needle)?;
    let rest = &body[pos + needle.len()..];
    let colon = rest.find(':')?;
    let rest = rest[colon + 1..].trim_start();
    let rest = rest.strip_prefix('"')?;
    let end = rest.find('"')?;
    Some(rest[..end].to_string())
}

/// Focus a window by Hyprland selector (for example `class:freebuff` or
/// `address:0x...`). Hyprland 0.56+ with a Lua config needs the Lua dispatcher
/// form; older hyprlang configs use the plain string form. Try both.
fn focus_window(selector: &str) -> bool {
    let escaped = selector.replace('\\', "\\\\").replace('"', "\\\"");
    let lua = format!("hl.dsp.focus({{ window = \"{}\" }})", escaped);
    if util::hypr_dispatch(&lua) {
        return true;
    }
    if let Some(out) = hyprctl(&["dispatch", "focuswindow", selector]) {
        if out.trim_start().starts_with("ok") {
            return true;
        }
    }
    if let Some(out) = hyprctl(&["dispatch", &lua]) {
        if out.trim_start().starts_with("ok") {
            return true;
        }
    }
    false
}

/// Focus the Freebuff Desktop window. Returns the previous window address so
/// it can be restored, or None when Hyprland or the window is not available.
fn focus_freebuff() -> Option<String> {
    let active = util::hypr_ipc("j/activewindow").or_else(|| hyprctl(&["activewindow", "-j"]))?;
    let prev_addr = json_string_field(&active, "address")?;
    let prev_class = json_string_field(&active, "class").unwrap_or_default();
    if prev_class.eq_ignore_ascii_case("freebuff") {
        return Some(prev_addr);
    }
    if focus_window("class:freebuff") {
        thread::sleep(Duration::from_millis(90));
        Some(prev_addr)
    } else {
        None
    }
}

fn restore_focus(addr: &str) {
    if !addr.is_empty() && addr != "0x0" {
        let arg = format!("address:{}", addr);
        let _ = focus_window(&arg);
    }
}

/// Run `f` with the configured target focused, then give focus back.
fn with_target<T>(cfg: &Config, f: impl FnOnce() -> T) -> T {
    if cfg.inject_target.eq_ignore_ascii_case("freebuff") {
        if let Some(prev) = focus_freebuff() {
            let out = f();
            thread::sleep(Duration::from_millis(90));
            restore_focus(&prev);
            return out;
        }
        util::log("inject_target=freebuff: Freebuff window not found; using focused window");
    }
    f()
}

fn inject_focused(cfg: &Config, text: &str) -> Result<&'static str, String> {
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

/// Send dictation text to the configured target (focused window by default).
pub fn inject(cfg: &Config, text: &str) -> Result<&'static str, String> {
    if text.trim().is_empty() {
        return Ok("empty");
    }
    with_target(cfg, || inject_focused(cfg, text))
}

/// Send dictation text and, when auto_send is on, press Enter in the same
/// target window before focus is given back. Returns (mode, enter_sent,
/// enter_error).
pub fn inject_and_send(cfg: &Config, text: &str) -> Result<(String, bool, Option<String>), String> {
    if text.trim().is_empty() {
        return Ok(("empty".into(), false, None));
    }
    with_target(cfg, || {
        let mode = inject_focused(cfg, text)?;
        if !cfg.auto_send {
            return Ok((mode.to_string(), false, None));
        }
        match press_enter() {
            Ok(()) => Ok((mode.to_string(), true, None)),
            Err(e) => Ok((mode.to_string(), false, Some(e))),
        }
    })
}
