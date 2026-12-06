//! egui rendering. No database access, model calls or filesystem walking here;
//! everything goes through [`DesktopState`] and the app command API.
//!
//! Layout (Explorer-like): search bar on top, navigation on the left
//! (Home, folders, file types), the main pane in the middle (dashboard tiles
//! or a file list), a preview pane on the right for the selected file, and a
//! status bar at the bottom with the number of files seen on the right.

use crate::actions;
use eframe::egui::{self, Color32, CornerRadius, RichText, Sense, Stroke, Vec2};
use egui_extras::{Column, TableBuilder};
use std::time::{Duration, Instant};
use trantor_app::{AppCommands, BrowseOrder, FileCategory, LocalApp};
use trantor_desktop::state::{DesktopState, ListItem, View};
use trantor_domain::{FileState, RootState, Timestamp};

const REFRESH_EVERY: Duration = Duration::from_millis(1500);

pub fn run(app: Result<LocalApp, String>, offset: time::UtcOffset) -> eframe::Result {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title(format!("Trantor {}", env!("CARGO_PKG_VERSION")))
            .with_inner_size([1200.0, 760.0])
            .with_min_inner_size([760.0, 480.0]),
        // Always open in the middle of the primary screen.
        centered: true,
        ..Default::default()
    };
    eframe::run_native(
        "Trantor",
        options,
        Box::new(move |cc| {
            egui_extras::install_image_loaders(&cc.egui_ctx);
            Ok(match app {
                Ok(app) => Box::new(TrantorApp::new(app, offset)) as Box<dyn eframe::App>,
                Err(e) => Box::new(StartupError(e)),
            })
        }),
    )
}

/// Shown instead of the app when the index cannot be opened.
struct StartupError(String);

impl eframe::App for StartupError {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        egui::CentralPanel::default().show(ui, |ui| {
            ui.heading("Trantor could not open its index");
            ui.label(&self.0);
            ui.label("Run `trantor-cli doctor --check-database` for details.");
        });
    }
}

pub fn category_color(c: FileCategory) -> Color32 {
    match c {
        FileCategory::Docs => Color32::from_rgb(0x3B, 0x82, 0xF6),
        FileCategory::Sheets => Color32::from_rgb(0x16, 0xA3, 0x4A),
        FileCategory::Pdfs => Color32::from_rgb(0xE5, 0x48, 0x4D),
        FileCategory::Images => Color32::from_rgb(0x8E, 0x4E, 0xC6),
        FileCategory::Videos => Color32::from_rgb(0xF7, 0x6B, 0x15),
        FileCategory::Others => Color32::from_rgb(0x12, 0xA5, 0x94),
    }
}

/// A small colored rounded square with the category's initial (the bundled
/// fonts have no reliable file-type emoji).
fn badge(ui: &mut egui::Ui, c: FileCategory, side: f32) {
    let (rect, _) = ui.allocate_exact_size(Vec2::splat(side), Sense::hover());
    ui.painter()
        .rect_filled(rect, CornerRadius::same(4), category_color(c));
    ui.painter().text(
        rect.center(),
        egui::Align2::CENTER_CENTER,
        &c.label()[..1],
        egui::FontId::proportional(side * 0.62),
        Color32::WHITE,
    );
}

fn human_size(n: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut v = n as f64;
    let mut u = 0;
    while v >= 1024.0 && u < UNITS.len() - 1 {
        v /= 1024.0;
        u += 1;
    }
    if u == 0 {
        format!("{n} B")
    } else {
        format!("{v:.1} {}", UNITS[u])
    }
}

fn with_thousands(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, ch) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

struct TrantorApp {
    state: DesktopState<LocalApp>,
    offset: time::UtcOffset,
    focus_search: bool,
    last_refresh: Instant,
    confirm_remove: Option<trantor_domain::RootId>,
    scroll_to_selected: bool,
}

impl TrantorApp {
    fn new(app: LocalApp, offset: time::UtcOffset) -> Self {
        Self {
            state: DesktopState::new(app),
            offset,
            focus_search: true,
            last_refresh: Instant::now(),
            confirm_remove: None,
            scroll_to_selected: false,
        }
    }

    fn date(&self, t: Option<Timestamp>) -> String {
        t.map(|t| {
            let t = t.to_offset(self.offset);
            format!(
                "{:04}-{:02}-{:02} {:02}:{:02}",
                t.year(),
                u8::from(t.month()),
                t.day(),
                t.hour(),
                t.minute()
            )
        })
        .unwrap_or_default()
    }

    fn handle_keys(&mut self, ctx: &egui::Context) {
        let (focus, down, up, esc, enter) = ctx.input(|i| {
            (
                i.modifiers.command && (i.key_pressed(egui::Key::K) || i.key_pressed(egui::Key::F)),
                i.key_pressed(egui::Key::ArrowDown),
                i.key_pressed(egui::Key::ArrowUp),
                i.key_pressed(egui::Key::Escape),
                i.key_pressed(egui::Key::Enter),
            )
        });
        if focus {
            self.focus_search = true;
        }
        if down {
            self.state.select_next();
            self.scroll_to_selected = true;
        }
        if up {
            self.state.select_prev();
            self.scroll_to_selected = true;
        }
        if esc {
            self.state.cancel();
        }
        if enter && let Some(item) = self.state.selected_item() {
            let r = actions::open(&item.path);
            self.note(r);
        }
    }

    fn note(&mut self, r: Result<(), String>) {
        if let Err(e) = r {
            self.state.error = Some(e);
        }
    }

    fn pick_folder(&mut self) {
        if let Some(path) = actions::pick_folder() {
            if self.state.view == View::Setup {
                self.state.folder_input = path.display().to_string();
                self.state.add_typed_folder();
            } else {
                self.state.add_folder(path);
            }
        }
    }

    // ---- top bar -------------------------------------------------------

    fn top_bar(&mut self, ui: &mut egui::Ui) {
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            if ui
                .add_enabled(self.state.view != View::Setup, egui::Button::new("Home"))
                .on_hover_text("Home")
                .clicked()
            {
                self.state.cancel();
            }
            let crumb = self.breadcrumb();
            ui.label(RichText::new(crumb).strong());
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let edit = ui.add(
                    egui::TextEdit::singleline(&mut self.state.query)
                        .hint_text("Search file names (Ctrl+K)")
                        .desired_width(340.0),
                );
                if self.focus_search {
                    edit.request_focus();
                    self.focus_search = false;
                }
                if edit.changed() {
                    self.state.run_search();
                }
            });
        });
        ui.add_space(6.0);
    }

    fn breadcrumb(&self) -> String {
        let place = self
            .state
            .root_filter
            .and_then(|id| self.state.roots.iter().find(|r| r.id == id))
            .map_or("All folders".to_owned(), |r| r.display_name.clone());
        match self.state.view {
            View::Setup => "Choose what to index".to_owned(),
            View::Dashboard => place,
            View::Category(c) => format!("{place}  ›  {}", c.label()),
            View::Search => format!("Search results in {place}"),
        }
    }

    // ---- navigation ----------------------------------------------------

    fn nav(&mut self, ui: &mut egui::Ui) {
        egui::ScrollArea::vertical().show(ui, |ui| {
            ui.add_space(6.0);
            let home = self.state.view == View::Dashboard && self.state.root_filter.is_none();
            if ui.selectable_label(home, "Home").clicked() {
                self.state.query.clear();
                self.state.select_root(None);
                self.state.show_dashboard();
            }
            ui.add_space(8.0);
            ui.label(RichText::new("FOLDERS").small().weak());
            let roots = self.state.roots.clone();
            for root in &roots {
                let selected = self.state.root_filter == Some(root.id);
                let badge = match root.state {
                    RootState::Scanning => " (scanning)",
                    RootState::Paused => " (paused)",
                    RootState::Offline => " (offline)",
                    RootState::Inaccessible => " (no access)",
                    RootState::NotScanned => " (waiting)",
                    RootState::Idle => "",
                };
                let resp = ui
                    .selectable_label(selected, format!("{}{badge}", root.display_name))
                    .on_hover_text(root.path.display().to_string());
                if resp.clicked() {
                    self.state.select_root(Some(root.id));
                    if self.state.view == View::Search {
                        self.state.run_search();
                    }
                }
                resp.context_menu(|ui| {
                    if ui.button("Rescan now").clicked() {
                        self.state.rescan(root.id);
                        ui.close();
                    }
                    if ui.button("Open in Explorer").clicked() {
                        let r = actions::open(&root.path);
                        self.note(r);
                        ui.close();
                    }
                    if ui.button("Remove from index…").clicked() {
                        self.confirm_remove = Some(root.id);
                        ui.close();
                    }
                });
            }
            if ui.button("+ Add folder…").clicked() {
                self.pick_folder();
            }
            ui.add_space(10.0);
            ui.label(RichText::new("FILE TYPES").small().weak());
            for c in FileCategory::ALL {
                let selected = self.state.view == View::Category(c);
                let n = self.state.counts.get(c);
                ui.horizontal(|ui| {
                    let (rect, _) = ui.allocate_exact_size(Vec2::splat(10.0), Sense::hover());
                    ui.painter()
                        .circle_filled(rect.center(), 5.0, category_color(c));
                    if ui
                        .selectable_label(
                            selected,
                            format!("{}  ({})", c.label(), with_thousands(n)),
                        )
                        .clicked()
                    {
                        self.state.show_category(c);
                    }
                });
            }
            ui.add_space(10.0);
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
            ui.add_space(6.0);
            self.health_summary(ui);
        });
    }

    fn health_summary(&self, ui: &mut egui::Ui) {
        let h = &self.state.health;
        egui::CollapsingHeader::new("Index health")
            .default_open(false)
            .show(ui, |ui| {
                egui::Grid::new("health_grid")
                    .num_columns(2)
                    .show(ui, |ui| {
                        for (label, v) in [
                            ("Files seen", h.files_known),
                            ("Searchable", h.indexed),
                            ("Scans waiting", h.queued),
                            ("Missing", h.stale),
                            ("Unreadable / offline", h.inaccessible),
                            ("Skipped", h.skipped),
                            ("Failed scans", h.failed),
                        ] {
                            ui.label(label);
                            ui.label(with_thousands(v));
                            ui.end_row();
                        }
                    });
                if h.is_complete() {
                    ui.label(
                        RichText::new("All folders fully scanned")
                            .color(Color32::from_rgb(0x16, 0xA3, 0x4A)),
                    );
                } else {
                    ui.label(RichText::new("Results may be incomplete").weak());
                }
            });
    }

    // ---- main pane -----------------------------------------------------

    fn setup_screen(&mut self, ui: &mut egui::Ui) {
        ui.add_space(20.0);
        ui.heading("Choose what to index");
        ui.label("Trantor only looks inside folders you approve. Nothing is read until you press Start indexing.");
        ui.add_space(12.0);
        if self.state.setup.is_empty() {
            ui.label(RichText::new("No standard folders found. Add your own below.").weak());
        }
        for choice in &mut self.state.setup {
            ui.checkbox(
                &mut choice.checked,
                format!("{}    {}", choice.label, choice.path.display()),
            );
        }
        ui.add_space(10.0);
        ui.horizontal(|ui| {
            let edit = ui.add(
                egui::TextEdit::singleline(&mut self.state.folder_input)
                    .hint_text("Type or paste a folder path")
                    .desired_width(360.0),
            );
            let enter = edit.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            if ui.button("Add").clicked() || enter {
                self.state.add_typed_folder();
            }
            if ui.button("Browse…").clicked() {
                self.pick_folder();
            }
        });
        ui.add_space(16.0);
        let any = self.state.setup.iter().any(|c| c.checked);
        let button = egui::Button::new(
            RichText::new("  Start indexing  ")
                .size(18.0)
                .color(Color32::WHITE),
        )
        .fill(category_color(FileCategory::Docs))
        .corner_radius(CornerRadius::same(8));
        if ui.add_enabled(any, button).clicked() {
            self.state.start_indexing();
        }
    }

    fn dashboard(&mut self, ui: &mut egui::Ui) {
        ui.add_space(10.0);
        let total = self.state.counts.total();
        ui.horizontal(|ui| {
            ui.heading(format!("{} files", with_thousands(total)));
            if self.state.health.scanning.is_some() {
                ui.spinner();
                ui.label(RichText::new("indexing…").weak());
            }
        });
        ui.add_space(10.0);
        let avail = ui.available_width();
        let cols = if avail > 900.0 { 3 } else { 2 };
        let gap = 14.0;
        let w = ((avail - gap * (cols as f32 - 1.0)) / cols as f32).max(160.0);
        let h = 118.0;
        let mut clicked = None;
        for row in FileCategory::ALL.chunks(cols) {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = gap;
                for &c in row {
                    if self.tile(ui, c, Vec2::new(w, h), total) {
                        clicked = Some(c);
                    }
                }
            });
            ui.add_space(gap);
        }
        if let Some(c) = clicked {
            self.state.show_category(c);
        }
        ui.add_space(6.0);
        ui.label(RichText::new("Recently modified").strong());
        ui.separator();
        let recent = self.state.recent.clone();
        if recent.is_empty() {
            ui.label(
                RichText::new("No files yet. They appear here as folders are indexed.").weak(),
            );
        }
        for item in recent {
            ui.horizontal(|ui| {
                badge(ui, item.category, 16.0);
                let r = ui
                    .link(&item.name)
                    .on_hover_text(item.path.display().to_string());
                if r.clicked() {
                    let res = actions::open(&item.path);
                    self.note(res);
                }
                ui.label(RichText::new(self.date(item.modified_at)).weak());
                ui.label(RichText::new(&item.folder).weak());
            });
        }
    }

    /// A colorful clickable count tile. Returns true when clicked.
    fn tile(&self, ui: &mut egui::Ui, c: FileCategory, size: Vec2, total: u64) -> bool {
        let (rect, resp) = ui.allocate_exact_size(size, Sense::click());
        let color = category_color(c);
        let hovered = resp.hovered();
        let fill = if hovered {
            color.gamma_multiply(1.0)
        } else {
            color.gamma_multiply(0.88)
        };
        let p = ui.painter();
        p.rect_filled(rect, CornerRadius::same(12), fill);
        let n = self.state.counts.get(c);
        let white = Color32::WHITE;
        p.text(
            rect.left_top() + Vec2::new(16.0, 14.0),
            egui::Align2::LEFT_TOP,
            c.label(),
            egui::FontId::proportional(18.0),
            white,
        );
        p.text(
            rect.left_bottom() + Vec2::new(16.0, -14.0),
            egui::Align2::LEFT_BOTTOM,
            with_thousands(n),
            egui::FontId::proportional(36.0),
            white,
        );
        if total > 0 {
            let pct = n as f32 / total as f32;
            let bar = egui::Rect::from_min_size(
                rect.right_bottom() + Vec2::new(-96.0, -26.0),
                Vec2::new(80.0, 8.0),
            );
            p.rect_filled(bar, CornerRadius::same(4), white.gamma_multiply(0.3));
            let mut fillbar = bar;
            fillbar.set_width(80.0 * pct);
            p.rect_filled(fillbar, CornerRadius::same(4), white);
            p.text(
                bar.right_top() + Vec2::new(0.0, -4.0),
                egui::Align2::RIGHT_BOTTOM,
                format!("{:.0}%", pct * 100.0),
                egui::FontId::proportional(13.0),
                white,
            );
        }
        if hovered {
            p.rect_stroke(
                rect,
                CornerRadius::same(12),
                Stroke::new(2.0, white),
                egui::StrokeKind::Inside,
            );
        }
        resp.on_hover_cursor(egui::CursorIcon::PointingHand)
            .clicked()
    }

    fn file_list(&mut self, ui: &mut egui::Ui) {
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            let shown = self.state.items.len() as u64;
            let mut label = if shown < self.state.total {
                format!(
                    "Showing {} of {} files",
                    with_thousands(shown),
                    with_thousands(self.state.total)
                )
            } else {
                format!("{} files", with_thousands(self.state.total))
            };
            if self.state.index_incomplete {
                label.push_str("  (index still catching up)");
            }
            ui.label(label);
            if matches!(self.state.view, View::Category(_)) {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let mut order = self.state.order;
                    egui::ComboBox::from_id_salt("order")
                        .selected_text(match order {
                            BrowseOrder::Recent => "Newest first",
                            BrowseOrder::Name => "Name",
                            BrowseOrder::Largest => "Largest first",
                        })
                        .show_ui(ui, |ui| {
                            ui.selectable_value(&mut order, BrowseOrder::Recent, "Newest first");
                            ui.selectable_value(&mut order, BrowseOrder::Name, "Name");
                            ui.selectable_value(&mut order, BrowseOrder::Largest, "Largest first");
                        });
                    ui.label("Sort:");
                    if order != self.state.order {
                        self.state.set_order(order);
                    }
                });
            }
        });
        if let View::Search = self.state.view
            && self.state.items.is_empty()
        {
            ui.add_space(20.0);
            ui.label(RichText::new("No file names match.").weak());
            return;
        }
        let items = self.state.items.clone();
        let selected = self.state.selected;
        let scroll_to = self.scroll_to_selected.then_some(selected).flatten();
        self.scroll_to_selected = false;
        let mut clicked = None;
        let mut double = None;
        let mut table = TableBuilder::new(ui)
            .striped(true)
            .sense(Sense::click())
            .cell_layout(egui::Layout::left_to_right(egui::Align::Center))
            .column(Column::exact(26.0))
            .column(Column::remainder().at_least(180.0).clip(true))
            .column(
                Column::initial(220.0)
                    .at_least(80.0)
                    .clip(true)
                    .resizable(true),
            )
            .column(Column::exact(80.0))
            .column(Column::exact(130.0));
        if let Some(row) = scroll_to {
            table = table.scroll_to_row(row, None);
        }
        table
            .header(22.0, |mut h| {
                for t in ["", "Name", "Folder", "Size", "Modified"] {
                    h.col(|ui| {
                        ui.strong(t);
                    });
                }
            })
            .body(|body| {
                body.rows(24.0, items.len(), |mut row| {
                    let i = row.index();
                    let item = &items[i];
                    row.set_selected(selected == Some(i));
                    row.col(|ui| {
                        badge(ui, item.category, 18.0);
                    });
                    row.col(|ui| {
                        let mut t = RichText::new(&item.name);
                        if item.state != FileState::Present {
                            t = t.weak().italics();
                        }
                        ui.label(t);
                    });
                    row.col(|ui| {
                        ui.label(RichText::new(&item.folder).weak());
                    });
                    row.col(|ui| {
                        ui.label(human_size(item.size_bytes));
                    });
                    row.col(|ui| {
                        ui.label(self.date(item.modified_at));
                    });
                    let resp = row.response();
                    if resp.clicked() {
                        clicked = Some(i);
                    }
                    if resp.double_clicked() {
                        double = Some(i);
                    }
                });
            });
        if let Some(i) = clicked {
            self.state.selected = Some(i);
        }
        if let Some(i) = double
            && let Some(item) = self.state.items.get(i)
        {
            let r = actions::open(&item.path);
            self.note(r);
        }
    }

    // ---- preview pane --------------------------------------------------

    fn preview(&mut self, ui: &mut egui::Ui, item: &ListItem) {
        let color = category_color(item.category);
        ui.add_space(10.0);
        let is_image = matches!(
            item.extension.as_deref(),
            Some("jpg" | "jpeg" | "png" | "gif" | "bmp" | "webp")
        );
        if is_image && item.state == FileState::Present && item.size_bytes < 50 * 1024 * 1024 {
            let uri = format!("file://{}", item.path.display());
            ui.add(
                egui::Image::new(uri)
                    .max_width(ui.available_width())
                    .max_height(260.0)
                    .corner_radius(CornerRadius::same(6)),
            );
        } else {
            let (rect, _) =
                ui.allocate_exact_size(Vec2::new(ui.available_width(), 120.0), Sense::hover());
            ui.painter()
                .rect_filled(rect, CornerRadius::same(10), color.gamma_multiply(0.9));
            ui.painter().text(
                rect.center(),
                egui::Align2::CENTER_CENTER,
                item.extension.as_deref().unwrap_or("file").to_uppercase(),
                egui::FontId::proportional(34.0),
                Color32::WHITE,
            );
        }
        ui.add_space(10.0);
        ui.label(RichText::new(&item.name).heading().strong());
        ui.add_space(6.0);
        egui::Grid::new("preview_grid")
            .num_columns(2)
            .spacing([10.0, 4.0])
            .show(ui, |ui| {
                ui.label(RichText::new("Type").weak());
                ui.label(format!(
                    "{} ({})",
                    item.category.label(),
                    item.extension.as_deref().unwrap_or("no extension")
                ));
                ui.end_row();
                ui.label(RichText::new("Size").weak());
                ui.label(format!(
                    "{} ({} bytes)",
                    human_size(item.size_bytes),
                    with_thousands(item.size_bytes)
                ));
                ui.end_row();
                ui.label(RichText::new("Modified").weak());
                ui.label(self.date(item.modified_at));
                ui.end_row();
                ui.label(RichText::new("Status").weak());
                ui.label(match item.state {
                    FileState::Present => "Available",
                    FileState::Missing => "Missing (not seen in the last scan)",
                    FileState::Offline => "Offline (drive not connected)",
                    FileState::Excluded => "Excluded",
                    FileState::Unreadable => "Unreadable",
                });
                ui.end_row();
                if let Some(m) = item.match_kind {
                    ui.label(RichText::new("Matched").weak());
                    ui.label(match m {
                        trantor_domain::MatchKind::ExactFilename => "exact file name",
                        trantor_domain::MatchKind::Filename => "file name",
                        trantor_domain::MatchKind::Path => "folder path",
                        trantor_domain::MatchKind::Content => "content",
                        trantor_domain::MatchKind::Semantic => "meaning",
                    });
                    ui.end_row();
                }
            });
        ui.add_space(6.0);
        ui.label(RichText::new("Location").weak());
        ui.add(egui::Label::new(item.path.display().to_string()).wrap());
        ui.add_space(10.0);
        ui.horizontal(|ui| {
            if ui.button("Open").clicked() {
                let r = actions::open(&item.path);
                self.note(r);
            }
            if ui.button("Show in folder").clicked() {
                let r = actions::reveal(&item.path);
                self.note(r);
            }
            if ui.button("Copy path").clicked() {
                ui.ctx().copy_text(item.path.display().to_string());
                self.state.set_notice("Path copied");
            }
        });
    }

    fn footer(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            let status = self.state.status_text();
            if self.state.health.scanning.is_some() {
                ui.spinner();
            }
            let warn = self.state.health.last_error.is_some();
            ui.label(if warn {
                RichText::new(status).color(ui.visuals().warn_fg_color)
            } else {
                RichText::new(status)
            });
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.label(
                    RichText::new(format!(
                        "{} files seen",
                        with_thousands(self.state.health.files_known)
                    ))
                    .strong(),
                );
                ui.separator();
                ui.label(format!(
                    "{} folder{}",
                    self.state.roots.len(),
                    if self.state.roots.len() == 1 { "" } else { "s" }
                ));
            });
        });
    }

    fn remove_dialog(&mut self, ctx: &egui::Context) {
        let Some(id) = self.confirm_remove else {
            return;
        };
        let name = self
            .state
            .roots
            .iter()
            .find(|r| r.id == id)
            .map_or_else(|| "this folder".to_owned(), |r| r.display_name.clone());
        let mut open = true;
        let mut decided = None;
        egui::Window::new("Remove folder from index?")
            .collapsible(false)
            .resizable(false)
            .open(&mut open)
            .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
            .show(ctx, |ui| {
                ui.label(format!(
                    "Trantor will forget everything it indexed in {name}. Your files stay exactly where they are."
                ));
                ui.horizontal(|ui| {
                    if ui.button("Remove").clicked() {
                        decided = Some(true);
                    }
                    if ui.button("Cancel").clicked() {
                        decided = Some(false);
                    }
                });
            });
        if decided == Some(true) {
            self.state.remove_root(id);
        }
        if decided.is_some() || !open {
            self.confirm_remove = None;
        }
    }
}

impl eframe::App for TrantorApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        if self.last_refresh.elapsed() >= REFRESH_EVERY {
            self.last_refresh = Instant::now();
            self.state.refresh();
        }
        ctx.request_repaint_after(REFRESH_EVERY);
        self.handle_keys(&ctx);

        egui::Panel::top("top").show(ui, |ui| self.top_bar(ui));
        egui::Panel::bottom("footer").show(ui, |ui| {
            ui.add_space(2.0);
            self.footer(ui);
            ui.add_space(2.0);
        });
        if self.state.view != View::Setup {
            egui::Panel::left("nav")
                .resizable(true)
                .default_size(220.0)
                .min_size(170.0)
                .show(ui, |ui| self.nav(ui));
        }
        let preview = matches!(self.state.view, View::Category(_) | View::Search)
            .then(|| self.state.selected_item().cloned())
            .flatten();
        if let Some(item) = preview {
            egui::Panel::right("preview")
                .resizable(true)
                .default_size(300.0)
                .min_size(220.0)
                .show(ui, |ui| {
                    egui::ScrollArea::vertical().show(ui, |ui| self.preview(ui, &item));
                });
        }
        egui::CentralPanel::default().show(ui, |ui| {
            if let Some(err) = self.state.error.clone() {
                ui.horizontal(|ui| {
                    ui.colored_label(ui.visuals().error_fg_color, format!("Problem: {err}"));
                    if ui.small_button("Dismiss").clicked() {
                        self.state.error = None;
                    }
                });
            }
            match self.state.view {
                View::Setup => {
                    egui::ScrollArea::vertical().show(ui, |ui| self.setup_screen(ui));
                }
                View::Dashboard => {
                    egui::ScrollArea::vertical().show(ui, |ui| self.dashboard(ui));
                }
                View::Category(_) | View::Search => self.file_list(ui),
            }
        });
        self.remove_dialog(&ctx);
    }
}
