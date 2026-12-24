use crate::config::{self, Config};
use crate::util;
use crate::{audio, inject, stt, tts, vocab, wake};
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

struct DictJob {
    wav: Vec<u8>,
    #[allow(dead_code)]
    dur_ms: u64,
    #[allow(dead_code)]
    rate: u32,
}

struct SpeakJob {
    text: String,
    source: &'static str,
    gen: u64,
}

struct Core {
    cfg: Config,
    recording: Option<Instant>,
    rec_id: u64,
    muted: bool,
    autoread: bool,
    speaking: bool,
    game_mode: bool,
    tap_down: Option<Instant>,
    last_tap_up: Option<Instant>,
    wake: bool,
    wake_state: String,
    /// Dictations currently in whisper/inject (for the widget state line).
    dict_busy: u32,
    wake_gen: u64,
    wake_child: Option<Child>,
    wake_stdin: Option<ChildStdin>,
    tts_gen: u64,
    tts_counter: u64,
    slot: audio::PlayerSlot,
    whisper_child: Option<Child>,
    /// Owner of the press-time GPU warm-up (0 = none, 1 = PTT, 2 = wake).
    warm_owner: u8,
    /// Vulkan compute helper that holds the GPU at boost clock while recording.
    heat_child: Option<Child>,
    warm_stop: Option<Arc<AtomicBool>>,
    warm_handle: Option<std::thread::JoinHandle<()>>,
    fb_child: Option<Child>,
    fb_gen: u64,
    started: Instant,
    last_text: String,
    last_stt_ms: u128,
    last_total_ms: u128,
    last_inject: String,
    dictations: u64,
    speak_count: u64,
}

impl Core {
    fn new(cfg: Config) -> Core {
        let muted = cfg.muted;
        let autoread = cfg.autoread;
        let game_mode = cfg.game_mode;
        let wake = cfg.wake;
        Core {
            cfg,
            recording: None,
            rec_id: 0,
            muted,
            autoread,
            speaking: false,
            game_mode,
            tap_down: None,
            last_tap_up: None,
            wake,
            wake_state: "off".into(),
            dict_busy: 0,
            wake_gen: 0,
            wake_child: None,
            wake_stdin: None,
            tts_gen: 0,
            tts_counter: 0,
            slot: audio::PlayerSlot::default(),
            whisper_child: None,
            warm_owner: 0,
            heat_child: None,
            warm_stop: None,
            warm_handle: None,
            fb_child: None,
            fb_gen: 0,
            started: Instant::now(),
            last_text: String::new(),
            last_stt_ms: 0,
            last_total_ms: 0,
            last_inject: String::new(),
            dictations: 0,
            speak_count: 0,
        }
    }
}

fn lock(core: &Arc<Mutex<Core>>) -> std::sync::MutexGuard<'_, Core> {
    core.lock().unwrap_or_else(|e| e.into_inner())
}

pub fn run(cfg: Config) {
    Config::ensure_file();
    vocab::init_seed(false);
    let rt = util::runtime_dir();
    util::ensure_dir(&rt);
    util::ensure_dir(&util::state_dir());
    let sock_path = util::socket_path();
    if UnixStream::connect(&sock_path).is_ok() {
        eprintln!("voxchat daemon is already running");
        return;
    }
    let _ = fs::remove_file(&sock_path);
    let listener = match UnixListener::bind(&sock_path) {
        Ok(l) => l,
        Err(e) => {
            eprintln!("cannot bind {}: {}", sock_path.display(), e);
            return;
        }
    };
    let _ = fs::write(rt.join("voxchat.pid"), format!("{}\n", std::process::id()));
    // Freebuff Desktop launches us with its AppImage lib dir in LD_LIBRARY_PATH.
    // That old libnotify breaks system tools (notify-send: missing symbol), so
    // drop mount entries and keep anything else.
    if let Ok(v) = std::env::var("LD_LIBRARY_PATH") {
        let kept: Vec<&str> = v
            .split(':')
            .filter(|p| !p.is_empty() && !p.contains(".mount_freebu"))
            .collect();
        if kept.is_empty() {
            std::env::remove_var("LD_LIBRARY_PATH");
        } else {
            std::env::set_var("LD_LIBRARY_PATH", kept.join(":"));
        }
    }
    util::log(&format!(
        "daemon starting pid={} model={}",
        std::process::id(),
        cfg.model.display()
    ));

    // Connect the audio stream now so push-to-talk does not spawn a recorder
    // in the key path.
    audio::prewarm(&cfg);
    let core = Arc::new(Mutex::new(Core::new(cfg)));
    let (dict_tx, dict_rx) = mpsc::channel::<DictJob>();
    let (tts_tx, tts_rx) = mpsc::channel::<SpeakJob>();

    // Start whisper-server now so the first dictation is warm.
    {
        let c = lock(&core);
        if c.cfg.use_server {
            let cfg2 = c.cfg.clone();
            let core2 = core.clone();
            thread::spawn(move || {
                if stt::server_ready(&cfg2) {
                    util::log("whisper-server already running");
                    return;
                }
                match stt::start_server(&cfg2) {
                    Ok(child) => {
                        util::log(&format!("whisper-server started pid={}", child.id()));
                        lock(&core2).whisper_child = Some(child);
                        if stt::wait_ready(&cfg2, 20) {
                            util::log("whisper-server ready");
                            // Compile the Vulkan pipeline and lift the GPU out
                            // of idle now, not on the first dictation.
                            stt::warmup(&cfg2);
                            util::log("whisper-server warmed");
                        } else {
                            util::log("whisper-server did not become ready in 20 s");
                        }
                    }
                    Err(e) => util::log(&format!("whisper-server start failed: {}", e)),
                }
            });
        }
    }

    // Load the Kokoro voice worker now so the first reply is fast.
    {
        let cfg2 = lock(&core).cfg.clone();
        thread::spawn(move || tts::warmup(&cfg2));
    }
    // Dictation worker.
    {
        let core2 = core.clone();
        thread::spawn(move || dict_worker(core2, dict_rx));
    }
    // Speech worker.
    {
        let core2 = core.clone();
        thread::spawn(move || tts_worker(core2, tts_rx));
    }
    // Auto-read watcher.
    if lock(&core).autoread {
        start_autoread(&core, &tts_tx);
    }
    // Wake-word listener (off by default; stays on in game mode too).
    if lock(&core).wake {
        start_wake(&core);
    }
    // Vocabulary learner (periodic, low CPU).
    {
        let core2 = core.clone();
        thread::spawn(move || learn_worker(core2));
    }

    let mut shutdown = false;
    for stream in listener.incoming() {
        let Ok(stream) = stream else { continue };
        if handle_stream(stream, &core, &dict_tx, &tts_tx) {
            shutdown = true;
            break;
        }
    }
    if shutdown {
        util::log("daemon shutting down");
    }
    stop_gpu_warm(&core, WARM_PTT);
    stop_gpu_warm(&core, WARM_WAKE);
    let mut c = lock(&core);
    stop_autoread_locked(&mut c);
    c.wake_gen += 1;
    c.wake_stdin = None;
    if let Some(mut ch) = c.wake_child.take() {
        let _ = ch.kill();
        let _ = ch.wait();
    }
    if c.recording.take().is_some() {
        audio::record_cancel();
    }
    audio::stop_warm();
    c.slot.kill();
    if let Some(mut ch) = c.whisper_child.take() {
        let _ = ch.kill();
        let _ = ch.wait();
    }
    drop(c);
    let _ = fs::remove_file(&sock_path);
    let _ = fs::remove_file(rt.join("voxchat.pid"));
}

fn handle_stream(
    stream: UnixStream,
    core: &Arc<Mutex<Core>>,
    dict_tx: &Sender<DictJob>,
    tts_tx: &Sender<SpeakJob>,
) -> bool {
    let mut reader = BufReader::new(match stream.try_clone() {
        Ok(s) => s,
        Err(_) => return false,
    });
    let mut line = String::new();
    if reader.read_line(&mut line).is_err() || line.trim().is_empty() {
        return false;
    }
    let (reply, shutdown) = handle_command(line.trim(), core, dict_tx, tts_tx);
    let mut w = stream;
    let _ = w.write_all(reply.as_bytes());
    let _ = w.write_all(b"\n");
    let _ = w.flush();
    shutdown
}

fn parse_toggle(arg: &str, current: bool) -> bool {
    match arg {
        "on" | "true" | "1" | "enable" => true,
        "off" | "false" | "0" | "disable" => false,
        _ => !current,
    }
}

fn handle_command(
    line: &str,
    core: &Arc<Mutex<Core>>,
    dict_tx: &Sender<DictJob>,
    tts_tx: &Sender<SpeakJob>,
) -> (String, bool) {
    let mut parts = line.splitn(2, ' ');
    let cmd = parts.next().unwrap_or("");
    let arg = parts.next().unwrap_or("").trim();
    match cmd {
        "ping" => ("pong".into(), false),
        "widget-status" => {
            let c = lock(core);
            let yn = |b: bool| if b { "on" } else { "off" };
            let listening = c.recording.is_some() || (c.wake && c.wake_state == "listening");
            let transcribing = c.dict_busy > 0;
            (
                format!(
                    "daemon=on autoread={} speaking={} game={} muted={} wake={} wake_state={} auto_send={} wake_phrases={} listening={} transcribing={}",
                    yn(c.autoread),
                    yn(c.speaking),
                    yn(c.game_mode),
                    yn(c.muted),
                    yn(c.wake),
                    c.wake_state,
                    yn(c.cfg.auto_send),
                    config::wake_phrases(&c.cfg).join(","),
                    yn(listening),
                    yn(transcribing)
                ),
                false,
            )
        }
        "game" => {
            let cur = lock(core).game_mode;
            let want = parse_toggle(arg, cur);
            (set_game_mode(core, want), false)
        }
        "wake" => wake_command(core, arg),
        "autosend" => {
            let (want, notify) = {
                let mut c = lock(core);
                let want = parse_toggle(arg.trim(), c.cfg.auto_send);
                c.cfg.auto_send = want;
                let _ = Config::set_key("auto_send", if want { "true" } else { "false" });
                (want, c.cfg.notify)
            };
            util::log(&format!("auto_send {}", if want { "on" } else { "off" }));
            util::notify(
                notify,
                if want {
                    "Auto-send after dictation: on"
                } else {
                    "Auto-send after dictation: off"
                },
            );
            (
                format!("auto_send {}", if want { "on" } else { "off" }),
                false,
            )
        }
        "ptt" | "talk" => match arg {
            "down" | "start" | "" => (ptt_down(core, dict_tx), false),
            "up" | "stop" => (ptt_up(core, dict_tx), false),
            "toggle" => {
                let (recording, game) = {
                    let c = lock(core);
                    (c.recording.is_some(), c.game_mode)
                };
                if recording {
                    (ptt_up(core, dict_tx), false)
                } else if game {
                    (ptt_down(core, dict_tx), false)
                } else {
                    (ptt_down(core, dict_tx), false)
                }
            }
            _ => ("usage: ptt down|up|toggle".into(), false),
        },
        "cancel" => {
            stop_gpu_warm(core, WARM_PTT);
            let had = {
                let mut c = lock(core);
                c.rec_id += 1;
                c.recording.take().is_some()
            };
            if had {
                audio::record_cancel();
                util::log("recording cancelled");
                ("cancelled".into(), false)
            } else {
                ("nothing to cancel".into(), false)
            }
        }
        "type" | "inject" => {
            let cfg = lock(core).cfg.clone();
            match inject::inject(&cfg, arg) {
                Ok(mode) => (format!("typed via {}", mode), false),
                Err(e) => (format!("error: {}", e), false),
            }
        }
        "speak" => (enqueue_speak(core, tts_tx, arg, "manual"), false),
        "speak-selection" | "read-selection" | "read" => {
            let text = inject::read_selection();
            if text.trim().is_empty() {
                ("no selection".into(), false)
            } else {
                (enqueue_speak(core, tts_tx, &text, "selection"), false)
            }
        }
        "speak-clipboard" | "read-clipboard" => {
            let text = inject::read_clipboard();
            if text.trim().is_empty() {
                ("clipboard is empty".into(), false)
            } else {
                (enqueue_speak(core, tts_tx, &text, "clipboard"), false)
            }
        }
        "stop" | "stop-speaking" | "hush" => (stop_tts(core), false),
        "mute" => {
            let (want, notify_msg) = {
                let mut c = lock(core);
                let want = parse_toggle(arg, c.muted);
                c.muted = want;
                let notify = c.cfg.notify;
                let _ = Config::set_key("muted", if want { "true" } else { "false" });
                (want, (notify, want))
            };
            if !want {
                // nothing to stop when unmuting
            } else {
                stop_tts(core);
            }
            util::notify(
                notify_msg.0,
                if want { "Speech muted" } else { "Speech on" },
            );
            (format!("muted {}", if want { "on" } else { "off" }), false)
        }
        "autoread" => {
            let (want, was, notify) = {
                let mut c = lock(core);
                let want = parse_toggle(arg, c.autoread);
                let was = c.autoread;
                c.autoread = want;
                let notify = c.cfg.notify;
                let _ = Config::set_key("autoread", if want { "true" } else { "false" });
                (want, was, notify)
            };
            if want && !was {
                start_autoread(core, tts_tx);
                util::notify(notify, "Auto-read Freebuff Desktop replies: on");
            } else if !want && was {
                stop_autoread_locked(&mut lock(core));
                util::notify(notify, "Auto-read Freebuff Desktop replies: off");
            }
            (
                format!("autoread {}", if want { "on" } else { "off" }),
                false,
            )
        }
        "reload" => {
            let (old_wake, old_words) = {
                let c = lock(core);
                (c.wake, config::wake_phrases(&c.cfg))
            };
            let (new_wake, new_words) = {
                let mut c = lock(core);
                c.cfg = Config::load();
                c.muted = c.cfg.muted;
                c.game_mode = c.cfg.game_mode;
                c.wake = c.cfg.wake;
                (c.wake, config::wake_phrases(&c.cfg))
            };
            if new_wake != old_wake || (new_wake && new_words != old_words) {
                if new_wake {
                    start_wake(core);
                } else {
                    stop_wake(core);
                }
            }
            {
                let cfg2 = lock(core).cfg.clone();
                thread::spawn(move || audio::prewarm(&cfg2));
            }
            util::log("config reloaded");
            ("reloaded".into(), false)
        }
        "status" => (status_text(core), false),
        "shutdown" | "quit" => ("bye".into(), true),
        _ => (format!("unknown command: {}", cmd), false),
    }
}

/// Tap timing for the Caps Lock game-mode gesture.
/// A tap is a press-release shorter than TAP_MAX_MS; it never dictates.
/// Two taps toggle game mode when the second press starts within
/// DOUBLE_TAP_GAP_MS after the first release (or within DOUBLE_TAP_PRESS_MS
/// of the first press). The toggle fires on the second press, so it does not
/// depend on the second release and works with slightly slow double-taps.
const TAP_MAX_MS: u64 = 450;
const DOUBLE_TAP_GAP_MS: u64 = 500;
const DOUBLE_TAP_PRESS_MS: u64 = 700;

fn ptt_down(core: &Arc<Mutex<Core>>, dict_tx: &Sender<DictJob>) -> String {
    let now = Instant::now();
    let (game, double_tap) = {
        let mut c = lock(core);
        let double = c
            .last_tap_up
            .map(|t| now.duration_since(t) <= Duration::from_millis(DOUBLE_TAP_GAP_MS))
            .unwrap_or(false);
        if double {
            c.last_tap_up = None;
            c.tap_down = None;
        } else {
            c.tap_down = Some(now);
        }
        (c.game_mode, double)
    };
    if double_tap {
        let on = !game;
        util::log(&format!(
            "ptt down: double-tap -> game mode {}",
            if on { "on" } else { "off" }
        ));
        stop_gpu_warm(core, WARM_PTT);
        let had = {
            let mut c = lock(core);
            c.recording.take().is_some()
        };
        if had {
            audio::record_cancel();
        }
        return set_game_mode(core, on);
    }
    if game {
        util::log("ptt down: game mode (ignored)");
        return "game mode (Caps Lock PTT off)".into();
    }
    util::log("ptt down: recording");
    start_recording(core, dict_tx)
}

fn ptt_up(core: &Arc<Mutex<Core>>, dict_tx: &Sender<DictJob>) -> String {
    let now = Instant::now();
    let (game, down, last_up) = {
        let mut c = lock(core);
        (c.game_mode, c.tap_down.take(), c.last_tap_up)
    };
    let Some(down) = down else {
        // Release after a double-tap press was already handled on press.
        return if game {
            "game mode (Caps Lock PTT off)".into()
        } else {
            "not recording".into()
        };
    };
    let dur_ms = down.elapsed().as_millis() as u64;
    let is_short = dur_ms <= TAP_MAX_MS;
    // Release-side fallback: a second short tap that ends soon after the first
    // release also toggles, in case the press happened before the first release
    // was recorded (very fast double-tap).
    let release_double = is_short
        && last_up
            .map(|t| now.duration_since(t) <= Duration::from_millis(DOUBLE_TAP_PRESS_MS))
            .unwrap_or(false)
        && last_up.map(|t| t < down).unwrap_or(false);
    if game {
        if release_double {
            util::log(&format!(
                "ptt up: dur={}ms double-tap -> game mode off",
                dur_ms
            ));
            return set_game_mode(core, false);
        }
        lock(core).last_tap_up = if is_short { Some(now) } else { None };
        util::log(&format!("ptt up: dur={}ms game mode (ignored)", dur_ms));
        return "game mode (Caps Lock PTT off)".into();
    }
    if release_double {
        stop_gpu_warm(core, WARM_PTT);
        let had = {
            let mut c = lock(core);
            c.last_tap_up = None;
            c.recording.take().is_some()
        };
        if had {
            audio::record_cancel();
        }
        util::log(&format!(
            "ptt up: dur={}ms double-tap -> game mode on",
            dur_ms
        ));
        return set_game_mode(core, true);
    }
    if is_short {
        // Single quick tap: no dictation. Remember it to spot a double-tap.
        stop_gpu_warm(core, WARM_PTT);
        let had = {
            let mut c = lock(core);
            c.recording.take().is_some()
        };
        if had {
            audio::record_cancel();
        }
        lock(core).last_tap_up = Some(now);
        util::log(&format!("ptt up: dur={}ms tap (ignored)", dur_ms));
        return "tap".into();
    }
    lock(core).last_tap_up = None;
    util::log(&format!("ptt up: dur={}ms dictation", dur_ms));
    finish_recording(core, dict_tx)
}

fn set_game_mode(core: &Arc<Mutex<Core>>, on: bool) -> String {
    if on {
        stop_gpu_warm(core, WARM_PTT);
    }
    let (changed, notify) = {
        let mut c = lock(core);
        let changed = c.game_mode != on;
        c.game_mode = on;
        c.last_tap_up = None;
        c.tap_down = None;
        if on {
            if c.recording.take().is_some() {
                audio::record_cancel();
            }
        }
        c.cfg.game_mode = on;
        let _ = Config::set_key("game_mode", if on { "true" } else { "false" });
        (changed, c.cfg.notify)
    };
    if changed {
        // Game mode only turns push-to-talk off. Wake mode keeps listening
        // (when it is on) and the microphone path is not touched.
        util::log(&format!("game mode {}", if on { "on" } else { "off" }));
        if notify {
            util::notify(
                true,
                if on {
                    "Game mode ON: Caps Lock push-to-talk is off. Wake mode stays on. Double-tap Caps Lock or use the VoxChat widget to leave."
                } else {
                    "Game mode OFF: Caps Lock push-to-talk is on"
                },
            );
        }
    }
    format!("game mode {}", if on { "on" } else { "off" })
}

fn wake_status_text(core: &Arc<Mutex<Core>>) -> String {
    let c = lock(core);
    if !c.wake {
        return "wake: off".into();
    }
    let phrases = config::wake_phrases(&c.cfg).join(", ");
    let worker = if c.wake_child.is_some() {
        "worker running"
    } else {
        "worker NOT running"
    };
    let src = if c.cfg.source.is_empty() {
        "default mic"
    } else {
        c.cfg.source.as_str()
    };
    format!(
        "wake: on ({}, phrases: {}; {}; mic: {}; target: {})",
        c.wake_state, phrases, worker, src, c.cfg.inject_target
    )
}

/// Type text into the configured target and press Enter there when auto_send
/// is on. Returns (mode, enter_sent).
fn inject_and_maybe_send(
    cfg: &Config,
    text: &str,
    context: &str,
) -> Result<(String, bool), String> {
    let (mode, sent, enter_err) = inject::inject_and_send(cfg, text)?;
    if sent {
        util::log(&format!("auto_send: pressed Enter ({})", context));
    }
    if let Some(e) = enter_err {
        util::log(&format!("auto_send failed: {}", e));
        util::notify(cfg.notify, &format!("Auto-send failed: {}", e));
    }
    Ok((mode, sent))
}

fn send_wake_continue(core: &Arc<Mutex<Core>>) -> bool {
    let mut c = lock(core);
    if let Some(stdin) = c.wake_stdin.as_mut() {
        if stdin
            .write_all(b"CONTINUE\n")
            .and_then(|_| stdin.flush())
            .is_ok()
        {
            return true;
        }
    }
    false
}

fn wake_command(core: &Arc<Mutex<Core>>, arg: &str) -> (String, bool) {
    let a = arg.trim().to_lowercase();
    match a.as_str() {
        "" | "status" => (wake_status_text(core), false),
        "on" | "true" | "1" | "enable" | "off" | "false" | "0" | "disable" | "toggle" => {
            let cur = lock(core).wake;
            let want = parse_toggle(&a, cur);
            {
                let mut c = lock(core);
                c.wake = want;
                c.cfg.wake = want;
                let _ = Config::set_key("wake", if want { "true" } else { "false" });
            }
            if !want {
                stop_wake(core);
                util::log("wake mode off");
                return ("wake off".into(), false);
            }
            start_wake(core);
            let phrases = config::wake_phrases(&lock(core).cfg).join(", ");
            util::log(&format!("wake mode on (phrases: {})", phrases));
            (format!("wake on (waiting for: {})", phrases), false)
        }
        _ => (
            format!("wake: unknown argument {} (use on|off|toggle|status)", arg),
            false,
        ),
    }
}

fn edit_distance(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    for (i, ca) in a.iter().enumerate() {
        let mut cur = vec![i + 1; b.len() + 1];
        for (j, cb) in b.iter().enumerate() {
            let cost = if ca == cb { 0 } else { 1 };
            cur[j + 1] = (prev[j + 1] + 1).min(cur[j] + 1).min(prev[j] + cost);
        }
        prev = cur;
    }
    prev[b.len()]
}

fn trim_after_wake(rest: &str) -> String {
    let rest = rest.trim_start_matches(|c: char| {
        c.is_whitespace() || matches!(c, ',' | '.' | '!' | '?' | ':' | ';' | '-' | '—' | '–')
    });
    rest.trim().to_string()
}

/// Keep only the text after the wake phrase. Speech before the wake phrase
/// (for example "I am talking to Sam, Buffy move this window") is dropped.
/// Whisper may mishear the wake word ("buffy" as "wuffy"), so a one-letter
/// mismatch is accepted for that word.
fn strip_wake_word(wake_words: &[String], text: &str) -> String {
    let t = text.trim();
    let tl = t.to_ascii_lowercase();
    let mut phrases: Vec<&str> = wake_words
        .iter()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .collect();
    phrases.sort_by_key(|p| std::cmp::Reverse(p.len()));
    let mut best: Option<usize> = None;
    for &w in &phrases {
        let wl = w.to_ascii_lowercase();
        if wl.is_empty() || wl.len() > tl.len() {
            continue;
        }
        let mut from = 0;
        while let Some(rel) = tl[from..].find(&wl) {
            let pos = from + rel;
            if !t.is_char_boundary(pos) || !t.is_char_boundary(pos + wl.len()) {
                from = pos + 1;
                if from >= tl.len() {
                    break;
                }
                while from < tl.len() && !t.is_char_boundary(from) {
                    from += 1;
                }
                continue;
            }
            let boundary_before = pos == 0
                || !t[..pos]
                    .chars()
                    .next_back()
                    .map(|c| c.is_alphanumeric())
                    .unwrap_or(false);
            let end = pos + wl.len();
            let boundary_after = end >= t.len()
                || !t[end..]
                    .chars()
                    .next()
                    .map(|c| c.is_alphanumeric())
                    .unwrap_or(false);
            if boundary_before && boundary_after {
                best = Some(match best {
                    Some(p) => p.min(pos),
                    None => pos,
                });
                break;
            }
            from = pos + 1;
            if from >= tl.len() {
                break;
            }
            while from < tl.len() && !t.is_char_boundary(from) {
                from += 1;
            }
        }
    }
    if let Some(pos) = best {
        // Skip the wake phrase itself and any punctuation or spaces around it.
        let wl = phrases
            .iter()
            .filter(|w| {
                let wl = w.to_ascii_lowercase();
                tl[pos..].starts_with(&wl)
            })
            .max_by_key(|w| w.len())
            .map(|w| w.len())
            .unwrap_or(0);
        let rest = &t[pos + wl..];
        return trim_after_wake(rest);
    }
    // Fallback: fuzzy match one word token at a time for single-word wake
    // phrases (handles Whisper mishearing "buffy" as "wuffy").
    let single: Vec<String> = phrases
        .iter()
        .filter(|w| !w.contains(char::is_whitespace))
        .map(|w| w.to_ascii_lowercase())
        .collect();
    if !single.is_empty() {
        for (i, ch) in t.char_indices() {
            if !ch.is_alphanumeric() {
                continue;
            }
            if i > 0 {
                let prev = t[..i].chars().next_back().unwrap_or(' ');
                if prev.is_alphanumeric() {
                    continue;
                }
            }
            let mut end = i + ch.len_utf8();
            for (j, c) in t[i + ch.len_utf8()..].char_indices() {
                if c.is_alphanumeric() {
                    end = i + ch.len_utf8() + j + c.len_utf8();
                } else {
                    break;
                }
            }
            let word: String = t[i..end].to_ascii_lowercase();
            let max_dist = if word.len() <= 5 { 1 } else { 2 };
            if single.iter().any(|w| edit_distance(&word, w) <= max_dist) {
                return trim_after_wake(&t[end..]);
            }
        }
    }
    t.to_string()
}

#[cfg(test)]
mod tests {
    use super::strip_wake_word;

    fn words() -> Vec<String> {
        vec!["buffy".into()]
    }

    #[test]
    fn strips_exact_wake_word_and_punctuation() {
        assert_eq!(
            strip_wake_word(&words(), "Buffy, move this window."),
            "move this window."
        );
        assert_eq!(
            strip_wake_word(&words(), "buffy move this window"),
            "move this window"
        );
    }

    #[test]
    fn drops_speech_before_wake_word() {
        assert_eq!(
            strip_wake_word(&words(), "I'm talking to Sam, Buffy, move this window."),
            "move this window."
        );
    }

    #[test]
    fn strips_misheard_wake_word() {
        assert_eq!(
            strip_wake_word(&words(), "Wuffy, move this window."),
            "move this window."
        );
    }

    #[test]
    fn keeps_text_when_no_wake_word() {
        assert_eq!(
            strip_wake_word(&words(), "I am talking to Sam."),
            "I am talking to Sam."
        );
    }

    #[test]
    fn warmup_clip_is_canonical_16k_mono_pcm16_wav() {
        let w = crate::stt::WARMUP_WAV;
        assert!(w.len() > 44);
        assert_eq!(&w[0..4], b"RIFF");
        assert_eq!(&w[8..12], b"WAVE");
        assert_eq!(&w[12..16], b"fmt ");
        assert_eq!(u16::from_le_bytes([w[20], w[21]]), 1); // PCM
        assert_eq!(u16::from_le_bytes([w[22], w[23]]), 1); // mono
        assert_eq!(u32::from_le_bytes([w[24], w[25], w[26], w[27]]), 16000);
        assert_eq!(u16::from_le_bytes([w[34], w[35]]), 16); // bits
        assert_eq!(&w[36..40], b"data");
    }
}

fn start_wake(core: &Arc<Mutex<Core>>) {
    let (cfg, gen, old) = {
        let mut c = lock(core);
        c.wake_gen += 1;
        let old = c.wake_child.take();
        (c.cfg.clone(), c.wake_gen, old)
    };
    if let Some(mut ch) = old {
        let _ = ch.kill();
        let _ = ch.wait();
    }
    if !cfg.wake {
        lock(core).wake_state = "off".into();
        return;
    }
    if let Some(reason) = wake::missing_reason(&cfg) {
        util::log(&format!("wake unavailable: {}", reason));
        util::notify(cfg.notify, &format!("Wake mode unavailable: {}", reason));
        lock(core).wake_state = "off".into();
        return;
    }
    let python = wake::python(&cfg).unwrap();
    let script = wake::script(&cfg);
    let model_dir = wake::model_dir(&cfg);
    let vad = wake::vad_model(&cfg);
    let silence = cfg.wake_silence_ms.clamp(400, 5000).to_string();
    let phrases = config::wake_phrases(&cfg);
    let phrases_arg = phrases.join(",");
    let mut cmd = Command::new(&python);
    cmd.arg(&script)
        .args(["--model-dir", &model_dir.to_string_lossy()])
        .args(["--vad-model", &vad.to_string_lossy()])
        .args(["--wake-words", &phrases_arg])
        .args(["--silence-ms", &silence])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if !cfg.source.is_empty() {
        cmd.args(["--source", &cfg.source]);
    }
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            util::log(&format!("wake worker failed to start: {}", e));
            util::notify(cfg.notify, "Wake worker failed to start");
            lock(core).wake_state = "off".into();
            return;
        }
    };
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let stdin = child.stdin.take();
    {
        let mut c = lock(core);
        c.wake_child = Some(child);
        c.wake_stdin = stdin;
        c.wake_state = "waiting".into();
    }
    util::log(&format!(
        "wake worker started gen={} phrases={} source={}",
        gen,
        phrases_arg,
        if cfg.source.is_empty() {
            "default"
        } else {
            &cfg.source
        }
    ));
    if let Some(out) = stdout {
        let core2 = core.clone();
        let cfg2 = cfg.clone();
        thread::spawn(move || {
            for line in BufReader::new(out).lines().map_while(Result::ok) {
                let line = line.trim();
                if line.is_empty() {
                    continue;
                }
                let active = {
                    let c = lock(&core2);
                    c.wake && c.wake_gen == gen
                };
                if !active {
                    continue;
                }
                if line.starts_with("READY") {
                    util::log(&format!("wake worker ready: {}", line));
                    lock(&core2).wake_state = "waiting".into();
                } else if let Some(rest) = line.strip_prefix("WAKE") {
                    util::log(&format!("wake word detected: {}", rest.trim()));
                    lock(&core2).wake_state = "listening".into();
                    start_gpu_warm(&core2, WARM_WAKE);
                } else if line == "LISTENING" {
                    lock(&core2).wake_state = "listening".into();
                    start_gpu_warm(&core2, WARM_WAKE);
                } else if line == "TIMEOUT" {
                    util::log("wake: no speech after wake word");
                    stop_gpu_warm(&core2, WARM_WAKE);
                    lock(&core2).wake_state = "waiting".into();
                } else if let Some(b64) = line.strip_prefix("UTTERANCE ") {
                    stop_gpu_warm(&core2, WARM_WAKE);
                    let mut keep_listening = false;
                    if let Some(pcm) = util::base64_decode(b64) {
                        keep_listening = handle_wake_utterance(&core2, &cfg2, &pcm, gen);
                    }
                    let active2 = {
                        let c = lock(&core2);
                        c.wake && c.wake_gen == gen
                    };
                    if active2 {
                        lock(&core2).wake_state = if keep_listening {
                            "listening".into()
                        } else {
                            "waiting".into()
                        };
                    }
                } else if line.starts_with("ERROR") {
                    util::log(&format!("wake worker error: {}", line));
                    stop_gpu_warm(&core2, WARM_WAKE);
                    lock(&core2).wake_state = "off".into();
                } else {
                    util::log(&format!("wake: {}", line));
                }
            }
            stop_gpu_warm(&core2, WARM_WAKE);
            util::log("wake worker stdout closed");
        });
    }
    if let Some(err) = stderr {
        thread::spawn(move || {
            for line in BufReader::new(err).lines().map_while(Result::ok) {
                if !line.trim().is_empty() {
                    util::log(&format!("wake-err: {}", line));
                }
            }
        });
    }
}

fn stop_wake(core: &Arc<Mutex<Core>>) {
    stop_gpu_warm(core, WARM_WAKE);
    let mut c = lock(core);
    c.wake_gen += 1;
    c.wake_state = "off".into();
    c.wake_stdin = None;
    if let Some(mut ch) = c.wake_child.take() {
        let _ = ch.kill();
        let _ = ch.wait();
    }
}

/// Returns true when the worker should stay in listening mode (the utterance
/// was only the wake phrase or silence, so VoxChat asks it for the sentence).
fn handle_wake_utterance(core: &Arc<Mutex<Core>>, cfg: &Config, pcm: &[u8], gen: u64) -> bool {
    lock(core).dict_busy += 1;
    let keep = handle_wake_utterance_inner(core, cfg, pcm, gen);
    let mut c = lock(core);
    c.dict_busy = c.dict_busy.saturating_sub(1);
    keep
}

fn handle_wake_utterance_inner(
    core: &Arc<Mutex<Core>>,
    cfg: &Config,
    pcm: &[u8],
    gen: u64,
) -> bool {
    let t0 = Instant::now();
    let wav = audio::wav_bytes(pcm, 16000);
    let raw = match transcribe(core, cfg, &wav) {
        Ok(t) => t,
        Err(e) => {
            util::log(&format!("wake transcription failed: {}", e));
            return false;
        }
    };
    let text = util::one_line(&raw);
    let lower = text.to_lowercase();
    let active = {
        let c = lock(core);
        c.wake && c.wake_gen == gen
    };
    if !active {
        return false;
    }
    if text.is_empty()
        || lower.contains("blank_audio")
        || lower.contains("[silence]")
        || lower.contains("(silence)")
    {
        let cont = send_wake_continue(core);
        util::log(&format!(
            "wake: no speech in utterance, {}",
            if cont {
                "still listening for the sentence"
            } else {
                "back to waiting"
            }
        ));
        return cont;
    }
    let cleaned = strip_wake_word(&config::wake_phrases(cfg), &text);
    if cleaned.trim().is_empty() {
        let cont = send_wake_continue(core);
        util::log(&format!(
            "wake: only wake phrase heard (\"{}\"), {}",
            text,
            if cont {
                "still listening for the sentence"
            } else {
                "back to waiting"
            }
        ));
        return cont;
    }
    let stt_ms = t0.elapsed().as_millis();
    match inject_and_maybe_send(cfg, &cleaned, "wake") {
        Ok((mode, sent)) => {
            let total = t0.elapsed().as_millis();
            util::log(&format!(
                "wake dictated {} chars in {} ms (stt {} ms, inject {}/{}{})",
                cleaned.chars().count(),
                total,
                stt_ms,
                total - stt_ms,
                mode,
                if sent { ", auto_send Enter" } else { "" }
            ));
            let mut c = lock(core);
            c.last_text = cleaned;
            c.last_stt_ms = stt_ms;
            c.last_total_ms = total;
            c.last_inject = mode;
            c.dictations += 1;
        }
        Err(e) => {
            util::log(&format!("wake inject failed: {}", e));
            util::notify(cfg.notify, &format!("Could not type text: {}", e));
        }
    }
    false
}

const WARM_PTT: u8 = 1;
const WARM_WAKE: u8 = 2;

/// Keep the GPU at boost clock while the user is speaking. The first GPU
/// inference after ~1.5 s of idle pays a 100-260 ms clock-ramp penalty on the
/// RTX 3060. `voxchat-gpuheat` is a tiny Vulkan compute helper spawned on press
/// and killed on release; it holds P0 without touching whisper-server, so the
/// release path is not delayed. If the helper is missing, fall back to sending
/// the warm-up clip to whisper-server about once a second. One owner at a time;
/// `owner` decides who may stop it.
fn start_gpu_warm(core: &Arc<Mutex<Core>>, owner: u8) {
    let cfg = {
        let mut c = lock(core);
        if !c.cfg.use_server || c.warm_owner != 0 {
            return;
        }
        c.warm_owner = owner;
        c.cfg.clone()
    };
    let helper = cfg.bin_dir.join("voxchat-gpuheat");
    if helper.exists() {
        let spawned = Command::new(&helper)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
        match spawned {
            Ok(mut ch) => {
                let mut c = lock(core);
                if c.warm_owner == owner {
                    c.heat_child = Some(ch);
                    return;
                }
                // stop_gpu_warm ran while we were spawning.
                drop(c);
                let _ = ch.kill();
                let _ = ch.wait();
                return;
            }
            Err(e) => util::log(&format!("gpu heat helper failed to start: {}", e)),
        }
    }
    let stop = Arc::new(AtomicBool::new(false));
    {
        let mut c = lock(core);
        if c.warm_owner != owner {
            return;
        }
        c.warm_stop = Some(stop.clone());
    }
    let cfg2 = cfg.clone();
    let stop_thread = stop.clone();
    let handle = thread::spawn(move || {
        while !stop_thread.load(Ordering::Relaxed) {
            stt::warmup(&cfg2);
            // Sleep ~0.9 s after the warm-up reply, in small steps so a release
            // is not held up.
            let until = Instant::now() + Duration::from_millis(900);
            while Instant::now() < until {
                if stop_thread.load(Ordering::Relaxed) {
                    return;
                }
                thread::sleep(Duration::from_millis(20));
            }
        }
    });
    let mut c = lock(core);
    if c.warm_owner != owner {
        drop(c);
        stop.store(true, Ordering::Relaxed);
        let _ = handle.join();
        return;
    }
    c.warm_handle = Some(handle);
}

/// Stop the GPU warm-up owned by `owner` and wait for it to end, so the real
/// dictation never shares the GPU with the heartbeat.
fn stop_gpu_warm(core: &Arc<Mutex<Core>>, owner: u8) {
    let (heat, stop, handle) = {
        let mut c = lock(core);
        if c.warm_owner != owner {
            return;
        }
        c.warm_owner = 0;
        (
            c.heat_child.take(),
            c.warm_stop.take(),
            c.warm_handle.take(),
        )
    };
    if let Some(mut ch) = heat {
        let _ = ch.kill();
        let _ = ch.wait();
    }
    if let Some(s) = stop {
        s.store(true, Ordering::Relaxed);
    }
    if let Some(h) = handle {
        let _ = h.join();
    }
}

fn start_recording(core: &Arc<Mutex<Core>>, dict_tx: &Sender<DictJob>) -> String {
    let mut c = lock(core);
    if c.recording.is_some() {
        return "already recording".into();
    }
    let cfg = c.cfg.clone();
    match audio::record_start(&cfg) {
        Ok(started) => {
            c.recording = Some(started);
            c.rec_id += 1;
            let id = c.rec_id;
            let max = cfg.max_record_secs.max(5);
            drop(c);
            start_gpu_warm(core, WARM_PTT);
            let core2 = core.clone();
            let tx2 = dict_tx.clone();
            thread::spawn(move || {
                thread::sleep(Duration::from_secs(max));
                let active = {
                    let c = lock(&core2);
                    c.rec_id == id && c.recording.is_some()
                };
                if active {
                    util::log(&format!("max recording length {} s reached", max));
                    finish_recording(&core2, &tx2);
                }
            });
            "listening".into()
        }
        Err(e) => {
            let notify = c.cfg.notify;
            drop(c);
            util::log(&format!("mic error: {}", e));
            util::notify(notify, &format!("Mic error: {}", e));
            format!("error: {}", e)
        }
    }
}

fn finish_recording(core: &Arc<Mutex<Core>>, dict_tx: &Sender<DictJob>) -> String {
    stop_gpu_warm(core, WARM_PTT);
    let (started, cfg) = {
        let mut c = lock(core);
        (c.recording.take(), c.cfg.clone())
    };
    let Some(started) = started else {
        return "not recording".into();
    };
    let dur = started.elapsed();
    let pcm = audio::record_stop();
    if dur < Duration::from_millis(250) || pcm.len() < 3200 {
        util::log(&format!("recording too short ({} ms)", dur.as_millis()));
        return "too short".into();
    }
    let pcm = if cfg.normalize {
        audio::normalize_pcm(&pcm)
    } else {
        pcm
    };
    let wav = audio::wav_bytes(&pcm, cfg.rate);
    let _ = dict_tx.send(DictJob {
        wav,
        dur_ms: dur.as_millis() as u64,
        rate: cfg.rate,
    });
    format!("transcribing ({} ms)", dur.as_millis())
}

fn transcribe(core: &Arc<Mutex<Core>>, cfg: &Config, wav: &[u8]) -> Result<String, String> {
    if cfg.use_server {
        // Try the warm server first: no health-check round trip in the key path.
        match stt::transcribe_server(cfg, wav) {
            Ok(t) => return Ok(t),
            Err(e) => {
                util::log(&format!("whisper-server inference failed: {}", e));
                let mut c = lock(core);
                let dead = match c.whisper_child.as_mut() {
                    Some(ch) => matches!(ch.try_wait(), Ok(Some(_))),
                    None => true,
                };
                if dead {
                    c.whisper_child = None;
                    match stt::start_server(cfg) {
                        Ok(ch) => {
                            util::log(&format!("whisper-server restarted pid={}", ch.id()));
                            c.whisper_child = Some(ch);
                        }
                        Err(e) => util::log(&format!("whisper-server restart failed: {}", e)),
                    }
                }
                drop(c);
                if stt::wait_ready(cfg, 12) {
                    match stt::transcribe_server(cfg, wav) {
                        Ok(t) => return Ok(t),
                        Err(e) => util::log(&format!("whisper-server inference failed: {}", e)),
                    }
                }
            }
        }
    }
    if cfg.model.exists() {
        stt::transcribe_cli(cfg, wav)
    } else {
        Err(format!("whisper model missing at {}", cfg.model.display()))
    }
}

fn dict_worker(core: Arc<Mutex<Core>>, rx: Receiver<DictJob>) {
    while let Ok(job) = rx.recv() {
        lock(&core).dict_busy += 1;
        let cfg = lock(&core).cfg.clone();
        // Snapshot clipboard/selection in parallel with transcription so the
        // two wl-paste calls never add latency after the text is ready.
        let snap_clip = if cfg.learn {
            Some(thread::spawn(inject::read_clipboard))
        } else {
            None
        };
        let snap_prim = if cfg.learn {
            Some(thread::spawn(inject::read_selection))
        } else {
            None
        };
        let t0 = Instant::now();
        let res = transcribe(&core, &cfg, &job.wav);
        let stt_ms = t0.elapsed().as_millis();
        match res {
            Ok(raw) => {
                let text = util::one_line(&raw);
                let lower = text.to_lowercase();
                let junk = text.is_empty()
                    || lower.contains("blank_audio")
                    || lower.contains("[silence]")
                    || lower.contains("(silence)");
                if junk {
                    util::log(&format!("no speech detected ({} ms)", stt_ms));
                    let mut c = lock(&core);
                    c.dict_busy = c.dict_busy.saturating_sub(1);
                    continue;
                }
                let t1 = Instant::now();
                let (base_clip, base_prim) = (
                    snap_clip.and_then(|h| h.join().ok()).unwrap_or_default(),
                    snap_prim.and_then(|h| h.join().ok()).unwrap_or_default(),
                );
                match inject_and_maybe_send(&cfg, &text, "dictation") {
                    Ok((mode, sent)) => {
                        let inj_ms = t1.elapsed().as_millis();
                        if cfg.learn {
                            let cfg2 = cfg.clone();
                            let injected = text.clone();
                            thread::spawn(move || {
                                observe_correction(&cfg2, &injected, &base_clip, &base_prim);
                            });
                        }
                        let total = t0.elapsed().as_millis();
                        util::log(&format!(
                            "dictated {} chars in {} ms (stt {} ms, inject {} ms/{}{})",
                            text.chars().count(),
                            total,
                            stt_ms,
                            inj_ms,
                            mode,
                            if sent { ", auto_send Enter" } else { "" }
                        ));
                        let mut c = lock(&core);
                        c.last_text = text;
                        c.last_stt_ms = stt_ms;
                        c.last_total_ms = total;
                        c.last_inject = mode;
                        c.dictations += 1;
                    }
                    Err(e) => {
                        util::log(&format!("inject failed: {}", e));
                        util::notify(cfg.notify, &format!("Could not type text: {}", e));
                    }
                }
            }
            Err(e) => {
                util::log(&format!("transcription failed: {}", e));
                util::notify(cfg.notify, &format!("Transcription failed: {}", e));
            }
        }
        let mut c = lock(&core);
        c.dict_busy = c.dict_busy.saturating_sub(1);
    }
}

/// Watch the clipboard and primary selection for a few seconds after a
/// dictation. If Nick selects or copies a fixed word or sentence, any word
/// that was not in the injected text is added to the vocabulary.
fn observe_correction(cfg: &Config, injected: &str, base_clip: &str, base_prim: &str) {
    let mut collected: Vec<String> = Vec::new();
    let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
    let base_clip = base_clip.trim().to_string();
    let base_prim = base_prim.trim().to_string();
    for _ in 0..8 {
        thread::sleep(Duration::from_millis(1000));
        let clip = inject::read_clipboard();
        let prim = inject::read_selection();
        for obs in [&clip, &prim] {
            let t = obs.trim();
            if t.is_empty() || t.len() > 2000 {
                continue;
            }
            if t == injected.trim() || t == base_clip || t == base_prim {
                continue;
            }
            if seen.insert(t.to_string()) {
                collected.push(t.to_string());
            }
        }
        if !seen.is_empty() {
            break;
        }
    }
    if collected.is_empty() {
        return;
    }
    let added = vocab::learn_from_correction(injected, &collected);
    if !added.is_empty() {
        util::log(&format!("learned from correction: {}", added.join(", ")));
        util::notify(cfg.notify, &format!("Vocab: learned {}", added.join(", ")));
    }
}

/// Periodic vocabulary learner: reads the text Nick typed in Freebuff Desktop
/// (local IndexedDB logs, via the Node helper) every `learn_interval` seconds.
fn learn_worker(core: Arc<Mutex<Core>>) {
    thread::sleep(Duration::from_secs(5));
    loop {
        let cfg = lock(&core).cfg.clone();
        if cfg.learn {
            match vocab::learn_from_freebuff(&cfg) {
                Ok(added) if !added.is_empty() => {
                    util::log(&format!(
                        "vocab learned from Freebuff text: {}",
                        added.join(", ")
                    ));
                }
                Ok(_) => {}
                Err(e) => util::log(&format!("vocab learn pass failed: {}", e)),
            }
        }
        let wait = cfg.learn_interval.clamp(60, 3600);
        thread::sleep(Duration::from_secs(wait));
    }
}

fn tts_worker(core: Arc<Mutex<Core>>, rx: Receiver<SpeakJob>) {
    while let Ok(job) = rx.recv() {
        let (cfg, muted, gen_now, slot) = {
            let c = lock(&core);
            (c.cfg.clone(), c.muted, c.tts_gen, c.slot.clone())
        };
        if muted || job.gen != gen_now {
            continue;
        }
        let clean = tts::clean_for_speech(&job.text);
        if clean.trim().is_empty() {
            continue;
        }
        lock(&core).speaking = true;
        let chunks = tts::chunks(&clean);
        util::log(&format!(
            "speak [{}] {} chars in {} chunks",
            job.source,
            clean.chars().count(),
            chunks.len()
        ));
        for chunk in chunks {
            {
                let c = lock(&core);
                if c.muted || c.tts_gen != job.gen {
                    break;
                }
            }
            let wav = {
                let mut c = lock(&core);
                c.tts_counter += 1;
                tts::temp_wav(c.tts_counter)
            };
            let synth_t0 = Instant::now();
            if let Err(e) = tts::synth(&cfg, &chunk, &wav, &slot) {
                let cancelled = {
                    let c = lock(&core);
                    c.tts_gen != job.gen || c.muted
                };
                if !cancelled {
                    util::log(&format!("tts synth failed: {}", e));
                }
                tts::remove_quiet(&wav);
                break;
            }
            util::log(&format!(
                "tts synth {} ms (engine={} voice={})",
                synth_t0.elapsed().as_millis(),
                cfg.engine,
                cfg.voice
            ));
            {
                let c = lock(&core);
                if c.muted || c.tts_gen != job.gen {
                    drop(c);
                    tts::remove_quiet(&wav);
                    break;
                }
            }
            if let Err(e) = tts::play(&cfg, &wav, &slot) {
                util::log(&format!("tts play failed: {}", e));
            }
            tts::remove_quiet(&wav);
        }
        lock(&core).speaking = false;
        slot.clear();
    }
}

fn enqueue_speak(
    core: &Arc<Mutex<Core>>,
    tx: &Sender<SpeakJob>,
    text: &str,
    source: &'static str,
) -> String {
    let text = text.trim();
    if text.is_empty() {
        return "nothing to say".into();
    }
    let mut c = lock(core);
    if c.muted {
        return "muted".into();
    }
    c.tts_gen += 1;
    let gen = c.tts_gen;
    c.slot.kill();
    c.speak_count += 1;
    let n = text.chars().count();
    let _ = tx.send(SpeakJob {
        text: text.to_string(),
        source,
        gen,
    });
    format!("speaking {} chars", n)
}

fn stop_tts(core: &Arc<Mutex<Core>>) -> String {
    let mut c = lock(core);
    c.tts_gen += 1;
    c.speaking = false;
    c.slot.kill();
    "stopped".into()
}

fn stop_autoread_locked(c: &mut Core) {
    c.fb_gen += 1;
    if let Some(mut ch) = c.fb_child.take() {
        let _ = ch.kill();
        let _ = ch.wait();
    }
}

fn start_autoread(core: &Arc<Mutex<Core>>, tts_tx: &Sender<SpeakJob>) {
    let (watcher, old) = {
        let mut c = lock(core);
        c.fb_gen += 1;
        let old = c.fb_child.take();
        (c.cfg.watcher.clone(), old)
    };
    if let Some(mut ch) = old {
        let _ = ch.kill();
        let _ = ch.wait();
    }
    let notify = lock(core).cfg.notify;
    if !watcher.exists() {
        util::log(&format!(
            "freebuff watcher missing at {}",
            watcher.display()
        ));
        util::notify(notify, "Auto-read unavailable: watcher file missing");
        return;
    }
    let Some(node) = util::which("node") else {
        util::log("node not found: auto-read needs Node.js");
        util::notify(notify, "Auto-read unavailable: install nodejs");
        return;
    };
    let spawned = Command::new(node)
        .arg(&watcher)
        .arg("--watch")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn();
    let mut child = match spawned {
        Ok(c) => c,
        Err(e) => {
            util::log(&format!("freebuff watcher failed: {}", e));
            util::notify(notify, "Auto-read watcher failed to start");
            return;
        }
    };
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let gen = {
        let mut c = lock(core);
        c.fb_gen += 1;
        c.fb_child = Some(child);
        c.fb_gen
    };
    util::log(&format!("freebuff auto-read watcher started gen={}", gen));
    if let Some(out) = stdout {
        let core2 = core.clone();
        let tx = tts_tx.clone();
        thread::spawn(move || {
            for line in BufReader::new(out).lines().map_while(Result::ok) {
                if let Some(rest) = line.strip_prefix("FBREAD ") {
                    let mut it = rest.splitn(2, ' ');
                    let fin = it.next().unwrap_or("");
                    let b64 = it.next().unwrap_or("");
                    if let Some(bytes) = util::base64_decode(b64) {
                        let text = String::from_utf8_lossy(&bytes).to_string();
                        let active = {
                            let c = lock(&core2);
                            c.autoread && c.fb_gen == gen
                        };
                        if active && !text.trim().is_empty() {
                            let r = enqueue_speak(&core2, &tx, &text, "freebuff");
                            util::log(&format!("freebuff reply {}: {}", fin, r));
                        }
                    }
                } else if !line.trim().is_empty() {
                    util::log(&format!("fbwatch: {}", line));
                }
            }
            util::log("freebuff watcher stdout closed");
        });
    }
    if let Some(err) = stderr {
        thread::spawn(move || {
            for line in BufReader::new(err).lines().map_while(Result::ok) {
                if !line.trim().is_empty() {
                    util::log(&format!("fbwatch-err: {}", line));
                }
            }
        });
    }
}

fn status_text(core: &Arc<Mutex<Core>>) -> String {
    let c = lock(core);
    let mut s = String::new();
    s.push_str("voxchat daemon: running\n");
    s.push_str(&format!("uptime: {} s\n", c.started.elapsed().as_secs()));
    s.push_str(&format!(
        "recording: {}\n",
        if c.recording.is_some() { "yes" } else { "no" }
    ));
    s.push_str(&format!("muted: {}\n", if c.muted { "yes" } else { "no" }));
    s.push_str(&format!(
        "autoread: {}\n",
        if c.autoread { "yes" } else { "no" }
    ));
    s.push_str(&format!(
        "speaking: {}\n",
        if c.speaking { "yes" } else { "no" }
    ));
    s.push_str(&format!(
        "game_mode: {}\n",
        if c.game_mode { "on" } else { "off" }
    ));
    if c.wake {
        s.push_str(&format!("wake: on ({})\n", c.wake_state));
    } else {
        s.push_str("wake: off\n");
    }
    s.push_str(&format!(
        "wake_words: {}\n",
        config::wake_phrases(&c.cfg).join(", ")
    ));
    s.push_str(&format!(
        "wake_worker: {}\n",
        if c.wake_child.is_some() {
            "running"
        } else {
            "not running"
        }
    ));
    s.push_str(&format!(
        "wake_source: {}\n",
        if c.cfg.source.is_empty() {
            "default mic"
        } else {
            c.cfg.source.as_str()
        }
    ));
    s.push_str(&format!(
        "whisper-server: {}\n",
        if stt::server_ready(&c.cfg) {
            "ready"
        } else {
            "not ready"
        }
    ));
    s.push_str(&format!(
        "model: {} ({})\n",
        c.cfg.model.display(),
        if c.cfg.model.exists() {
            "ok"
        } else {
            "missing"
        }
    ));
    s.push_str(&format!("engine: {}\n", c.cfg.engine));
    let voice_ok = if c.cfg.is_kokoro() {
        tts::kokoro_python(&c.cfg).is_some()
            && tts::kokoro_model_dir(&c.cfg)
                .join("voices-v1.0.bin")
                .exists()
    } else {
        c.cfg.piper_voice_path().exists()
    };
    s.push_str(&format!(
        "voice: {} ({})\n",
        c.cfg.voice,
        if voice_ok { "ok" } else { "missing" }
    ));
    s.push_str(&format!("inject_mode: {}\n", c.cfg.inject_mode));
    s.push_str(&format!("inject_target: {}\n", c.cfg.inject_target));
    s.push_str(&format!(
        "auto_send: {}\n",
        if c.cfg.auto_send { "on" } else { "off" }
    ));
    let (vocab_words, vocab_learned) = vocab::prompt_stats(&c.cfg);
    s.push_str(&format!(
        "vocab: {} hint words ({} learned), learning: {}\n",
        vocab_words,
        vocab_learned,
        if c.cfg.learn { "on" } else { "off" }
    ));
    s.push_str(&format!("dictations: {}\n", c.dictations));
    if !c.last_text.is_empty() {
        let short: String = c.last_text.chars().take(80).collect();
        s.push_str(&format!(
            "last: \"{}\" ({} ms total, {} ms stt, {})\n",
            short, c.last_total_ms, c.last_stt_ms, c.last_inject
        ));
    }
    s.push_str(&format!("speak jobs: {}\n", c.speak_count));
    s.trim_end().to_string()
}
