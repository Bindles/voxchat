use std::collections::HashMap;
use std::env;
use std::fs;
use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::process::Command;
use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

static LOG_LOCK: Mutex<()> = Mutex::new(());
static WHICH_CACHE: Mutex<Option<HashMap<String, Option<PathBuf>>>> = Mutex::new(None);

/// Run a Hyprland IPC command directly on the compositor socket (no process
/// spawn). Returns None when Hyprland is not available.
pub fn hypr_ipc(cmd: &str) -> Option<String> {
    let sig = env::var("HYPRLAND_INSTANCE_SIGNATURE").ok()?;
    if sig.is_empty() {
        return None;
    }
    let runtime = env::var("XDG_RUNTIME_DIR").ok()?;
    let path = PathBuf::from(runtime)
        .join("hypr")
        .join(sig)
        .join(".socket.sock");
    let mut stream = UnixStream::connect(path).ok()?;
    let _ = stream.set_read_timeout(Some(Duration::from_millis(700)));
    let _ = stream.set_write_timeout(Some(Duration::from_millis(300)));
    stream.write_all(cmd.as_bytes()).ok()?;
    let _ = stream.shutdown(std::net::Shutdown::Write);
    let mut out = String::new();
    stream.read_to_string(&mut out).ok()?;
    Some(out)
}

/// Run a Hyprland Lua dispatcher through IPC. True when the compositor replies ok.
pub fn hypr_dispatch(lua: &str) -> bool {
    hypr_ipc(&format!("dispatch {}", lua))
        .map(|r| r.trim_start().starts_with("ok"))
        .unwrap_or(false)
}

pub fn home() -> PathBuf {
    PathBuf::from(env::var("HOME").unwrap_or_else(|_| "/tmp".into()))
}

pub fn data_dir() -> PathBuf {
    home().join(".local/share/voxchat")
}

pub fn config_dir() -> PathBuf {
    home().join(".config/voxchat")
}

pub fn config_path() -> PathBuf {
    config_dir().join("config")
}

pub fn runtime_dir() -> PathBuf {
    if let Ok(x) = env::var("XDG_RUNTIME_DIR") {
        if !x.is_empty() {
            return PathBuf::from(x).join("voxchat");
        }
    }
    PathBuf::from(format!("/tmp/voxchat-{}", unsafe { geteuid() }))
}

pub fn state_dir() -> PathBuf {
    home().join(".local/state/voxchat")
}

pub fn socket_path() -> PathBuf {
    runtime_dir().join("voxchat.sock")
}

pub fn ensure_dir(p: &std::path::Path) {
    let _ = fs::create_dir_all(p);
}

pub fn log(msg: &str) {
    let _g = LOG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let dir = state_dir();
    ensure_dir(&dir);
    let path = dir.join("voxchat.log");
    // Keep the log small: rotate at 512 KB.
    if let Ok(m) = fs::metadata(&path) {
        if m.len() > 512 * 1024 {
            let _ = fs::rename(&path, dir.join("voxchat.log.1"));
        }
    }
    if let Ok(mut f) = fs::OpenOptions::new().create(true).append(true).open(&path) {
        let ts = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let _ = writeln!(f, "[{}] {}", ts, msg);
    }
}

pub fn notify(cfg_notify: bool, msg: &str) {
    if !cfg_notify {
        return;
    }
    // Drop Freebuff's AppImage lib dir: its old libnotify breaks notify-send
    // with a missing-symbol error, so the popup never appears.
    let ok = Command::new("notify-send")
        .env_remove("LD_LIBRARY_PATH")
        .env_remove("LD_PRELOAD")
        .args(["-a", "VoxChat", "-t", "1800", "VoxChat", msg])
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    if !ok {
        // Fallback: call the D-Bus notification API directly.
        let _ = Command::new("gdbus")
            .env_remove("LD_LIBRARY_PATH")
            .env_remove("LD_PRELOAD")
            .args([
                "call",
                "--session",
                "--dest",
                "org.freedesktop.Notifications",
                "--object-path",
                "/org/freedesktop/Notifications",
                "--method",
                "org.freedesktop.Notifications.Notify",
                "VoxChat",
                "0",
                "",
                "VoxChat",
                msg,
                "[]",
                "{}",
                "1800",
            ])
            .status();
    }
}

pub fn expand_tilde(s: &str) -> PathBuf {
    if let Some(rest) = s.strip_prefix("~/") {
        home().join(rest)
    } else if s == "~" {
        home()
    } else {
        PathBuf::from(s)
    }
}

pub fn base64_decode(s: &str) -> Option<Vec<u8>> {
    let val = |c: u8| -> Option<u8> {
        match c {
            b'A'..=b'Z' => Some(c - b'A'),
            b'a'..=b'z' => Some(c - b'a' + 26),
            b'0'..=b'9' => Some(c - b'0' + 52),
            b'+' => Some(62),
            b'/' => Some(63),
            _ => None,
        }
    };
    let bytes: Vec<u8> = s.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
    let mut out = Vec::with_capacity(bytes.len() * 3 / 4);
    let mut i = 0;
    while i + 4 <= bytes.len() {
        let a = val(bytes[i])? as u32;
        let b = val(bytes[i + 1])? as u32;
        let c = if bytes[i + 2] == b'=' {
            64
        } else {
            val(bytes[i + 2])? as u32
        };
        let d = if bytes[i + 3] == b'=' {
            64
        } else {
            val(bytes[i + 3])? as u32
        };
        out.push(((a << 2) | (b >> 4)) as u8);
        if c != 64 {
            out.push((((b & 0x0f) << 4) | (c >> 2)) as u8);
        }
        if d != 64 {
            out.push((((c & 0x03) << 6) | d) as u8);
        }
        i += 4;
    }
    Some(out)
}

#[cfg(unix)]
extern "C" {
    fn geteuid() -> u32;
    fn kill(pid: i32, sig: i32) -> i32;
}

#[cfg(unix)]
pub fn terminate(pid: u32) {
    if pid > 1 {
        unsafe {
            kill(pid as i32, 15);
        }
    }
}

#[cfg(not(unix))]
pub fn terminate(pid: u32) {
    let _ = Command::new("taskkill")
        .args(["/PID", &pid.to_string(), "/F"])
        .status();
}

/// Strip whitespace runs into a single line (dictation output).
pub fn one_line(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut last_space = false;
    for ch in s.chars() {
        if ch.is_whitespace() {
            if !out.is_empty() {
                last_space = true;
            }
        } else {
            if last_space {
                out.push(' ');
                last_space = false;
            }
            out.push(ch);
        }
    }
    out.trim().to_string()
}

pub fn which(bin: &str) -> Option<PathBuf> {
    if bin.contains('/') {
        let p = expand_tilde(bin);
        return if p.exists() { Some(p) } else { None };
    }
    let path = env::var("PATH").unwrap_or_default();
    let key = format!("{}\u{1}{}", bin, path);
    {
        let guard = WHICH_CACHE.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(map) = guard.as_ref() {
            if let Some(hit) = map.get(&key) {
                return hit.clone();
            }
        }
    }
    let mut found = None;
    for dir in path.split(':') {
        if dir.is_empty() {
            continue;
        }
        let p = PathBuf::from(dir).join(bin);
        if p.is_file() {
            found = Some(p);
            break;
        }
    }
    {
        let mut guard = WHICH_CACHE.lock().unwrap_or_else(|e| e.into_inner());
        guard
            .get_or_insert_with(HashMap::new)
            .insert(key, found.clone());
    }
    found
}
