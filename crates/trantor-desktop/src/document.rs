//! Single in-flight job, debounced selection, no unbounded request queue.
use eframe::egui::{self, Color32, RichText, Vec2};
use std::{
    sync::mpsc,
    time::{Duration, Instant},
};
use trantor_app::{
    LocalApp, SearchSection,
    preview::{AVAILABLE, Output, Preferences, Request},
};
use trantor_desktop::state::{DesktopState, ListItem};
use trantor_domain::{FileId, FileState, Timestamp};

type Selection = (FileId, Option<Timestamp>, Option<u32>);
struct Job {
    generation: u64,
    page: Option<u32>,
    rx: mpsc::Receiver<Result<Output, String>>,
}
pub struct Panel {
    pub prefs: Preferences,
    selection: Option<Selection>,
    generation: u64,
    pending: Option<Job>,
    due: Instant,
    text: Option<Output>,
    current: usize,
    page: u32,
    pages: Option<u32>,
    visible: bool,
    overlay: bool,
    zoom: f32,
    texture: Option<egui::TextureHandle>,
    boxes: Vec<[f32; 4]>,
    note: Option<String>,
    error: Option<String>,
    settings_error: Option<String>,
}
impl Panel {
    pub fn new(prefs: Preferences) -> Self {
        Self {
            prefs,
            selection: None,
            generation: 0,
            pending: None,
            due: Instant::now(),
            text: None,
            current: 0,
            page: 1,
            pages: None,
            visible: false,
            overlay: false,
            zoom: 1.0,
            texture: None,
            boxes: vec![],
            note: None,
            error: None,
            settings_error: None,
        }
    }
    pub fn settings(&mut self, ui: &mut egui::Ui, app: &LocalApp) {
        let before = self.prefs;
        ui.strong("Document previews & recognition");
        ui.checkbox(
            &mut self.prefs.highlights,
            "Highlight matches in indexed text",
        );
        ui.add_enabled_ui(AVAILABLE, |ui| {
            ui.checkbox(&mut self.prefs.auto_pdf,"Render PDF pages automatically");
            ui.checkbox(&mut self.prefs.scans,"Read scanned PDFs without a text layer");
            ui.checkbox(&mut self.prefs.images,"Read text in photos and screenshots");
            ui.checkbox(&mut self.prefs.quiet,"Quiet OCR · longer breaks between pages");
            ui.label(RichText::new(
                "OCR runs locally after other indexing. Pause to stop after the current page. Turning it off keeps indexed text."
            ).weak());
            ui.label(RichText::new(if self.prefs.quiet {
                "Quiet mode rests for three times the processing time after each page."
            } else {
                "Balanced mode rests for the processing time of each page."
            }).weak());
            #[cfg(windows)]
            ui.group(|ui|{
                use trantor_app::paddle::Status;
                ui.strong("OCR engine");
                let engine=app.paddle();
                let status=engine.status();
                ui.radio_value(&mut self.prefs.paddle,false,"Windows OCR · built in");
                ui.add_enabled_ui(matches!(status,Status::Ready),|ui|{
                    ui.radio_value(&mut self.prefs.paddle,true,"PaddleOCR · English");
                });
                match status {
                    Status::Ready=>{ui.weak("Installed · applies to future OCR and page highlights. Existing indexed text is kept.");}
                    Status::Downloading(fraction)=>{
                        ui.add(egui::ProgressBar::new(fraction).show_percentage());
                        if ui.small_button("Cancel download").clicked(){engine.cancel();}
                        ui.ctx().request_repaint_after(std::time::Duration::from_millis(200));
                    }
                    other=>{
                        if let Status::Failed(error)=other{ui.colored_label(ui.visuals().error_fg_color,error);}
                        if self.prefs.paddle{ui.label("OCR paused. Select Windows OCR or restore PaddleOCR.");}
                        ui.weak("English models from Hugging Face (12.7 MB). Includes Microsoft ONNX Runtime from GitHub if needed (+20.9 MB). Documents stay on this PC.");
                        if ui.button("Download PaddleOCR English").clicked(){engine.download();ui.ctx().request_repaint();}
                    }
                }
            });
            if ui.small_button("Retry failed OCR files").clicked(){
                self.settings_error=app.retry_ocr().err().map(|e|e.message);
            }
        });
        if !AVAILABLE {
            ui.label("This build supports indexed text previews only.");
        }
        if before != self.prefs {
            if let Err(e) = app.set_preview_settings(self.prefs) {
                self.settings_error = Some(e.message);
                self.prefs = before;
            } else {
                self.selection = None;
                self.settings_error = None;
            }
        }
        if let Some(e) = &self.settings_error {
            ui.colored_label(ui.visuals().error_fg_color, e);
        }
    }
    fn invalidate_page(&mut self) {
        self.generation += 1;
        self.texture = None;
        self.note = None;
        self.error = None;
        self.boxes.clear();
    }
    fn poll(&mut self, ctx: &egui::Context) {
        let Some(job) = &self.pending else { return };
        let result = match job.rx.try_recv() {
            Err(mpsc::TryRecvError::Empty) => {
                ctx.request_repaint_after(Duration::from_millis(90));
                return;
            }
            Err(_) => Err("Preview worker stopped".into()),
            Ok(r) => r,
        };
        let Some(job) = self.pending.take() else {
            return;
        };
        if job.generation != self.generation {
            return;
        }
        match result {
            Err(e) => self.error = Some(e),
            Ok(out) => {
                self.pages = out.pages.or(self.pages);
                if job.page.is_some() {
                    if let Some(img) = out.image {
                        let pixels = egui::ColorImage::from_rgba_unmultiplied(
                            [img.width() as usize, img.height() as usize],
                            img.as_raw(),
                        );
                        self.texture = Some(ctx.load_texture(
                            "document-page",
                            pixels,
                            egui::TextureOptions::LINEAR,
                        ));
                    }
                    self.boxes = out.boxes;
                    self.note = out.note;
                } else {
                    if let Some(p) = out.passages.first().and_then(|p| p.page) {
                        self.page = p;
                    }
                    self.text = Some(out);
                }
            }
        }
    }

    pub fn show(
        &mut self,
        ui: &mut egui::Ui,
        state: &DesktopState<LocalApp>,
        item: &ListItem,
    ) -> bool {
        let tab = state.current_tab();
        let key = (item.file_id, item.modified_at, tab.map(|t| t.id));
        let pdf = AVAILABLE && item.extension.as_deref() == Some("pdf");
        let exact =
            tab.is_some_and(|t| t.section == SearchSection::Content) && self.prefs.highlights;
        let photo = AVAILABLE
            && exact
            && matches!(
                item.extension.as_deref(),
                Some("jpg" | "jpeg" | "png" | "bmp")
            );
        if self.selection != Some(key) {
            self.selection = Some(key);
            self.invalidate_page();
            self.text = None;
            self.current = 0;
            self.pages = None;
            self.page = item
                .location
                .as_deref()
                .and_then(|s| s.strip_prefix("page "))
                .and_then(|s| s.parse().ok())
                .unwrap_or(1);
            self.visible = pdf && self.prefs.auto_pdf;
            self.overlay = false;
            self.zoom = 1.0;
            self.due = Instant::now() + Duration::from_millis(220);
        }
        self.poll(ui.ctx());
        if item.state != FileState::Present {
            return false;
        }
        let mut highlighted = false;
        if let Some(text) = &self.text
            && text.total > 0
        {
            highlighted = true;
            let was = self.current;
            ui.horizontal_wrapped(|ui| {
                let (f3, shift) = ui.input(|i| (i.key_pressed(egui::Key::F3), i.modifiers.shift));
                if ui
                    .button("‹")
                    .on_hover_text("Previous match · Shift+F3")
                    .clicked()
                    || (f3 && shift)
                {
                    self.current = (self.current + text.total - 1) % text.total;
                }
                if ui.button("›").on_hover_text("Next match · F3").clicked() || (f3 && !shift) {
                    self.current = (self.current + 1) % text.total;
                }
                ui.strong(format!("Match {} of {}", self.current + 1, text.total));
            });
            let mut n = self.current;
            let mut jump = None;
            for p in &text.passages {
                if n >= p.ranges.len() {
                    n -= p.ranges.len();
                    continue;
                }
                if let Some(loc) = &p.location {
                    ui.weak(loc);
                }
                if self.current != was {
                    jump = p.page;
                }
                let mut job = egui::text::LayoutJob::default();
                let active = &p.ranges[n];
                let left = p.text[..active.start]
                    .char_indices()
                    .rev()
                    .nth(90)
                    .map_or(0, |(i, _)| i);
                let right = p.text[active.end..]
                    .char_indices()
                    .nth(160)
                    .map_or(p.text.len(), |(i, _)| active.end + i);
                let normal = egui::TextFormat {
                    font_id: egui::FontId::proportional(14.0),
                    color: ui.visuals().text_color(),
                    ..Default::default()
                };
                let mut cursor = left;
                for (i, r) in p.ranges.iter().enumerate() {
                    if r.start < cursor || r.end > right {
                        continue;
                    }
                    job.append(&p.text[cursor..r.start], 0., normal.clone());
                    let bg = if i == n {
                        Color32::from_rgb(255, 168, 77)
                    } else {
                        Color32::from_rgb(255, 235, 125)
                    };
                    job.append(
                        &p.text[r.clone()],
                        0.,
                        egui::TextFormat {
                            color: Color32::BLACK,
                            background: bg,
                            ..normal.clone()
                        },
                    );
                    cursor = r.end;
                }
                job.append(&p.text[cursor..right], 0., normal);
                ui.add(egui::Label::new(job).wrap().selectable(true));
                break;
            }
            if let Some(info) = &text.note {
                ui.weak(info);
            }
            if let Some(page) = jump
                && page != self.page
            {
                self.page = page;
                self.invalidate_page();
            }
        }
        if pdf || photo {
            if ui
                .checkbox(
                    &mut self.visible,
                    if pdf {
                        "Show PDF page"
                    } else {
                        "Show image matches"
                    },
                )
                .changed()
            {
                self.overlay = photo;
                self.invalidate_page();
            }
            if self.visible {
                if pdf {
                    ui.horizontal_wrapped(|ui| {
                        if ui
                            .add_enabled(self.page > 1, egui::Button::new("‹"))
                            .clicked()
                        {
                            self.page -= 1;
                            self.invalidate_page();
                        }
                        ui.label(format!(
                            "Page {} / {}",
                            self.page,
                            self.pages.map_or("?".into(), |v| v.to_string())
                        ));
                        if ui
                            .add_enabled(
                                self.pages.is_some_and(|p| p > self.page),
                                egui::Button::new("›"),
                            )
                            .clicked()
                        {
                            self.page += 1;
                            self.invalidate_page();
                        }
                    });
                    if exact
                        && ui
                            .checkbox(&mut self.overlay, "Locate text on page with OCR")
                            .changed()
                    {
                        self.invalidate_page();
                    }
                }
                if let Some(texture) = &self.texture {
                    ui.add(egui::Slider::new(&mut self.zoom, 1.0..=4.0).text("Zoom"));
                    let width = ui.available_width() * self.zoom;
                    egui::ScrollArea::both()
                        .id_salt("page-image")
                        .max_height(460.)
                        .show(ui, |ui| {
                            let size = Vec2::new(width, width * texture.aspect_ratio().recip());
                            let rect = ui.image((texture.id(), size)).rect;
                            for &[x, y, w, h] in &self.boxes {
                                let r = egui::Rect::from_min_size(
                                    rect.min + Vec2::new(x * size.x, y * size.y),
                                    Vec2::new(w * size.x, h * size.y),
                                );
                                ui.painter().rect_filled(
                                    r,
                                    1.,
                                    Color32::from_rgba_unmultiplied(255, 185, 0, 98),
                                );
                            }
                        });
                    if let Some(msg) = &self.note {
                        ui.weak(msg);
                    }
                }
            }
        }
        if let Some(e) = &self.error {
            ui.colored_label(ui.visuals().error_fg_color, e);
            if ui.small_button("Retry preview").clicked() {
                self.error = None;
            }
        } else if self.pending.is_none()
            && ((exact && self.text.is_none()) || (self.visible && self.texture.is_none()))
        {
            if Instant::now() < self.due {
                ui.ctx()
                    .request_repaint_after(self.due.saturating_duration_since(Instant::now()));
            } else {
                let page = if exact && self.text.is_none() {
                    None
                } else {
                    Some(self.page)
                };
                let task = state.local_app().preview_task(Request {
                    file: item.file_id,
                    query: tab
                        .filter(|_| exact)
                        .map(|t| t.plan.request.query.clone())
                        .unwrap_or_default(),
                    options: tab.map(|t| t.plan.options).unwrap_or_default(),
                    page,
                    overlay: self.overlay,
                });
                let (tx, rx) = mpsc::channel();
                let ctx = ui.ctx().clone();
                match std::thread::Builder::new()
                    .name("trantor-preview".into())
                    .spawn(move || {
                        let _ = tx.send(task());
                        ctx.request_repaint();
                    }) {
                    Ok(_) => {
                        self.pending = Some(Job {
                            generation: self.generation,
                            page,
                            rx,
                        })
                    }
                    Err(e) => self.error = Some(e.to_string()),
                }
            }
        }
        if self.pending.is_some() {
            ui.spinner();
        }
        highlighted
    }
}
