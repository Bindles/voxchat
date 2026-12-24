//! VoxChat tray widget: a small, quiet control panel.
//! Hidden until called (SUPER + ALT + W). Shows one short state line
//! (listening, transcribing, done, ...) and compact on/off toggles.
//! Never takes focus; the window rule in ~/.config/hypr/voxchat.lua keeps it
//! floating, unfocused and not pinned, so games and Freebuff stay on top.
//! Talks to the VoxChat daemon over its local Unix socket (std only).
#![allow(dead_code)]

#[path = "../util.rs"]
mod util;

use eframe::egui;
use std::io::{Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// Run a Hyprland Lua dispatcher (0.57+ Lua config).
fn hypr(cmd: &str) -> bool {
    if std::env::var_os("HYPRLAND_INSTANCE_SIGNATURE").is_none() {
        return false;
    }
    Command::new("hyprctl")
        .args(["dispatch", cmd])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

fn hypr_ok() -> bool {
    std::env::var_os("HYPRLAND_INSTANCE_SIGNATURE").is_some()
        && Command::new("hyprctl")
            .arg("version")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
}

/// True while the `special:voxchat` scratchpad is open.
fn hypr_special_open() -> bool {
    match Command::new("hyprctl").args(["monitors", "-j"]).output() {
        Ok(o) => String::from_utf8_lossy(&o.stdout)
            .replace(' ', "")
            .contains("\"name\":\"special:voxchat\""),
        Err(_) => false,
    }
}

/// True when the widget is on the `special:voxchat` scratchpad.
fn hypr_parked() -> bool {
    match Command::new("hyprctl").args(["clients", "-j"]).output() {
        Ok(o) => String::from_utf8_lossy(&o.stdout).contains("special:voxchat"),
        Err(_) => false,
    }
}

/// Park the widget on a hidden scratchpad workspace until it is called.
/// Returns true when the move worked.
fn hypr_park() -> bool {
    hypr("hl.dsp.window.move({ workspace = \"special:voxchat\", window = \"class:^(voxchat-widget)$\" })");
    let on = hypr_parked();
    if on && hypr_special_open() {
        hypr("hl.dsp.workspace.toggle_special(\"voxchat\")");
    }
    on
}

/// Open or close the widget scratchpad, without touching focus.
fn hypr_visible(show: bool) {
    let open = hypr_special_open();
    if show != open {
        hypr("hl.dsp.workspace.toggle_special(\"voxchat\")");
    }
}

fn json_field(out: &str, key: &str) -> String {
    let pat = format!("\"{}\":", key);
    let Some(i) = out.find(&pat) else {
        return String::new();
    };
    let rest = &out[i + pat.len()..];
    let rest = rest.trim_start();
    if let Some(q) = rest.strip_prefix('"') {
        q.split('"').next().unwrap_or("").to_string()
    } else {
        rest.split(|c: char| c == ',' || c == '}' || c.is_whitespace())
            .next()
            .unwrap_or("")
            .to_string()
    }
}

/// Active window (address, fullscreen state). Empty when unknown.
fn active_info() -> (String, u32) {
    match Command::new("hyprctl")
        .args(["activewindow", "-j"])
        .output()
    {
        Ok(o) => {
            let out = String::from_utf8_lossy(&o.stdout);
            let addr = json_field(&out, "address");
            let fs = json_field(&out, "fullscreen").parse().unwrap_or(0);
            (addr, fs)
        }
        Err(_) => (String::new(), 0),
    }
}

fn send_cmd(cmd: &str) -> Option<String> {
    let sock = util::socket_path();
    let mut stream = UnixStream::connect(&sock).ok()?;
    let _ = stream.set_read_timeout(Some(Duration::from_millis(600)));
    let _ = stream.set_write_timeout(Some(Duration::from_millis(600)));
    stream.write_all(cmd.as_bytes()).ok()?;
    stream.write_all(b"\n").ok()?;
    stream.flush().ok()?;
    let mut out = String::new();
    stream.read_to_string(&mut out).ok()?;
    Some(out.trim().to_string())
}

const BG: egui::Color32 = egui::Color32::from_rgb(18, 20, 26);
const TEXT: egui::Color32 = egui::Color32::from_rgb(235, 238, 245);
const DIM: egui::Color32 = egui::Color32::from_rgb(150, 156, 170);
const GREEN: egui::Color32 = egui::Color32::from_rgb(96, 210, 130);
const AMBER: egui::Color32 = egui::Color32::from_rgb(255, 176, 64);
const BLUE: egui::Color32 = egui::Color32::from_rgb(130, 190, 255);
const OFF_FILL: egui::Color32 = egui::Color32::from_rgb(44, 48, 60);

#[derive(Default, Clone)]
struct State {
    connected: bool,
    autoread: bool,
    speaking: bool,
    game: bool,
    muted: bool,
    auto_send: bool,
    wake: bool,
    wake_state: String,
    wake_phrases: String,
    listening: bool,
    transcribing: bool,
}

impl State {
    fn poll(&mut self) {
        match send_cmd("widget-status") {
            Some(line) => {
                self.connected = true;
                for part in line.split_whitespace() {
                    if let Some((k, v)) = part.split_once('=') {
                        let on = v == "on" || v == "yes" || v == "true";
                        match k {
                            "autoread" => self.autoread = on,
                            "speaking" => self.speaking = on,
                            "game" => self.game = on,
                            "muted" => self.muted = on,
                            "auto_send" => self.auto_send = on,
                            "wake" => self.wake = on,
                            "wake_state" => self.wake_state = v.to_string(),
                            "wake_phrases" => {
                                self.wake_phrases = v.replace(',', ", ");
                            }
                            "listening" => self.listening = on,
                            "transcribing" => self.transcribing = on,
                            _ => {}
                        }
                    }
                }
            }
            None => self.connected = false,
        }
    }
}

struct Widget {
    st: State,
    last_poll: Instant,
    visible: bool,
    was_transcribing: bool,
    done_until: Option<Instant>,
    sock: Option<UnixListener>,
    positioned: bool,
    parked: bool,
    use_hypr: bool,
    shown_active: Option<(String, u32)>,
    last_watch: Instant,
    park_tries: u32,
    last_park: Instant,
}

impl Widget {
    fn new() -> Self {
        let mut st = State::default();
        st.poll();
        let visible = !std::env::args().any(|a| a == "--hidden" || a == "hidden");
        let sock_path = util::runtime_dir().join("widget.sock");
        util::ensure_dir(&util::runtime_dir());
        let _ = std::fs::remove_file(&sock_path);
        let sock = UnixListener::bind(&sock_path).ok();
        if let Some(l) = &sock {
            let _ = l.set_nonblocking(true);
        }
        Self {
            st,
            last_poll: Instant::now(),
            visible,
            was_transcribing: false,
            done_until: None,
            sock,
            positioned: false,
            parked: false,
            use_hypr: hypr_ok(),
            shown_active: None,
            last_watch: Instant::now(),
            park_tries: 0,
            last_park: Instant::now(),
        }
    }

    fn act(&mut self, cmd: &str) {
        let _ = send_cmd(cmd);
        self.st.poll();
        self.last_poll = Instant::now();
    }

    fn set_visible(&mut self, ctx: &egui::Context, show: bool) {
        self.visible = show;
        if show {
            self.shown_active = Some(active_info());
            self.position(ctx, true);
        }
        if self.parked && self.use_hypr {
            hypr_visible(show);
        } else {
            ctx.send_viewport_cmd(egui::ViewportCommand::Visible(show));
        }
    }

    /// Put the panel in the top-right corner of the monitor (never over the
    /// chat input area of a focused window) and do not ask for focus.
    fn position(&mut self, ctx: &egui::Context, force: bool) {
        if self.positioned && !force {
            return;
        }
        let mut screen = egui::vec2(1920.0, 1080.0);
        let mut win = egui::vec2(280.0, 122.0);
        ctx.input(|i| {
            if let Some(m) = i.viewport().monitor_size {
                if m.x > 1.0 && m.y > 1.0 {
                    screen = m;
                }
            }
            if let Some(r) = i.viewport().outer_rect {
                if r.width() > 1.0 && r.height() > 1.0 {
                    win = r.size();
                }
            }
        });
        let pos = egui::pos2((screen.x - win.x - 12.0).max(0.0), 12.0);
        ctx.send_viewport_cmd(egui::ViewportCommand::OuterPosition(pos));
        self.positioned = true;
    }

    fn poll_control(&mut self, ctx: &egui::Context) {
        let mut cmds: Vec<String> = Vec::new();
        if let Some(listener) = &self.sock {
            loop {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        let _ = stream.set_read_timeout(Some(Duration::from_millis(200)));
                        let mut line = String::new();
                        let _ = stream.read_to_string(&mut line);
                        cmds.push(line.trim().to_string());
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                    Err(_) => break,
                }
            }
        }
        for cmd in cmds {
            match cmd.as_str() {
                "toggle" => {
                    let show = !self.visible;
                    self.set_visible(ctx, show);
                }
                "show" => self.set_visible(ctx, true),
                "hide" => self.set_visible(ctx, false),
                "quit" => {
                    self.set_visible(ctx, false);
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }
                _ => {}
            }
        }
    }

    /// Track transcribing -> done so the state line shows "done" briefly.
    fn track_activity(&mut self) {
        if self.st.transcribing {
            self.was_transcribing = true;
            self.done_until = None;
        } else if self.was_transcribing {
            self.was_transcribing = false;
            if self.st.connected {
                self.done_until = Some(Instant::now() + Duration::from_millis(1800));
            }
        }
        if self.st.listening {
            self.done_until = None;
        }
    }

    fn state_line(&self) -> (&'static str, egui::Color32) {
        if !self.st.connected {
            return ("daemon off", DIM);
        }
        if self.st.listening {
            return ("listening", AMBER);
        }
        if self.st.transcribing {
            return ("transcribing", AMBER);
        }
        if self.done_until.map(|t| Instant::now() < t).unwrap_or(false) {
            return ("done", GREEN);
        }
        if self.st.speaking {
            return ("speaking", AMBER);
        }
        if self.st.muted {
            return ("muted", DIM);
        }
        if self.st.wake && self.st.wake_state == "waiting" {
            return ("waiting for wake word", BLUE);
        }
        ("ready", GREEN)
    }
}

impl eframe::App for Widget {
    /// Runs even while the window is hidden, so the toggle socket stays live.
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        if !self.parked {
            if self.use_hypr {
                // Hyprland cannot hide a Wayland window directly, so park it on
                // a closed scratchpad workspace until the user calls it. Retry
                // briefly because the class may not be registered on frame 1.
                if self.park_tries < 12
                    && (self.park_tries == 0
                        || self.last_park.elapsed() >= Duration::from_millis(250))
                {
                    self.park_tries += 1;
                    self.last_park = Instant::now();
                    if hypr_park() {
                        self.parked = true;
                        if self.visible {
                            self.shown_active = Some(active_info());
                            hypr_visible(true);
                        }
                    }
                }
            } else {
                if !self.visible {
                    ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
                }
                self.parked = true;
            }
        }
        self.poll_control(ctx);
        if self.visible && self.last_watch.elapsed() >= Duration::from_millis(500) {
            self.last_watch = Instant::now();
            if let Some((shown_addr, shown_fs)) = self.shown_active.clone() {
                let (addr, fs) = active_info();
                // Get out of the way when focus moves to another window or a
                // fullscreen game opens while the panel is up.
                let moved = !addr.is_empty() && addr != shown_addr;
                let fullscreened = fs > 0 && shown_fs == 0;
                if moved || fullscreened {
                    self.set_visible(ctx, false);
                }
            }
        }
        let every = if self.visible {
            Duration::from_millis(250)
        } else {
            Duration::from_millis(500)
        };
        if self.last_poll.elapsed() >= every {
            self.st.poll();
            self.track_activity();
            self.last_poll = Instant::now();
        }
        if self.visible {
            self.position(ctx, false);
        }
        ctx.request_repaint_after(Duration::from_millis(if self.visible { 250 } else { 400 }));
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        if !self.visible {
            return;
        }
        if self
            .done_until
            .map(|t| Instant::now() >= t)
            .unwrap_or(false)
        {
            self.done_until = None;
        }

        let (state_txt, state_col) = self.state_line();
        let st = self.st.clone();
        let mut dismiss = false;
        let mut start_daemon = false;
        let mut pending: Option<&'static str> = None;
        ui.painter().rect_filled(ui.max_rect(), 0.0, BG);

        egui::Frame::new()
            .fill(BG)
            .inner_margin(egui::Margin::symmetric(10, 8))
            .show(ui, |ui| {
                ui.set_min_width(260.0);
                // Header: title, state dot + one short state line, close button.
                ui.horizontal(|ui| {
                    ui.label(
                        egui::RichText::new("VoxChat")
                            .strong()
                            .size(13.0)
                            .color(DIM),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let close = ui.add(
                            egui::Button::new(egui::RichText::new("×").size(15.0).color(DIM))
                                .fill(egui::Color32::TRANSPARENT)
                                .min_size(egui::vec2(20.0, 18.0)),
                        );
                        if close.clicked() {
                            dismiss = true;
                        }
                        ui.add_space(2.0);
                        ui.label(
                            egui::RichText::new(state_txt)
                                .size(13.0)
                                .strong()
                                .color(state_col),
                        );
                        let (rect, _) =
                            ui.allocate_exact_size(egui::vec2(10.0, 10.0), egui::Sense::hover());
                        ui.painter().circle_filled(rect.center(), 4.0, state_col);
                    });
                });
                ui.add_space(6.0);

                if !st.connected {
                    ui.horizontal(|ui| {
                        ui.label(
                            egui::RichText::new("Daemon is not running.")
                                .size(12.0)
                                .color(TEXT),
                        );
                        if ui
                            .add(
                                egui::Button::new(egui::RichText::new("Start").size(12.0))
                                    .min_size(egui::vec2(56.0, 24.0)),
                            )
                            .clicked()
                        {
                            start_daemon = true;
                        }
                    });
                    return;
                }

                // Compact 2 x 2 toggles.
                let gap = 6.0;
                let btn_w = (ui.available_width() - gap) / 2.0;
                let toggle = |ui: &mut egui::Ui,
                              label: &str,
                              on: bool,
                              on_col: egui::Color32,
                              cmd: &'static str,
                              act: &mut Option<&'static str>| {
                    let text = format!("{}: {}", label, if on { "ON" } else { "OFF" });
                    let btn = egui::Button::new(
                        egui::RichText::new(text).size(12.0).strong().color(TEXT),
                    )
                    .fill(if on { on_col } else { OFF_FILL })
                    .min_size(egui::vec2(btn_w, 26.0));
                    if ui.add(btn).clicked() {
                        *act = Some(cmd);
                    }
                };
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = gap;
                    let mut a1 = None;
                    let mut a2 = None;
                    toggle(
                        ui,
                        "Auto-read",
                        st.autoread,
                        egui::Color32::from_rgb(32, 112, 68),
                        "autoread toggle",
                        &mut a1,
                    );
                    toggle(
                        ui,
                        "Auto-send",
                        st.auto_send,
                        egui::Color32::from_rgb(86, 66, 140),
                        "autosend toggle",
                        &mut a2,
                    );
                    pending = a1.or(a2);
                });
                ui.add_space(gap);
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = gap;
                    let mut a1 = None;
                    let mut a2 = None;
                    toggle(
                        ui,
                        "Game",
                        st.game,
                        egui::Color32::from_rgb(150, 78, 26),
                        "game toggle",
                        &mut a1,
                    );
                    toggle(
                        ui,
                        "Wake",
                        st.wake,
                        egui::Color32::from_rgb(36, 84, 132),
                        "wake toggle",
                        &mut a2,
                    );
                    if pending.is_none() {
                        pending = a1.or(a2);
                    }
                });
                if st.game {
                    ui.add_space(2.0);
                    ui.label(
                        egui::RichText::new("PTT off - double-tap Caps Lock to leave")
                            .size(10.5)
                            .color(egui::Color32::from_rgb(255, 190, 120)),
                    );
                }
            });

        if let Some(cmd) = pending {
            self.act(cmd);
        }
        if dismiss {
            self.set_visible(&ctx, false);
            return;
        }
        if start_daemon {
            let _ = std::process::Command::new("voxchat")
                .arg("start")
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn();
        }
    }
}

fn main() -> eframe::Result {
    let visible = !std::env::args().any(|a| a == "--hidden" || a == "hidden");
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("VoxChat")
            .with_app_id("voxchat-widget")
            .with_inner_size([280.0, 122.0])
            .with_min_inner_size([280.0, 122.0])
            .with_position([1628.0, 12.0])
            .with_resizable(false)
            .with_decorations(false)
            .with_taskbar(false)
            .with_visible(visible)
            .with_window_level(egui::WindowLevel::Normal),
        ..Default::default()
    };
    eframe::run_native(
        "VoxChat",
        options,
        Box::new(|cc| {
            let mut visuals = egui::Visuals::dark();
            visuals.panel_fill = BG;
            visuals.window_fill = BG;
            cc.egui_ctx.set_visuals(visuals);
            Ok(Box::new(Widget::new()))
        }),
    )
}
