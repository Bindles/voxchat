//! VoxChat tray widget: a small, quiet control panel.
//! Hidden until called (SUPER + ALT + W). Shows one short state line
//! (listening, transcribing, done, ...) and compact on/off toggles.
//! Never keeps focus; the window rule in ~/.config/hypr/voxchat.lua keeps it
//! floating, unfocused on open and not pinned, and a click hands focus straight
//! back, so games and Freebuff stay on top.
//! Talks to the VoxChat daemon over its local Unix socket (std only).
#![allow(dead_code)]

#[path = "../util.rs"]
mod util;

use eframe::egui;
use std::io::{Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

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

fn now_ms() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0)
}

/// Run a Hyprland Lua dispatcher through the compositor socket (no process).
fn hypr(cmd: &str) -> bool {
    util::hypr_dispatch(cmd)
}

fn hypr_ok() -> bool {
    util::hypr_ipc("j/monitors").is_some()
}

/// True while the `special:voxchat` scratchpad is open.
fn hypr_special_open() -> bool {
    util::hypr_ipc("j/monitors")
        .map(|s| s.replace(' ', "").contains("\"name\":\"special:voxchat\""))
        .unwrap_or(false)
}

/// True when the widget is on the `special:voxchat` scratchpad.
fn hypr_parked() -> bool {
    util::hypr_ipc("j/clients")
        .map(|s| s.contains("special:voxchat"))
        .unwrap_or(false)
}

/// Name of the active workspace on the focused monitor.
fn hypr_active_ws() -> String {
    let out = util::hypr_ipc("j/monitors").unwrap_or_default();
    let Some(i) = out.find("\"activeWorkspace\"") else {
        return String::new();
    };
    let rest = &out[i..];
    let Some(n) = rest.find("\"name\"") else {
        return String::new();
    };
    let rest = rest[n + 6..].trim_start();
    let rest = rest.strip_prefix(':').unwrap_or(rest).trim_start();
    rest.strip_prefix('"')
        .and_then(|q| q.split('"').next())
        .unwrap_or("")
        .to_string()
}

/// Park the widget on a hidden scratchpad workspace until it is called.
fn hypr_park() -> bool {
    hypr("hl.dsp.window.move({ workspace = \"special:voxchat\", window = \"class:^(voxchat-widget)$\" })");
    let on = hypr_parked();
    if on && hypr_special_open() {
        hypr("hl.dsp.workspace.toggle_special(\"voxchat\")");
    }
    on
}

/// Move the widget to the active workspace (visible and clickable), or park it
/// on the closed scratchpad (hidden). A normal workspace window is needed for
/// pointer clicks; the widget hands focus back right after a click.
fn hypr_visible(show: bool) {
    if show {
        let ws = hypr_active_ws();
        if !ws.is_empty() && ws != "special:voxchat" {
            hypr(&format!(
                "hl.dsp.window.move({{ workspace = \"{}\", window = \"class:^(voxchat-widget)$\" }})",
                ws
            ));
        }
        hypr("hl.dsp.window.bring_to_top({ window = \"class:^(voxchat-widget)$\" })");
    } else {
        hypr("hl.dsp.window.move({ workspace = \"special:voxchat\", window = \"class:^(voxchat-widget)$\" })");
        if hypr_special_open() {
            hypr("hl.dsp.workspace.toggle_special(\"voxchat\")");
        }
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

/// Active window (address, fullscreen state, class). Empty when unknown.
fn active_info() -> (String, u32, String) {
    let out = match util::hypr_ipc("j/activewindow") {
        Some(o) => o,
        None => match std::process::Command::new("hyprctl")
            .args(["activewindow", "-j"])
            .output()
        {
            Ok(o) => String::from_utf8_lossy(&o.stdout).to_string(),
            Err(_) => return (String::new(), 0, String::new()),
        },
    };
    let addr = json_field(&out, "address");
    let fs = json_field(&out, "fullscreen").parse().unwrap_or(0);
    let class = json_field(&out, "class");
    (addr, fs, class)
}

/// Give keyboard focus back to the window that was active when the panel opened.
/// Hyprland focuses a clicked window; clicking a toggle must not keep focus.
fn focus_back(addr: &str) {
    if addr.is_empty() || addr == "0x0" {
        return;
    }
    let _ = hypr(&format!(
        "hl.dsp.focus({{ window = \"address:{}\" }})",
        addr
    ));
}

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
    parked: bool,
    use_hypr: bool,
    shown_active: Option<(String, u32)>,
    last_watch: Instant,
    park_tries: u32,
    last_park: Instant,
    last_state: String,
    auto_hide_pending: bool,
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
            parked: false,
            use_hypr: hypr_ok(),
            shown_active: None,
            last_watch: Instant::now(),
            park_tries: 0,
            last_park: Instant::now(),
            last_state: String::new(),
            auto_hide_pending: false,
        }
    }

    fn act(&mut self, cmd: &str) {
        let _ = send_cmd(cmd);
        self.st.poll();
        self.last_poll = Instant::now();
    }

    fn set_visible(&mut self, ctx: &egui::Context, show: bool) {
        if show {
            // Refresh before revealing so the first frame shows the real state.
            self.st.poll();
            self.track_activity();
            self.last_poll = Instant::now();
        }
        self.visible = show;
        self.auto_hide_pending = false;
        if show {
            let (addr, fs, _) = active_info();
            self.shown_active = Some((addr, fs));
            if !self.use_hypr {
                self.position(ctx, true);
            }
        }
        if self.parked && self.use_hypr {
            hypr_visible(show);
            if show {
                if let Some((addr, _)) = self.shown_active.clone() {
                    focus_back(&addr);
                }
            }
        } else {
            ctx.send_viewport_cmd(egui::ViewportCommand::Visible(show));
        }
        ctx.request_repaint();
    }

    /// Put the panel in the bottom-right corner on non-Hyprland desktops.
    /// On Hyprland the window rule sets the position, so there is no jump.
    fn position(&mut self, ctx: &egui::Context, force: bool) {
        if !force {
            return;
        }
        let mut screen = egui::vec2(1920.0, 1080.0);
        let mut win = egui::vec2(280.0, 132.0);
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
        let pos = egui::pos2((screen.x - win.x - 12.0).max(0.0), screen.y - win.y - 40.0);
        ctx.send_viewport_cmd(egui::ViewportCommand::OuterPosition(pos));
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

    fn done_active(&self) -> bool {
        self.done_until.map(|t| Instant::now() < t).unwrap_or(false)
    }

    fn busy(&self) -> bool {
        self.st.listening || self.st.transcribing || self.done_active()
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
        if self.done_active() {
            return ("done", GREEN);
        }
        if self.st.speaking {
            return ("speaking", AMBER);
        }
        if self.st.muted {
            return ("muted", DIM);
        }
        if self.st.wake && self.st.wake_state == "waiting" {
            return ("waiting", BLUE);
        }
        ("ready", GREEN)
    }
}

impl eframe::App for Widget {
    /// Runs even while the window is parked, so the toggle socket stays live.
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
                            let (addr, fs, _) = active_info();
                            self.shown_active = Some((addr, fs));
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
        let every = if self.visible {
            Duration::from_millis(30)
        } else {
            Duration::from_millis(500)
        };
        if self.last_poll.elapsed() >= every {
            self.st.poll();
            self.track_activity();
            self.last_poll = Instant::now();
        }
        if self.visible && self.last_watch.elapsed() >= Duration::from_millis(400) {
            self.last_watch = Instant::now();
            if let Some((shown_addr, shown_fs)) = self.shown_active.clone() {
                let (addr, fs, class) = active_info();
                if class == "voxchat-widget" {
                    // A click briefly focuses the panel so the pointer reaches it.
                    // Hand focus straight back and never treat that as leaving.
                    focus_back(&shown_addr);
                } else {
                    // Get out of the way when focus moves to another window or a
                    // fullscreen game opens while the panel is up. Never hide while
                    // a dictation is listening, transcribing or showing "done".
                    let moved = !addr.is_empty() && addr != shown_addr;
                    let fullscreened = fs > 0 && shown_fs == 0;
                    if moved || fullscreened {
                        if self.busy() {
                            self.auto_hide_pending = true;
                        } else {
                            self.set_visible(ctx, false);
                        }
                    }
                }
            }
        }
        if self.auto_hide_pending && self.visible && !self.busy() {
            self.set_visible(ctx, false);
        }
        ctx.request_repaint_after(Duration::from_millis(if self.visible { 30 } else { 500 }));
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        if !self.visible {
            return;
        }
        // Hyprland focuses a window on pointer press. Restore the previous window
        // at once so a toggle click never leaves the panel holding focus.
        if ui.input(|i| i.pointer.any_pressed()) {
            if let Some((addr, _)) = self.shown_active.clone() {
                focus_back(&addr);
            }
        }
        if self
            .done_until
            .map(|t| Instant::now() >= t)
            .unwrap_or(false)
        {
            self.done_until = None;
        }

        let (state_txt, state_col) = self.state_line();
        if state_txt != self.last_state {
            self.last_state = state_txt.to_string();
            eprintln!("widget state {} at {}", state_txt, now_ms());
        }
        let st = self.st.clone();
        let mut dismiss = false;
        let mut start_daemon = false;
        let mut pending: Option<&'static str> = None;
        ui.painter().rect_filled(ui.max_rect(), 0.0, BG);

        egui::Frame::new()
            .fill(BG)
            .inner_margin(egui::Margin::symmetric(12, 8))
            .show(ui, |ui| {
                ui.set_min_width(256.0);
                // Header: title, state dot + one short state line, close button.
                ui.horizontal(|ui| {
                    ui.label(
                        egui::RichText::new("VoxChat")
                            .strong()
                            .size(12.5)
                            .color(DIM),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let close = ui.add(
                            egui::Button::new(egui::RichText::new("×").size(16.0).color(DIM))
                                .fill(egui::Color32::TRANSPARENT)
                                .min_size(egui::vec2(24.0, 24.0)),
                        );
                        if close.clicked() {
                            dismiss = true;
                        }
                        ui.add_space(2.0);
                        ui.label(
                            egui::RichText::new(state_txt)
                                .size(13.5)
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
                                egui::Button::new(egui::RichText::new("Start").size(12.5))
                                    .min_size(egui::vec2(64.0, 30.0)),
                            )
                            .clicked()
                        {
                            start_daemon = true;
                        }
                    });
                    return;
                }

                // Compact 2 x 2 toggles with comfortable 30 px hit areas.
                let gap = 8.0;
                let btn_w = (ui.available_width() - gap) / 2.0;
                let toggle = |ui: &mut egui::Ui,
                              label: &str,
                              on: bool,
                              on_col: egui::Color32,
                              cmd: &'static str,
                              act: &mut Option<&'static str>| {
                    let text = format!("{}: {}", label, if on { "ON" } else { "OFF" });
                    let btn = egui::Button::new(
                        egui::RichText::new(text).size(12.5).strong().color(TEXT),
                    )
                    .fill(if on { on_col } else { OFF_FILL })
                    .min_size(egui::vec2(btn_w, 30.0));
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
                ui.add_space(7.0);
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
                        egui::RichText::new("PTT off - click Game to leave")
                            .size(10.5)
                            .color(egui::Color32::from_rgb(255, 190, 120)),
                    );
                }
            });

        if let Some(cmd) = pending {
            self.act(cmd);
        }
        if dismiss {
            // Hiding never cancels a recording or transcription.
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
            .with_inner_size([280.0, 132.0])
            .with_min_inner_size([280.0, 132.0])
            .with_position([1628.0, 908.0])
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
