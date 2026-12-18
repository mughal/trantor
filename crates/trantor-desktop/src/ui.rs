//! egui rendering. No database access, model calls or filesystem walking here;
//! everything goes through [`DesktopState`] and the app command API.
//!
//! Layout (Explorer-like): menu and breadcrumb on top, navigation on the
//! left (Home, Search, folders, file types), the main pane in the middle
//! (dashboard tiles, the search panel, or a file list), a preview pane on
//! the right for the selected file, and a status bar at the bottom with the
//! number of files seen on the right.
//!
//! The search panel works like a chat: a composer at the bottom, and each
//! search answered with cards per section (file names, exact text inside
//! files, close matches by meaning) and file type. A card opens a result
//! tab with the file list and preview; right-click on a file offers Open,
//! Open with, Show in Explorer and Copy path.

use crate::actions;
use eframe::egui::{self, Color32, CornerRadius, RichText, Sense, Stroke, Vec2};
use egui_extras::{Column, TableBuilder};
use std::sync::mpsc;
use std::time::{Duration, Instant};
use trantor_app::facts::{FileFacts, file_facts};
use trantor_app::{
    AiAnswerState, AiTest, AppCommands, BrowseOrder, DuplicateStat, FileCategory, HashLookup,
    LocalApp, MagikaState, RecycleReport, RecycleStatus, SearchOverview, SearchSection,
    SemanticState, ai_copy, languages_line, semantic_copy,
};
use trantor_desktop::state::{
    ChatTurn, DesktopState, ListItem, SettingsTab, View, download_progress, with_thousands,
};
use trantor_desktop::update::{self, UpdateConfig, UpdateState, Updater};
use trantor_domain::{FileId, FileState, MatchKind, RootState, Timestamp};

const REFRESH_EVERY: Duration = Duration::from_millis(1500);
/// Preferred window size in points; shrunk to fit smaller or scaled screens.
const PREFERRED_SIZE: Vec2 = Vec2::new(1200.0, 760.0);

pub fn run(app: Result<LocalApp, String>, offset: time::UtcOffset) -> eframe::Result {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title(format!("Trantor {}", env!("CARGO_PKG_VERSION")))
            // A conservative first size; the first frames resize it to fit
            // the screen's work area (see `TrantorApp::fit_to_screen`).
            .with_inner_size([1000.0, 620.0])
            .with_min_inner_size([720.0, 440.0]),
        // Always open in the middle of the primary screen.
        centered: true,
        ..Default::default()
    };
    eframe::run_native(
        "Trantor",
        options,
        Box::new(move |cc| {
            egui_extras::install_image_loaders(&cc.egui_ctx);
            // Use an installed Windows fallback for Urdu and Arabic glyphs.
            // No font files are redistributed or fetched.
            #[cfg(windows)]
            if let Some(windows) = std::env::var_os("SystemRoot")
                && let Ok(data) = std::fs::read(
                    std::path::PathBuf::from(windows)
                        .join("Fonts")
                        .join("tahoma.ttf"),
                )
            {
                let mut fonts = egui::FontDefinitions::default();
                fonts
                    .font_data
                    .insert("Tahoma".into(), egui::FontData::from_owned(data).into());
                for family in fonts.families.values_mut() {
                    family.push("Tahoma".into());
                }
                cc.egui_ctx.set_fonts(fonts);
            }
            apply_style(&cc.egui_ctx);
            style_native_frame(cc);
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
        FileCategory::Code => Color32::from_rgb(0x47, 0x55, 0x69),
        FileCategory::Programs => Color32::from_rgb(0xDB, 0x27, 0x77),
        FileCategory::Others => Color32::from_rgb(0x12, 0xA5, 0x94),
    }
}

/// A framed group inside Settings.
fn settings_card(ui: &mut egui::Ui, add: impl FnOnce(&mut egui::Ui)) {
    egui::Frame::new()
        .fill(ui.visuals().faint_bg_color)
        .stroke(ui.visuals().widgets.noninteractive.bg_stroke)
        .corner_radius(CornerRadius::same(8))
        .inner_margin(12.0)
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            add(ui);
        });
}

/// Trantor's look: egui's standard dark theme for the main screen, with
/// dialogs and menus given a visible outline, rounder corners and a shadow.
pub fn apply_style(ctx: &egui::Context) {
    let mut v = egui::Visuals::dark();
    v.window_stroke = Stroke::new(1.0, Color32::from_rgb(0x5B, 0x63, 0x6E));
    v.window_corner_radius = CornerRadius::same(10);
    v.window_shadow = egui::Shadow {
        offset: [0, 8],
        blur: 28,
        spread: 0,
        color: Color32::from_black_alpha(150),
    };
    v.menu_corner_radius = CornerRadius::same(8);
    ctx.set_visuals(v);
}

/// Color of the application window's outer border.
const WINDOW_EDGE: Color32 = Color32::from_rgb(0x6B, 0x75, 0x84);

/// On Windows 11, color the window's system border and use a dark title
/// bar to match the app (Windows 10 ignores the border color). Elsewhere
/// the window manager draws the frame.
#[cfg(windows)]
fn style_native_frame(cc: &eframe::CreationContext<'_>) {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use windows_sys::Win32::Graphics::Dwm::{
        DWMWA_BORDER_COLOR, DWMWA_USE_IMMERSIVE_DARK_MODE, DwmSetWindowAttribute,
    };
    let Ok(handle) = cc.window_handle() else {
        return;
    };
    let RawWindowHandle::Win32(h) = handle.as_raw() else {
        return;
    };
    let hwnd = h.hwnd.get() as windows_sys::Win32::Foundation::HWND;
    // COLORREF is 0x00BBGGRR.
    let border: u32 = u32::from(WINDOW_EDGE.r())
        | (u32::from(WINDOW_EDGE.g()) << 8)
        | (u32::from(WINDOW_EDGE.b()) << 16);
    let dark: i32 = 1;
    #[allow(unsafe_code)]
    // SAFETY: `hwnd` is this app's live top-level window; each call passes
    // a pointer to a value of the size the attribute expects. Failures
    // (older Windows) are harmless and ignored.
    unsafe {
        DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE as u32,
            (&raw const dark).cast(),
            std::mem::size_of::<i32>() as u32,
        );
        DwmSetWindowAttribute(
            hwnd,
            DWMWA_BORDER_COLOR as u32,
            (&raw const border).cast(),
            std::mem::size_of::<u32>() as u32,
        );
    }
}

#[cfg(not(windows))]
fn style_native_frame(_cc: &eframe::CreationContext<'_>) {}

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

/// Accent for duplicate markers.
const DUP_COLOR: Color32 = Color32::from_rgb(0xD9, 0x77, 0x06);
/// Accent of AI features.
const AI_COLOR: Color32 = Color32::from_rgb(0x7C, 0x3A, 0xED);
/// "Who can read this" notices.
const PRIVACY_COLOR: Color32 = Color32::from_rgb(0xB4, 0x53, 0x09);

/// What a dashboard tile click hit.
enum TileClick {
    None,
    Open,
    Duplicates,
}

fn dup_hover(d: DuplicateStat, pending: u64) -> String {
    let mut s = format!(
        "{} sets of identical files, {} files in all. Removing the extra copies would free {}. Click to list them.",
        with_thousands(d.sets),
        with_thousands(d.files),
        human_size(d.extra_bytes)
    );
    if pending > 0 {
        s.push_str(&format!(
            "\nStill checking {} files.",
            with_thousands(pending)
        ));
    }
    s
}

/// What the right-click menu on a file asked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FileAction {
    Open,
    OpenWith,
    Reveal,
    OpenFolder,
    CopyPath,
}

/// Right-click menu of a file row. Returns the choice, if any.
fn file_menu(ui: &mut egui::Ui, item: &ListItem) -> Option<FileAction> {
    let mut out = None;
    let present = item.state == FileState::Present;
    let ext = item.extension.as_deref().unwrap_or("file").to_uppercase();
    if ui
        .add_enabled(
            present,
            egui::Button::new(RichText::new(format!("Open {ext} file")).strong()),
        )
        .on_hover_text("Open with the app Windows uses for this file type")
        .clicked()
    {
        out = Some(FileAction::Open);
    }
    if actions::CAN_OPEN_WITH
        && ui
            .add_enabled(present, egui::Button::new("Open with…"))
            .on_hover_text("Choose which app opens it")
            .clicked()
    {
        out = Some(FileAction::OpenWith);
    }
    ui.separator();
    if ui
        .add_enabled(present, egui::Button::new("Show in Explorer"))
        .on_hover_text("Open its folder with this file selected")
        .clicked()
    {
        out = Some(FileAction::Reveal);
    }
    if ui.button("Open containing folder").clicked() {
        out = Some(FileAction::OpenFolder);
    }
    ui.separator();
    if ui.button("Copy path").clicked() {
        out = Some(FileAction::CopyPath);
    }
    if out.is_some() {
        ui.close();
    }
    out
}

/// The user's search, right-aligned like a sent message.
fn question_bubble(ui: &mut egui::Ui, text: &str) {
    ui.with_layout(egui::Layout::right_to_left(egui::Align::TOP), |ui| {
        egui::Frame::new()
            .fill(category_color(FileCategory::Docs))
            .corner_radius(CornerRadius {
                nw: 14,
                ne: 4,
                sw: 14,
                se: 14,
            })
            .inner_margin(egui::Margin::symmetric(14, 8))
            .show(ui, |ui| {
                ui.set_max_width(480.0);
                ui.add(
                    egui::Label::new(RichText::new(text).color(Color32::WHITE).size(15.0)).wrap(),
                );
            });
    });
}

/// Accent per result section.
const fn section_color(s: SearchSection) -> Color32 {
    match s {
        SearchSection::Names => Color32::from_rgb(0x25, 0x63, 0xEB),
        SearchSection::Content => Color32::from_rgb(0x05, 0x96, 0x69),
        SearchSection::Meaning => AI_COLOR,
        SearchSection::Hash => HASH_COLOR,
    }
}

/// Hash search results and the hash in the preview.
const HASH_COLOR: Color32 = Color32::from_rgb(0x0E, 0x74, 0x90);

/// What a click in a search reply asked for.
enum ReplyClick {
    Correct,
    /// Open a section (of one type, or all) in a tab.
    Open(SearchSection, Option<FileCategory>),
    /// Open a section in a tab with this file selected.
    File(SearchSection, trantor_domain::FileId),
    /// Right-click menu choice on a top file.
    Menu(ListItem, FileAction),
    /// The search-by-meaning settings.
    Settings,
    /// The "Hash every file" setting.
    HashSettings,
}

/// A small clickable chip: colored dot, label and count. One widget, so
/// it wraps like a word.
fn type_chip(ui: &mut egui::Ui, c: FileCategory, n: u64) -> bool {
    let font = egui::FontId::proportional(12.5);
    let text_color = ui.visuals().text_color();
    let label = ui
        .painter()
        .layout_no_wrap(c.label().to_owned(), font.clone(), text_color);
    let count =
        ui.painter()
            .layout_no_wrap(with_thousands(n), font, ui.visuals().strong_text_color());
    let size = Vec2::new(
        8.0 + 8.0 + 5.0 + label.size().x + 6.0 + count.size().x + 9.0,
        label.size().y + 8.0,
    );
    let (rect, resp) = ui.allocate_exact_size(size, Sense::click());
    let p = ui.painter();
    let fill = if resp.hovered() {
        ui.visuals().widgets.hovered.weak_bg_fill
    } else {
        ui.visuals().widgets.inactive.weak_bg_fill
    };
    p.rect_filled(rect, CornerRadius::same(10), fill);
    let mut x = rect.left() + 8.0;
    p.circle_filled(egui::pos2(x + 4.0, rect.center().y), 4.0, category_color(c));
    x += 8.0 + 5.0;
    let y = rect.center().y - label.size().y / 2.0;
    let lw = label.size().x;
    p.galley(egui::pos2(x, y), label, text_color);
    x += lw + 6.0;
    p.galley(egui::pos2(x, y), count, text_color);
    let clicked = resp.clicked();
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
        .on_hover_text(format!(
            "Open the {} {} in a tab",
            with_thousands(n),
            c.label()
        ));
    clicked
}

/// A magnifying glass, drawn (the bundled fonts have no such symbol).
fn search_icon(ui: &mut egui::Ui, color: Color32) {
    let (rect, _) = ui.allocate_exact_size(Vec2::splat(18.0), Sense::hover());
    let c = rect.center() + Vec2::new(-2.0, -2.0);
    let stroke = Stroke::new(1.8, color);
    ui.painter().circle_stroke(c, 5.5, stroke);
    ui.painter()
        .line_segment([c + Vec2::splat(4.0), c + Vec2::splat(8.5)], stroke);
}

/// A right-pointing arrow centred in `rect`, drawn.
fn arrow_icon(p: &egui::Painter, rect: egui::Rect, color: Color32) {
    let c = rect.center();
    let stroke = Stroke::new(2.2, color);
    p.line_segment([c + Vec2::new(-6.0, 0.0), c + Vec2::new(6.0, 0.0)], stroke);
    p.line_segment([c + Vec2::new(1.0, -5.0), c + Vec2::new(6.0, 0.0)], stroke);
    p.line_segment([c + Vec2::new(1.0, 5.0), c + Vec2::new(6.0, 0.0)], stroke);
}

fn folder_of(display_path: &str) -> String {
    display_path
        .replace('\\', "/")
        .rsplit_once('/')
        .map_or_else(String::new, |(d, _)| d.to_owned())
}

fn ext_of_name(name: &str) -> Option<String> {
    name.rsplit_once('.')
        .filter(|(stem, _)| !stem.is_empty())
        .map(|(_, e)| e.to_lowercase())
}

/// One of a section's best files: badge, name, and a line on why it matched.
fn top_file_row(
    ui: &mut egui::Ui,
    section: SearchSection,
    top: &trantor_app::TopFile,
    out: &mut Option<ReplyClick>,
) {
    let h = &top.hit;
    let cat = FileCategory::of_extension(
        h.detected_type
            .clone()
            .or_else(|| ext_of_name(&h.file_name))
            .as_deref(),
    );
    let color = section_color(section);
    // A leading figure in the section's color ("3×", "83%"), then a weak
    // detail line (folder or the text around the match).
    let (lead, detail) = match section {
        SearchSection::Names | SearchSection::Hash => {
            let f = folder_of(&h.display_path);
            (
                None,
                if f.is_empty() {
                    "top folder".to_owned()
                } else {
                    f
                },
            )
        }
        SearchSection::Content => (
            top.times.map(|n| format!("{}×", with_thousands(n))),
            format!("“…{}…”", h.excerpt.clone().unwrap_or_default()),
        ),
        SearchSection::Meaning => (
            Some(format!("{:.0}%", (h.score * 100.0).clamp(0.0, 100.0))),
            "similar in meaning".to_owned(),
        ),
    };
    ui.separator();
    let resp = ui
        .scope_builder(egui::UiBuilder::new().sense(Sense::click()), |ui| {
            ui.horizontal(|ui| {
                badge(ui, cat, 18.0);
                ui.vertical(|ui| {
                    ui.add(
                        egui::Label::new(RichText::new(&h.file_name).strong())
                            .truncate()
                            .selectable(false),
                    );
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 5.0;
                        if let Some(l) = &lead {
                            ui.add(
                                egui::Label::new(RichText::new(l).size(11.5).strong().color(color))
                                    .selectable(false),
                            );
                        }
                        ui.add(
                            egui::Label::new(
                                RichText::new(&detail)
                                    .size(11.5)
                                    .color(ui.visuals().weak_text_color()),
                            )
                            .truncate()
                            .selectable(false),
                        );
                    });
                });
            })
        })
        .response;
    if resp.clicked() {
        *out = Some(ReplyClick::File(section, h.file_id));
    }
    if resp.double_clicked() {
        *out = Some(ReplyClick::Menu(item_of(h), FileAction::Open));
    }
    let item = item_of(h);
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
        .on_hover_text(format!(
            "{}\nClick to see it with the other matches; double-click to open; right-click for more.",
            h.path.display()
        ))
        .context_menu(|ui| {
            if let Some(a) = file_menu(ui, &item) {
                *out = Some(ReplyClick::Menu(item.clone(), a));
            }
        });
}

/// A list row for a search hit outside a listing (right-click actions).
fn item_of(h: &trantor_domain::SearchHit) -> ListItem {
    let extension = ext_of_name(&h.file_name);
    ListItem {
        file_id: h.file_id,
        root_id: h.root_id,
        name: h.file_name.clone(),
        folder: folder_of(&h.display_path),
        path: h.path.clone(),
        size_bytes: h.size_bytes,
        modified_at: h.modified_at,
        state: h.state,
        category: FileCategory::of_extension(h.detected_type.as_deref().or(extension.as_deref())),
        extension,
        match_kind: Some(h.match_kind),
        excerpt: h.excerpt.clone(),
        location: None,
        dup_set: None,
        dup_copies: 0,
    }
}

/// One section of a reply: a card with its total, type chips, best files
/// and "Show all".
fn section_card(
    ui: &mut egui::Ui,
    sec: &trantor_app::SectionSummary,
    out: &mut Option<ReplyClick>,
) {
    let color = section_color(sec.section);
    let frame = egui::Frame::new()
        .fill(ui.visuals().faint_bg_color)
        .stroke(Stroke::new(
            1.0,
            ui.visuals().widgets.noninteractive.bg_stroke.color,
        ))
        .corner_radius(CornerRadius::same(10))
        .inner_margin(egui::Margin {
            left: 12,
            right: 12,
            top: 12,
            bottom: 10,
        })
        .show(ui, |ui| {
            let w = ui.available_width();
            ui.set_width(w);
            ui.set_max_width(w);
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(sec.section.title())
                        .strong()
                        .size(15.0)
                        .color(color),
                );
                if sec.unavailable.is_none() {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.label(
                            RichText::new(with_thousands(sec.total()))
                                .strong()
                                .size(22.0),
                        );
                    });
                }
            });

            if let Some(why) = &sec.unavailable {
                ui.add_space(6.0);
                ui.label(RichText::new(why).weak().italics());
                if sec.section == SearchSection::Meaning && ui.link("Open settings").clicked() {
                    *out = Some(ReplyClick::Settings);
                }
                if sec.section == SearchSection::Hash
                    && why.contains("Hash every file")
                    && ui.link("Open settings").clicked()
                {
                    *out = Some(ReplyClick::HashSettings);
                }
                return;
            }
            if sec.total() == 0 {
                ui.add_space(6.0);
                ui.label(
                    RichText::new(match sec.section {
                        SearchSection::Content => {
                            "No exact text found. Try a shorter phrase or check punctuation."
                        }
                        SearchSection::Names => "No matching names or paths.",
                        SearchSection::Meaning => "No similar passages found.",
                        SearchSection::Hash => "No matching files.",
                    })
                    .weak(),
                );
                return;
            }
            ui.add_space(4.0);
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = Vec2::new(6.0, 6.0);
                for c in FileCategory::ALL {
                    let n = sec.counts.get(c);
                    if n > 0 && type_chip(ui, c, n) {
                        *out = Some(ReplyClick::Open(sec.section, Some(c)));
                    }
                }
            });
            if !sec.languages.is_empty() {
                ui.label(
                    RichText::new(format!("Code: {}", languages_line(&sec.languages, 3)))
                        .size(12.5)
                        .color(Color32::from_rgb(0x94, 0xA3, 0xB8)),
                );
            }
            ui.add_space(2.0);
            for top in &sec.top {
                top_file_row(ui, sec.section, top, out);
            }
            ui.add_space(6.0);
            let mut t = format!("Show all {}  »", with_thousands(sec.total()));
            if sec.capped {
                t = format!("Show the best {}  »", with_thousands(sec.total()));
            }
            if ui.link(RichText::new(t).color(color)).clicked() {
                *out = Some(ReplyClick::Open(sec.section, None));
            }
        });
    // Colored band along the top edge.
    let r = frame.response.rect;
    ui.painter().rect_filled(
        egui::Rect::from_min_max(r.left_top(), egui::pos2(r.right(), r.top() + 3.0)),
        CornerRadius {
            nw: 10,
            ne: 10,
            sw: 0,
            se: 0,
        },
        color,
    );
}

/// Trantor's answer to one search: a summary line and three section cards
/// side by side.
fn reply_block(ui: &mut egui::Ui, turn: &ChatTurn) -> Option<ReplyClick> {
    let mut out = None;
    let o: &SearchOverview = match &turn.result {
        Ok(o) => o,
        Err(e) => {
            ui.colored_label(ui.visuals().error_fg_color, format!("Search failed: {e}"));
            return None;
        }
    };
    if let Some(sec) = o.section(SearchSection::Hash) {
        let total = sec.total();
        ui.horizontal_wrapped(|ui| {
            ui.label(
                RichText::new(match total {
                    0 => format!("No file with this hash in {}.", turn.scope),
                    1 => format!("1 file with this hash in {}", turn.scope),
                    n => format!(
                        "{} identical files with this hash in {}",
                        with_thousands(n),
                        turn.scope
                    ),
                })
                .strong()
                .size(15.0),
            );
        });
        ui.add_space(8.0);
        section_card(ui, sec, &mut out);
        return out;
    }
    let options = turn.plan.options;
    ui.horizontal_wrapped(|ui| {
        for label in &turn.plan.labels {
            ui.strong(label);
        }
        if options.match_case {
            ui.label("Match case");
        }
        if options.ignore_accents {
            ui.label("Ignore accents");
        }
        if options.flexible_spaces {
            ui.label("Flexible spacing");
        }
    });
    if let Some(word) = &turn.suggestion
        && ui.link(format!("Did you mean “{word}”?")).clicked()
    {
        out = Some(ReplyClick::Correct);
    }
    if o.sections.len() == 1 {
        section_card(ui, &o.sections[0], &mut out);
        return out;
    }
    let n = |s| o.section(s).map_or(0, trantor_app::SectionSummary::total);
    ui.horizontal_wrapped(|ui| {
        let total = o.total();
        if total == 0 {
            ui.label(RichText::new(format!("Nothing found in {}.", turn.scope)).strong());
        } else {
            ui.label(
                RichText::new(format!("{} matches", with_thousands(total)))
                    .strong()
                    .size(15.0),
            );
            ui.label(
                RichText::new(format!(
                    "in {} · {} by name · {} with exact text · {} by meaning",
                    turn.scope,
                    with_thousands(n(SearchSection::Names)),
                    with_thousands(n(SearchSection::Content)),
                    with_thousands(n(SearchSection::Meaning))
                ))
                .weak(),
            );
        }
        if o.index_incomplete {
            ui.label(RichText::new("· index still catching up").weak().italics());
        }
    });
    ui.add_space(8.0);
    let wide = ui.available_width() > 760.0;
    if wide {
        ui.columns(3, |cols| {
            for (col, sec) in cols.iter_mut().zip(&o.sections) {
                section_card(col, sec, &mut out);
            }
        });
    } else {
        for sec in &o.sections {
            section_card(ui, sec, &mut out);
            ui.add_space(8.0);
        }
    }
    out
}

struct TrantorApp {
    state: DesktopState<LocalApp>,
    document: crate::document::Panel,
    offset: time::UtcOffset,
    focus_search: bool,
    last_refresh: Instant,
    confirm_remove: Option<trantor_domain::RootId>,
    scroll_to_selected: bool,
    /// The window has been sized to the screen.
    fitted: bool,
    frames: u32,
    about_open: bool,
    /// "Check for updates" in About (runs only when pressed).
    updater: Updater,
    /// Facts for the file shown in the preview pane.
    facts: Option<(FileId, FileFacts)>,
    facts_pending: Option<(FileId, mpsc::Receiver<FileFacts>)>,
    /// The search composer had keyboard focus last frame (for its outline).
    composer_focused: bool,
}

impl TrantorApp {
    fn new(app: LocalApp, offset: time::UtcOffset) -> Self {
        Self {
            document: crate::document::Panel::new(app.preview_settings()),
            state: {
                let mut state = DesktopState::new(app);
                state.offset = offset;
                state
            },
            offset,
            focus_search: true,
            last_refresh: Instant::now(),
            confirm_remove: None,
            scroll_to_selected: false,
            fitted: false,
            frames: 0,
            about_open: false,
            updater: Updater::default(),
            facts: None,
            facts_pending: None,
            composer_focused: false,
        }
    }

    /// Size the window to fit the monitor (in points, so display scaling is
    /// accounted for) with room for the taskbar and title bar, and centre it.
    /// Runs once, as soon as the monitor size is known.
    fn fit_to_screen(&mut self, ctx: &egui::Context) {
        if self.fitted {
            return;
        }
        self.frames += 1;
        let monitor = ctx.input(|i| i.viewport().monitor_size);
        let Some(monitor) = monitor.filter(|m| m.x > 1.0 && m.y > 1.0) else {
            if self.frames > 30 {
                self.fitted = true; // unknown monitor: keep the small default
            }
            return;
        };
        self.fitted = true;
        // Leave space for the taskbar (~48 px) and the title bar (~32 px).
        let size = Vec2::new(
            PREFERRED_SIZE.x.min(monitor.x * 0.92),
            PREFERRED_SIZE.y.min(monitor.y * 0.86 - 40.0),
        )
        .max(Vec2::new(640.0, 400.0));
        let pos = egui::pos2(
            ((monitor.x - size.x) * 0.5).max(0.0),
            ((monitor.y - size.y - 80.0) * 0.5).max(0.0),
        );
        ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(size));
        ctx.send_viewport_cmd(egui::ViewportCommand::OuterPosition(pos));
    }

    /// Start reading facts for the selected file on a background thread, and
    /// pick up finished results.
    fn update_facts(&mut self, ctx: &egui::Context) {
        if let Some((id, rx)) = &self.facts_pending
            && let Ok(f) = rx.try_recv()
        {
            self.facts = Some((*id, f));
            self.facts_pending = None;
        }
        let Some(item) = self.state.selected_item() else {
            return;
        };
        let id = item.file_id;
        let have = self.facts.as_ref().is_some_and(|(f, _)| *f == id)
            || self.facts_pending.as_ref().is_some_and(|(f, _)| *f == id);
        if have || item.state != FileState::Present {
            return;
        }
        let path = item.path.clone();
        let (tx, rx) = mpsc::channel();
        let ctx = ctx.clone();
        let spawned = std::thread::Builder::new()
            .name("trantor-facts".into())
            .spawn(move || {
                let _ = tx.send(file_facts(&path));
                ctx.request_repaint();
            });
        if spawned.is_ok() {
            self.facts_pending = Some((id, rx));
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
        if focus && self.state.view != View::Setup {
            self.state.show_search();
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
        // Enter in the composer is handled by the composer itself.
        if self.state.view == View::Search {
            return;
        }
        if enter
            && !ctx.egui_wants_keyboard_input()
            && let Some(item) = self.state.selected_item()
        {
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

    fn menu_bar(&mut self, ui: &mut egui::Ui) {
        egui::MenuBar::new().ui(ui, |ui| {
            ui.menu_button("File", |ui| {
                if ui.button("Add folder…").clicked() {
                    ui.close();
                    self.pick_folder();
                }
                if ui.button("Indexed folders…").clicked() {
                    ui.close();
                    self.state.open_folders();
                }
                if ui.button("Settings…").clicked() {
                    ui.close();
                    self.state.open_settings();
                }
                ui.separator();
                if ui.button("Exit").clicked() {
                    ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
                }
            });
            ui.menu_button("Index", |ui| {
                if ui.button("Indexed folders…").clicked() {
                    ui.close();
                    self.state.open_folders();
                }
                if ui.button("Rescan all folders").clicked() {
                    ui.close();
                    self.state.rescan_all();
                }
                let paused = self.state.app().is_paused();
                if ui
                    .button(if paused {
                        "Resume indexing"
                    } else {
                        "Pause indexing"
                    })
                    .clicked()
                {
                    ui.close();
                    self.state.toggle_pause();
                }
                ui.separator();
                for (label, tab) in [
                    ("Search by meaning…", SettingsTab::Meaning),
                    ("File types…", SettingsTab::FileTypes),
                    ("AI assistant…", SettingsTab::Ai),
                ] {
                    if ui.button(label).clicked() {
                        ui.close();
                        self.state.open_settings_at(tab);
                    }
                }
            });
            ui.menu_button("Help", |ui| {
                if ui.button("About Trantor").clicked() {
                    ui.close();
                    self.about_open = true;
                }
            });
        });
    }

    fn top_bar(&mut self, ui: &mut egui::Ui) {
        self.menu_bar(ui);
        ui.separator();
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
                if self.state.view != View::Setup
                    && ui
                        .button("Search")
                        .on_hover_text("Open the search panel (Ctrl+K)")
                        .clicked()
                {
                    self.state.show_search();
                    self.focus_search = true;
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
            View::Search => format!("Search  ›  in {place}"),
            View::Results(_) => self.state.current_tab().map_or_else(
                || "Search".to_owned(),
                |t| format!("Search  ›  {}", t.title()),
            ),
            View::Duplicates(None) => format!("{place}  ›  Duplicates"),
            View::Duplicates(Some(c)) => format!("{place}  ›  {}  ›  Duplicates", c.label()),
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
            let searching = matches!(self.state.view, View::Search | View::Results(_));
            if ui
                .selectable_label(searching, "Search")
                .on_hover_text("Search names, words inside files and meaning (Ctrl+K)")
                .clicked()
            {
                self.state.show_search();
                self.focus_search = true;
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
            ui.horizontal(|ui| {
                if ui.button("+ Add folder…").clicked() {
                    self.pick_folder();
                }
                if ui.button("Manage…").clicked() {
                    self.state.open_folders();
                }
            });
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
            let all = self.state.dupes.all;
            if all.sets > 0 || self.state.dupes.pending > 0 {
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    let (rect, _) = ui.allocate_exact_size(Vec2::splat(10.0), Sense::hover());
                    ui.painter()
                        .circle_stroke(rect.center(), 4.5, Stroke::new(1.5, DUP_COLOR));
                    let selected = self.state.view == View::Duplicates(None);
                    if ui
                        .selectable_label(
                            selected,
                            format!("Duplicates  ({})", with_thousands(all.sets)),
                        )
                        .on_hover_text(dup_hover(all, self.state.dupes.pending))
                        .clicked()
                    {
                        self.state.show_duplicates(None);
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
                            ("Documents read", h.documents_indexed),
                            ("Documents waiting", h.documents_pending),
                            ("Documents unreadable", h.documents_unreadable),
                            ("Scans waiting", h.queued),
                            ("Missing", h.stale),
                            ("Unreadable / offline", h.inaccessible),
                            ("Skipped", h.skipped),
                            ("Failed scans", h.failed),
                            ("Waiting for duplicate check", h.duplicates_pending),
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

    /// Shown while indexing is paused (also right after a start that
    /// remembered the pause), with the way out.
    fn paused_banner(&mut self, ui: &mut egui::Ui) {
        if !self.state.is_paused() {
            return;
        }
        egui::Frame::new()
            .fill(PRIVACY_COLOR.gamma_multiply(0.15))
            .stroke(Stroke::new(1.0, PRIVACY_COLOR))
            .corner_radius(CornerRadius::same(6))
            .inner_margin(8.0)
            .show(ui, |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.label(
                        RichText::new("Indexing is paused.")
                            .strong()
                            .color(PRIVACY_COLOR),
                    );
                    ui.label(
                        "New and changed files are not picked up until you resume. \
                         Search still works on what is already indexed.",
                    );
                    if ui
                        .button(RichText::new("Resume indexing").strong())
                        .clicked()
                    {
                        self.state.toggle_pause();
                    }
                });
            });
        ui.add_space(6.0);
    }

    fn dashboard(&mut self, ui: &mut egui::Ui) {
        ui.add_space(10.0);
        self.paused_banner(ui);
        let total = self.state.counts.total();
        ui.horizontal(|ui| {
            ui.heading(format!("{} files", with_thousands(total)));
            if self.state.health.scanning.is_some() {
                ui.spinner();
                ui.label(RichText::new("indexing…").weak());
            }
        });
        if self.state.semantic.offer && !self.state.offer_open {
            ui.add_space(6.0);
            egui::Frame::new()
                .fill(ui.visuals().faint_bg_color)
                .corner_radius(CornerRadius::same(6))
                .inner_margin(8.0)
                .show(ui, |ui| {
                    ui.horizontal_wrapped(|ui| {
                        ui.label(RichText::new(semantic_copy::TITLE).strong());
                        if ui.button("Tell me more").clicked() {
                            self.state.offer_open = true;
                        }
                        if ui.small_button(semantic_copy::NOT_NOW_BUTTON).clicked() {
                            self.state.not_now();
                        }
                    });
                });
        }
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
                    match self.tile(ui, c, Vec2::new(w, h), total) {
                        TileClick::None => {}
                        TileClick::Open => clicked = Some((c, false)),
                        TileClick::Duplicates => clicked = Some((c, true)),
                    }
                }
            });
            ui.add_space(gap);
        }
        match clicked {
            Some((c, false)) => self.state.show_category(c),
            Some((c, true)) => self.state.show_duplicates(Some(c)),
            None => {}
        }
        let all = self.state.dupes.all;
        let pending = self.state.dupes.pending;
        if all.sets > 0 || pending > 0 {
            ui.horizontal(|ui| {
                if all.sets > 0
                    && ui
                        .link(format!(
                            "{} files have identical copies ({} sets, {} could be freed)",
                            with_thousands(all.files),
                            with_thousands(all.sets),
                            human_size(all.extra_bytes)
                        ))
                        .clicked()
                {
                    self.state.show_duplicates(None);
                }
                if pending > 0 {
                    ui.spinner();
                    ui.label(
                        RichText::new(format!(
                            "checking {} files for duplicates…",
                            with_thousands(pending)
                        ))
                        .weak(),
                    );
                }
            });
            ui.add_space(8.0);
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

    /// A colorful clickable count tile, with a smaller duplicates badge in
    /// the top-right corner when the type has identical copies.
    fn tile(&self, ui: &mut egui::Ui, c: FileCategory, size: Vec2, total: u64) -> TileClick {
        let (rect, resp) = ui.allocate_exact_size(size, Sense::click());
        let dup = self.state.dupes.get(c);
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
        if c == FileCategory::Code && !self.state.languages.is_empty() {
            let line = languages_line(&self.state.languages, 2);
            let galley = p.layout(
                line,
                egui::FontId::proportional(12.5),
                white.gamma_multiply(0.92),
                size.x - 32.0,
            );
            p.galley(rect.left_top() + Vec2::new(16.0, 40.0), galley, white);
        }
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
        // Duplicates badge: registered after the tile, so it is on top and
        // takes the click.
        let mut badge_clicked = false;
        let mut badge_hovered = false;
        if dup.sets > 0 {
            let galley = p.layout_no_wrap(
                format!(
                    "{} duplicate{}",
                    with_thousands(dup.sets),
                    if dup.sets == 1 { "" } else { "s" }
                ),
                egui::FontId::proportional(13.0),
                color,
            );
            let pill = egui::Rect::from_min_size(
                rect.right_top() + Vec2::new(-16.0 - galley.size().x - 16.0, 12.0),
                galley.size() + Vec2::new(16.0, 8.0),
            );
            let b = ui
                .interact(pill, resp.id.with("dupes"), Sense::click())
                .on_hover_text(dup_hover(dup, 0))
                .on_hover_cursor(egui::CursorIcon::PointingHand);
            badge_hovered = b.hovered();
            badge_clicked = b.clicked();
            let p = ui.painter();
            p.rect_filled(
                pill,
                CornerRadius::same(10),
                if badge_hovered {
                    white
                } else {
                    white.gamma_multiply(0.85)
                },
            );
            p.galley(pill.min + Vec2::new(8.0, 4.0), galley, color);
        }
        if hovered && !badge_hovered {
            ui.painter().rect_stroke(
                rect,
                CornerRadius::same(12),
                Stroke::new(2.0, white),
                egui::StrokeKind::Inside,
            );
        }
        let clicked = resp
            .on_hover_cursor(egui::CursorIcon::PointingHand)
            .clicked();
        if badge_clicked {
            TileClick::Duplicates
        } else if clicked {
            TileClick::Open
        } else {
            TileClick::None
        }
    }

    fn file_list(&mut self, ui: &mut egui::Ui) {
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            let shown = self.state.items.len() as u64;
            let dupes = matches!(self.state.view, View::Duplicates(_));
            let mut label = if dupes {
                let mut l = format!(
                    "{} files · {} sets · {} recoverable · Most copies first",
                    with_thousands(self.state.total),
                    with_thousands(self.state.dup_sets),
                    human_size(self.state.dup_extra_bytes)
                );
                if shown < self.state.total {
                    l.push_str(&format!(" (showing the first {})", with_thousands(shown)));
                }
                l
            } else if shown < self.state.total {
                format!(
                    "Showing {} of {} files",
                    with_thousands(shown),
                    with_thousands(self.state.total)
                )
            } else {
                format!(
                    "{} file{}",
                    with_thousands(self.state.total),
                    if self.state.total == 1 { "" } else { "s" }
                )
            };
            if dupes && let RecycleStatus::Running { done, total } = self.state.recycle {
                label.push_str(&format!(
                    "  · moving copies to the Recycle Bin ({done} of {total})"
                ));
            }
            if self.state.index_incomplete {
                label.push_str(if dupes {
                    "  (still checking files, more may appear)"
                } else {
                    "  (index still catching up)"
                });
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
        if let View::Results(_) = self.state.view
            && self.state.items.is_empty()
        {
            ui.add_space(20.0);
            ui.label(RichText::new("No files match any more.").weak());
            return;
        }
        if let View::Duplicates(_) = self.state.view
            && self.state.items.is_empty()
        {
            ui.add_space(20.0);
            ui.label(
                RichText::new(if self.state.dupes.pending > 0 {
                    "No identical copies found yet. Files are still being checked."
                } else {
                    "No identical copies found."
                })
                .weak(),
            );
            return;
        }
        let dupes = matches!(self.state.view, View::Duplicates(_));
        let items = self.state.items.clone();
        let folder_header = if self
            .state
            .current_tab()
            .is_some_and(|t| !matches!(t.section, SearchSection::Names | SearchSection::Hash))
        {
            "Folder, or text found"
        } else {
            "Folder"
        };
        let selected = self.state.selected;
        let scroll_to = self.scroll_to_selected.then_some(selected).flatten();
        self.scroll_to_selected = false;
        let mut clicked = None;
        let mut double = None;
        let mut menu: Option<(usize, FileAction)> = None;
        let mut table = TableBuilder::new(ui)
            .striped(!dupes)
            .sense(Sense::click())
            .cell_layout(egui::Layout::left_to_right(egui::Align::Center))
            .column(Column::exact(if dupes { 100.0 } else { 26.0 }))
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
                let first = if dupes { "Set / copies" } else { "" };
                for t in [first, "Name", folder_header, "Size", "Modified"] {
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
                    let set_start = dupes && (i == 0 || items[i - 1].dup_set != item.dup_set);
                    row.set_overline(set_start && i > 0);
                    row.col(|ui| {
                        badge(ui, item.category, 18.0);
                        if set_start && let Some(set) = item.dup_set {
                            ui.label(
                                RichText::new(format!("#{set} ×{}", item.dup_copies))
                                    .color(DUP_COLOR)
                                    .strong(),
                            )
                            .on_hover_text(format!(
                                "{} identical copies of this file",
                                item.dup_copies
                            ));
                        }
                    });
                    row.col(|ui| {
                        let mut t = RichText::new(&item.name);
                        if item.state != FileState::Present {
                            t = t.weak().italics();
                        }
                        ui.label(t);
                    });
                    row.col(|ui| match &item.excerpt {
                        Some(ex) => {
                            let loc = item
                                .location
                                .as_deref()
                                .map(|l| format!("[{l}] "))
                                .unwrap_or_default();
                            let kind = match item.match_kind {
                                Some(MatchKind::Semantic) => "≈ ",
                                Some(MatchKind::Summary) => "AI: ",
                                _ => "",
                            };
                            ui.label(RichText::new(format!("{kind}{loc}{ex}")).italics())
                                .on_hover_text(if kind.is_empty() {
                                    item.folder.clone()
                                } else if item.match_kind == Some(MatchKind::Summary) {
                                    format!("Matched the AI summary. {}", item.folder)
                                } else {
                                    format!("Similar meaning. {}", item.folder)
                                });
                        }
                        None => {
                            ui.label(RichText::new(&item.folder).weak());
                        }
                    });
                    row.col(|ui| {
                        ui.label(human_size(item.size_bytes));
                    });
                    row.col(|ui| {
                        ui.label(self.date(item.modified_at));
                    });
                    let resp = row.response();
                    if resp.clicked() || resp.secondary_clicked() {
                        clicked = Some(i);
                    }
                    resp.context_menu(|ui| {
                        if let Some(a) = file_menu(ui, item) {
                            menu = Some((i, a));
                        }
                    });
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
        if let Some((i, a)) = menu
            && let Some(item) = self.state.items.get(i).cloned()
        {
            self.file_action(ui.ctx(), &item, a);
        }
    }

    fn file_action(&mut self, ctx: &egui::Context, item: &ListItem, a: FileAction) {
        let r = match a {
            FileAction::Open => actions::open(&item.path),
            FileAction::OpenWith => actions::open_with(&item.path),
            FileAction::Reveal => actions::reveal(&item.path),
            FileAction::OpenFolder => actions::open(item.path.parent().unwrap_or(&item.path)),
            FileAction::CopyPath => {
                ctx.copy_text(item.path.display().to_string());
                self.state.set_notice("Path copied");
                Ok(())
            }
        };
        self.note(r);
    }

    // ---- search panel --------------------------------------------------

    /// "Search" plus one tab per opened result card.
    fn tab_strip(&mut self, ui: &mut egui::Ui) {
        let mut go: Option<Option<u32>> = None;
        let mut close: Option<u32> = None;
        egui::ScrollArea::horizontal()
            .id_salt("tabs")
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    if ui
                        .selectable_label(
                            self.state.view == View::Search,
                            RichText::new("Search").strong(),
                        )
                        .clicked()
                    {
                        go = Some(None);
                    }
                    for tab in &self.state.tabs {
                        ui.separator();
                        let on = self.state.view == View::Results(tab.id);
                        let color = tab
                            .category
                            .map_or(ui.visuals().text_color(), category_color);
                        let (rect, _) = ui.allocate_exact_size(Vec2::splat(10.0), Sense::hover());
                        ui.painter().circle_filled(rect.center(), 4.0, color);
                        if ui
                            .selectable_label(on, tab.title())
                            .on_hover_text(format!("{} for \"{}\"", tab.section.title(), tab.query))
                            .clicked()
                        {
                            go = Some(Some(tab.id));
                        }
                        if ui
                            .small_button("×")
                            .on_hover_text("Close this tab")
                            .clicked()
                        {
                            close = Some(tab.id);
                        }
                    }
                });
            });
        ui.separator();
        match go {
            Some(None) => self.state.show_search(),
            Some(Some(id)) => self.state.show_tab(id),
            None => {}
        }
        if let Some(id) = close {
            self.state.close_tab(id);
        }
    }

    fn chat_panel(&mut self, ui: &mut egui::Ui) {
        egui::Panel::bottom("composer")
            .frame(egui::Frame::new().inner_margin(egui::Margin::symmetric(0, 8)))
            .show(ui, |ui| self.composer(ui));
        let mut click: Option<(usize, ReplyClick)> = None;
        egui::ScrollArea::vertical()
            .id_salt("chat")
            .stick_to_bottom(true)
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.add_space(8.0);
                if self.state.chat.is_empty() {
                    self.chat_welcome(ui);
                }
                let turns = self.state.chat.clone();
                let last = turns.len().saturating_sub(1);
                for (i, turn) in turns.iter().enumerate() {
                    question_bubble(ui, &turn.query);
                    ui.add_space(6.0);
                    if let Some(c) = reply_block(ui, turn) {
                        click = Some((i, c));
                    }
                    if i == last && turn.asked_ai {
                        ui.add_space(6.0);
                        self.ai_answer(ui);
                    }
                    ui.add_space(16.0);
                }
            });
        match click {
            Some((turn, ReplyClick::Correct)) => self.state.accept_suggestion(turn),
            Some((turn, ReplyClick::Open(section, cat))) => {
                self.state.open_results(turn, section, cat);
            }
            Some((turn, ReplyClick::File(section, id))) => {
                self.state.open_results(turn, section, None);
                if let Some(i) = self.state.items.iter().position(|x| x.file_id == id) {
                    self.state.selected = Some(i);
                    self.scroll_to_selected = true;
                }
            }
            Some((_, ReplyClick::Menu(item, a))) => {
                let ctx = ui.ctx().clone();
                self.file_action(&ctx, &item, a);
            }
            Some((_, ReplyClick::Settings)) => self.state.open_settings_at(SettingsTab::Meaning),
            Some((_, ReplyClick::HashSettings)) => {
                self.state.open_settings_at(SettingsTab::General);
            }
            None => {}
        }
    }

    fn chat_welcome(&mut self, ui: &mut egui::Ui) {
        ui.vertical_centered(|ui| {
            ui.add_space(30.0);
            ui.heading("Find a file");
            ui.add_space(6.0);
            ui.label("Type a name, paste a sentence or describe a file. Press Enter to search.");
            ui.add_space(16.0);
            for (section, example) in [
                (
                    SearchSection::Names,
                    "Excel files about salaries modified last month",
                ),
                (SearchSection::Content, "Payment is due within 30 days."),
                (SearchSection::Meaning, "last year's travel expenses"),
            ] {
                let response = ui.add(
                    egui::Button::new(
                        RichText::new(format!("{}   ·   {example}", section.title())).strong(),
                    )
                    .min_size(Vec2::new(ui.available_width().min(410.0), 34.0))
                    .stroke(Stroke::new(1.0, section_color(section)))
                    .corner_radius(CornerRadius::same(8)),
                );
                if response.on_hover_text("Use this example").clicked() {
                    self.state.query = example.to_owned();
                    self.focus_search = true;
                }
                ui.add_space(6.0);
            }
            ui.add_space(6.0);
            ui.label(
                RichText::new(
                    "Names and text ignore case by default. Meaning search needs a local model.",
                )
                .weak(),
            );
        });
        ui.add_space(20.0);
    }

    fn composer(&mut self, ui: &mut egui::Ui) {
        let ai = self.state.ai.configured;
        let busy = matches!(self.state.ai.answer, AiAnswerState::Working { .. });
        let accent = category_color(FileCategory::Docs);
        let mut send = false;
        let mut ask = false;
        let mut pick_root: Option<Option<trantor_domain::RootId>> = None;
        ui.horizontal_wrapped(|ui|{
            ui.checkbox(&mut self.state.options.match_case,"Match case").on_hover_text("Names and document text only. Meaning search always ignores query case.");
            ui.checkbox(&mut self.state.options.ignore_accents,"Ignore accents").on_hover_text("Find résumé with resume in names and text.");
            ui.checkbox(&mut self.state.options.flexible_spaces,"Flexible spacing").on_hover_text("Match spaces, tabs and line breaks in document text.");
            ui.checkbox(&mut self.state.interpret_filters,"Smart filters").on_hover_text("Try Excel files about salaries modified last month. Turn off to find the literal sentence.");
        });
        ui.add_space(4.0);
        let focused = self.composer_focused;
        egui::Frame::new()
            .fill(ui.visuals().extreme_bg_color)
            .stroke(if focused {
                Stroke::new(1.5, accent)
            } else {
                Stroke::new(1.0, ui.visuals().widgets.inactive.bg_stroke.color)
            })
            .corner_radius(CornerRadius::same(24))
            .inner_margin(egui::Margin {
                left: 16,
                right: 8,
                top: 8,
                bottom: 8,
            })
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    search_icon(ui, ui.visuals().weak_text_color());
                    let right = if ai { 270.0 } else { 200.0 };
                    let edit = ui.add(
                        egui::TextEdit::multiline(&mut self.state.query)
                            .hint_text("File name, exact sentence or description…")
                            .font(egui::FontId::proportional(15.0))
                            .desired_rows(1)
                            .return_key(egui::KeyboardShortcut::new(
                                egui::Modifiers::SHIFT,
                                egui::Key::Enter,
                            ))
                            .frame(egui::Frame::NONE)
                            .desired_width((ui.available_width() - right).max(120.0)),
                    );
                    if self.focus_search {
                        edit.request_focus();
                        self.focus_search = false;
                    }
                    self.composer_focused = edit.has_focus();
                    if edit.has_focus() {
                        let (enter, cmd) = ui.input(|i| {
                            (
                                i.key_pressed(egui::Key::Enter) && !i.modifiers.shift,
                                i.modifiers.command,
                            )
                        });
                        if enter && cmd && ai {
                            ask = true;
                        } else if enter {
                            send = true;
                        }
                    }
                    let empty = self.state.query.trim().is_empty();
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        // Round send button.
                        let (rect, resp) =
                            ui.allocate_exact_size(Vec2::splat(34.0), Sense::click());
                        let fill = if empty {
                            accent.gamma_multiply(0.45)
                        } else if resp.hovered() {
                            accent
                        } else {
                            accent.gamma_multiply(0.9)
                        };
                        ui.painter().circle_filled(rect.center(), 17.0, fill);
                        arrow_icon(ui.painter(), rect, Color32::WHITE);
                        if resp
                            .on_hover_cursor(egui::CursorIcon::PointingHand)
                            .on_hover_text("Search (Enter)")
                            .clicked()
                            && !empty
                        {
                            send = true;
                        }
                        if ai
                            && ui
                                .add_enabled(
                                    !busy && !empty,
                                    egui::Button::new(RichText::new("Ask AI").color(AI_COLOR))
                                        .corner_radius(CornerRadius::same(12)),
                                )
                                .on_hover_text(ai_copy::ask_tooltip(&self.state.ai.host))
                                .clicked()
                        {
                            ask = true;
                        }
                        // Folder scope.
                        let current = self.state.root_filter;
                        let label = current
                            .and_then(|id| self.state.roots.iter().find(|r| r.id == id))
                            .map_or("All folders".to_owned(), |r| r.display_name.clone());
                        egui::ComboBox::from_id_salt("scope")
                            .selected_text(format!("In: {label}"))
                            .width(130.0)
                            .show_ui(ui, |ui| {
                                if ui
                                    .selectable_label(current.is_none(), "All folders")
                                    .clicked()
                                {
                                    pick_root = Some(None);
                                }
                                for r in &self.state.roots {
                                    if ui
                                        .selectable_label(current == Some(r.id), &r.display_name)
                                        .clicked()
                                    {
                                        pick_root = Some(Some(r.id));
                                    }
                                }
                            });
                    });
                });
            });
        ui.horizontal(|ui| {
            ui.add_space(16.0);
            let mut hint = "Enter to search · Shift+Enter new line · Esc clear".to_owned();
            if ai {
                hint =
                    "Enter to search · Shift+Enter new line · Ctrl+Enter ask AI · Esc clear".into();
            }
            ui.label(RichText::new(hint).size(11.0).weak());
            if !self.state.chat.is_empty() {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.small_button("Clear conversation").clicked() {
                        self.state.clear_chat();
                    }
                });
            }
        });
        if let Some(r) = pick_root {
            self.state.select_root(r);
            self.focus_search = true;
        }
        if ask {
            self.state.ask_ai();
            self.focus_search = true;
        } else if send {
            self.state.run_search();
            self.focus_search = true;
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
        ui.add_space(4.0);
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
                        MatchKind::ExactFilename => "exact file name",
                        MatchKind::Filename => "file name",
                        MatchKind::Path => "folder path",
                        MatchKind::Content => "exact text",
                        MatchKind::Semantic => "similar meaning",
                        MatchKind::Summary => "words in the AI summary",
                        MatchKind::Hash => "same SHA-256 hash",
                    });
                    ui.end_row();
                }
            });
        let highlighted = self.document.show(ui, &self.state, item);
        if !highlighted && let Some(excerpt) = &item.excerpt {
            ui.add_space(6.0);
            egui::Frame::new()
                .fill(ui.visuals().faint_bg_color)
                .corner_radius(CornerRadius::same(6))
                .inner_margin(8.0)
                .show(ui, |ui| {
                    ui.label(
                        RichText::new({
                            let head = match item.match_kind {
                                Some(MatchKind::Semantic) => "Similar meaning",
                                Some(MatchKind::Summary) => "Found in the AI summary",
                                _ => "Found in the text",
                            };
                            match &item.location {
                                Some(loc) => format!("{head}, {loc}"),
                                None => head.to_owned(),
                            }
                        })
                        .strong(),
                    );
                    if item.match_kind == Some(MatchKind::Semantic)
                        && self.document.prefs.highlights
                    {
                        ui.label(
                            RichText::new(excerpt)
                                .background_color(Color32::from_rgb(201, 226, 255))
                                .color(Color32::from_rgb(15, 45, 78)),
                        );
                    } else {
                        ui.label(format!("…{excerpt}…"));
                    }
                });
        }

        if let Some((id, Some((what, by_model)))) = &self.state.detected
            && *id == item.file_id
        {
            ui.add_space(4.0);
            ui.label(
                RichText::new(match &item.extension {
                    Some(ext) => format!(
                        "Its name says .{ext}, but its content shows it is {what}{}, \
                         so it is listed with that type.",
                        if *by_model {
                            " (found by the file-type model)"
                        } else {
                            ""
                        }
                    ),
                    None => format!(
                        "Its content shows it is {what}{}.",
                        if *by_model {
                            " (found by the file-type model)"
                        } else {
                            ""
                        }
                    ),
                })
                .color(category_color(FileCategory::Programs)),
            );
        }
        self.preview_facts(ui, item);
        let copies: Vec<ListItem> = self.state.other_copies().into_iter().cloned().collect();
        if !copies.is_empty() {
            ui.add_space(8.0);
            ui.label(
                RichText::new(format!("Identical copies ({} more)", copies.len()))
                    .color(DUP_COLOR)
                    .strong(),
            );
            let busy = matches!(self.state.recycle, RecycleStatus::Running { .. });
            let n = copies.len();
            if ui
                .add_enabled(
                    item.state == FileState::Present && !busy,
                    egui::Button::new(
                        RichText::new(format!(
                            "Keep this one, remove the other {}…",
                            if n == 1 {
                                "copy".to_owned()
                            } else {
                                format!("{n} copies")
                            }
                        ))
                        .color(DUP_COLOR),
                    ),
                )
                .on_hover_text(
                    "Choose which copies to move to the Recycle Bin. You confirm before \
                     anything is moved, and you can restore them from the Recycle Bin.",
                )
                .clicked()
            {
                self.state.plan_keep_selected();
            }
            for c in &copies {
                let shown = if c.folder.is_empty() {
                    c.name.clone()
                } else {
                    format!("{}/{}", c.folder, c.name)
                };
                if ui
                    .link(shown)
                    .on_hover_text(c.path.display().to_string())
                    .clicked()
                    && let Some(i) = self.state.items.iter().position(|x| x.file_id == c.file_id)
                {
                    self.state.selected = Some(i);
                    self.scroll_to_selected = true;
                }
            }
        }
        self.hash_row(ui, item);
        ui.add_space(6.0);
        ui.label(RichText::new("Location").weak());
        ui.add(egui::Label::new(item.path.display().to_string()).wrap());
    }

    /// The file's SHA-256 with a Copy button, or why it is not shown.
    fn hash_row(&mut self, ui: &mut egui::Ui, item: &ListItem) {
        let Some((id, lookup)) = self.state.hash.clone() else {
            return;
        };
        if id != item.file_id {
            return;
        }
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            ui.label(RichText::new("SHA-256").weak()).on_hover_text(
                "A fingerprint of the file's content: identical files have the same hash",
            );
            match &lookup {
                HashLookup::Known(h) => {
                    if ui
                        .small_button("Copy")
                        .on_hover_text("Copy the hash")
                        .clicked()
                    {
                        ui.ctx().copy_text(h.clone());
                        self.state.set_notice("Hash copied");
                    }
                    if ui
                        .small_button("Find")
                        .on_hover_text("Search for files with this hash")
                        .clicked()
                    {
                        self.state.query = h.clone();
                        self.state.run_search();
                    }
                }
                HashLookup::Computing => {
                    ui.spinner();
                    ui.label(RichText::new("Calculating…").weak());
                }
                HashLookup::NotYet => {
                    if ui
                        .small_button("Calculate")
                        .on_hover_text(format!(
                            "Read the whole file ({}) to calculate its hash",
                            human_size(item.size_bytes)
                        ))
                        .clicked()
                    {
                        self.state.calculate_hash();
                    }
                }
                HashLookup::Failed(why) => {
                    ui.label(RichText::new(format!("Could not read it: {why}")).weak());
                    if ui.small_button("Try again").clicked() {
                        self.state.calculate_hash();
                    }
                }
                HashLookup::Unavailable(why) => {
                    ui.label(RichText::new(why).weak());
                }
            }
        });
        if let HashLookup::Known(h) = &lookup {
            ui.add(
                egui::Label::new(RichText::new(h).monospace().size(11.5).color(HASH_COLOR))
                    .wrap()
                    .selectable(true),
            );
        }
    }

    fn preview_facts(&self, ui: &mut egui::Ui, item: &ListItem) {
        if item.state != FileState::Present {
            return;
        }
        let facts = self
            .facts
            .as_ref()
            .filter(|(id, _)| *id == item.file_id)
            .map(|(_, f)| f);
        let Some(f) = facts else {
            if self
                .facts_pending
                .as_ref()
                .is_some_and(|(id, _)| *id == item.file_id)
            {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(RichText::new("Reading details…").weak());
                });
            }
            return;
        };
        if !f.facts.is_empty() {
            ui.add_space(4.0);
            egui::Grid::new("facts_grid")
                .num_columns(2)
                .spacing([10.0, 4.0])
                .show(ui, |ui| {
                    for (label, value) in &f.facts {
                        ui.label(RichText::new(label).weak());
                        ui.label(RichText::new(value).strong());
                        ui.end_row();
                    }
                });
        }
        if !f.sheets.is_empty() {
            ui.add_space(4.0);
            ui.label(RichText::new("Sheet names").weak());
            for name in f.sheets.iter().take(30) {
                ui.label(format!("  • {name}"));
            }
            if f.sheets.len() > 30 {
                ui.label(RichText::new(format!("  and {} more", f.sheets.len() - 30)).weak());
            }
        }
        if let Some(note) = &f.note {
            ui.label(RichText::new(note).weak().italics());
        }
        if matches!(
            item.category,
            FileCategory::Docs | FileCategory::Sheets | FileCategory::Pdfs | FileCategory::Images
        ) {
            ui.add_space(8.0);
            egui::Frame::new()
                .fill(ui.visuals().faint_bg_color)
                .corner_radius(CornerRadius::same(6))
                .inner_margin(8.0)
                .show(ui, |ui| self.summary_box(ui, item));
        }
    }

    /// The AI summary spot of the preview pane.
    fn summary_box(&self, ui: &mut egui::Ui, item: &ListItem) {
        ui.label(RichText::new("AI summary").strong());
        let ai = &self.state.ai;
        let stored = self
            .state
            .summary
            .as_ref()
            .filter(|(id, _)| *id == item.file_id)
            .and_then(|(_, s)| s.as_ref());
        match stored {
            Some(s) if s.text.is_some() => {
                ui.label(s.text.clone().unwrap_or_default());
                if !s.current {
                    ui.label(
                        RichText::new("The file changed since; a new summary is on its way.")
                            .weak()
                            .italics(),
                    );
                }
                ui.add_space(4.0);
                ui.label(
                    RichText::new(format!(
                        "{} Model {}, {}.",
                        ai_copy::summary_notice(&s.host),
                        s.model,
                        self.date(s.written_at)
                    ))
                    .small()
                    .color(PRIVACY_COLOR),
                );
            }
            Some(s) if s.current => {
                ui.label(
                    RichText::new(format!(
                        "Could not summarise: {}",
                        s.problem.as_deref().unwrap_or("unknown reason")
                    ))
                    .weak(),
                );
                ui.label(
                    RichText::new(format!(
                        "The attempt sent this file's content to {}.",
                        s.host
                    ))
                    .small()
                    .color(PRIVACY_COLOR),
                );
            }
            _ if !ai.available => {
                ui.label(RichText::new("AI summaries are not included in this build.").weak());
            }
            _ if !ai.configured => {
                ui.label(
                    RichText::new(
                        "Connect an AI service in Settings to get a short summary here. \
                         Nothing is sent anywhere until you do.",
                    )
                    .weak(),
                );
            }
            _ => {
                ui.label(
                    RichText::new(if ai.paused {
                        "Waiting: AI summaries are paused."
                    } else {
                        "Waiting in line to be summarised."
                    })
                    .weak(),
                );
                ui.label(
                    RichText::new(format!(
                        "When its turn comes, this file's content is sent to {}, which can read it.",
                        ai.host
                    ))
                    .small()
                    .color(PRIVACY_COLOR),
                );
            }
        }
    }

    // ---- AI answer -----------------------------------------------------

    /// The answer to "Ask AI", above the result list.
    fn ai_answer(&mut self, ui: &mut egui::Ui) {
        let answer = self.state.ai.answer.clone();
        if answer == AiAnswerState::Idle {
            return;
        }
        let mut close = false;
        let mut select: Option<trantor_domain::FileId> = None;
        let mut open_path: Option<std::path::PathBuf> = None;
        egui::Frame::new()
            .fill(ui.visuals().faint_bg_color)
            .stroke(Stroke::new(1.0, AI_COLOR))
            .corner_radius(CornerRadius::same(8))
            .inner_margin(10.0)
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(RichText::new("AI answer").strong().color(AI_COLOR));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.small_button("Close").clicked() {
                            close = true;
                        }
                    });
                });
                match &answer {
                    AiAnswerState::Idle => {}
                    AiAnswerState::Working { question } => {
                        ui.label(RichText::new(question).italics());
                        ui.horizontal(|ui| {
                            ui.spinner();
                            ui.label(format!(
                                "Finding passages on this computer, then asking {}…",
                                self.state.ai.host
                            ));
                        });
                        ui.ctx().request_repaint_after(Duration::from_millis(300));
                    }
                    AiAnswerState::Failed { question, message } => {
                        ui.label(RichText::new(question).italics());
                        ui.colored_label(ui.visuals().error_fg_color, message);
                    }
                    AiAnswerState::Done(a) => {
                        ui.label(RichText::new(&a.question).italics());
                        ui.add_space(4.0);
                        egui::ScrollArea::vertical()
                            .id_salt("ai_answer_text")
                            .max_height(180.0)
                            .show(ui, |ui| {
                                ui.add(egui::Label::new(&a.text).wrap());
                            });
                        if !a.invalid_citations.is_empty() {
                            ui.label(
                                RichText::new(format!(
                                    "Note: the answer cites {} which were not sent; treat those \
                                     parts with care.",
                                    a.invalid_citations
                                        .iter()
                                        .map(|n| format!("[{n}]"))
                                        .collect::<Vec<_>>()
                                        .join(", ")
                                ))
                                .color(ui.visuals().warn_fg_color),
                            );
                        }
                        if !a.sources.is_empty() {
                            ui.add_space(4.0);
                            ui.label(RichText::new("Sources sent").weak());
                            for src in &a.sources {
                                let cited = a.cited.contains(&src.n);
                                let label = match &src.location {
                                    Some(l) => format!("[{}] {} ({l})", src.n, src.file_name),
                                    None => format!("[{}] {}", src.n, src.file_name),
                                };
                                let text = if cited {
                                    RichText::new(label).strong()
                                } else {
                                    RichText::new(label).weak()
                                };
                                let r = ui.link(text).on_hover_text(format!(
                                    "{}\n\nSent:\n{}",
                                    src.path.display(),
                                    src.sent_text
                                ));
                                if r.clicked() {
                                    select = Some(src.file_id);
                                    open_path = Some(src.path.clone());
                                }
                            }
                        }
                        ui.add_space(4.0);
                        let files = a.sources.len();
                        ui.label(
                            RichText::new(ai_copy::answer_notice(&a.host, files, files))
                                .small()
                                .color(PRIVACY_COLOR),
                        );
                        ui.label(
                            RichText::new("AI answers can be wrong; check the sources.")
                                .small()
                                .weak(),
                        );
                    }
                }
            });
        ui.add_space(6.0);
        if close {
            self.state.clear_ai_answer();
        }
        if let Some(id) = select {
            if let Some(i) = self.state.items.iter().position(|x| x.file_id == id) {
                self.state.selected = Some(i);
                self.scroll_to_selected = true;
            } else if let Some(p) = open_path {
                let r = actions::reveal(&p);
                self.note(r);
            }
        }
    }

    fn folders_window(&mut self, ctx: &egui::Context) {
        if !self.state.folders_open {
            return;
        }
        let mut open = true;
        let roots = self.state.roots.clone();
        let mut rescan = None;
        let mut remove = None;
        let mut reveal = None;
        let mut add = false;
        let mut add_typed = false;
        egui::Window::new("Indexed folders")
            .open(&mut open)
            .collapsible(false)
            .resizable(true)
            .default_width(720.0)
            .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
            .show(ctx, |ui| {
                ui.label(
                    "Trantor only looks inside these folders. Removing a folder deletes its \
                     index entries; your files are never touched.",
                );
                ui.add_space(6.0);
                if roots.is_empty() {
                    ui.label(RichText::new("No folders yet.").weak());
                }
                egui::Grid::new("folders_grid")
                    .striped(true)
                    .num_columns(5)
                    .spacing([14.0, 6.0])
                    .show(ui, |ui| {
                        for t in ["Folder", "Status", "Files", "Last scanned", ""] {
                            ui.strong(t);
                        }
                        ui.end_row();
                        for r in &roots {
                            ui.vertical(|ui| {
                                ui.label(RichText::new(&r.display_name).strong());
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(r.path.display().to_string()).weak().small(),
                                    )
                                    .wrap_mode(egui::TextWrapMode::Extend),
                                );
                            });
                            let scanning = self.state.health.scanning == Some(r.id);
                            ui.label(if scanning {
                                "Scanning…"
                            } else {
                                match r.state {
                                    RootState::NotScanned => "Waiting to scan",
                                    RootState::Scanning => "Scanning",
                                    RootState::Paused => "Paused",
                                    RootState::Idle if r.last_scan_completed_at.is_none() => {
                                        "Scan not finished"
                                    }
                                    RootState::Idle => "Up to date",
                                    RootState::Offline => "Offline (drive not connected)",
                                    RootState::Inaccessible => "No access",
                                }
                            });
                            ui.label(with_thousands(
                                self.state.root_files.get(&r.id).copied().unwrap_or(0),
                            ));
                            ui.label(self.date(r.last_scan_completed_at));
                            ui.horizontal(|ui| {
                                if ui.button("Open").clicked() {
                                    reveal = Some(r.path.clone());
                                }
                                if ui.button("Rescan").clicked() {
                                    rescan = Some(r.id);
                                }
                                if ui.button("Remove…").clicked() {
                                    remove = Some(r.id);
                                }
                            });
                            ui.end_row();
                        }
                    });
                ui.add_space(8.0);
                ui.separator();
                ui.horizontal(|ui| {
                    if ui.button("+ Add folder…").clicked() {
                        add = true;
                    }
                    let edit = ui.add(
                        egui::TextEdit::singleline(&mut self.state.folder_input)
                            .hint_text("or type a folder path")
                            .desired_width(300.0),
                    );
                    let enter = edit.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                    if ui.button("Add").clicked() || enter {
                        add_typed = true;
                    }
                });
            });
        if let Some(p) = reveal {
            let r = actions::open(&p);
            self.note(r);
        }
        if let Some(id) = rescan {
            self.state.rescan(id);
        }
        if let Some(id) = remove {
            self.confirm_remove = Some(id);
        }
        if add {
            self.pick_folder();
        }
        if add_typed {
            self.state.add_typed_folder();
        }
        if !open {
            self.state.folders_open = false;
        }
    }

    fn about_window(&mut self, ctx: &egui::Context) {
        if !self.about_open {
            return;
        }
        let visuals = ctx.global_style().visuals.clone();
        let frame = egui::Frame::new()
            .fill(visuals.window_fill)
            .stroke(visuals.window_stroke)
            .corner_radius(visuals.window_corner_radius)
            .shadow(visuals.window_shadow)
            .inner_margin(egui::Margin::same(18));
        let mut close = false;
        let resp = egui::Modal::new(egui::Id::unique("trantor_about"))
            .frame(frame)
            .backdrop_color(Color32::from_black_alpha(150))
            .show(ctx, |ui| {
                ui.set_width(460.0);
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(format!("Trantor {}", env!("CARGO_PKG_VERSION")))
                            .size(20.0)
                            .strong(),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.button("Close").on_hover_text("Close (Esc)").clicked() {
                            close = true;
                        }
                    });
                });
                ui.add_space(4.0);
                ui.label("Find what you know is somewhere on your computer.");
                ui.label("Everything stays on this PC: indexing and search run locally.");
                ui.label(
                    RichText::new(format!(
                        "Folder scanner: {}",
                        self.state.app().walker_name()
                    ))
                    .weak(),
                );
                ui.add_space(10.0);
                ui.separator();
                ui.add_space(6.0);
                self.update_section(ui);
            });
        if (close || resp.should_close()) && !self.updater.is_busy() {
            self.about_open = false;
            self.updater.dismiss();
        }
    }

    /// "Check for updates" and what follows. Nothing is fetched until the
    /// button is pressed, and nothing is downloaded until the user confirms.
    fn update_section(&mut self, ui: &mut egui::Ui) {
        ui.label(RichText::new("Updates").strong());
        match self.updater.state() {
            UpdateState::Idle => {
                ui.label(
                    RichText::new(
                        "Trantor never checks by itself. Press the button to ask \
                         utils.hrvertica.com for the newest version number.",
                    )
                    .weak(),
                );
                if ui.button("Check for updates").clicked() {
                    match UpdateConfig::for_this_exe() {
                        Ok(c) => self.updater.check(c),
                        Err(e) => self.state.error = Some(e),
                    }
                }
            }
            UpdateState::Checking => {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label("Checking for updates…");
                });
                ui.ctx().request_repaint_after(Duration::from_millis(200));
            }
            UpdateState::UpToDate { latest } => {
                ui.label(
                    RichText::new(format!(
                        "You have the newest version (latest release: {latest})."
                    ))
                    .color(Color32::from_rgb(0x22, 0xC5, 0x5E)),
                );
                if ui.button("Check again").clicked() {
                    self.updater.dismiss();
                }
            }
            UpdateState::Available(m) => {
                ui.label(
                    RichText::new(format!(
                        "Trantor {} is available{}. You have {}.",
                        m.version,
                        m.date
                            .as_deref()
                            .map(|d| format!(" (released {d})"))
                            .unwrap_or_default(),
                        env!("CARGO_PKG_VERSION")
                    ))
                    .strong(),
                );
                ui.label(
                    RichText::new(format!(
                        "Update and restart downloads trantor.exe ({}) from GitHub, \
                         checks its SHA-256, puts it in place of this one and \
                         restarts. Your index, settings and models stay as they are.",
                        human_size(m.size)
                    ))
                    .weak(),
                );
                if let Some(notes) = &m.notes {
                    ui.hyperlink_to("What's new in this release", notes);
                }
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    if ui
                        .button(RichText::new("Update and restart").strong())
                        .clicked()
                    {
                        match UpdateConfig::for_this_exe() {
                            Ok(c) => self.updater.install(c),
                            Err(e) => self.state.error = Some(e),
                        }
                    }
                    if ui.button("Not now").clicked() {
                        self.updater.dismiss();
                    }
                });
            }
            UpdateState::Downloading { done, total } => {
                let frac = if total > 0 {
                    (done as f32 / total as f32).clamp(0.0, 1.0)
                } else {
                    0.0
                };
                ui.label("Downloading the update…");
                ui.add(
                    egui::ProgressBar::new(frac)
                        .text(download_progress(done, total))
                        .desired_width(400.0),
                );
                if ui.button("Cancel").clicked() {
                    self.updater.cancel();
                }
                ui.ctx().request_repaint_after(Duration::from_millis(200));
            }
            UpdateState::Installed { version, exe } => {
                ui.label(format!("Trantor {version} is installed. Restarting…"));
                match update::restart(&exe) {
                    Ok(()) => ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close),
                    Err(e) => self.state.error = Some(e),
                }
                self.updater.dismiss();
            }
            UpdateState::Failed(e) => {
                ui.label(
                    RichText::new(format!("The update did not go through: {e}."))
                        .color(ui.visuals().error_fg_color),
                );
                if ui.button("Try again").clicked() {
                    self.updater.dismiss();
                }
            }
        }
    }

    // ---- semantic search ------------------------------------------------

    /// Download progress, loading, failure and "done" lines shared by the
    /// offer and the settings window. Returns true when it drew something
    /// (so the caller hides its own buttons).
    fn model_progress(&mut self, ui: &mut egui::Ui, in_offer: bool) -> bool {
        match self.state.semantic.state.clone() {
            SemanticState::Downloading { done, total } => {
                let frac = if total > 0 {
                    (done as f32 / total as f32).clamp(0.0, 1.0)
                } else {
                    0.0
                };
                ui.label("Downloading the search model…");
                ui.add(
                    egui::ProgressBar::new(frac)
                        .text(download_progress(done, total))
                        .desired_width(360.0),
                );
                ui.horizontal(|ui| {
                    if in_offer && ui.button(semantic_copy::BACKGROUND_BUTTON).clicked() {
                        self.state.close_offer();
                    }
                    if ui.button("Cancel").clicked() {
                        self.state.cancel_download();
                    }
                });
                ui.ctx().request_repaint_after(Duration::from_millis(300));
                true
            }
            SemanticState::Loading => {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(if self.state.health.documents_pending > 0 {
                        "Downloaded. Waiting for document reading to finish…"
                    } else {
                        "Loading the search model…"
                    });
                });
                ui.label(
                    RichText::new(
                        "Trantor reads your documents first, then loads the model (a few \
                         seconds) and indexes them for meaning. The status bar shows progress.",
                    )
                    .weak(),
                );
                true
            }
            SemanticState::Failed(msg) => {
                ui.colored_label(ui.visuals().error_fg_color, msg);
                ui.horizontal(|ui| {
                    if ui.button("Try again").clicked() {
                        self.state.download_model();
                    }
                    if in_offer {
                        if ui.button(semantic_copy::NOT_NOW_BUTTON).clicked() {
                            self.state.not_now();
                        }
                    } else if ui.button("Turn off").clicked() {
                        self.state.disable_semantic();
                    }
                });
                true
            }
            SemanticState::Ready if self.state.model_ready_note => {
                ui.label(semantic_copy::AFTER_DOWNLOAD);
                true
            }
            _ => false,
        }
    }

    /// First-run offer: what semantic search does, why it is a download and
    /// that it stays private. Stays open to show the download.
    fn offer_window(&mut self, ctx: &egui::Context) {
        if !self.state.offer_open || self.state.semantic.state == SemanticState::Unavailable {
            return;
        }
        let mut open = true;
        let mut close = false;
        egui::Window::new("Optional: smarter search")
            .collapsible(false)
            .resizable(false)
            .open(&mut open)
            .default_width(440.0)
            .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
            .show(ctx, |ui| {
                ui.set_max_width(440.0);
                ui.heading(semantic_copy::TITLE);
                ui.add_space(6.0);
                ui.label(semantic_copy::PITCH);
                ui.add_space(6.0);
                ui.label(semantic_copy::PRIVACY);
                ui.label(RichText::new(semantic_copy::WHY_SEPARATE).weak());
                ui.add_space(10.0);
                if self.model_progress(ui, true) {
                    // Progress drawn; the window closes itself when done.
                } else if self.state.semantic.state == SemanticState::Ready {
                    close = true;
                } else {
                    ui.horizontal(|ui| {
                        if ui
                            .button(RichText::new(semantic_copy::DOWNLOAD_BUTTON).strong())
                            .clicked()
                        {
                            self.state.download_model();
                        }
                        if ui.button(semantic_copy::NOT_NOW_BUTTON).clicked() {
                            self.state.not_now();
                        }
                    });
                }
            });
        if close || !open {
            self.state.close_offer();
        }
    }

    fn settings_window(&mut self, ctx: &egui::Context) {
        if !self.state.settings_open {
            return;
        }
        let screen = ctx.content_rect();
        let size = Vec2::new(
            680.0_f32.min(screen.width() - 60.0),
            540.0_f32.min(screen.height() - 80.0),
        );
        let visuals = ctx.global_style().visuals.clone();
        let frame = egui::Frame::new()
            .fill(visuals.window_fill)
            .stroke(visuals.window_stroke)
            .corner_radius(visuals.window_corner_radius)
            .shadow(visuals.window_shadow)
            .inner_margin(egui::Margin::same(18));
        let mut close = false;
        let resp = egui::Modal::new(egui::Id::unique("trantor_settings"))
            .frame(frame)
            .backdrop_color(Color32::from_black_alpha(150))
            .show(ctx, |ui| {
                ui.set_width(size.x);
                ui.set_height(size.y);
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Settings").size(20.0).strong());
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui
                            .add(egui::Button::new(RichText::new("Close").size(13.0)))
                            .on_hover_text("Close (Esc)")
                            .clicked()
                        {
                            close = true;
                        }
                    });
                });
                ui.add_space(6.0);
                self.settings_tabs(ui);
                ui.add_space(12.0);
                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        ui.set_max_width(size.x - 16.0);
                        match self.state.settings_tab {
                            SettingsTab::General => self.general_settings(ui),
                            SettingsTab::Meaning => self.semantic_settings(ui),
                            SettingsTab::FileTypes => self.file_type_settings(ui),
                            SettingsTab::Ai => self.ai_settings(ui),
                        }
                    });
            });
        if close || resp.should_close() {
            self.state.settings_open = false;
            self.state.cancel_ai_edit();
        }
    }

    /// The tab strip of Settings: one tab per area, the open one
    /// underlined in the accent color.
    fn settings_tabs(&mut self, ui: &mut egui::Ui) {
        let accent = ui.visuals().selection.bg_fill;
        let line = ui.visuals().widgets.noninteractive.bg_stroke;
        let (strip, _) =
            ui.allocate_exact_size(Vec2::new(ui.available_width(), 34.0), Sense::hover());
        ui.painter()
            .line_segment([strip.left_bottom(), strip.right_bottom()], line);
        let mut x = strip.left();
        for tab in SettingsTab::ALL {
            let selected = self.state.settings_tab == tab;
            let font = egui::FontId::proportional(14.5);
            let color = if selected {
                ui.visuals().strong_text_color()
            } else {
                ui.visuals().weak_text_color()
            };
            let galley = ui
                .painter()
                .layout_no_wrap(tab.label().to_owned(), font, color);
            let w = galley.size().x + 28.0;
            let rect = egui::Rect::from_min_size(egui::pos2(x, strip.top()), Vec2::new(w, 34.0));
            let resp = ui
                .interact(
                    rect,
                    ui.scope_id().with(("settings_tab", tab.label())),
                    Sense::click(),
                )
                .on_hover_cursor(egui::CursorIcon::PointingHand);
            if resp.hovered() && !selected {
                ui.painter().rect_filled(
                    rect.shrink2(Vec2::new(2.0, 3.0)),
                    CornerRadius::same(6),
                    ui.visuals().widgets.hovered.weak_bg_fill,
                );
            }
            ui.painter().galley(
                egui::pos2(rect.left() + 14.0, rect.center().y - galley.size().y / 2.0),
                galley,
                color,
            );
            if selected {
                let bar = egui::Rect::from_min_max(
                    egui::pos2(rect.left() + 6.0, rect.bottom() - 3.0),
                    egui::pos2(rect.right() - 6.0, rect.bottom()),
                );
                ui.painter().rect_filled(bar, CornerRadius::same(2), accent);
            }
            if resp.clicked() {
                self.state.settings_tab = tab;
            }
            x += w + 2.0;
        }
    }

    /// Settings > Indexing: what is indexed and how indexing runs.
    fn general_settings(&mut self, ui: &mut egui::Ui) {
        ui.heading("Indexing");
        ui.label(
            RichText::new(
                "Trantor keeps an index of the folders you choose, on this computer only, \
                 and updates it in the background.",
            )
            .weak(),
        );
        ui.add_space(10.0);
        let paused = self.state.is_paused();
        settings_card(ui, |ui| self.document.settings(ui, self.state.local_app()));
        ui.add_space(8.0);
        settings_card(ui, |ui| {
            egui::Grid::new("indexing_grid")
                .num_columns(2)
                .spacing([16.0, 8.0])
                .show(ui, |ui| {
                    ui.label(RichText::new("Status").weak());
                    ui.label(self.state.status_text());
                    ui.end_row();
                    ui.label(RichText::new("Folders").weak());
                    ui.label(format!(
                        "{} folder{}",
                        self.state.roots.len(),
                        if self.state.roots.len() == 1 { "" } else { "s" }
                    ));
                    ui.end_row();
                    ui.label(RichText::new("Files").weak());
                    ui.label(format!(
                        "{} seen",
                        with_thousands(self.state.health.files_known)
                    ));
                    ui.end_row();
                    ui.label(RichText::new("Version").weak());
                    ui.label(format!("Trantor {}", env!("CARGO_PKG_VERSION")));
                    ui.end_row();
                });
        });
        ui.add_space(10.0);
        ui.horizontal(|ui| {
            if ui.button("Indexed folders…").clicked() {
                self.state.settings_open = false;
                self.state.open_folders();
            }
            if ui.button("Rescan all folders").clicked() {
                self.state.rescan_all();
            }
            if ui
                .button(if paused {
                    "Resume indexing"
                } else {
                    "Pause indexing"
                })
                .on_hover_text("A pause is remembered, even after a restart, until you resume")
                .clicked()
            {
                self.state.toggle_pause();
            }
        });
        ui.add_space(16.0);
        ui.label(RichText::new("File hashes").size(15.0).strong());
        ui.add_space(4.0);
        ui.label(
            RichText::new(
                "To find identical copies, Trantor calculates a SHA-256 hash only for files \
                 that have the same size as another file. Turn this on to hash every file, so \
                 that pasting a hash into search can find any file. Each file is read once, \
                 in the background; this can take a long time for big folders.",
            )
            .weak(),
        );
        let mut every = self.state.hash_every_file;
        if ui.checkbox(&mut every, "Hash every file").changed() {
            self.state.set_hash_every_file(every);
        }
        ui.add_space(16.0);
        ui.label(
            RichText::new("Updates and starting over")
                .size(15.0)
                .strong(),
        );
        ui.add_space(4.0);
        let place = self
            .state
            .app()
            .data_location()
            .map_or_else(String::new, |p| format!(" ({})", p.display()));
        ui.label(
            RichText::new(format!(
                "The index, your settings and downloaded models are kept in Trantor's data \
                 folder{place}. Every new version uses them as they are, upgrading the index \
                 in place when needed, so nothing is indexed or downloaded again."
            ))
            .weak(),
        );
        ui.add_space(6.0);
        if ui
            .button("Reindex everything")
            .on_hover_text(
                "Read every folder, document and file type again. Search keeps working on \
                 the current index while this runs.",
            )
            .clicked()
        {
            self.state.reindex_all();
        }
    }

    fn file_type_settings(&mut self, ui: &mut egui::Ui) {
        ui.heading("File types");
        let ft = self.state.filetypes.clone();
        ui.label(
            RichText::new(
                "Trantor groups files by their extension, and also checks the first bytes of \
                 every file, so a renamed program still counts as a program and a video named \
                 .ts is not taken for TypeScript code.",
            )
            .weak(),
        );
        ui.add_space(8.0);
        settings_card(ui, |ui| {
            egui::Grid::new("filetype_grid")
                .num_columns(2)
                .spacing([16.0, 8.0])
                .show(ui, |ui| {
                    ui.label(RichText::new("Checked").weak());
                    ui.label(format!("{} files", with_thousands(ft.checked)));
                    ui.end_row();
                    ui.label(RichText::new("Still to check").weak());
                    ui.label(with_thousands(ft.pending));
                    ui.end_row();
                    ui.label(RichText::new("Placed by content").weak());
                    ui.label(if ft.by_magika > 0 {
                        format!(
                            "{} ({} by the model)",
                            with_thousands(ft.by_signature + ft.by_magika),
                            with_thousands(ft.by_magika)
                        )
                    } else {
                        with_thousands(ft.by_signature)
                    });
                    ui.end_row();
                });
        });
        ui.add_space(14.0);
        ui.label(
            RichText::new("Optional: file-type model (Magika)")
                .size(15.0)
                .strong(),
        );
        ui.add_space(4.0);
        let size = human_size(ft.download_bytes);
        match ft.magika {
            MagikaState::Unavailable => {
                ui.label("The file-type model is not included in this build of Trantor.");
            }
            MagikaState::NotInstalled => {
                ui.label(format!(
                    "Google's free Magika model ({size}) recognises over 200 file types, \
                     including the language of code, from a file's content. Trantor uses it \
                     only for files whose name says nothing useful (no extension, or one it \
                     does not know). It runs on this computer; no file leaves it. It is not \
                     downloaded unless you press Download."
                ));
                if ui.button(format!("Download ({size})")).clicked() {
                    self.state.download_type_model();
                }
            }
            MagikaState::Downloading { done, total } => {
                let frac = if total > 0 {
                    (done as f32 / total as f32).clamp(0.0, 1.0)
                } else {
                    0.0
                };
                ui.label("Downloading the file-type model…");
                ui.horizontal(|ui| {
                    ui.add(
                        egui::ProgressBar::new(frac)
                            .text(download_progress(done, total))
                            .desired_width(300.0),
                    );
                    if ui.button("Cancel").clicked() {
                        self.state.cancel_type_download();
                    }
                });
                ui.ctx().request_repaint_after(Duration::from_millis(300));
            }
            MagikaState::Ready => {
                ui.label(
                    RichText::new(
                        "Installed. Files whose name says nothing useful are checked with it.",
                    )
                    .color(Color32::from_rgb(0x16, 0xA3, 0x4A)),
                );
                ui.add_space(4.0);
                if ui
                    .button(format!("Download again ({size})"))
                    .on_hover_text("Delete the model on this computer and download a fresh copy")
                    .clicked()
                {
                    self.state.redownload_type_model();
                }
            }
            MagikaState::Failed(e) => {
                ui.label(RichText::new(e).color(ui.visuals().warn_fg_color));
                if ui.button("Try again").clicked() {
                    self.state.download_type_model();
                }
            }
        }
    }

    fn semantic_settings(&mut self, ui: &mut egui::Ui) {
        ui.heading("Semantic search");
        ui.label(RichText::new(semantic_copy::TITLE).weak());
        ui.add_space(6.0);
        let st = self.state.semantic.clone();
        if st.state == SemanticState::Unavailable {
            ui.label("Search by meaning is not included in this build of Trantor.");
            return;
        }
        settings_card(ui, |ui| {
            egui::Grid::new("semantic_grid")
                .num_columns(2)
                .spacing([12.0, 4.0])
                .show(ui, |ui| {
                    ui.label(RichText::new("Status").weak());
                    ui.label(match &st.state {
                        SemanticState::Off => "Off (searching names and exact text only)",
                        SemanticState::Downloading { .. } => "Downloading",
                        SemanticState::Loading => "Getting ready",
                        SemanticState::Ready => "On",
                        SemanticState::Failed(_) => "Problem",
                        SemanticState::Unavailable => "Not available",
                    });
                    ui.end_row();
                    if let Some(m) = &st.model_name {
                        ui.label(RichText::new("Model").weak());
                        ui.label(m);
                        ui.end_row();
                    }
                    if let Some(e) = &st.engine {
                        ui.label(RichText::new("Runs on").weak());
                        ui.label(e);
                        ui.end_row();
                    }
                    if st.state == SemanticState::Ready {
                        ui.label(RichText::new("Text passages").weak());
                        ui.label(if st.pending > 0 {
                            format!(
                                "{} understood, {} still to read",
                                with_thousands(st.embedded),
                                with_thousands(st.pending)
                            )
                        } else {
                            format!("{} understood", with_thousands(st.embedded))
                        });
                        ui.end_row();
                    }
                });
        });
        ui.add_space(8.0);
        let busy = self.model_progress(ui, false);
        if !busy && st.state == SemanticState::Off {
            ui.label(semantic_copy::PITCH);
            ui.label(RichText::new(semantic_copy::PRIVACY).weak());
            ui.add_space(4.0);
            // Already on disk: turning it on downloads nothing.
            let label = if st.installed {
                semantic_copy::TURN_ON_BUTTON
            } else {
                semantic_copy::DOWNLOAD_BUTTON
            };
            if ui.button(RichText::new(label).strong()).clicked() {
                self.state.download_model();
            }
        }
        ui.horizontal(|ui| {
            if st.state == SemanticState::Ready && ui.button("Turn off search by meaning").clicked()
            {
                self.state.disable_semantic();
            }
            let idle = matches!(
                st.state,
                SemanticState::Ready | SemanticState::Off | SemanticState::Failed(_)
            );
            if idle
                && st.model_name.as_deref() != Some("Multilingual E5 small")
                && st.installed
                && ui
                    .button("Download English BGE again")
                    .on_hover_text(
                        "Delete the built-in model on this computer and download a fresh copy \
                         (about 134 MB). Search by meaning returns when it is done.",
                    )
                    .clicked()
            {
                self.state.redownload_model();
            }
        });
        ui.add_space(10.0);
        ui.separator();
        if !busy && st.state != SemanticState::Unavailable {
            ui.strong("Multilingual search");
            ui.label("Find documents in another language with Multilingual E5 small. Switching models builds a separate local index.");
            if st.model_name.as_deref() == Some("Multilingual E5 small") {
                if ui
                    .button(if st.installed {
                        "Use English BGE"
                    } else {
                        "Download English BGE (134 MB)"
                    })
                    .clicked()
                {
                    self.state.download_model();
                }
            } else if ui
                .button("Use multilingual E5 · download if needed (487 MB)")
                .on_hover_text(
                    "Downloads from Hugging Face only if needed. Documents stay on this computer.",
                )
                .clicked()
            {
                self.state.multilingual_model();
            }
            ui.separator();
        }
        ui.label(RichText::new(semantic_copy::OWN_MODEL).weak());
        ui.horizontal(|ui| {
            ui.add(
                egui::TextEdit::singleline(&mut self.state.model_folder_input)
                    .hint_text("Folder with model.onnx")
                    .desired_width(250.0),
            );
            if cfg!(windows)
                && ui.button("Browse…").clicked()
                && let Some(p) = actions::pick_model_folder()
            {
                self.state.model_folder_input = p.display().to_string();
            }
            if ui.button("Use this folder").clicked() {
                self.state.use_model_folder();
            }
        });
    }

    fn ai_settings(&mut self, ui: &mut egui::Ui) {
        ui.heading(RichText::new(ai_copy::TITLE).color(AI_COLOR));
        let ai = self.state.ai.clone();
        if !ai.available {
            ui.label("AI features are not included in this build of Trantor.");
            return;
        }
        ui.label(ai_copy::PITCH);
        ui.add_space(6.0);
        egui::Frame::new()
            .stroke(Stroke::new(1.0, PRIVACY_COLOR))
            .corner_radius(CornerRadius::same(6))
            .inner_margin(8.0)
            .show(ui, |ui| {
                ui.label(RichText::new(ai_copy::PRIVACY).color(PRIVACY_COLOR));
            });
        ui.add_space(8.0);
        if !self.state.ai_form_open() {
            egui::Grid::new("ai_grid")
                .num_columns(2)
                .spacing([12.0, 4.0])
                .show(ui, |ui| {
                    ui.label(RichText::new("Service").weak());
                    ui.label(&ai.base_url);
                    ui.end_row();
                    ui.label(RichText::new("Model").weak());
                    ui.label(&ai.model);
                    ui.end_row();
                    ui.label(RichText::new("Content goes to").weak());
                    ui.label(
                        RichText::new(format!("{}, {}", ai.host, ai.where_label))
                            .color(PRIVACY_COLOR),
                    );
                    ui.end_row();
                    ui.label(RichText::new("API key").weak());
                    ui.label(if ai.has_key {
                        format!("Yes, {}", ai.key_storage)
                    } else {
                        "None".to_owned()
                    });
                    ui.end_row();
                    ui.label(RichText::new("Summaries").weak());
                    ui.label(format!(
                        "{} written, {} to go{}{}",
                        with_thousands(ai.done),
                        with_thousands(ai.pending),
                        if ai.failed > 0 {
                            format!(", {} could not be summarised", with_thousands(ai.failed))
                        } else {
                            String::new()
                        },
                        if ai.paused { " (paused)" } else { "" }
                    ));
                    ui.end_row();
                });
            if let Some(p) = &ai.problem {
                ui.colored_label(ui.visuals().warn_fg_color, p);
            }
            if ai.pictures_skipped {
                ui.label(
                    RichText::new(
                        "This model did not accept pictures, so pictures are skipped for now.",
                    )
                    .weak(),
                );
            }
            ui.add_space(6.0);
            ui.horizontal_wrapped(|ui| {
                if ui.button("Change settings").clicked() {
                    self.state.edit_ai();
                }
                if ui
                    .button(if ai.paused {
                        "Resume summaries"
                    } else {
                        "Pause summaries"
                    })
                    .clicked()
                {
                    self.state.toggle_ai_pause();
                }
                if ai.failed > 0 && ui.button("Try failed files again").clicked() {
                    self.state.retry_ai();
                }
            });
            ui.add_space(4.0);
            ui.horizontal_wrapped(|ui| {
                if ui
                    .button("Turn off AI")
                    .on_hover_text("Stop using the service and delete the saved key. Summaries already written are kept.")
                    .clicked()
                {
                    self.state.remove_ai(false);
                }
                if ui
                    .button("Turn off and delete summaries")
                    .on_hover_text("Also delete every AI summary stored in the index.")
                    .clicked()
                {
                    self.state.remove_ai(true);
                }
            });
            return;
        }
        egui::Grid::new("ai_form")
            .num_columns(2)
            .spacing([12.0, 6.0])
            .show(ui, |ui| {
                ui.label("Service URL");
                ui.add(
                    egui::TextEdit::singleline(&mut self.state.ai_input.base_url)
                        .hint_text("https://api.openai.com/v1")
                        .desired_width(320.0),
                );
                ui.end_row();
                ui.label("Model");
                ui.add(
                    egui::TextEdit::singleline(&mut self.state.ai_input.model)
                        .hint_text("gpt-4o-mini, llama3.2, qwen2.5…")
                        .desired_width(320.0),
                );
                ui.end_row();
                ui.label("API key (optional)");
                ui.add(
                    egui::TextEdit::singleline(&mut self.state.ai_input.api_key)
                        .password(true)
                        .hint_text("sk-…")
                        .desired_width(320.0),
                );
                ui.end_row();
            });
        ui.label(
            RichText::new(format!(
                "{} The key is {}; it is never written to Trantor's index or files.",
                ai_copy::KEY_HINT,
                ai.key_storage
            ))
            .weak()
            .small(),
        );
        ui.add_space(6.0);
        ui.label(RichText::new(ai_copy::TEST_FIRST).weak());
        ui.horizontal(|ui| {
            let running = ai.test == AiTest::Running;
            if ui
                .add_enabled(!running, egui::Button::new("Test connection"))
                .clicked()
            {
                self.state.test_ai();
            }
            let can_save = self.state.can_save_ai();
            if ui
                .add_enabled(
                    can_save,
                    egui::Button::new(RichText::new(ai_copy::SAVE_BUTTON).strong()),
                )
                .on_disabled_hover_text("Available after a successful test of these settings")
                .clicked()
            {
                self.state.save_ai();
            }
            if self.state.ai_editing && ui.button("Cancel").clicked() {
                self.state.cancel_ai_edit();
            }
        });
        match &ai.test {
            AiTest::Idle => {}
            AiTest::Running => {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label("Testing…");
                });
            }
            AiTest::Passed(reply) => {
                if self.state.ai_input_changed_since_test() {
                    ui.colored_label(
                        ui.visuals().warn_fg_color,
                        "The settings changed since the test. Test again to save them.",
                    );
                } else {
                    ui.colored_label(
                        Color32::from_rgb(0x15, 0x80, 0x3D),
                        format!("Connected. The model replied: \"{reply}\""),
                    );
                    ui.label(
                        RichText::new(
                            "Saving starts summarising your documents, PDFs, spreadsheets and \
                             pictures in the background; their content is sent to this service.",
                        )
                        .color(PRIVACY_COLOR),
                    );
                }
            }
            AiTest::Failed(msg) => {
                ui.colored_label(ui.visuals().error_fg_color, format!("Test failed: {msg}"));
            }
        }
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
            if self.state.is_paused()
                && ui
                    .small_button("Resume")
                    .on_hover_text("Indexing stays paused, even after a restart, until you resume")
                    .clicked()
            {
                self.state.toggle_pause();
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if let Some(text) = self.state.ai_status_text() {
                    let label = if self.state.ai.paused {
                        "Resume"
                    } else {
                        "Pause"
                    };
                    if ui
                        .small_button(label)
                        .on_hover_text("Pause or resume AI summaries")
                        .clicked()
                    {
                        self.state.toggle_ai_pause();
                    }
                    let color = if self.state.ai.problem.is_some() {
                        ui.visuals().warn_fg_color
                    } else {
                        AI_COLOR
                    };
                    ui.label(RichText::new(text).color(color))
                        .on_hover_text(format!(
                            "File content is sent to {} ({}) to write summaries; it can read what \
                         is sent.",
                            self.state.ai.host, self.state.ai.where_label
                        ));
                    if self.state.ai.working_on.is_some() && !self.state.ai.paused {
                        ui.spinner();
                    }
                    ui.separator();
                }
                if let Some(badge) = self.state.ai_badge() {
                    let text = if badge.configured {
                        RichText::new(badge.text).color(AI_COLOR).strong()
                    } else {
                        RichText::new(badge.text).weak()
                    };
                    if ui
                        .add(egui::Label::new(text).sense(egui::Sense::click()))
                        .on_hover_text(badge.tooltip)
                        .on_hover_cursor(egui::CursorIcon::PointingHand)
                        .clicked()
                    {
                        self.state.open_settings_at(SettingsTab::Ai);
                    }
                    ui.separator();
                }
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
                if let Some((text, busy)) = self.state.semantic_badge() {
                    ui.separator();
                    let clicked = ui
                        .add(egui::Label::new(text).sense(egui::Sense::click()))
                        .on_hover_text("Open semantic search settings")
                        .clicked();
                    if busy {
                        ui.spinner();
                        ui.ctx().request_repaint_after(Duration::from_millis(500));
                    }
                    if clicked {
                        self.state.open_settings_at(SettingsTab::Meaning);
                    }
                }
            });
        });
    }

    /// Confirm moving duplicate copies to the Recycle Bin.
    fn recycle_dialog(&mut self, ctx: &egui::Context) {
        let Some(mut plan) = self.state.recycle_plan.clone() else {
            return;
        };
        let mut open = true;
        let mut decided = None;
        egui::Window::new("Move copies to the Recycle Bin?")
            .collapsible(false)
            .resizable(false)
            .open(&mut open)
            .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
            .show(ctx, |ui| {
                ui.set_max_width(560.0);
                let shown = |i: &ListItem| i.path.display().to_string();
                ui.label(RichText::new("Keep").strong());
                ui.label(
                    RichText::new(shown(&plan.keep)).color(Color32::from_rgb(0x05, 0x96, 0x69)),
                );
                ui.add_space(6.0);
                ui.label(RichText::new("Move to the Recycle Bin").strong());
                egui::ScrollArea::vertical()
                    .max_height(220.0)
                    .show(ui, |ui| {
                        for (item, on) in &mut plan.remove {
                            ui.checkbox(on, shown(item));
                        }
                    });
                ui.add_space(6.0);
                ui.label(
                    RichText::new(
                        "Right before moving, Trantor reads each file again and only moves \
                         copies that are still byte-for-byte identical to the one you keep. \
                         Files go to the Recycle Bin, so you can restore them.",
                    )
                    .weak(),
                );
                ui.add_space(6.0);
                let (n, bytes) = plan.chosen();
                ui.horizontal(|ui| {
                    let label = format!(
                        "Move {n} cop{} to the Recycle Bin ({})",
                        if n == 1 { "y" } else { "ies" },
                        human_size(bytes)
                    );
                    if ui
                        .add_enabled(n > 0, egui::Button::new(RichText::new(label).strong()))
                        .clicked()
                    {
                        decided = Some(true);
                    }
                    if ui.button("Cancel").clicked() {
                        decided = Some(false);
                    }
                });
            });
        match decided {
            Some(true) => {
                self.state.recycle_plan = Some(plan);
                self.state.confirm_recycle();
            }
            Some(false) => self.state.recycle_plan = None,
            None if !open => self.state.recycle_plan = None,
            None => self.state.recycle_plan = Some(plan),
        }
    }

    /// What the last move to the Recycle Bin did.
    fn recycle_result_window(&mut self, ctx: &egui::Context) {
        let Some(result) = self.state.recycle_result.clone() else {
            return;
        };
        let mut open = true;
        let mut close = false;
        egui::Window::new("Duplicate copies")
            .collapsible(false)
            .resizable(false)
            .open(&mut open)
            .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
            .show(ctx, |ui| {
                ui.set_max_width(560.0);
                match &result {
                    Ok(RecycleReport {
                        recycled,
                        freed_bytes,
                        skipped,
                    }) => {
                        ui.label(
                            RichText::new(format!(
                                "Moved {recycled} cop{} to the Recycle Bin, freeing {} once it is emptied.",
                                if *recycled == 1 { "y" } else { "ies" },
                                human_size(*freed_bytes)
                            ))
                            .strong(),
                        );
                        if !skipped.is_empty() {
                            ui.add_space(6.0);
                            ui.label(format!("{} left where they are:", skipped.len()));
                            egui::ScrollArea::vertical()
                                .max_height(180.0)
                                .show(ui, |ui| {
                                    for (p, why) in skipped {
                                        let name = if p.as_os_str().is_empty() {
                                            "A copy".to_owned()
                                        } else {
                                            p.display().to_string()
                                        };
                                        ui.label(format!("• {name}: {why}"));
                                    }
                                });
                        }
                    }
                    Err(e) => {
                        ui.colored_label(ui.visuals().error_fg_color, e);
                    }
                }
                ui.add_space(6.0);
                if ui.button("OK").clicked() {
                    close = true;
                }
            });
        if close || !open {
            self.state.recycle_result = None;
        }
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
        self.fit_to_screen(&ctx);
        if !self.fitted {
            ctx.request_repaint();
        }
        self.handle_keys(&ctx);
        self.update_facts(&ctx);
        self.state.sync_summary(false);

        if self.state.ai_busy() {
            self.state.load_ai();
            ctx.request_repaint_after(Duration::from_millis(300));
        }
        if matches!(self.state.recycle, RecycleStatus::Running { .. }) {
            self.state.sync_recycle();
            ctx.request_repaint_after(Duration::from_millis(300));
        }
        if matches!(self.state.hash, Some((_, HashLookup::Computing))) {
            ctx.request_repaint_after(Duration::from_millis(300));
        }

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
        let preview = self
            .state
            .view
            .is_list()
            .then(|| self.state.selected_item().cloned())
            .flatten();
        if let Some(item) = preview {
            egui::Panel::right("preview")
                .resizable(true)
                .default_size(360.0)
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
                View::Search => {
                    self.paused_banner(ui);
                    self.tab_strip(ui);
                    self.chat_panel(ui);
                }
                View::Results(_) => {
                    self.tab_strip(ui);
                    self.file_list(ui);
                }
                View::Category(_) | View::Duplicates(_) => self.file_list(ui),
            }
        });
        self.folders_window(&ctx);
        self.about_window(&ctx);
        self.offer_window(&ctx);
        self.settings_window(&ctx);
        // An outline around the whole window, so its edge stays clear
        // against a dark desktop or another dark window.
        let edge = ctx.content_rect();
        ctx.layer_painter(egui::LayerId::new(
            egui::Order::Foreground,
            egui::Id::unique("trantor_window_edge"),
        ))
        .rect_stroke(
            edge,
            CornerRadius::ZERO,
            Stroke::new(2.0, WINDOW_EDGE),
            egui::StrokeKind::Inside,
        );
        self.remove_dialog(&ctx);
        self.recycle_dialog(&ctx);
        self.recycle_result_window(&ctx);
    }
}
