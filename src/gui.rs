//! The settings window: a form over `config.toml`. The daemon picks up the
//! saved file on its own.

use std::time::{Duration, Instant};

use eframe::egui;

use crate::{
    config::{self, Config, Peer},
    daemon,
    proto::Msg,
};

const WIDTH: f32 = 460.0;

struct Settings {
    saved: Config,
    cfg: Config,
    /// Why the file could not be read or written.
    error: Option<String>,
    status: String,
    status_at: Option<Instant>,
}

impl Settings {
    fn new() -> Self {
        let (saved, error) = match Config::load() {
            Ok(cfg) => (cfg, None),
            Err(e) => (
                Config::default(),
                Some(format!("Could not read the config, showing defaults: {e}")),
            ),
        };
        Self {
            cfg: saved.clone(),
            saved,
            error,
            status: String::new(),
            status_at: None,
        }
    }

    fn save(&mut self) {
        for peer in &mut self.cfg.peers {
            peer.host = peer.host.trim().to_owned();
        }
        self.cfg.peers.retain(|p| !p.host.is_empty());
        match self.cfg.save() {
            Ok(()) => {
                self.saved = self.cfg.clone();
                self.error = None;
                // Show the daemon's reaction soon, not at the next poll.
                self.status_at = Some(Instant::now() - Duration::from_secs(1));
            }
            Err(e) => self.error = Some(format!("Could not save: {e}")),
        }
    }
}

impl eframe::App for Settings {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        if self
            .status_at
            .is_none_or(|at| at.elapsed() > Duration::from_secs(2))
        {
            self.status = daemon::control(&Msg::Status).unwrap_or_else(|text| text);
            self.status_at = Some(Instant::now());
        }
        ui.ctx().request_repaint_after(Duration::from_secs(1));

        let frame = egui::Frame::central_panel(ui.style()).inner_margin(16);
        egui::CentralPanel::default().frame(frame).show(ui, |ui| {
            egui::ScrollArea::vertical().show(ui, |ui| {
                // Tiling window managers stretch the window; the form stays compact.
                ui.set_max_width(WIDTH - 32.0);
                let cfg = &mut self.cfg;
                ui.checkbox(&mut cfg.enabled, "Sync enabled");
                ui.add_space(6.0);

                egui::Grid::new("general")
                    .num_columns(2)
                    .spacing([12.0, 8.0])
                    .show(ui, |ui| {
                        ui.label("This device");
                        ui.add(
                            egui::TextEdit::singleline(&mut cfg.name)
                                .hint_text(Config::default().name()),
                        );
                        ui.end_row();

                        ui.label("Sync");
                        ui.horizontal(|ui| {
                            ui.checkbox(&mut cfg.sync_text, "Text");
                            ui.checkbox(&mut cfg.sync_images, "Images");
                            ui.checkbox(&mut cfg.sync_files, "Copied files");
                        });
                        ui.end_row();

                        ui.label("");
                        ui.checkbox(
                            &mut cfg.sync_concealed,
                            "Passwords (clips marked as concealed)",
                        );
                        ui.end_row();

                        ui.label("Size limit");
                        ui.add(
                            egui::DragValue::new(&mut cfg.max_size_mb)
                                .range(1..=100_000)
                                .suffix(" MB"),
                        )
                        .on_hover_text(
                            "Larger clips are not sent automatically; `cliperr send` has no limit",
                        );
                        ui.end_row();

                        ui.label("Received files");
                        ui.text_edit_singleline(&mut cfg.download_dir)
                            .on_hover_text("Where files sent with `cliperr send` are saved");
                        ui.end_row();

                        ui.label("");
                        ui.checkbox(&mut cfg.notifications, "Notify about received files");
                        ui.end_row();
                    });

                ui.add_space(10.0);
                ui.separator();
                ui.strong("Peers");
                ui.weak("SSH destinations this machine connects to. One side of a pair is enough.");
                ui.add_space(4.0);
                let mut remove = None;
                for (i, peer) in cfg.peers.iter_mut().enumerate() {
                    ui.horizontal(|ui| {
                        ui.checkbox(&mut peer.enabled, "");
                        ui.add(
                            egui::TextEdit::singleline(&mut peer.host)
                                .hint_text("host or user@host")
                                .desired_width(260.0),
                        );
                        if ui.button("Remove").clicked() {
                            remove = Some(i);
                        }
                    });
                }
                if let Some(i) = remove {
                    cfg.peers.remove(i);
                }
                if ui.button("Add peer").clicked() {
                    cfg.peers.push(Peer::default());
                }
                ui.add_space(4.0);
                ui.checkbox(&mut cfg.discovery, "Find peers on the local network")
                    .on_hover_text(
                        "Announces this machine and connects over SSH to others running cliperr, \
                         but only to ones whose host key SSH already knows",
                    );

                ui.add_space(10.0);
                ui.separator();
                ui.horizontal(|ui| {
                    let dirty = self.cfg != self.saved;
                    if ui.add_enabled(dirty, egui::Button::new("Save")).clicked() {
                        self.save();
                    }
                    if ui.add_enabled(dirty, egui::Button::new("Revert")).clicked() {
                        self.cfg = self.saved.clone();
                    }
                    if dirty {
                        ui.weak("Unsaved changes");
                    }
                });
                if let Some(error) = &self.error {
                    ui.colored_label(ui.visuals().error_fg_color, error);
                }
                ui.weak(config::path().display().to_string());

                ui.add_space(10.0);
                ui.separator();
                ui.strong("Status");
                ui.monospace(self.status.trim_end());
            });
        });
    }
}

pub fn run() -> Result<(), String> {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("cliperr")
            .with_app_id("cliperr")
            .with_inner_size([WIDTH, 520.0])
            // A fixed size makes AeroSpace and niri float it like a dialog.
            .with_resizable(false),
        ..Default::default()
    };
    eframe::run_native(
        "cliperr",
        options,
        Box::new(|_| Ok(Box::new(Settings::new()))),
    )
    .map_err(|e| e.to_string())
}
