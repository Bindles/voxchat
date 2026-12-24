mod audio;
mod config;
mod daemon;
mod inject;
mod stt;
mod tts;
mod util;
mod vocab;
mod wake;

use config::Config;
use std::env;
use std::fs;
use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::process::{Command, Stdio};
use std::time::Duration;

fn usage() {
    println!(
        "voxchat - local push-to-talk dictation and read-aloud

USAGE
  voxchat daemon                  Run the background service (foreground)
  voxchat start | restart         Start or restart the background service
  voxchat status                  Show daemon state and last timings
  voxchat doctor                  Check tools, models, devices
  voxchat shutdown                Stop the background service

  voxchat ptt down | up | toggle  Push-to-talk control (used by hotkeys)
  voxchat cancel                  Drop the current recording
  voxchat speak <text>            Read text aloud (cleans markdown)
  voxchat speak-selection         Read the selected text aloud
  voxchat speak-clipboard         Read the clipboard aloud
  voxchat stop                    Stop speaking now
  voxchat mute [on|off|toggle]    Mute / unmute speech
  voxchat autoread [on|off|toggle]  Read new Freebuff Desktop replies
  voxchat game [on|off|toggle]    Game mode (Caps Lock PTT off)
  voxchat wake [on|off|toggle|status]  Wake-word mode (phrases in config wake_words)
  voxchat autosend [on|off|toggle]  Press Enter after dictation (config auto_send)
  voxchat widget                  Open the small VoxChat widget (auto-read/game)
  voxchat vocab [show]            Show the whisper vocabulary hint and learned words
  voxchat vocab add WORD...       Add words to ~/.config/voxchat/vocab.txt
  voxchat vocab learn             Run a learning pass now (Freebuff text)
  voxchat vocab clear [all]       Clear learned words (and reset vocab.txt)
  voxchat vocab init              Write the default vocab.txt if missing

    voxchat config [get KEY | set KEY VALUE]
  voxchat voices                  List available Kokoro and Piper voices
  voxchat transcribe-file FILE.wav  Test speech-to-text on a 16 kHz WAV
  voxchat version"
    );
}

fn send_cmd(cmd: &str) -> Result<String, String> {
    let sock = util::socket_path();
    let mut stream =
        UnixStream::connect(&sock).map_err(|e| format!("daemon not running ({})", e))?;
    let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));
    stream
        .write_all(cmd.as_bytes())
        .map_err(|e| e.to_string())?;
    stream.write_all(b"\n").map_err(|e| e.to_string())?;
    stream.flush().map_err(|e| e.to_string())?;
    let mut out = String::new();
    stream.read_to_string(&mut out).map_err(|e| e.to_string())?;
    Ok(out.trim_end().to_string())
}

fn send_or_start(cmd: &str) -> String {
    match send_cmd(cmd) {
        Ok(r) => r,
        Err(_) => {
            if start_daemon().is_ok() {
                match send_cmd(cmd) {
                    Ok(r) => r,
                    Err(e) => format!("error: {}", e),
                }
            } else {
                "error: could not start voxchat daemon".into()
            }
        }
    }
}

fn start_daemon() -> Result<(), String> {
    if send_cmd("ping").is_ok() {
        return Ok(());
    }
    util::ensure_dir(&util::state_dir());
    let log = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(util::state_dir().join("daemon.out"))
        .map_err(|e| e.to_string())?;
    let log2 = log.try_clone().map_err(|e| e.to_string())?;
    let exe = env::current_exe().map_err(|e| e.to_string())?;
    let wayland = env::var("WAYLAND_DISPLAY").unwrap_or_else(|_| "wayland-1".into());
    let xdg = env::var("XDG_RUNTIME_DIR")
        .unwrap_or_else(|_| format!("/run/user/{}", unsafe { getuid() }));
    // setsid detaches from the terminal so the daemon survives the shell.
    let mut cmd = if util::which("setsid").is_some() {
        let mut c = Command::new("setsid");
        c.arg(&exe).arg("daemon");
        c
    } else {
        let mut c = Command::new(exe);
        c.arg("daemon");
        c
    };
    cmd.stdin(Stdio::null())
        .stdout(Stdio::from(log))
        .stderr(Stdio::from(log2))
        .env("WAYLAND_DISPLAY", wayland)
        .env("XDG_RUNTIME_DIR", xdg);
    cmd.spawn().map_err(|e| e.to_string())?;
    for _ in 0..60 {
        std::thread::sleep(Duration::from_millis(100));
        if send_cmd("ping").is_ok() {
            return Ok(());
        }
    }
    Err("daemon did not answer".into())
}

extern "C" {
    fn getuid() -> u32;
}

fn doctor() -> i32 {
    let cfg = Config::load();
    let mut fails = 0;
    let mut check = |ok: bool, label: &str, detail: &str| {
        println!(
            "{} {:<22} {}",
            if ok { "OK  " } else { "FAIL" },
            label,
            detail
        );
        if !ok {
            fails += 1;
        }
    };
    check(
        cfg.model.exists(),
        "whisper model",
        &cfg.model.display().to_string(),
    );
    println!(
        "INFO {:<22} {} ({})",
        "speech engine", cfg.engine, cfg.voice
    );
    if cfg.is_kokoro() {
        let kdir = tts::kokoro_model_dir(&cfg);
        check(
            kdir.join("kokoro-v1.0.onnx").exists(),
            "kokoro model",
            &kdir.join("kokoro-v1.0.onnx").display().to_string(),
        );
        check(
            kdir.join("voices-v1.0.bin").exists(),
            "kokoro voices",
            &kdir.join("voices-v1.0.bin").display().to_string(),
        );
        let py = tts::kokoro_python(&cfg);
        check(
            py.is_some(),
            "kokoro runtime",
            &py.map(|p| p.display().to_string())
                .unwrap_or_else(|| "missing (run install.sh)".into()),
        );
        let script = tts::kokoro_script(&cfg);
        check(
            script.exists(),
            "kokoro worker",
            &script.display().to_string(),
        );
    } else {
        let pv = cfg.piper_voice_path();
        check(pv.exists(), "piper voice", &pv.display().to_string());
    }
    check(
        !cfg.vad || cfg.vad_model.exists(),
        "vad model",
        &cfg.vad_model.display().to_string(),
    );
    let ws = cfg.bin_dir.join("whisper-server");
    check(ws.exists(), "whisper-server", &ws.display().to_string());
    let wc = cfg.bin_dir.join("whisper-cli");
    check(wc.exists(), "whisper-cli", &wc.display().to_string());
    let widget_bin = util::which("voxchat-widget");
    check(
        widget_bin.is_some(),
        "widget",
        &widget_bin
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| "missing (run install.sh)".into()),
    );
    let wake_py = wake::python(&cfg);
    check(
        wake_py.is_some(),
        "wake runtime",
        &wake_py
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| "missing (run install.sh)".into()),
    );
    let wake_script = wake::script(&cfg);
    check(
        wake_script.exists(),
        "wake worker",
        &wake_script.display().to_string(),
    );
    let wake_kws = wake::kws_dir(&cfg);
    check(
        wake_kws.is_some(),
        "wake kws model",
        &wake_kws
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| "missing (run install.sh)".into()),
    );
    let wake_vad = wake::vad_model(&cfg);
    check(
        wake_vad.is_file(),
        "wake silero vad",
        &wake_vad.display().to_string(),
    );
    println!(
        "INFO {:<22} {} (phrases: {})",
        "wake mode",
        if cfg.wake { "on" } else { "off" },
        config::wake_phrases(&cfg).join(", ")
    );
    println!(
        "INFO {:<22} {}",
        "auto_send",
        if cfg.auto_send {
            "on (press Enter after text)"
        } else {
            "off (type text only)"
        }
    );
    println!(
        "INFO {:<22} {}",
        "inject target",
        if cfg.inject_target == "freebuff" {
            "freebuff (Freebuff Desktop window)"
        } else {
            "focused (active window)"
        }
    );
    let piper = tts::piper_bin(&cfg);
    if cfg.is_kokoro() {
        println!(
            "{} {:<22} {}",
            if piper.is_some() { "OK  " } else { "INFO" },
            "piper (fallback)",
            piper
                .map(|p| p.display().to_string())
                .unwrap_or_else(|| "missing (optional)".into())
        );
    } else {
        check(
            piper.is_some(),
            "piper",
            &piper
                .map(|p| p.display().to_string())
                .unwrap_or_else(|| "missing".into()),
        );
    }
    for (label, bin) in [
        ("wtype", "wtype"),
        ("wl-copy", "wl-copy"),
        ("wl-paste", "wl-paste"),
        ("recorder", "pw-record"),
        ("player", "paplay"),
    ] {
        let found = util::which(bin);
        check(
            found.is_some(),
            label,
            &found
                .map(|p| p.display().to_string())
                .unwrap_or_else(|| format!("{} missing", bin)),
        );
    }
    let node = util::which("node");
    check(
        node.is_some(),
        "node (auto-read)",
        &node
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| "missing (optional)".into()),
    );
    check(
        cfg.watcher.exists(),
        "reply watcher",
        &cfg.watcher.display().to_string(),
    );
    let vpath = vocab::seed_path();
    println!(
        "{} {:<22} {}",
        if vpath.exists() { "OK  " } else { "INFO" },
        "vocabulary",
        if vpath.exists() {
            vpath.display().to_string()
        } else {
            format!("{} (run: voxchat vocab init)", vpath.display())
        }
    );
    let session = env::var("WAYLAND_DISPLAY").unwrap_or_default();
    check(
        !session.is_empty(),
        "wayland session",
        &format!("WAYLAND_DISPLAY={}", session),
    );
    let daemon = send_cmd("ping").is_ok();
    println!(
        "{} {:<22} {}",
        if daemon { "OK  " } else { "INFO" },
        "daemon",
        if daemon {
            "running"
        } else {
            "not running (voxchat start)"
        }
    );
    if let Some(out) = Command::new("pactl")
        .arg("get-default-source")
        .output()
        .ok()
    {
        if out.status.success() {
            println!(
                "INFO {:<22} {}",
                "default microphone",
                String::from_utf8_lossy(&out.stdout).trim()
            );
        }
    }
    if let Ok(log) = fs::read_to_string(util::state_dir().join("whisper-server.log")) {
        let gpu = log
            .lines()
            .rev()
            .find(|l| l.contains("using Vulkan") || l.contains("CPU"));
        if let Some(line) = gpu {
            println!("INFO {:<22} {}", "whisper backend", line.trim());
        }
    }
    println!(
        "{}",
        if fails == 0 {
            "All checks passed."
        } else {
            "Some checks failed; run install.sh."
        }
    );
    if fails == 0 {
        0
    } else {
        1
    }
}

fn transcribe_file(path: &str) -> i32 {
    let cfg = Config::load();
    let data = match fs::read(path) {
        Ok(d) => d,
        Err(e) => {
            eprintln!("cannot read {}: {}", path, e);
            return 1;
        }
    };
    if cfg.use_server && !stt::server_ready(&cfg) {
        match stt::start_server(&cfg) {
            Ok(_child) => {
                // keep the server alive for the duration of this process
                let _ = stt::wait_ready(&cfg, 20);
                std::mem::forget(_child);
            }
            Err(e) => eprintln!("server start: {}", e),
        }
    }
    let res = if cfg.use_server && stt::server_ready(&cfg) {
        stt::transcribe_server(&cfg, &data)
    } else {
        stt::transcribe_cli(&cfg, &data)
    };
    match res {
        Ok(text) => {
            println!("{}", util::one_line(&text));
            0
        }
        Err(e) => {
            eprintln!("error: {}", e);
            1
        }
    }
}

fn config_cmd(args: &[String]) -> i32 {
    Config::ensure_file();
    match args.first().map(|s| s.as_str()) {
        None => {
            println!("# {}", util::config_path().display());
            print!(
                "{}",
                fs::read_to_string(util::config_path()).unwrap_or_default()
            );
            0
        }
        Some("get") => {
            let key = args.get(1).cloned().unwrap_or_default();
            let text = fs::read_to_string(util::config_path()).unwrap_or_default();
            let map = config::parse_text(&text);
            match map.get(&key) {
                Some(v) => {
                    println!("{}", v);
                    0
                }
                None => {
                    eprintln!("no such key: {}", key);
                    1
                }
            }
        }
        Some("set") => {
            if args.len() < 3 {
                eprintln!("usage: voxchat config set KEY VALUE");
                return 2;
            }
            let key = &args[1];
            let value = args[2..].join(" ");
            match Config::set_key(key, &value) {
                Ok(()) => {
                    let _ = send_cmd("reload");
                    println!("{}={}", key, value);
                    0
                }
                Err(e) => {
                    eprintln!("error: {}", e);
                    1
                }
            }
        }
        Some(other) => {
            eprintln!("unknown config argument: {}", other);
            2
        }
    }
}

fn widget_running(pid_path: &std::path::Path) -> Option<u32> {
    let pid: u32 = fs::read_to_string(pid_path).ok()?.trim().parse().ok()?;
    let cmd = fs::read(format!("/proc/{}/cmdline", pid)).ok()?;
    let cmd = String::from_utf8_lossy(&cmd);
    if cmd.contains("voxchat-widget") {
        Some(pid)
    } else {
        None
    }
}

/// Ask the running widget to show/hide. Returns false when no control socket.
fn widget_control(arg: &str) -> bool {
    let sock = util::runtime_dir().join("widget.sock");
    let Ok(mut stream) = std::os::unix::net::UnixStream::connect(&sock) else {
        return false;
    };
    let _ = stream.set_write_timeout(Some(std::time::Duration::from_millis(600)));
    let _ = stream.set_read_timeout(Some(std::time::Duration::from_millis(600)));
    if stream.write_all(arg.as_bytes()).is_err() || stream.write_all(b"\n").is_err() {
        return false;
    }
    let _ = stream.flush();
    let mut out = String::new();
    let _ = stream.read_to_string(&mut out);
    true
}

fn widget_cmd(arg: &str) -> i32 {
    util::ensure_dir(&util::runtime_dir());
    util::ensure_dir(&util::state_dir());
    let pid_path = util::runtime_dir().join("widget.pid");
    if let Some(pid) = widget_running(&pid_path) {
        if widget_control("toggle") {
            println!("VoxChat widget toggled (pid {})", pid);
            return 0;
        }
        println!("VoxChat widget is already running (pid {})", pid);
        return 0;
    }
    let start_hidden = matches!(arg, "hidden" | "--hidden");
    let exe = env::current_exe().ok();
    let widget = exe
        .as_ref()
        .and_then(|p| p.parent().map(|d| d.join("voxchat-widget")))
        .filter(|p| p.exists())
        .or_else(|| util::which("voxchat-widget"));
    let Some(widget) = widget else {
        eprintln!("voxchat-widget binary not found; run install.sh");
        return 1;
    };
    let log_path = util::state_dir().join("widget.log");
    let log = match fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log_path)
    {
        Ok(f) => f,
        Err(e) => {
            eprintln!("cannot open {}: {}", log_path.display(), e);
            return 1;
        }
    };
    let log2 = match log.try_clone() {
        Ok(f) => f,
        Err(e) => {
            eprintln!("cannot open widget log: {}", e);
            return 1;
        }
    };
    let wayland = env::var("WAYLAND_DISPLAY").unwrap_or_else(|_| "wayland-1".into());
    let xdg = env::var("XDG_RUNTIME_DIR")
        .unwrap_or_else(|_| format!("/run/user/{}", unsafe { getuid() }));
    let mut cmd = if util::which("setsid").is_some() {
        let mut c = Command::new("setsid");
        c.arg(&widget);
        c
    } else {
        Command::new(&widget)
    };
    if start_hidden {
        cmd.arg("--hidden");
    }
    cmd.stdin(Stdio::null())
        .stdout(Stdio::from(log))
        .stderr(Stdio::from(log2))
        .env("WAYLAND_DISPLAY", wayland)
        .env("XDG_RUNTIME_DIR", xdg);
    match cmd.spawn() {
        Ok(child) => {
            let _ = fs::write(&pid_path, format!("{}\n", child.id()));
            println!("VoxChat widget started (pid {})", child.id());
            0
        }
        Err(e) => {
            eprintln!("cannot start voxchat-widget: {}", e);
            1
        }
    }
}

fn voices_cmd() -> i32 {
    let cfg = Config::load();
    let kdir = tts::kokoro_model_dir(&cfg);
    let kokoro_ok = tts::kokoro_python(&cfg).is_some() && kdir.join("voices-v1.0.bin").exists();
    println!("engine: {}  voice: {}", cfg.engine, cfg.voice);
    println!("\nKokoro quick voices (Nick's picks):");
    if !kokoro_ok {
        println!("  (kokoro not installed; run install.sh)");
    } else {
        let quick = ["af_heart", "bf_emma"];
        for v in quick {
            println!("  {} {}", if v == cfg.voice { "*" } else { " " }, v);
        }
        if !quick.contains(&cfg.voice.as_str()) {
            println!("  * {} (extra)", cfg.voice);
        }
        println!("  Other Kokoro voices are hidden from this list; pick any id with:");
        println!("    voxchat config set voice ID");
        println!("  List all ids: python ~/.local/share/voxchat/tools/kokoro/bin/python ~/.local/share/voxchat/kokoro-tts.py --list-voices");
    }
    println!("\nPiper voices in ~/.local/share/voxchat/voices:");
    let dir = util::data_dir().join("voices");
    let mut any = false;
    if let Ok(rd) = fs::read_dir(&dir) {
        let mut names: Vec<String> = rd
            .flatten()
            .filter_map(|e| {
                let n = e.file_name().to_string_lossy().to_string();
                n.strip_suffix(".onnx").map(|s| s.to_string())
            })
            .collect();
        names.sort();
        for n in names {
            any = true;
            let mark = if !cfg.is_kokoro() && n == cfg.voice {
                "*"
            } else {
                " "
            };
            println!("  {} {}", mark, n);
        }
    }
    if !any {
        println!("  (none)");
    }
    println!(
        "\nSwitch with: voxchat config set engine kokoro|piper  and  voxchat config set voice NAME"
    );
    0
}

fn vocab_cmd(args: &[String]) -> i32 {
    let cfg = Config::load();
    vocab::init_seed(false);
    match args.first().map(|s| s.as_str()) {
        None | Some("show") => {
            vocab::show(&cfg);
            0
        }
        Some("add") => {
            let words: Vec<&str> = args[1..]
                .iter()
                .map(|s| s.as_str())
                .filter(|s| !s.trim().is_empty())
                .collect();
            if words.is_empty() {
                eprintln!("usage: voxchat vocab add WORD...");
                return 2;
            }
            let path = vocab::seed_path();
            let mut text = fs::read_to_string(&path).unwrap_or_default();
            if !text.ends_with('\n') && !text.is_empty() {
                text.push('\n');
            }
            for w in &words {
                text.push_str(w.trim());
                text.push('\n');
            }
            match fs::write(&path, text) {
                Ok(()) => {
                    println!("added: {}", words.join(", "));
                    0
                }
                Err(e) => {
                    eprintln!("error: {}", e);
                    1
                }
            }
        }
        Some("learn") => match vocab::learn_from_freebuff(&cfg) {
            Ok(added) if added.is_empty() => {
                println!("no new words");
                0
            }
            Ok(added) => {
                println!("learned: {}", added.join(", "));
                0
            }
            Err(e) => {
                eprintln!("error: {}", e);
                1
            }
        },
        Some("clear") | Some("reset") => {
            vocab::clear(
                args.get(1)
                    .map(|s| s == "all" || s == "--all")
                    .unwrap_or(false),
            );
            0
        }
        Some("init") => {
            let p = vocab::init_seed(false);
            println!("{}", p.display());
            0
        }
        Some(other) => {
            eprintln!("unknown vocab argument: {}\n", other);
            eprintln!("usage: voxchat vocab [show|add WORD...|learn|clear [all]|init]");
            2
        }
    }
}

fn main() {
    let args: Vec<String> = env::args().skip(1).collect();
    let code = match args.first().map(|s| s.as_str()) {
        None | Some("help") | Some("-h") | Some("--help") => {
            usage();
            0
        }
        Some("version") | Some("--version") => {
            println!("voxchat {}", env!("CARGO_PKG_VERSION"));
            0
        }
        Some("daemon") => {
            daemon::run(Config::load());
            0
        }
        Some("start") => match start_daemon() {
            Ok(()) => {
                println!("voxchat daemon started");
                0
            }
            Err(e) => {
                eprintln!("error: {}", e);
                1
            }
        },
        Some("restart") => {
            let _ = send_cmd("shutdown");
            std::thread::sleep(Duration::from_millis(400));
            match start_daemon() {
                Ok(()) => {
                    println!("voxchat daemon restarted");
                    0
                }
                Err(e) => {
                    eprintln!("error: {}", e);
                    1
                }
            }
        }
        Some("doctor") => doctor(),
        Some("config") => config_cmd(&args[1..]),
        Some("voices") => voices_cmd(),
        Some("widget") => widget_cmd(args.get(1).map(|s| s.as_str()).unwrap_or("")),
        Some("vocab") => vocab_cmd(&args[1..]),
        Some("transcribe-file") => match args.get(1) {
            Some(p) => transcribe_file(p),
            None => {
                eprintln!("usage: voxchat transcribe-file FILE.wav");
                2
            }
        },
        Some("status") => {
            match send_cmd("status") {
                Ok(r) => println!("{}", r),
                Err(_) => println!("voxchat daemon: not running (start it with: voxchat start)"),
            }
            0
        }
        Some(cmd) => {
            let rest = if args.len() > 1 {
                args[1..].join(" ")
            } else {
                String::new()
            };
            let line = match cmd {
                "ptt" | "talk" => format!("ptt {}", rest).trim().to_string(),
                "toggle" => "ptt toggle".into(),
                "cancel" => "cancel".into(),
                "type" | "inject" => {
                    if rest.trim().is_empty() {
                        eprintln!("usage: voxchat type <text>");
                        return;
                    }
                    format!("type {}", rest)
                }
                "speak" | "say" => {
                    if rest.trim().is_empty() {
                        eprintln!("usage: voxchat speak <text>");
                        return;
                    }
                    format!("speak {}", rest)
                }
                "speak-selection" | "read-selection" | "read" => "speak-selection".into(),
                "speak-clipboard" | "read-clipboard" => "speak-clipboard".into(),
                "stop" | "stop-speaking" | "hush" => "stop".into(),
                "mute" => format!("mute {}", rest).trim().to_string(),
                "game" => format!("game {}", rest).trim().to_string(),
                "wake" => format!("wake {}", rest).trim().to_string(),
                "autosend" => format!("autosend {}", rest).trim().to_string(),
                "autoread" => format!("autoread {}", rest).trim().to_string(),
                "shutdown" | "quit" => "shutdown".into(),
                "reload" => "reload".into(),
                _ => {
                    eprintln!("unknown command: {}\n", cmd);
                    usage();
                    std::process::exit(2);
                }
            };
            if line == "shutdown" {
                match send_cmd(&line) {
                    Ok(r) => println!("{}", r),
                    Err(e) => println!("{}", e),
                }
            } else {
                println!("{}", send_or_start(&line));
            }
            0
        }
    };
    std::process::exit(code);
}
