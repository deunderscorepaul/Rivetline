//! In-app War Thunder Model Explorer pre-step: auto-detects the user's War Thunder install,
//! catalogs extractable vehicles with country/category/rank/localized display names, renders
//! fast 3D shaded previews directly from `.grp` packs, and extracts `.wtveh` packs in the background.

use std::path::{Path, PathBuf};
use std::sync::mpsc;

use eframe::egui;
use wt_model_bridge::{
    VehicleCatalogEntry, VehicleCategory, VehicleCountry, VehiclePreview, build_vehicle_catalog,
    detect_war_thunder_dirs, pack_vehicle_models_from_wt, render_vehicle_preview_multi,
};

use crate::theme;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExplorerLoadAction {
    NewSkinProject,
    AttachToCurrentSkin,
    CacheOnly,
}

#[derive(Debug, Clone)]
pub enum ExplorerOutcome {
    LoadNewProject {
        model_name: String,
        wtveh_path: PathBuf,
    },
    AttachToCurrent {
        model_name: String,
        wtveh_path: PathBuf,
    },
    Status(String),
}

struct PreviewMeta {
    lod_count: usize,
    triangle_count: usize,
    node_count: usize,
}

type ScanResult = Result<(Option<PathBuf>, Vec<PathBuf>, Vec<VehicleCatalogEntry>), String>;
type PreviewResult = (String, f32, Result<VehiclePreview, String>);
type ExtractResult = Result<(String, PathBuf, ExplorerLoadAction), String>;

pub struct WtVehicleExplorer {
    pub open: bool,
    detected_dirs: Vec<PathBuf>,
    selected_wt_dir: Option<PathBuf>,
    cache_dir: PathBuf,
    catalog: Vec<VehicleCatalogEntry>,
    scan_error: Option<String>,
    scan_rx: Option<mpsc::Receiver<ScanResult>>,
    preview_rx: Option<mpsc::Receiver<PreviewResult>>,
    extract_rx: Option<(String, ExplorerLoadAction, mpsc::Receiver<ExtractResult>)>,
    search_query: String,
    country_filter: Option<VehicleCountry>,
    category_filter: Option<VehicleCategory>,
    cached_only: bool,
    selected_model: Option<String>,
    preview_yaw_deg: f32,
    preview_pitch_deg: f32,
    preview_tex: Option<(String, f32, egui::TextureHandle, PreviewMeta)>,
    preview_error: Option<String>,
    preview_pending_key: Option<(String, f32)>,
    extract_status: Option<String>,
    has_started_initial_scan: bool,
    just_opened: bool,
}

impl WtVehicleExplorer {
    pub fn new(open_on_launch: bool) -> Self {
        let cache_dir = if Path::new("samples").is_dir() {
            PathBuf::from("samples/models")
        } else if let Ok(exe) = std::env::current_exe()
            && let Some(parent) = exe.parent()
        {
            parent.join("models_cache")
        } else {
            PathBuf::from("models_cache")
        };

        Self {
            open: open_on_launch,
            detected_dirs: Vec::new(),
            selected_wt_dir: None,
            cache_dir,
            catalog: Vec::new(),
            scan_error: None,
            scan_rx: None,
            preview_rx: None,
            extract_rx: None,
            search_query: String::new(),
            country_filter: None,
            category_filter: None,
            cached_only: false,
            selected_model: None,
            preview_yaw_deg: 38.0,
            preview_pitch_deg: 20.0,
            preview_tex: None,
            preview_error: None,
            preview_pending_key: None,
            extract_status: None,
            has_started_initial_scan: false,
            just_opened: false,
        }
    }

    pub fn is_loading(&self) -> bool {
        self.open
            && (!self.has_started_initial_scan
                || self.scan_rx.is_some()
                || self.preview_rx.is_some()
                || self.preview_pending_key.is_some()
                || (self.selected_model.is_some()
                    && self.preview_tex.is_none()
                    && self.preview_error.is_none()))
    }

    pub fn open_explorer(&mut self, ctx: &egui::Context) {
        self.open = true;
        self.just_opened = true;
        if !self.has_started_initial_scan && self.scan_rx.is_none() {
            self.start_scan(None, ctx);
        }
    }

    fn start_scan(&mut self, explicit_dir: Option<PathBuf>, ctx: &egui::Context) {
        self.has_started_initial_scan = true;
        self.scan_error = None;
        self.extract_status = None;
        let cache_dir = self.cache_dir.clone();
        let (tx, rx) = mpsc::channel();
        let ctx_clone = ctx.clone();
        self.scan_rx = Some(rx);

        std::thread::spawn(move || {
            let res: ScanResult = (|| {
                let mut dirs = detect_war_thunder_dirs();
                let chosen = if let Some(exp) = explicit_dir {
                    if !dirs.iter().any(|d| d == &exp) {
                        dirs.insert(0, exp.clone());
                    }
                    Some(exp)
                } else {
                    dirs.first().cloned()
                };
                let catalog = if let Some(ref game_dir) = chosen {
                    build_vehicle_catalog(game_dir, &cache_dir).map_err(|e| format!("{e:#}"))?
                } else {
                    Vec::new()
                };
                Ok((chosen, dirs, catalog))
            })();
            let _ = tx.send(res);
            ctx_clone.request_repaint();
        });
    }

    fn request_preview(
        &mut self,
        entry: &VehicleCatalogEntry,
        yaw_deg: f32,
        pitch_deg: f32,
        ctx: &egui::Context,
    ) {
        let model = entry.model_name.clone();
        let models = if entry.component_models.is_empty() {
            vec![entry.model_name.clone()]
        } else {
            entry.component_models.clone()
        };
        let grp_path = entry.grp_path.clone();
        self.preview_pending_key = Some((model.clone(), yaw_deg));
        self.preview_error = None;
        let (tx, rx) = mpsc::channel();
        let ctx_clone = ctx.clone();
        self.preview_rx = Some(rx);

        std::thread::spawn(move || {
            let res =
                render_vehicle_preview_multi(&grp_path, &models, 480, 290, yaw_deg, pitch_deg)
                    .map_err(|e| format!("{e:#}"));
            let _ = tx.send((model, yaw_deg, res));
            ctx_clone.request_repaint();
        });
    }

    fn start_extract(
        &mut self,
        entry: &VehicleCatalogEntry,
        action: ExplorerLoadAction,
        ctx: &egui::Context,
    ) {
        let Some(game_dir) = self.selected_wt_dir.clone() else {
            self.extract_status = Some("No War Thunder folder selected.".into());
            return;
        };
        let out_path = self.cache_dir.join(format!("{}.wtveh", entry.model_name));
        if entry.cached_wtveh.is_some()
            && out_path.is_file()
            && action != ExplorerLoadAction::CacheOnly
        {
            // Instant load when already cached on disk
            let model_name = entry.model_name.clone();
            let (tx, rx) = mpsc::channel();
            let ctx_clone = ctx.clone();
            let _ = tx.send(Ok((model_name.clone(), out_path, action)));
            self.extract_rx = Some((model_name, action, rx));
            ctx_clone.request_repaint();
            return;
        }

        let model_name = entry.model_name.clone();
        let models = if entry.component_models.is_empty() {
            vec![entry.model_name.clone()]
        } else {
            entry.component_models.clone()
        };
        let grp_path = entry.grp_path.clone();
        let display = entry.display_name.clone();
        self.extract_status = Some(if models.len() > 1 {
            format!("Extracting `{display}` ({} parts)...", models.len())
        } else {
            format!("Extracting `{display}` ({model_name})...")
        });
        let (tx, rx) = mpsc::channel();
        let ctx_clone = ctx.clone();
        self.extract_rx = Some((model_name.clone(), action, rx));

        std::thread::spawn(move || {
            let res = pack_vehicle_models_from_wt(
                &game_dir,
                &grp_path,
                &model_name,
                &models,
                0,
                &out_path,
            )
            .map(|_| (model_name, out_path, action))
            .map_err(|e| format!("{e:#}"));
            let _ = tx.send(res);
            ctx_clone.request_repaint();
        });
    }

    fn poll_channels(&mut self, ctx: &egui::Context) -> Option<ExplorerOutcome> {
        if let Some(rx) = &self.scan_rx
            && let Ok(res) = rx.try_recv()
        {
            self.scan_rx = None;
            match res {
                Ok((chosen, dirs, catalog)) => {
                    self.selected_wt_dir = chosen;
                    self.detected_dirs = dirs;
                    let total = catalog.len();
                    self.catalog = catalog;
                    if self.selected_model.is_none()
                        && let Some(first) = self
                            .catalog
                            .iter()
                            .find(|e| e.model_name.eq_ignore_ascii_case("pzkpfw_VIII_maus"))
                            .or_else(|| self.catalog.first())
                    {
                        self.selected_model = Some(first.model_name.clone());
                    }
                    self.extract_status = if total > 0 {
                        Some(format!(
                            "Indexed {total} vehicles from War Thunder install."
                        ))
                    } else if self.selected_wt_dir.is_none() {
                        Some(
                            "War Thunder install not auto-detected — click Browse WT Folder."
                                .into(),
                        )
                    } else {
                        Some("No vehicle `.grp` models found in selected folder.".into())
                    };
                }
                Err(err) => {
                    self.scan_error = Some(err);
                }
            }
        }

        if let Some(rx) = &self.preview_rx
            && let Ok((model, yaw, res)) = rx.try_recv()
        {
            self.preview_rx = None;
            if self.preview_pending_key.as_ref() == Some(&(model.clone(), yaw)) {
                self.preview_pending_key = None;
            }
            if self.selected_model.as_deref() == Some(model.as_str()) {
                match res {
                    Ok(preview) => {
                        let w = preview.image.width as usize;
                        let h = preview.image.height as usize;
                        let pixels = preview
                            .image
                            .data
                            .as_chunks::<4>()
                            .0
                            .iter()
                            .map(|p| egui::Color32::from_rgb(p[0], p[1], p[2]))
                            .collect();
                        let img = egui::ColorImage {
                            size: [w, h],
                            source_size: egui::Vec2::new(w as f32, h as f32),
                            pixels,
                        };
                        let handle = ctx.load_texture(
                            "wt_explorer_preview_tex",
                            img,
                            egui::TextureOptions::LINEAR,
                        );
                        self.preview_tex = Some((
                            model,
                            yaw,
                            handle,
                            PreviewMeta {
                                lod_count: preview.lod_count,
                                triangle_count: preview.triangle_count,
                                node_count: preview.node_count,
                            },
                        ));
                        self.preview_error = None;
                    }
                    Err(e) => {
                        self.preview_error = Some(e);
                    }
                }
            }
        }

        if let Some((_, _, rx)) = &self.extract_rx
            && let Ok(res) = rx.try_recv()
        {
            self.extract_rx = None;
            match res {
                Ok((model_name, wtveh_path, action)) => {
                    if let Some(entry) =
                        self.catalog.iter_mut().find(|e| e.model_name == model_name)
                    {
                        entry.cached_wtveh = Some(wtveh_path.clone());
                    }
                    match action {
                        ExplorerLoadAction::NewSkinProject => {
                            self.open = false;
                            return Some(ExplorerOutcome::LoadNewProject {
                                model_name,
                                wtveh_path,
                            });
                        }
                        ExplorerLoadAction::AttachToCurrentSkin => {
                            self.open = false;
                            return Some(ExplorerOutcome::AttachToCurrent {
                                model_name,
                                wtveh_path,
                            });
                        }
                        ExplorerLoadAction::CacheOnly => {
                            let msg =
                                format!("Cached `{model_name}.wtveh` -> {}", wtveh_path.display());
                            self.extract_status = Some(msg.clone());
                            return Some(ExplorerOutcome::Status(msg));
                        }
                    }
                }
                Err(e) => {
                    let msg = format!("Extraction failed: {e}");
                    self.extract_status = Some(msg.clone());
                    return Some(ExplorerOutcome::Status(msg));
                }
            }
        }

        None
    }

    pub fn show(&mut self, ctx: &egui::Context) -> Option<ExplorerOutcome> {
        let outcome = self.poll_channels(ctx);
        if outcome.is_some() {
            return outcome;
        }
        if !self.open {
            return None;
        }
        if !self.has_started_initial_scan && self.scan_rx.is_none() {
            self.start_scan(None, ctx);
        }

        let mut close_clicked = false;
        let mut keep_open = true;
        if !self.just_opened && ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            close_clicked = true;
        }

        // Dim backdrop behind modal explorer (strictly below the Foreground window)
        let screen = ctx.content_rect();
        egui::Area::new(egui::Id::unique("wt_explorer_backdrop"))
            .order(egui::Order::Middle)
            .fixed_pos(screen.min)
            .show(ctx, |ui| {
                let backdrop_resp = ui.allocate_rect(screen, egui::Sense::click());
                if !self.just_opened && backdrop_resp.clicked() {
                    close_clicked = true;
                }
                ui.painter().rect_filled(
                    screen,
                    0.0,
                    egui::Color32::from_rgba_unmultiplied(6, 8, 12, 185),
                );
            });

        let win_w = (screen.width() * 0.88).clamp(820.0, 1140.0);
        let win_h = (screen.height() * 0.86).clamp(540.0, 740.0);
        let inner_w = win_w - 28.0;
        let mut browse_clicked = false;
        let mut rescan_clicked = false;
        let mut trigger_extract: Option<(VehicleCatalogEntry, ExplorerLoadAction)> = None;
        let mut preview_to_request: Option<(VehicleCatalogEntry, f32, f32)> = None;

        egui::Window::new("War Thunder Model Explorer")
            .id(egui::Id::unique("wt_model_explorer_win"))
            .order(egui::Order::Foreground)
            .open(&mut keep_open)
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
            .fixed_size(egui::vec2(win_w, win_h))
            .max_size(egui::vec2(win_w, win_h))
            .frame(
                egui::Frame::window(&ctx.global_style())
                    .fill(theme::colors::PANEL_BG)
                    .stroke(egui::Stroke::new(1.0, theme::colors::CARD_BORDER))
                    .corner_radius(egui::CornerRadius::same(10))
                    .inner_margin(egui::Margin::same(14)),
            )
            .show(ctx, |ui| {
                ui.vertical(|ui| {
                    ui.set_width(inner_w);
                    ui.set_max_width(inner_w);

                    // Header: WT install path (truncated) & action buttons
                    let btn_area_w = 310.0;
                    ui.horizontal(|ui| {
                        ui.set_width(inner_w);
                        ui.allocate_ui_with_layout(
                            egui::vec2((inner_w - btn_area_w - 8.0).max(200.0), 24.0),
                            egui::Layout::left_to_right(egui::Align::Center),
                            |ui| {
                                if self.selected_wt_dir.is_some() {
                                    theme::badge_pill(ui, "WT FOUND", theme::colors::SUCCESS);
                                } else if self.scan_rx.is_some() {
                                    theme::badge_pill(ui, "SCANNING", theme::colors::WARNING);
                                } else {
                                    theme::badge_pill(ui, "NOT FOUND", theme::colors::WARNING);
                                }
                                let path_txt = self
                                    .selected_wt_dir
                                    .as_ref()
                                    .map(|p| p.display().to_string())
                                    .unwrap_or_else(|| {
                                        "Select your War Thunder folder to browse models".into()
                                    });
                                ui.add(
                                    egui::Label::new(
                                        egui::RichText::new(path_txt)
                                            .size(11.5)
                                            .color(theme::colors::TEXT_SECONDARY),
                                    )
                                    .truncate(),
                                );
                            },
                        );
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui
                                .button("Back to Editor")
                                .on_hover_text("Return to your current project (Esc)")
                                .clicked()
                            {
                                close_clicked = true;
                            }
                            if ui
                                .add_enabled(self.scan_rx.is_none(), egui::Button::new("Rescan"))
                                .clicked()
                            {
                                rescan_clicked = true;
                            }
                            if ui.button("Browse WT Folder...").clicked() {
                                browse_clicked = true;
                            }
                        });
                    });

                    if self.detected_dirs.len() > 1 {
                        ui.horizontal_wrapped(|ui| {
                            ui.label(
                                egui::RichText::new("Detected installs:")
                                    .size(11.0)
                                    .color(theme::colors::TEXT_MUTED),
                            );
                            for dir in &self.detected_dirs.clone() {
                                let active = self.selected_wt_dir.as_ref() == Some(dir);
                                let label = dir
                                    .file_name()
                                    .and_then(|s| s.to_str())
                                    .unwrap_or("War Thunder");
                                if theme::pill_toggle(ui, active, label).clicked() && !active {
                                    self.start_scan(Some(dir.clone()), ctx);
                                }
                            }
                        });
                    }

                    ui.add_space(6.0);
                    ui.separator();
                    ui.add_space(4.0);

                    // Count vehicles per country
                    let mut country_counts = [0usize; VehicleCountry::ALL.len()];
                    for entry in &self.catalog {
                        if let Some(i) = VehicleCountry::ALL.iter().position(|&c| c == entry.country)
                        {
                            country_counts[i] += 1;
                        }
                    }

                    // Country filter chips
                    ui.horizontal_wrapped(|ui| {
                        ui.set_max_width(inner_w);
                        ui.spacing_mut().item_spacing = egui::vec2(4.0, 4.0);
                        let all_label = format!("All ({})", self.catalog.len());
                        if theme::pill_toggle(ui, self.country_filter.is_none(), &all_label)
                            .clicked()
                        {
                            self.country_filter = None;
                        }
                        for (i, country) in VehicleCountry::ALL.iter().copied().enumerate() {
                            let count = country_counts[i];
                            if count == 0 && self.country_filter != Some(country) {
                                continue;
                            }
                            let sel = self.country_filter == Some(country);
                            let lbl =
                                format!("{} {} ({count})", country.short_code(), country.label());
                            if theme::pill_toggle(ui, sel, &lbl).clicked() {
                                self.country_filter = if sel { None } else { Some(country) };
                            }
                        }
                    });

                    ui.add_space(4.0);

                    // Category filter + Search bar + Cached Only
                    ui.horizontal_wrapped(|ui| {
                        ui.set_max_width(inner_w);
                        if theme::pill_toggle(ui, self.category_filter.is_none(), "All Types")
                            .clicked()
                        {
                            self.category_filter = None;
                        }
                        for cat in [
                            VehicleCategory::Ground,
                            VehicleCategory::Aircraft,
                            VehicleCategory::Helicopter,
                            VehicleCategory::Naval,
                        ] {
                            let sel = self.category_filter == Some(cat);
                            if theme::pill_toggle(ui, sel, cat.label()).clicked() {
                                self.category_filter = if sel { None } else { Some(cat) };
                            }
                        }
                        ui.separator();
                        ui.add(
                            egui::TextEdit::singleline(&mut self.search_query)
                                .hint_text("Search name or ID (Maus, JA37, MiG-25...)")
                                .desired_width(220.0),
                        );
                        ui.checkbox(&mut self.cached_only, "Cached Only");
                    });

                    ui.add_space(6.0);

                    if let Some(ref err) = self.scan_error {
                        ui.label(
                            egui::RichText::new(format!("Scan error: {err}"))
                                .color(theme::colors::WARNING),
                        );
                    }

                    // Filter catalog rows
                    let q = self.search_query.trim().to_ascii_lowercase();
                    let filtered: Vec<usize> = self
                        .catalog
                        .iter()
                        .enumerate()
                        .filter(|(_, e)| {
                            if let Some(cf) = self.country_filter
                                && e.country != cf
                            {
                                return false;
                            }
                            if let Some(cat) = self.category_filter
                                && e.category != cat
                            {
                                return false;
                            }
                            if self.cached_only && e.cached_wtveh.is_none() {
                                return false;
                            }
                            if !q.is_empty()
                                && !e.display_name.to_ascii_lowercase().contains(&q)
                                && !e.model_name.to_ascii_lowercase().contains(&q)
                                && !e
                                    .component_models
                                    .iter()
                                    .any(|m| m.to_ascii_lowercase().contains(&q))
                            {
                                return false;
                            }
                            true
                        })
                        .map(|(i, _)| i)
                        .collect();

                    // Split pane: Left list, Right preview + actions (explicit top_down inside each!)
                    let gap = 10.0;
                    let left_w = ((inner_w - gap) * 0.44).floor();
                    let right_w = (inner_w - gap - left_w).floor();
                    let content_h = (ui.available_height() - 28.0).clamp(280.0, win_h - 190.0);

                    ui.horizontal_top(|ui| {
                        ui.spacing_mut().item_spacing.x = gap;

                        // Left: virtualized vehicle list (forced vertical layout)
                        ui.allocate_ui_with_layout(
                            egui::vec2(left_w, content_h),
                            egui::Layout::top_down(egui::Align::Min),
                            |ui| {
                                egui::Frame::new()
                                    .fill(theme::colors::WIDGET_BG)
                                    .stroke(egui::Stroke::new(1.0, theme::colors::CARD_BORDER))
                                    .corner_radius(egui::CornerRadius::same(8))
                                    .inner_margin(egui::Margin::same(6))
                                    .show(ui, |ui| {
                                        let list_inner_w = (left_w - 14.0).max(200.0);
                                        let list_inner_h = (content_h - 14.0).max(160.0);
                                        ui.vertical(|ui| {
                                            ui.set_min_size(egui::vec2(list_inner_w, list_inner_h));
                                            ui.set_max_size(egui::vec2(list_inner_w, list_inner_h));
                                            if self.scan_rx.is_some() {
                                                ui.centered_and_justified(|ui| {
                                                    ui.horizontal(|ui| {
                                                        ui.spinner();
                                                        ui.label("Scanning War Thunder `.grp` archives...");
                                                    });
                                                });
                                            } else if filtered.is_empty() {
                                                ui.centered_and_justified(|ui| {
                                                    ui.label(
                                                        egui::RichText::new("No matching vehicles")
                                                            .color(theme::colors::TEXT_MUTED),
                                                    );
                                                });
                                            } else {
                                                let row_h = 38.0;
                                                let row_w = (list_inner_w - 14.0).max(160.0);
                                                egui::ScrollArea::vertical()
                                                    .id_salt("wt_explorer_list_scroll")
                                                    .max_height(list_inner_h)
                                                    .auto_shrink([false, false])
                                                    .show_rows(
                                                        ui,
                                                        row_h,
                                                        filtered.len(),
                                                        |ui, range| {
                                                            for pos in range {
                                                                let entry =
                                                                    &self.catalog[filtered[pos]];
                                                                let selected =
                                                                    self.selected_model.as_deref()
                                                                        == Some(
                                                                            entry
                                                                                .model_name
                                                                                .as_str(),
                                                                        );
                                                                let fill = if selected {
                                                                    theme::colors::ACCENT_FILL
                                                                } else {
                                                                    egui::Color32::TRANSPARENT
                                                                };
                                                                let stroke = if selected {
                                                                    egui::Stroke::new(
                                                                        1.0,
                                                                        theme::colors::ACCENT,
                                                                    )
                                                                } else {
                                                                    egui::Stroke::NONE
                                                                };
                                                                let (rect, resp) = ui
                                                                    .allocate_exact_size(
                                                                        egui::vec2(
                                                                            row_w,
                                                                            row_h - 3.0,
                                                                        ),
                                                                        egui::Sense::click(),
                                                                    );
                                                                ui.painter().rect(
                                                                    rect,
                                                                    egui::CornerRadius::same(5),
                                                                    fill,
                                                                    stroke,
                                                                    egui::StrokeKind::Inside,
                                                                );
                                                                let [cr, cg, cb] =
                                                                    entry.country.accent_rgb();
                                                                let chip_rect =
                                                                    egui::Rect::from_min_size(
                                                                        rect.left_top()
                                                                            + egui::vec2(6.0, 8.0),
                                                                        egui::vec2(26.0, 18.0),
                                                                    );
                                                                ui.painter().rect_filled(
                                                                    chip_rect,
                                                                    egui::CornerRadius::same(4),
                                                                    egui::Color32::from_rgba_unmultiplied(
                                                                        cr, cg, cb, 55,
                                                                    ),
                                                                );
                                                                ui.painter().text(
                                                                    chip_rect.center(),
                                                                    egui::Align2::CENTER_CENTER,
                                                                    entry.country.short_code(),
                                                                    egui::FontId::proportional(10.0),
                                                                    egui::Color32::from_rgb(
                                                                        cr, cg, cb,
                                                                    ),
                                                                );
                                                                let part_count =
                                                                    entry.component_models.len();
                                                                let has_parts_badge =
                                                                    part_count > 1;
                                                                let has_cached_badge =
                                                                    entry.cached_wtveh.is_some();
                                                                let mut badge_right =
                                                                    rect.right() - 6.0;
                                                                if has_cached_badge {
                                                                    badge_right -= 52.0;
                                                                }
                                                                if has_parts_badge {
                                                                    badge_right -= 56.0;
                                                                }
                                                                let text_right = badge_right - 4.0;
                                                                let text_clip =
                                                                    egui::Rect::from_min_max(
                                                                        egui::pos2(
                                                                            chip_rect.right() + 6.0,
                                                                            rect.top(),
                                                                        ),
                                                                        egui::pos2(
                                                                            text_right.max(
                                                                                chip_rect.right()
                                                                                    + 40.0,
                                                                            ),
                                                                            rect.bottom(),
                                                                        ),
                                                                    );
                                                                let tp = ui
                                                                    .painter()
                                                                    .with_clip_rect(text_clip);
                                                                tp.text(
                                                                    egui::pos2(
                                                                        chip_rect.right() + 8.0,
                                                                        rect.top() + 11.0,
                                                                    ),
                                                                    egui::Align2::LEFT_CENTER,
                                                                    &entry.display_name,
                                                                    egui::FontId::proportional(12.0),
                                                                    if selected {
                                                                        theme::colors::ACCENT_TEXT
                                                                    } else {
                                                                        theme::colors::TEXT_PRIMARY
                                                                    },
                                                                );
                                                                let subtitle = if has_parts_badge {
                                                                    format!(
                                                                        "{} · {} · {} parts",
                                                                        entry.model_name,
                                                                        entry.category.label(),
                                                                        part_count
                                                                    )
                                                                } else {
                                                                    format!(
                                                                        "{} · {}",
                                                                        entry.model_name,
                                                                        entry.category.label()
                                                                    )
                                                                };
                                                                tp.text(
                                                                    egui::pos2(
                                                                        chip_rect.right() + 8.0,
                                                                        rect.top() + 25.0,
                                                                    ),
                                                                    egui::Align2::LEFT_CENTER,
                                                                    subtitle,
                                                                    egui::FontId::monospace(9.5),
                                                                    theme::colors::TEXT_MUTED,
                                                                );
                                                                let mut cur_badge_right =
                                                                    rect.right() - 6.0;
                                                                if has_cached_badge {
                                                                    let badge_r =
                                                                        egui::Rect::from_min_size(
                                                                            egui::pos2(
                                                                                cur_badge_right
                                                                                    - 48.0,
                                                                                rect.top() + 9.0,
                                                                            ),
                                                                            egui::vec2(48.0, 17.0),
                                                                        );
                                                                    cur_badge_right -= 52.0;
                                                                    ui.painter().rect_filled(
                                                                        badge_r,
                                                                        egui::CornerRadius::same(4),
                                                                        egui::Color32::from_rgba_unmultiplied(
                                                                            52, 211, 153, 45,
                                                                        ),
                                                                    );
                                                                    ui.painter().text(
                                                                        badge_r.center(),
                                                                        egui::Align2::CENTER_CENTER,
                                                                        "CACHED",
                                                                        egui::FontId::proportional(
                                                                            9.0,
                                                                        ),
                                                                        theme::colors::SUCCESS,
                                                                    );
                                                                }
                                                                if has_parts_badge {
                                                                    let badge_r =
                                                                        egui::Rect::from_min_size(
                                                                            egui::pos2(
                                                                                cur_badge_right
                                                                                    - 52.0,
                                                                                rect.top() + 9.0,
                                                                            ),
                                                                            egui::vec2(52.0, 17.0),
                                                                        );
                                                                    ui.painter().rect_filled(
                                                                        badge_r,
                                                                        egui::CornerRadius::same(4),
                                                                        egui::Color32::from_rgba_unmultiplied(
                                                                            96, 165, 250, 45,
                                                                        ),
                                                                    );
                                                                    ui.painter().text(
                                                                        badge_r.center(),
                                                                        egui::Align2::CENTER_CENTER,
                                                                        format!(
                                                                            "{part_count} PARTS"
                                                                        ),
                                                                        egui::FontId::proportional(
                                                                            9.0,
                                                                        ),
                                                                        theme::colors::ACCENT_TEXT,
                                                                    );
                                                                }
                                                                if resp.clicked() {
                                                                    self.selected_model = Some(
                                                                        entry.model_name.clone(),
                                                                    );
                                                                }
                                                            }
                                                        },
                                                    );
                                            }
                                        });
                                    });
                            },
                        );

                        // Right: 3D preview & extraction actions (forced vertical layout)
                        ui.allocate_ui_with_layout(
                            egui::vec2(right_w, content_h),
                            egui::Layout::top_down(egui::Align::Min),
                            |ui| {
                                egui::Frame::new()
                                    .fill(theme::colors::WIDGET_BG)
                                    .stroke(egui::Stroke::new(1.0, theme::colors::CARD_BORDER))
                                    .corner_radius(egui::CornerRadius::same(8))
                                    .inner_margin(egui::Margin::same(12))
                                    .show(ui, |ui| {
                                        let preview_inner_w = (right_w - 26.0).max(240.0);
                                        let preview_inner_h = (content_h - 26.0).max(160.0);
                                        ui.vertical(|ui| {
                                            ui.set_min_size(egui::vec2(
                                                preview_inner_w,
                                                preview_inner_h,
                                            ));
                                            ui.set_max_size(egui::vec2(
                                                preview_inner_w,
                                                preview_inner_h,
                                            ));
                                            let selected_entry = self
                                                .selected_model
                                                .as_deref()
                                                .and_then(|m| {
                                                    self.catalog.iter().find(|e| e.model_name == m)
                                                })
                                                .cloned();

                                            if let Some(entry) = selected_entry {
                                                let key = (
                                                    entry.model_name.clone(),
                                                    self.preview_yaw_deg,
                                                );
                                                let tex_ready = self.preview_tex.as_ref().is_some_and(
                                                    |(m, y, _, _)| {
                                                        m == &key.0 && (*y - key.1).abs() < 0.1
                                                    },
                                                );
                                                if !tex_ready
                                                    && self.preview_pending_key.as_ref()
                                                        != Some(&key)
                                                    && self.preview_rx.is_none()
                                                {
                                                    preview_to_request = Some((
                                                        entry.clone(),
                                                        self.preview_yaw_deg,
                                                        self.preview_pitch_deg,
                                                    ));
                                                }

                                                ui.horizontal(|ui| {
                                                    let [cr, cg, cb] = entry.country.accent_rgb();
                                                    theme::badge_pill(
                                                        ui,
                                                        entry.country.label(),
                                                        egui::Color32::from_rgb(cr, cg, cb),
                                                    );
                                                    theme::badge_pill(
                                                        ui,
                                                        entry.category.label(),
                                                        theme::colors::ACCENT,
                                                    );
                                                    if let Some(r) = entry.rank {
                                                        theme::badge_pill(
                                                            ui,
                                                            &format!("Rank {r}"),
                                                            theme::colors::WARNING,
                                                        );
                                                    }
                                                    if entry.component_models.len() > 1 {
                                                        theme::badge_pill(
                                                            ui,
                                                            &format!(
                                                                "{} Parts",
                                                                entry.component_models.len()
                                                            ),
                                                            theme::colors::SUCCESS,
                                                        );
                                                    }
                                                });
                                                ui.add_space(4.0);
                                                ui.add(
                                                    egui::Label::new(
                                                        egui::RichText::new(&entry.display_name)
                                                            .size(18.0)
                                                            .strong()
                                                            .color(theme::colors::TEXT_PRIMARY),
                                                    )
                                                    .truncate(),
                                                );
                                                ui.add(
                                                    egui::Label::new(
                                                        egui::RichText::new(&entry.model_name)
                                                            .size(11.0)
                                                            .monospace()
                                                            .color(theme::colors::TEXT_MUTED),
                                                    )
                                                    .truncate(),
                                                );
                                                ui.add_space(8.0);

                                                // 3D Shaded Preview frame
                                                let prev_w = preview_inner_w;
                                                let prev_h = (prev_w * 0.52).clamp(170.0, 265.0);
                                                let (prev_rect, _) = ui.allocate_exact_size(
                                                    egui::vec2(prev_w, prev_h),
                                                    egui::Sense::hover(),
                                                );
                                                ui.painter().rect(
                                                    prev_rect,
                                                    egui::CornerRadius::same(8),
                                                    theme::colors::CANVAS_BG,
                                                    egui::Stroke::new(
                                                        1.0,
                                                        theme::colors::CARD_BORDER,
                                                    ),
                                                    egui::StrokeKind::Inside,
                                                );
                                                if let Some((_, _, handle, _)) =
                                                    self.preview_tex.as_ref().filter(
                                                        |(m, _, _, _)| m == &entry.model_name,
                                                    )
                                                {
                                                    ui.painter().image(
                                                        handle.id(),
                                                        prev_rect.shrink(1.0),
                                                        egui::Rect::from_min_max(
                                                            egui::pos2(0.0, 0.0),
                                                            egui::pos2(1.0, 1.0),
                                                        ),
                                                        egui::Color32::WHITE,
                                                    );
                                                } else if let Some(ref pe) = self.preview_error {
                                                    ui.painter().text(
                                                        prev_rect.center(),
                                                        egui::Align2::CENTER_CENTER,
                                                        format!("Preview unavailable:\n{pe}"),
                                                        egui::FontId::proportional(11.0),
                                                        theme::colors::TEXT_MUTED,
                                                    );
                                                } else {
                                                    ui.painter().text(
                                                        prev_rect.center(),
                                                        egui::Align2::CENTER_CENTER,
                                                        "Rendering 3D preview...",
                                                        egui::FontId::proportional(12.0),
                                                        theme::colors::TEXT_SECONDARY,
                                                    );
                                                }

                                                ui.add_space(6.0);
                                                ui.horizontal(|ui| {
                                                    for (lbl, yaw, pitch) in [
                                                        ("Front 3/4", 38.0, 20.0),
                                                        ("Side", 90.0, 12.0),
                                                        ("Rear 3/4", 142.0, 20.0),
                                                        ("Top", 90.0, 78.0),
                                                    ] {
                                                        let sel = (self.preview_yaw_deg - yaw)
                                                            .abs()
                                                            < 1.0
                                                            && (self.preview_pitch_deg - pitch)
                                                                .abs()
                                                                < 1.0;
                                                        if theme::pill_toggle(ui, sel, lbl)
                                                            .clicked()
                                                        {
                                                            self.preview_yaw_deg = yaw;
                                                            self.preview_pitch_deg = pitch;
                                                            preview_to_request = Some((
                                                                entry.clone(),
                                                                yaw,
                                                                pitch,
                                                            ));
                                                        }
                                                    }
                                                });

                                                ui.add_space(8.0);
                                                if let Some((_, _, _, meta)) =
                                                    self.preview_tex.as_ref().filter(
                                                        |(m, _, _, _)| m == &entry.model_name,
                                                    )
                                                {
                                                    ui.label(
                                                        egui::RichText::new(format!(
                                                            "{} tris (preview)  ·  {} LODs  ·  {} skeleton nodes",
                                                            meta.triangle_count,
                                                            meta.lod_count,
                                                            meta.node_count
                                                        ))
                                                        .size(11.0)
                                                        .color(theme::colors::TEXT_SECONDARY),
                                                    );
                                                }
                                                ui.add(
                                                    egui::Label::new(
                                                        egui::RichText::new(format!(
                                                            "Pack: {}",
                                                            entry
                                                                .grp_path
                                                                .file_name()
                                                                .and_then(|s| s.to_str())
                                                                .unwrap_or("")
                                                        ))
                                                        .size(10.5)
                                                        .monospace()
                                                        .color(theme::colors::TEXT_MUTED),
                                                    )
                                                    .truncate(),
                                                );
                                                if entry.component_models.len() > 1 {
                                                    ui.add(
                                                        egui::Label::new(
                                                            egui::RichText::new(format!(
                                                                "Parts: {}",
                                                                entry.component_models.join(" + ")
                                                            ))
                                                            .size(10.5)
                                                            .monospace()
                                                            .color(theme::colors::ACCENT_TEXT),
                                                        )
                                                        .truncate(),
                                                    );
                                                }

                                                ui.add_space(12.0);
                                                let busy = self.extract_rx.is_some();
                                                let btn_w =
                                                    ((preview_inner_w - 12.0) / 3.0).floor();
                                                ui.horizontal(|ui| {
                                                    ui.spacing_mut().item_spacing.x = 6.0;
                                                    if ui
                                                        .add_enabled(
                                                            !busy,
                                                            egui::Button::new(
                                                                egui::RichText::new("New Skin")
                                                                    .strong()
                                                                    .color(egui::Color32::WHITE),
                                                            )
                                                            .min_size(egui::vec2(btn_w, 32.0))
                                                            .fill(theme::colors::ACCENT)
                                                            .corner_radius(
                                                                egui::CornerRadius::same(6),
                                                            ),
                                                        )
                                                        .clicked()
                                                    {
                                                        trigger_extract = Some((
                                                            entry.clone(),
                                                            ExplorerLoadAction::NewSkinProject,
                                                        ));
                                                    }
                                                    if ui
                                                        .add_enabled(
                                                            !busy,
                                                            egui::Button::new("Attach to Skin")
                                                                .min_size(egui::vec2(btn_w, 32.0))
                                                                .corner_radius(
                                                                    egui::CornerRadius::same(6),
                                                                ),
                                                        )
                                                        .clicked()
                                                    {
                                                        trigger_extract = Some((
                                                            entry.clone(),
                                                            ExplorerLoadAction::AttachToCurrentSkin,
                                                        ));
                                                    }
                                                    if ui
                                                        .add_enabled(
                                                            !busy,
                                                            egui::Button::new(
                                                                if entry.cached_wtveh.is_some() {
                                                                    "Re-cache"
                                                                } else {
                                                                    "Cache .wtveh"
                                                                },
                                                            )
                                                            .min_size(egui::vec2(btn_w, 32.0))
                                                            .corner_radius(
                                                                egui::CornerRadius::same(6),
                                                            ),
                                                        )
                                                        .clicked()
                                                    {
                                                        trigger_extract = Some((
                                                            entry.clone(),
                                                            ExplorerLoadAction::CacheOnly,
                                                        ));
                                                    }
                                                });
                                                if busy {
                                                    ui.add_space(6.0);
                                                    ui.horizontal(|ui| {
                                                        ui.spinner();
                                                        ui.label(
                                                            egui::RichText::new(
                                                                self.extract_status
                                                                    .as_deref()
                                                                    .unwrap_or(
                                                                        "Extracting `.wtveh`...",
                                                                    ),
                                                            )
                                                            .size(11.5)
                                                            .color(theme::colors::WARNING),
                                                        );
                                                    });
                                                }
                                            } else {
                                                ui.centered_and_justified(|ui| {
                                                    ui.label(
                                                        egui::RichText::new(
                                                            "Select a vehicle from the list to preview & extract.",
                                                        )
                                                        .color(theme::colors::TEXT_MUTED),
                                                    );
                                                });
                                            }
                                        });
                                    });
                            },
                        );
                    });

                    // Footer status (truncated)
                    ui.add_space(4.0);
                    ui.horizontal(|ui| {
                        ui.set_max_width(inner_w);
                        let left_footer_w = if self.extract_status.is_some()
                            && self.extract_rx.is_none()
                        {
                            (inner_w * 0.58).floor()
                        } else {
                            inner_w
                        };
                        ui.allocate_ui_with_layout(
                            egui::vec2(left_footer_w, 18.0),
                            egui::Layout::left_to_right(egui::Align::Center),
                            |ui| {
                                ui.add(
                                    egui::Label::new(
                                        egui::RichText::new(format!(
                                            "Showing {} of {} vehicles  ·  Cache: {}",
                                            filtered.len(),
                                            self.catalog.len(),
                                            self.cache_dir.display()
                                        ))
                                        .size(10.5)
                                        .color(theme::colors::TEXT_MUTED),
                                    )
                                    .truncate(),
                                );
                            },
                        );
                        if let Some(ref st) = self.extract_status
                            && self.extract_rx.is_none()
                        {
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    ui.add(
                                        egui::Label::new(
                                            egui::RichText::new(st)
                                                .size(10.5)
                                                .color(theme::colors::TEXT_SECONDARY),
                                        )
                                        .truncate(),
                                    );
                                },
                            );
                        }
                    });
                });
            });

        if close_clicked || !keep_open {
            self.open = false;
        }
        self.just_opened = false;
        if rescan_clicked {
            self.start_scan(self.selected_wt_dir.clone(), ctx);
        }
        if browse_clicked
            && let Some(dir) = rfd::FileDialog::new()
                .set_title("Select War Thunder Installation Folder")
                .pick_folder()
        {
            self.start_scan(Some(dir), ctx);
        }
        if let Some((entry, yaw, pitch)) = preview_to_request {
            self.request_preview(&entry, yaw, pitch, ctx);
        }
        if let Some((entry, action)) = trigger_extract {
            self.start_extract(&entry, action, ctx);
        }

        None
    }
}
