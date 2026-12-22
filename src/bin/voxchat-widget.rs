//! VoxChat tray widget: a tiny always-available panel window.
//! Shows auto-read ON/OFF, whether VoxChat is speaking, and game mode.
//! One click toggles auto-read; one click toggles game mode.
//! Talks to the VoxChat daemon over its local Unix socket (std only).
#![allow(dead_code)]

#[path = "../util.rs"]
mod util;

use eframe::egui;
use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::time::{Duration, Instant};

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
    status_msg: String,
}

impl Widget {
    fn new() -> Self {
        let mut st = State::default();
        st.poll();
        Self {
            st,
            last_poll: Instant::now(),
            status_msg: String::new(),
        }
    }

    fn act(&mut self, cmd: &str) {
        match send_cmd(cmd) {
            Some(r) => self.status_msg = r,
            None => self.status_msg = "daemon not running".into(),
        }
        self.st.poll();
        self.last_poll = Instant::now();
    }
}

impl eframe::App for Widget {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        if self.last_poll.elapsed() >= Duration::from_millis(250) {
            self.st.poll();
            self.last_poll = Instant::now();
        }
        // Poll at 4 Hz when idle; repaint at once after a click.
        ui.ctx().request_repaint_after(Duration::from_millis(250));

        egui::Frame::new()
            .fill(egui::Color32::from_rgb(18, 20, 26))
            .inner_margin(12)
            .show(ui, |ui| {
                ui.set_min_width(228.0);
                ui.horizontal(|ui| {
                    ui.label(
                        egui::RichText::new("VoxChat")
                            .strong()
                            .size(17.0)
                            .color(egui::Color32::from_rgb(235, 238, 245)),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let (txt, col) = if !self.st.connected {
                            ("daemon off", egui::Color32::from_rgb(150, 150, 160))
                        } else if self.st.wake && self.st.wake_state == "listening" {
                            ("listening", egui::Color32::from_rgb(255, 176, 64))
                        } else if self.st.speaking {
                            ("speaking", egui::Color32::from_rgb(255, 176, 64))
                        } else if self.st.muted {
                            ("muted", egui::Color32::from_rgb(150, 150, 160))
                        } else {
                            ("idle", egui::Color32::from_rgb(96, 210, 130))
                        };
                        ui.label(egui::RichText::new(txt).size(12.0).color(col));
                        let (rect, _) = ui.allocate_exact_size(
                            egui::vec2(10.0, 10.0),
                            egui::Sense::hover(),
                        );
                        ui.painter().circle_filled(rect.center(), 4.0, col);
                    });
                });
                ui.add_space(8.0);

                if !self.st.connected {
                    ui.label(
                        egui::RichText::new("Daemon is not running.")
                            .size(13.0)
                            .color(egui::Color32::from_rgb(230, 230, 235)),
                    );
                    ui.add_space(6.0);
                    if ui
                        .add_sized(
                            [ui.available_width(), 30.0],
                            egui::Button::new("Start daemon"),
                        )
                        .clicked()
                    {
                        let _ = std::process::Command::new("voxchat")
                            .arg("start")
                            .stdout(std::process::Stdio::null())
                            .stderr(std::process::Stdio::null())
                            .spawn();
                        self.status_msg = "starting daemon...".into();
                    }
                    return;
                }

                // Auto-read toggle.
                let ar_btn = if self.st.autoread {
                    egui::Button::new(egui::RichText::new("Auto-read: ON").size(15.0).strong())
                        .fill(egui::Color32::from_rgb(32, 112, 68))
                } else {
                    egui::Button::new(egui::RichText::new("Auto-read: OFF").size(15.0).strong())
                        .fill(egui::Color32::from_rgb(52, 56, 68))
                };
                if ui
                    .add_sized([ui.available_width(), 34.0], ar_btn)
                    .clicked()
                {
                    self.act("autoread toggle");
                }
                ui.add_space(6.0);

                // Auto-send toggle (press Enter after dictation).
                let as_btn = if self.st.auto_send {
                    egui::Button::new(
                        egui::RichText::new("Auto-send: ON  (Enter)")
                            .size(15.0)
                            .strong(),
                    )
                    .fill(egui::Color32::from_rgb(96, 74, 150))
                } else {
                    egui::Button::new(egui::RichText::new("Auto-send: OFF").size(15.0).strong())
                        .fill(egui::Color32::from_rgb(52, 56, 68))
                };
                if ui
                    .add_sized([ui.available_width(), 34.0], as_btn)
                    .clicked()
                {
                    self.act("autosend toggle");
                }
                ui.add_space(6.0);

                // Game mode toggle.
                let gm_btn = if self.st.game {
                    egui::Button::new(
                        egui::RichText::new("Game mode: ON  (PTT off)")
                            .size(15.0)
                            .strong(),
                    )
                    .fill(egui::Color32::from_rgb(150, 78, 26))
                } else {
                    egui::Button::new(egui::RichText::new("Game mode: OFF").size(15.0).strong())
                        .fill(egui::Color32::from_rgb(52, 56, 68))
                };
                if ui
                    .add_sized([ui.available_width(), 34.0], gm_btn)
                    .clicked()
                {
                    self.act("game toggle");
                }
                ui.add_space(4.0);

                ui.add_space(6.0);

                // Wake mode toggle.
                let wk_btn = if self.st.wake {
                    egui::Button::new(
                        egui::RichText::new("Wake mode: ON").size(15.0).strong(),
                    )
                    .fill(egui::Color32::from_rgb(36, 84, 132))
                } else {
                    egui::Button::new(
                        egui::RichText::new("Wake mode: OFF").size(15.0).strong(),
                    )
                    .fill(egui::Color32::from_rgb(52, 56, 68))
                };
                if ui
                    .add_sized([ui.available_width(), 34.0], wk_btn)
                    .clicked()
                {
                    self.act("wake toggle");
                }
                ui.add_space(4.0);

                if self.st.game {
                    ui.label(
                        egui::RichText::new(
                            "Game mode ON: Caps Lock PTT is off. Double-tap Caps Lock to leave.",
                        )
                        .size(11.0)
                        .color(egui::Color32::from_rgb(255, 190, 120)),
                    );
                }
                if self.st.wake {
                    let (txt, col) = if self.st.wake_state == "listening" {
                        (
                            "Wake: listening... speak now".to_string(),
                            egui::Color32::from_rgb(255, 176, 64),
                        )
                    } else {
                        let phrases = if self.st.wake_phrases.is_empty() {
                            "wake word".to_string()
                        } else {
                            self.st.wake_phrases.clone()
                        };
                        (
                            format!("Wake: waiting for {}", phrases),
                            egui::Color32::from_rgb(130, 190, 255),
                        )
                    };
                    ui.label(egui::RichText::new(txt).size(11.5).color(col));
                }
                if !self.st.game {
                    ui.label(
                        egui::RichText::new(
                            "Hold Caps Lock to talk. Double-tap Caps Lock for game mode.",
                        )
                        .size(11.0)
                        .color(egui::Color32::from_rgb(150, 156, 170)),
                    );
                }
                if !self.status_msg.is_empty() {
                    ui.add_space(2.0);
                    ui.label(
                        egui::RichText::new(&self.status_msg)
                            .size(11.0)
                            .color(egui::Color32::from_rgb(140, 146, 160)),
                    );
                }
            });
    }
}

fn main() -> eframe::Result {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("VoxChat")
            .with_app_id("voxchat-widget")
            .with_inner_size([276.0, 304.0])
            .with_min_inner_size([240.0, 274.0])
            .with_resizable(false)
            .with_always_on_top(),
        ..Default::default()
    };
    eframe::run_native(
        "VoxChat",
        options,
        Box::new(|cc| {
            let mut visuals = egui::Visuals::dark();
            visuals.panel_fill = egui::Color32::from_rgb(18, 20, 26);
            visuals.window_fill = visuals.panel_fill;
            cc.egui_ctx.set_visuals(visuals);
            Ok(Box::new(Widget::new()))
        }),
    )
}
