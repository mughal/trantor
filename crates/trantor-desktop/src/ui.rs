//! egui rendering. No database access, model calls or filesystem walking here;
//! everything goes through [`DesktopState`] and the app command API.

use eframe::egui;
use trantor_app::{AppCommands, MockApp};
use trantor_desktop::state::DesktopState;
use trantor_domain::FileState;

pub fn run() -> eframe::Result {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title(format!("Trantor {}", env!("CARGO_PKG_VERSION")))
            .with_inner_size([900.0, 600.0]),
        ..Default::default()
    };
    eframe::run_native(
        "Trantor",
        options,
        Box::new(|_cc| Ok(Box::new(TrantorApp::new()))),
    )
}

struct TrantorApp {
    state: DesktopState<MockApp>,
    focus_search: bool,
}

impl TrantorApp {
    fn new() -> Self {
        Self {
            state: DesktopState::new(MockApp::with_sample_data()),
            focus_search: true,
        }
    }

    fn handle_keys(&mut self, ctx: &egui::Context) {
        let (focus, down, up, esc) = ctx.input(|i| {
            (
                i.modifiers.command && (i.key_pressed(egui::Key::K) || i.key_pressed(egui::Key::F)),
                i.key_pressed(egui::Key::ArrowDown),
                i.key_pressed(egui::Key::ArrowUp),
                i.key_pressed(egui::Key::Escape),
            )
        });
        if focus {
            self.focus_search = true;
        }
        if down {
            self.state.select_next();
        }
        if up {
            self.state.select_prev();
        }
        if esc {
            self.state.cancel();
        }
    }
}

impl eframe::App for TrantorApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.handle_keys(&ui.ctx().clone());

        egui::Panel::top("search").show(ui, |ui| {
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                let edit = ui.add(
                    egui::TextEdit::singleline(&mut self.state.query)
                        .hint_text("Search file names (Ctrl+K)")
                        .desired_width(f32::INFINITY),
                );
                if self.focus_search {
                    edit.request_focus();
                    self.focus_search = false;
                }
                if edit.changed() {
                    self.state.run_search();
                }
            });
            ui.label(
                egui::RichText::new("Demo mode: showing synthetic sample data, not your files.")
                    .weak(),
            );
            ui.add_space(4.0);
        });

        egui::Panel::right("health").min_size(200.0).show(ui, |ui| {
            ui.heading("Index health");
            let h = &self.state.health;
            egui::Grid::new("health_grid")
                .num_columns(2)
                .show(ui, |ui| {
                    for (label, v) in [
                        ("Roots", u64::from(h.roots)),
                        ("Known files", h.files_known),
                        ("Queued", h.queued),
                        ("Indexed", h.indexed),
                        ("Skipped", h.skipped),
                        ("Failed", h.failed),
                        ("Stale", h.stale),
                        ("Inaccessible", h.inaccessible),
                    ] {
                        ui.label(label);
                        ui.label(v.to_string());
                        ui.end_row();
                    }
                });
            ui.separator();
            let paused = self.state.app().is_paused();
            if ui
                .button(if paused {
                    "Resume indexing"
                } else {
                    "Pause indexing"
                })
                .clicked()
            {
                self.state.toggle_pause();
            }
        });

        egui::CentralPanel::default().show(ui, |ui| {
            if let Some(err) = &self.state.error {
                ui.colored_label(ui.visuals().error_fg_color, err);
            }
            if !self.state.status_line.is_empty() {
                ui.label(&self.state.status_line);
            }
            egui::ScrollArea::vertical().show(ui, |ui| {
                let mut clicked = None;
                for (i, hit) in self.state.results.iter().enumerate() {
                    let selected = self.state.selected == Some(i);
                    let suffix = match hit.state {
                        FileState::Present => "",
                        FileState::Missing => "  [missing]",
                        FileState::Offline => "  [offline]",
                        FileState::Excluded => "  [excluded]",
                        FileState::Unreadable => "  [unreadable]",
                    };
                    let text = format!("{}{}\n{}", hit.file_name, suffix, hit.display_path);
                    if ui.selectable_label(selected, text).clicked() {
                        clicked = Some(i);
                    }
                }
                if clicked.is_some() {
                    self.state.selected = clicked;
                }
            });
        });
    }
}
