//! WT-SkinCraft — Cross-platform (macOS Metal & Windows DX12/Vulkan) 3D War Thunder Skin Studio.
//!
//! Wraps `storytold/texturecraft` (`texturecraft-geom`), `storytold/craft-libs` (`craft`),
//! and `patodois/wt-unpack` (via `wt-model-bridge`) without forking.

use std::path::{Path, PathBuf};
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

use eframe::egui;
use glam::Vec2;
use image::{ImageFormat, RgbaImage};
use texturecraft_geom::OrbitCamera;
use wt_blk::{MappingKind, SkinVehicleKind, TextureMapping};
use wt_dds::{ExportFormat, ExportOptions, RgbaTexture, read_texture};
use wt_project::{
    BrushSettings, CamoPreset, SkinLayer, SkinLayerKind, SkinProject, VariantTarget, WeatheringKind,
};
use wt_viewport::{ViewMode, ViewportRenderer, ViewportSyncState};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ActiveTool {
    Orbit,
    Brush,
    DecalStamp,
}

struct PendingDecal {
    name: String,
    image: RgbaTexture,
}

struct DemoCaptureState {
    out_dir: PathBuf,
    step: usize,
    frames_in_step: u32,
    pending_writes: Arc<AtomicUsize>,
    in_flight: bool,
}

struct WtSkinCraftApp {
    project: SkinProject,
    camera: OrbitCamera,
    viewport_sync: ViewportSyncState,
    view_mode: ViewMode,
    light_yaw_rad: f32,
    exposure: f32,
    show_2d_uv: bool,
    active_tool: ActiveTool,
    brush: BrushSettings,
    pending_decal: Option<PendingDecal>,
    /// Use true 3D frustum projection when clicking the 3D viewport with the Decal tool.
    decal_project_3d: bool,
    decal_mirror_x: bool,
    /// Project 3D decals across all bound vehicle parts (e.g. hull + turret + gun) in lockstep.
    decal_span_all_parts: bool,
    /// Last `UserSkins` folder exported to (enables one-click `Cmd/Ctrl+E` quick re-export).
    last_export_dir: Option<PathBuf>,
    /// Cached egui 2D preview texture for the active slot `(slot_idx, revision, view_mode, handle)`.
    uv_preview_cache: Option<(usize, u64, ViewMode, egui::TextureHandle)>,
    /// Text inputs for adding a new sibling `.blk` variant.
    new_variant_id: String,
    new_variant_old_prefix: String,
    new_variant_new_prefix: String,
    status_line: String,
    demo_capture: Option<DemoCaptureState>,
}

impl WtSkinCraftApp {
    fn new(cc: &eframe::CreationContext<'_>, capture_dir: Option<PathBuf>) -> Self {
        if let Some(render_state) = &cc.wgpu_render_state {
            ViewportRenderer::register(render_state);
        }

        // Apply a clean dark studio visual theme
        cc.egui_ctx.set_visuals(egui::Visuals::dark());

        // Auto-open demo showcase if `--capture-demo`, else sample skin if present
        let mut status_line =
            "Ready. Open a WT Live skin folder or attach a `.wtveh` 3D vehicle pack.".to_string();
        let (project, active_tool) = if capture_dir.is_some() {
            status_line =
                "Demo Studio Project — Procedural 3-Tone Camo + Squadron Emblem + Factory Panel Rivets"
                    .to_string();
            (build_copyright_safe_demo_project(), ActiveTool::Brush)
        } else {
            let jas = Path::new("samples/JAS39A&C_Koharu_BA");
            let leo = Path::new("samples/Leopard 2A4 HK416 GFL 4K DDS");
            let proj = if leo.is_dir() {
                match SkinProject::open_skin_folder(leo) {
                    Ok(p) => {
                        status_line = format!("Loaded sample tank skin: {}", p.title);
                        p
                    }
                    Err(e) => {
                        status_line = format!("Started with preview orb ({e})");
                        SkinProject::empty_preview()
                    }
                }
            } else if jas.is_dir() {
                match SkinProject::open_skin_folder(jas) {
                    Ok(p) => {
                        status_line = format!("Loaded sample aircraft skin: {}", p.title);
                        p
                    }
                    Err(e) => {
                        status_line = format!("Started with preview orb ({e})");
                        SkinProject::empty_preview()
                    }
                }
            } else {
                SkinProject::empty_preview()
            };
            (proj, ActiveTool::Orbit)
        };

        let mut camera = OrbitCamera::default();
        let (lo, hi) = project.mesh.bounds();
        camera.frame(lo, hi);
        if capture_dir.is_some() {
            // Frame the front face where UV (0.5, 0.48) sits on the material ball
            camera.set_angles(std::f32::consts::PI + 0.45, 0.28);
        }

        let demo_capture = capture_dir.map(|out_dir| DemoCaptureState {
            out_dir,
            step: 0,
            frames_in_step: 0,
            pending_writes: Arc::new(AtomicUsize::new(0)),
            in_flight: false,
        });

        Self {
            project,
            camera,
            viewport_sync: ViewportSyncState::default(),
            view_mode: ViewMode::FinalPbr,
            light_yaw_rad: 0.75,
            exposure: 1.05,
            show_2d_uv: true,
            active_tool,
            brush: BrushSettings::default(),
            pending_decal: None,
            decal_project_3d: true,
            decal_mirror_x: false,
            decal_span_all_parts: true,
            last_export_dir: None,
            uv_preview_cache: None,
            new_variant_id: String::new(),
            new_variant_old_prefix: String::new(),
            new_variant_new_prefix: String::new(),
            status_line,
            demo_capture,
        }
    }

    fn frame_camera(&mut self) {
        let (lo, hi) = self.project.mesh.bounds();
        self.camera.frame(lo, hi);
    }

    fn open_skin_dir(&mut self, dir: &Path) {
        let prev_pack = self.project.vehicle_pack.clone();
        let prev_label = self.project.mesh_label.clone();
        let prev_mesh = prev_label.is_some().then(|| self.project.mesh.clone());
        match SkinProject::open_skin_folder(dir) {
            Ok(mut proj) => {
                // Re-attach current 3D `.wtveh` or `.glb`/`.obj` model if user already loaded one
                if let Some(mesh) = prev_mesh {
                    proj.bvh = texturecraft_geom::Bvh::new(&mesh);
                    let mat_count = mesh.materials.len().max(1);
                    proj.material_to_slot = vec![Some(proj.active_slot); mat_count];
                    proj.mesh = mesh;
                    proj.vehicle_pack = prev_pack;
                    proj.mesh_label = prev_label;
                    proj.mesh_revision = proj.mesh_revision.wrapping_add(1);
                }
                self.status_line = format!(
                    "Opened `{}` ({:?}, {} slots, {} `.blk` variant(s))",
                    proj.title,
                    proj.vehicle_kind,
                    proj.slots.len(),
                    proj.variants.len()
                );
                self.project = proj;
                self.viewport_sync.invalidate_all();
                self.uv_preview_cache = None;
                self.frame_camera();
            }
            Err(e) => {
                self.status_line = format!("Error opening skin folder: {e:#}");
            }
        }
    }

    fn attach_wtveh(&mut self, path: &Path) {
        match self.project.attach_vehicle_pack(path) {
            Ok(()) => {
                self.viewport_sync.invalidate_all();
                self.uv_preview_cache = None;
                self.frame_camera();
                self.status_line = format!(
                    "Loaded 3D vehicle `{}` ({} tris, {} materials)",
                    self.project
                        .vehicle_pack
                        .as_ref()
                        .map(|p| p.manifest.model_name.as_str())
                        .unwrap_or("vehicle"),
                    self.project.mesh.triangle_count(),
                    self.project.mesh.materials.len()
                );
            }
            Err(e) => {
                self.status_line = format!("Error loading `.wtveh`: {e:#}");
            }
        }
    }

    fn import_external_mesh(&mut self, path: &Path) {
        match self.project.attach_external_mesh(path) {
            Ok(()) => {
                self.viewport_sync.invalidate_all();
                self.uv_preview_cache = None;
                self.frame_camera();
                self.status_line = format!(
                    "Imported 3D mesh `{}` ({} tris, {} materials)",
                    self.project.mesh_label.as_deref().unwrap_or("mesh"),
                    self.project.mesh.triangle_count(),
                    self.project.mesh.materials.len()
                );
            }
            Err(e) => {
                self.status_line = format!("Error importing 3D mesh: {e:#}");
            }
        }
    }

    fn quick_reexport(&mut self) {
        if let Some(dir) = self.last_export_dir.clone() {
            let opts = ExportOptions {
                format: ExportFormat::Tga32,
                generate_mipmaps: false,
                high_quality: false,
            };
            match self.project.export_to_userskins(&dir, opts) {
                Ok(files) => {
                    self.status_line = format!(
                        "Quick-synced {} TGA/BLK file(s) to {} — press Alt+F9 in War Thunder!",
                        files.len(),
                        dir.display()
                    );
                }
                Err(e) => self.status_line = format!("Quick sync failed: {e:#}"),
            }
        } else {
            self.export_skin(ExportFormat::Tga32, false);
        }
    }

    fn export_wt_live_zip(&mut self) {
        let Some(path) = rfd::FileDialog::new()
            .add_filter("WT Live Zip Bundle", &["zip"])
            .set_file_name(format!("{}.zip", self.project.title))
            .save_file()
        else {
            return;
        };
        let opts = ExportOptions {
            format: ExportFormat::DdsBc3,
            generate_mipmaps: true,
            high_quality: false,
        };
        match self.project.export_wt_live_zip(&path, opts) {
            Ok(count) => {
                self.status_line = format!(
                    "Published WT Live bundle ({count} DXT5/BLK files) -> {}",
                    path.display()
                );
            }
            Err(e) => {
                self.status_line = format!("WT Live ZIP export failed: {e:#}");
            }
        }
    }

    fn export_skin(&mut self, format: ExportFormat, generate_mipmaps: bool) {
        let Some(dir) = rfd::FileDialog::new()
            .set_title("Choose UserSkins Export Folder")
            .pick_folder()
        else {
            return;
        };
        self.last_export_dir = Some(dir.clone());
        let opts = ExportOptions {
            format,
            generate_mipmaps,
            high_quality: false,
        };
        match self.project.export_to_userskins(&dir, opts) {
            Ok(files) => {
                self.status_line = format!(
                    "Exported {} file(s) to {} (press Alt+F9 in War Thunder hangar to reload!)",
                    files.len(),
                    dir.display()
                );
            }
            Err(e) => {
                self.status_line = format!("Export failed: {e:#}");
            }
        }
    }

    fn ensure_2d_uv_texture(&mut self, ctx: &egui::Context) -> Option<(egui::TextureId, [u32; 2])> {
        let slot_idx = self.project.active_slot;
        let slot = self.project.slots.get(slot_idx)?;
        let needs_rebuild = match &self.uv_preview_cache {
            Some((idx, rev, mode, _)) => {
                *idx != slot_idx || *rev != slot.revision || *mode != self.view_mode
            }
            None => true,
        };

        if needs_rebuild {
            // Downsample 4K/8K textures to max 1024px for crisp, instant 2D UV panel display
            let max_dim = 1024u32;
            let scale = (slot.width.max(slot.height) as f32 / max_dim as f32).max(1.0);
            let pw = ((slot.width as f32 / scale).round() as usize).max(1);
            let ph = ((slot.height as f32 / scale).round() as usize).max(1);
            let sw = slot.width as usize;
            let sh = slot.height as usize;

            let mut pixels = Vec::with_capacity(pw * ph);
            for y in 0..ph {
                let sy = (y * sh / ph).min(sh - 1);
                for x in 0..pw {
                    let sx = (x * sw / pw).min(sw - 1);
                    let i = (sy * sw + sx) * 4;
                    let c = match self.view_mode {
                        ViewMode::FinalPbr | ViewMode::Albedo | ViewMode::UvChecker => {
                            let p = &slot.composited_albedo_rgba[i..i + 4];
                            egui::Color32::from_rgb(p[0], p[1], p[2])
                        }
                        ViewMode::CamoMask => {
                            let a = slot.composited_albedo_rgba[i + 3];
                            egui::Color32::from_rgb(a, a, a)
                        }
                        ViewMode::Roughness => {
                            let r = slot.composited_mr_rgba[i + 1];
                            egui::Color32::from_rgb(r, r, r)
                        }
                        ViewMode::Metallic => {
                            let m = slot.composited_mr_rgba[i + 2];
                            egui::Color32::from_rgb(m, m, m)
                        }
                        ViewMode::Normals => {
                            let n = &slot.composited_normal_gl_rgba[i..i + 4];
                            egui::Color32::from_rgb(n[0], n[1], n[2])
                        }
                    };
                    pixels.push(c);
                }
            }
            let color_img = egui::ColorImage {
                size: [pw, ph],
                source_size: egui::Vec2::new(pw as f32, ph as f32),
                pixels,
            };
            let handle = ctx.load_texture(
                format!("wt_uv_preview_{slot_idx}"),
                color_img,
                egui::TextureOptions::LINEAR,
            );
            self.uv_preview_cache = Some((slot_idx, slot.revision, self.view_mode, handle));
        }

        self.uv_preview_cache
            .as_ref()
            .map(|(_, _, _, h)| (h.id(), [slot.width, slot.height]))
    }

    fn handle_hotkeys(&mut self, ctx: &egui::Context) {
        if ctx.egui_wants_keyboard_input() {
            return;
        }
        let mut do_undo = false;
        let mut do_redo = false;
        let mut do_quick_export = false;
        ctx.input(|i| {
            let cmd = i.modifiers.command;
            if cmd && i.key_pressed(egui::Key::Z) {
                if i.modifiers.shift {
                    do_redo = true;
                } else {
                    do_undo = true;
                }
            } else if cmd && i.key_pressed(egui::Key::Y) {
                do_redo = true;
            } else if cmd && i.key_pressed(egui::Key::E) {
                do_quick_export = true;
            } else if !cmd {
                if i.key_pressed(egui::Key::Num1) {
                    self.view_mode = ViewMode::FinalPbr;
                } else if i.key_pressed(egui::Key::Num2) {
                    self.view_mode = ViewMode::Albedo;
                } else if i.key_pressed(egui::Key::Num3) {
                    self.view_mode = ViewMode::CamoMask;
                } else if i.key_pressed(egui::Key::Num4) {
                    self.view_mode = ViewMode::Roughness;
                } else if i.key_pressed(egui::Key::Num5) {
                    self.view_mode = ViewMode::Metallic;
                } else if i.key_pressed(egui::Key::Num6) {
                    self.view_mode = ViewMode::Normals;
                } else if i.key_pressed(egui::Key::Num7) {
                    self.view_mode = ViewMode::UvChecker;
                } else if i.key_pressed(egui::Key::F) {
                    self.frame_camera();
                } else if i.key_pressed(egui::Key::B) {
                    self.active_tool = ActiveTool::Brush;
                } else if i.key_pressed(egui::Key::V) {
                    self.active_tool = ActiveTool::Orbit;
                }
            }
        });
        if do_undo && self.project.undo() {
            self.status_line = "Undo".into();
        }
        if do_redo && self.project.redo() {
            self.status_line = "Redo".into();
        }
        if do_quick_export {
            self.quick_reexport();
        }
    }

    fn render_top_bar(&mut self, ui: &mut egui::Ui) {
        egui::Panel::top("wt_top_bar").show(ui, |ui| {
            egui::MenuBar::new().ui(ui, |ui| {
                ui.menu_button("File", |ui| {
                    if ui.button("Open WT Live Skin Folder...").clicked() {
                        ui.close();
                        if let Some(dir) = rfd::FileDialog::new()
                            .set_title("Open War Thunder Skin Folder")
                            .pick_folder()
                        {
                            self.open_skin_dir(&dir);
                        }
                    }
                    if ui.button("Attach 3D Vehicle Pack (.wtveh)...").clicked() {
                        ui.close();
                        if let Some(file) = rfd::FileDialog::new()
                            .add_filter("WT Vehicle Pack", &["wtveh"])
                            .pick_file()
                        {
                            self.attach_wtveh(&file);
                        }
                    }
                    if ui
                        .button("Import 3D Model (.glb / .gltf / .obj)...")
                        .clicked()
                    {
                        ui.close();
                        if let Some(file) = rfd::FileDialog::new()
                            .add_filter("3D Models", &["glb", "gltf", "obj"])
                            .pick_file()
                        {
                            self.import_external_mesh(&file);
                        }
                    }
                    ui.separator();
                    if Path::new("samples/JAS39A&C_Koharu_BA").is_dir()
                        && ui.button("Sample: JAS39A/C Koharu (Aircraft)").clicked()
                    {
                        ui.close();
                        self.open_skin_dir(Path::new("samples/JAS39A&C_Koharu_BA"));
                    }
                    if Path::new("samples/Leopard 2A4 HK416 GFL 4K DDS").is_dir()
                        && ui.button("Sample: Leopard 2A6 HK416 (Tank)").clicked()
                    {
                        ui.close();
                        self.open_skin_dir(Path::new("samples/Leopard 2A4 HK416 GFL 4K DDS"));
                    }
                    ui.separator();
                    if ui.button("Save Project (.wtskin)...").clicked() {
                        ui.close();
                        if let Some(path) = rfd::FileDialog::new()
                            .add_filter("WT SkinCraft Project", &["wtskin"])
                            .set_file_name(format!("{}.wtskin", self.project.title))
                            .save_file()
                        {
                            match self.project.save_wtskin(&path) {
                                Ok(()) => self.status_line = format!("Saved {}", path.display()),
                                Err(e) => self.status_line = format!("Save failed: {e:#}"),
                            }
                        }
                    }
                    if ui.button("Open Project (.wtskin)...").clicked() {
                        ui.close();
                        if let Some(path) = rfd::FileDialog::new()
                            .add_filter("WT SkinCraft Project", &["wtskin"])
                            .pick_file()
                        {
                            match SkinProject::load_wtskin(&path) {
                                Ok(proj) => {
                                    self.project = proj;
                                    self.viewport_sync.invalidate_all();
                                    self.uv_preview_cache = None;
                                    self.frame_camera();
                                    self.status_line = format!("Loaded {}", path.display());
                                }
                                Err(e) => self.status_line = format!("Load failed: {e:#}"),
                            }
                        }
                    }
                    ui.separator();
                    if ui
                        .button("Quick Export to UserSkins (TGA32 / Alt+F9)...")
                        .clicked()
                    {
                        ui.close();
                        self.export_skin(ExportFormat::Tga32, false);
                    }
                    if ui
                        .add_enabled(
                            self.last_export_dir.is_some(),
                            egui::Button::new("Quick Re-Export Last Folder (Cmd/Ctrl+E)"),
                        )
                        .clicked()
                    {
                        ui.close();
                        self.quick_reexport();
                    }
                    if ui
                        .button("Publish Export Folder (DXT5 BC3 DDS + Mipmaps)...")
                        .clicked()
                    {
                        ui.close();
                        self.export_skin(ExportFormat::DdsBc3, true);
                    }
                    if ui.button("Publish WT Live Bundle (.zip)...").clicked() {
                        ui.close();
                        self.export_wt_live_zip();
                    }
                });

                ui.separator();
                if ui
                    .add_enabled(self.project.can_undo(), egui::Button::new("Undo"))
                    .clicked()
                {
                    self.project.undo();
                }
                if ui
                    .add_enabled(self.project.can_redo(), egui::Button::new("Redo"))
                    .clicked()
                {
                    self.project.redo();
                }

                ui.separator();
                ui.label(egui::RichText::new(&self.project.title).strong());
                ui.label(format!("[{:?}]", self.project.vehicle_kind));

                ui.separator();
                egui::ComboBox::from_id_salt("view_mode_combo")
                    .selected_text(self.view_mode.label())
                    .show_ui(ui, |ui| {
                        for mode in ViewMode::ALL {
                            ui.selectable_value(&mut self.view_mode, mode, mode.label());
                        }
                    });

                ui.separator();
                ui.checkbox(&mut self.show_2d_uv, "2D UV Split");
                if ui.button("Frame (F)").clicked() {
                    self.frame_camera();
                }

                ui.separator();
                ui.label("Sun");
                ui.add(
                    egui::Slider::new(
                        &mut self.light_yaw_rad,
                        -std::f32::consts::PI..=std::f32::consts::PI,
                    )
                    .show_value(false),
                );
                ui.label("Exp");
                ui.add(egui::Slider::new(&mut self.exposure, 0.4..=2.0).max_decimals(2));
            });
        });
    }

    fn render_left_panel(&mut self, ui: &mut egui::Ui) {
        egui::Panel::left("wt_left_panel")
            .default_size(250.0)
            .show(ui, |ui| {
                egui::ScrollArea::vertical().show(ui, |ui| {
                    ui.heading("Texture Slots");
                    ui.add_space(4.0);
                    let mut chosen = self.project.active_slot;
                    for (idx, slot) in self.project.slots.iter().enumerate() {
                        let selected = idx == chosen;
                        let subtitle = format!("{}x{}", slot.width, slot.height);
                        if ui
                            .selectable_label(selected, format!("{}  ({})", slot.label, subtitle))
                            .clicked()
                        {
                            chosen = idx;
                        }
                    }
                    if chosen != self.project.active_slot {
                        self.project.active_slot = chosen;
                        // When using the preview orb (no `.wtveh` / external mesh), remap orb material to the selected slot!
                        if self.project.mesh_label.is_none() {
                            for m in &mut self.project.material_to_slot {
                                *m = Some(chosen);
                            }
                            self.project.mesh_revision = self.project.mesh_revision.wrapping_add(1);
                        }
                        self.uv_preview_cache = None;
                    }

                    if let Some(slot) = self.project.slots.get_mut(self.project.active_slot) {
                        ui.add_space(4.0);
                        if ui
                            .checkbox(
                                &mut slot.preserve_factory_normals,
                                "Preserve Factory Rivets (_n)",
                            )
                            .changed()
                        {
                            slot.recomposite();
                        }
                    }

                    // Manual Material -> Slot binder (handy for external .glb/.obj models!)
                    if self.project.mesh_label.is_some() && !self.project.mesh.materials.is_empty()
                    {
                        ui.add_space(4.0);
                        let mat_names: Vec<String> = self.project.mesh.materials.clone();
                        let slot_labels: Vec<String> =
                            self.project.slots.iter().map(|s| s.label.clone()).collect();
                        let mut rebinds: Vec<(usize, Option<usize>)> = Vec::new();

                        ui.collapsing(
                            format!("Mesh Material Binding ({})", mat_names.len()),
                            |ui| {
                                for (mat_idx, mat_name) in mat_names.iter().enumerate() {
                                    let current = self
                                        .project
                                        .material_to_slot
                                        .get(mat_idx)
                                        .copied()
                                        .flatten();
                                    let current_label = current
                                        .and_then(|s| slot_labels.get(s))
                                        .map(String::as_str)
                                        .unwrap_or("(Unbound)");
                                    ui.horizontal(|ui| {
                                        ui.label(format!("[{mat_idx}] {mat_name}"));
                                    });
                                    let mut next = current;
                                    egui::ComboBox::from_id_salt(("mat_bind", mat_idx))
                                        .width(220.0)
                                        .selected_text(current_label)
                                        .show_ui(ui, |ui| {
                                            ui.selectable_value(&mut next, None, "(Unbound)");
                                            for (s_idx, s_label) in slot_labels.iter().enumerate() {
                                                ui.selectable_value(
                                                    &mut next,
                                                    Some(s_idx),
                                                    s_label,
                                                );
                                            }
                                        });
                                    if next != current {
                                        rebinds.push((mat_idx, next));
                                    }
                                }
                            },
                        );
                        for (mat_idx, target) in rebinds {
                            self.project.rebind_material_slot(mat_idx, target);
                            self.status_line = format!("Rebound mesh material [{mat_idx}]");
                        }
                    }

                    ui.separator();
                    ui.heading("Tools");
                    ui.horizontal(|ui| {
                        ui.selectable_value(&mut self.active_tool, ActiveTool::Orbit, "Orbit (V)");
                        ui.selectable_value(&mut self.active_tool, ActiveTool::Brush, "Brush (B)");
                        ui.selectable_value(
                            &mut self.active_tool,
                            ActiveTool::DecalStamp,
                            "Decal",
                        );
                    });

                    ui.add_space(6.0);
                    match self.active_tool {
                        ActiveTool::Orbit => {
                            ui.label("Left drag: Orbit\nRight/Middle drag: Pan\nScroll: Zoom\nKeys 1–7: Channel Solo");
                        }
                        ActiveTool::Brush => {
                            ui.add(
                                egui::Slider::new(&mut self.brush.radius_uv, 0.002..=0.18)
                                    .text("Radius"),
                            );
                            ui.add(
                                egui::Slider::new(&mut self.brush.hardness, 0.0..=1.0)
                                    .text("Hardness"),
                            );
                            ui.add(
                                egui::Slider::new(&mut self.brush.opacity, 0.05..=1.0)
                                    .text("Opacity"),
                            );
                            ui.checkbox(&mut self.brush.symmetry_x, "Mirror Symmetry (X = 0)");
                            ui.separator();
                            ui.checkbox(&mut self.brush.paint_color, "Paint Albedo (_c RGB)");
                            if self.brush.paint_color {
                                ui.color_edit_button_srgb(&mut self.brush.color);
                            }
                            ui.checkbox(&mut self.brush.paint_roughness, "Paint Roughness (_n R)");
                            if self.brush.paint_roughness {
                                ui.add(
                                    egui::Slider::new(&mut self.brush.roughness, 0..=255)
                                        .text("Rough"),
                                );
                            }
                            ui.checkbox(&mut self.brush.paint_metallic, "Paint Metallic (_n B)");
                            if self.brush.paint_metallic {
                                ui.add(
                                    egui::Slider::new(&mut self.brush.metallic, 0..=255)
                                        .text("Metal"),
                                );
                            }
                            ui.checkbox(&mut self.brush.paint_camo_mask, "Paint Tank Camo Mask");
                            if self.brush.paint_camo_mask {
                                ui.add(
                                    egui::Slider::new(&mut self.brush.camo_passthrough, 0..=255)
                                        .text("0=Paint 255=Camo"),
                                );
                            }
                        }
                        ActiveTool::DecalStamp => {
                            ui.checkbox(
                                &mut self.decal_project_3d,
                                "3D Frustum Projection (Seam-Free)",
                            );
                            if self.decal_project_3d {
                                ui.checkbox(&mut self.decal_mirror_x, "Mirror Across X = 0");
                                ui.checkbox(
                                    &mut self.decal_span_all_parts,
                                    "Span All Vehicle Parts (Hull+Turret)",
                                );
                            }
                            if ui.button("Load Decal Image (PNG/WEBP/TGA)...").clicked() {
                                if let Some(path) = rfd::FileDialog::new()
                                    .add_filter("Images", &["png", "webp", "tga", "jpg", "jpeg"])
                                    .pick_file()
                                {
                                    match read_texture(&path) {
                                        Ok(img) => {
                                            let name = path
                                                .file_name()
                                                .and_then(|s| s.to_str())
                                                .unwrap_or("decal.png")
                                                .to_string();
                                            self.status_line = format!(
                                                "Loaded decal `{name}` ({}x{}). Click 3D model or 2D UV to place!",
                                                img.width, img.height
                                            );
                                            self.pending_decal = Some(PendingDecal { name, image: img });
                                        }
                                        Err(e) => {
                                            self.status_line = format!("Failed loading decal: {e:#}");
                                        }
                                    }
                                }
                            }
                            if let Some(d) = &self.pending_decal {
                                ui.label(format!(
                                    "Ready: {} ({}x{})\nClick on 3D mesh or 2D UV to stamp.",
                                    d.name, d.image.width, d.image.height
                                ));
                            } else {
                                ui.label("Load a PNG/WEBP artwork, emblem, or roundel to project.");
                            }
                        }
                    }

                    ui.separator();
                    ui.heading("Procedural Camo");
                    for preset in CamoPreset::ALL {
                        if ui.button(format!("+ {}", preset.label())).clicked() {
                            let active = self.project.active_slot;
                            self.project.push_undo_for_slot(active);
                            if let Some(slot) = self.project.slots.get_mut(active) {
                                slot.layers.push(SkinLayer::new_procedural_camo(preset));
                                slot.active_layer = Some(slot.layers.len() - 1);
                                slot.recomposite();
                            }
                        }
                    }

                    ui.separator();
                    ui.heading("Smart Weathering");
                    if ui
                        .button("Bake Mesh Maps (AO / Curvature / Height)")
                        .clicked()
                    {
                        let n = self.project.bake_all_slot_maps(512, 12);
                        self.status_line = format!(
                            "Baked AO, Curvature, Height & World-Space maps for {n} slot(s)."
                        );
                    }
                    for wkind in WeatheringKind::ALL {
                        if ui.button(format!("+ {}", wkind.label())).clicked() {
                            let active = self.project.active_slot;
                            if self
                                .project
                                .slots
                                .get(active)
                                .is_some_and(|s| s.baked_maps.is_none())
                            {
                                self.project.bake_all_slot_maps(512, 12);
                            }
                            self.project.push_undo_for_slot(active);
                            if let Some(slot) = self.project.slots.get_mut(active) {
                                slot.layers.push(SkinLayer::new_smart_weathering(wkind));
                                slot.active_layer = Some(slot.layers.len() - 1);
                                slot.recomposite();
                            }
                        }
                    }
                });
            });
    }

    fn render_right_panel(&mut self, ui: &mut egui::Ui) {
        egui::Panel::right("wt_right_panel")
            .default_size(280.0)
            .show(ui, |ui| {
                egui::ScrollArea::vertical().show(ui, |ui| {
                    // 1. Tank Camo Preview Shader Controls
                    ui.heading("Tank Camo Preview");
                    ui.checkbox(
                        &mut self.project.camo_preview.enabled,
                        "Enable Live Tank Camo Overlay",
                    );
                    if self.project.camo_preview.enabled {
                        ui.add(
                            egui::Slider::new(&mut self.project.camo_preview.scale, 0.4..=2.5)
                                .text("Scale"),
                        );
                        ui.add(
                            egui::Slider::new(
                                &mut self.project.camo_preview.rotation_deg,
                                -180.0..=180.0,
                            )
                            .text("Rotation °"),
                        );
                        ui.add(
                            egui::Slider::new(&mut self.project.camo_preview.wear, 0.0..=1.0)
                                .text("Wear"),
                        );
                    }

                    ui.separator();
                    // 2. Non-destructive Layer Stack for Active Slot
                    ui.heading("Layers");
                    let active_slot = self.project.active_slot;
                    let mut remove_idx: Option<usize> = None;
                    let mut sync_layer_idx: Option<usize> = None;
                    if let Some(slot) = self.project.slots.get_mut(active_slot) {
                        ui.horizontal(|ui| {
                            if ui.button("+ Paint Layer").clicked() {
                                let name = format!("Paint Layer {}", slot.layers.len() + 1);
                                slot.layers.push(SkinLayer::new_paint(
                                    name,
                                    slot.width,
                                    slot.height,
                                ));
                                slot.active_layer = Some(slot.layers.len() - 1);
                            }
                        });

                        let mut dirty = false;
                        for idx in (0..slot.layers.len()).rev() {
                            let is_active = slot.active_layer == Some(idx);
                            ui.horizontal(|ui| {
                                if ui.checkbox(&mut slot.layers[idx].visible, "").changed() {
                                    dirty = true;
                                    sync_layer_idx = Some(idx);
                                }
                                if ui
                                    .selectable_label(is_active, &slot.layers[idx].name)
                                    .clicked()
                                {
                                    slot.active_layer = Some(idx);
                                }
                                if ui.small_button("×").clicked() {
                                    remove_idx = Some(idx);
                                }
                            });
                        }

                        if let Some(active_idx) = slot.active_layer {
                            if let Some(layer) = slot.layers.get_mut(active_idx) {
                                ui.separator();
                                ui.label(egui::RichText::new(&layer.name).strong());
                                let mut edited_active = false;
                                if ui
                                    .add(
                                        egui::Slider::new(&mut layer.opacity, 0.0..=1.0)
                                            .text("Opacity"),
                                    )
                                    .changed()
                                {
                                    dirty = true;
                                    edited_active = true;
                                }
                                match &mut layer.kind {
                                    SkinLayerKind::Decal {
                                        center_uv,
                                        scale_uv,
                                        rotation_deg,
                                        block_tank_camo,
                                        ..
                                    } => {
                                        dirty |= ui
                                            .add(
                                                egui::Slider::new(&mut center_uv[0], 0.0..=1.0)
                                                    .text("U"),
                                            )
                                            .changed();
                                        dirty |= ui
                                            .add(
                                                egui::Slider::new(&mut center_uv[1], 0.0..=1.0)
                                                    .text("V"),
                                            )
                                            .changed();
                                        dirty |= ui
                                            .add(
                                                egui::Slider::new(&mut scale_uv[0], 0.02..=1.5)
                                                    .text("Scale W"),
                                            )
                                            .changed();
                                        dirty |= ui
                                            .add(
                                                egui::Slider::new(&mut scale_uv[1], 0.02..=1.5)
                                                    .text("Scale H"),
                                            )
                                            .changed();
                                        dirty |= ui
                                            .add(
                                                egui::Slider::new(rotation_deg, -180.0..=180.0)
                                                    .text("Rot °"),
                                            )
                                            .changed();
                                        dirty |= ui
                                            .checkbox(
                                                block_tank_camo,
                                                "Block Tank Camo Under Decal",
                                            )
                                            .changed();
                                    }
                                    SkinLayerKind::ProjectedDecal3D {
                                        size_m,
                                        depth_m,
                                        angle_cutoff_deg,
                                        rotation_deg,
                                        mirror_x,
                                        block_tank_camo,
                                        ..
                                    } => {
                                        let mut ch = false;
                                        ch |= ui
                                            .add(
                                                egui::Slider::new(&mut size_m[0], 0.05..=6.0)
                                                    .text("Size W"),
                                            )
                                            .changed();
                                        ch |= ui
                                            .add(
                                                egui::Slider::new(&mut size_m[1], 0.05..=6.0)
                                                    .text("Size H"),
                                            )
                                            .changed();
                                        ch |= ui
                                            .add(
                                                egui::Slider::new(depth_m, 0.05..=3.0)
                                                    .text("Depth"),
                                            )
                                            .changed();
                                        ch |= ui
                                            .add(
                                                egui::Slider::new(angle_cutoff_deg, 15.0..=90.0)
                                                    .text("Angle °"),
                                            )
                                            .changed();
                                        ch |= ui
                                            .add(
                                                egui::Slider::new(rotation_deg, -180.0..=180.0)
                                                    .text("Rot °"),
                                            )
                                            .changed();
                                        ch |= ui.checkbox(mirror_x, "Mirror X = 0").changed();
                                        ch |= ui
                                            .checkbox(
                                                block_tank_camo,
                                                "Block Tank Camo Under Decal",
                                            )
                                            .changed();
                                        if ch {
                                            dirty = true;
                                            edited_active = true;
                                        }
                                    }
                                    SkinLayerKind::ProceduralCamo {
                                        scale,
                                        seed,
                                        block_tank_camo,
                                        triplanar_3d,
                                        ..
                                    } => {
                                        dirty |= ui
                                            .add(egui::Slider::new(scale, 1.0..=24.0).text("Scale"))
                                            .changed();
                                        dirty |= ui
                                            .add(egui::Slider::new(seed, 0..=9999).text("Seed"))
                                            .changed();
                                        dirty |= ui
                                            .checkbox(triplanar_3d, "Tri-Planar 3D (Seam-Free)")
                                            .changed();
                                        dirty |= ui
                                            .checkbox(block_tank_camo, "Block In-Game Camo")
                                            .changed();
                                    }
                                    SkinLayerKind::SmartWeathering {
                                        intensity,
                                        threshold,
                                        color,
                                        block_tank_camo,
                                        ..
                                    } => {
                                        dirty |= ui
                                            .add(
                                                egui::Slider::new(intensity, 0.0..=2.0)
                                                    .text("Intensity"),
                                            )
                                            .changed();
                                        dirty |= ui
                                            .add(
                                                egui::Slider::new(threshold, 0.05..=0.95)
                                                    .text("Threshold"),
                                            )
                                            .changed();
                                        dirty |= ui.color_edit_button_srgb(color).changed();
                                        dirty |= ui
                                            .checkbox(block_tank_camo, "Block In-Game Camo")
                                            .changed();
                                    }
                                    SkinLayerKind::Paint { .. } => {}
                                }
                                if edited_active {
                                    sync_layer_idx = Some(active_idx);
                                }
                            }
                        }

                        if dirty {
                            slot.recomposite();
                        }
                    }
                    if let Some(layer_idx) = sync_layer_idx {
                        self.project.sync_linked_decal_group(active_slot, layer_idx);
                    }
                    if let Some(idx) = remove_idx {
                        self.project.remove_layer_at(active_slot, idx);
                    }

                    ui.separator();
                    // 3. Multi-Variant `.blk` Export List
                    ui.heading(format!("BLK Variants ({})", self.project.variants.len()));
                    let mut remove_v = None;
                    for (i, v) in self.project.variants.iter().enumerate() {
                        ui.horizontal(|ui| {
                            ui.label(format!("{}.blk ({} maps)", v.variant_id, v.mappings.len()));
                            if ui.small_button("×").clicked() {
                                remove_v = Some(i);
                            }
                        });
                    }
                    if let Some(i) = remove_v {
                        self.project.variants.remove(i);
                    }

                    ui.collapsing("Add Sibling Variant (.blk)", |ui| {
                        ui.horizontal(|ui| {
                            ui.label("ID:");
                            ui.text_edit_singleline(&mut self.new_variant_id);
                        });
                        ui.horizontal(|ui| {
                            ui.label("From prefix:");
                            ui.text_edit_singleline(&mut self.new_variant_old_prefix);
                        });
                        ui.horizontal(|ui| {
                            ui.label("New prefix:");
                            ui.text_edit_singleline(&mut self.new_variant_new_prefix);
                        });
                        if ui.button("Clone Primary Variant").clicked()
                            && !self.new_variant_id.trim().is_empty()
                        {
                            if let Some(base) = self.project.variants.first().cloned() {
                                let old_p = self.new_variant_old_prefix.trim();
                                let new_p = self.new_variant_new_prefix.trim();
                                let mut mappings = base.mappings;
                                if !old_p.is_empty() && !new_p.is_empty() {
                                    for m in &mut mappings {
                                        if let Some(rest) = m.from.strip_prefix(old_p) {
                                            m.from = format!("{new_p}{rest}");
                                        }
                                    }
                                }
                                self.project.variants.push(VariantTarget {
                                    variant_id: self.new_variant_id.trim().to_string(),
                                    skin_name: base.skin_name,
                                    mappings,
                                });
                                self.new_variant_id.clear();
                            }
                        }
                    });
                });
            });
    }

    fn render_center_workspace(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        egui::CentralPanel::default().show(ui, |ui| {
            let total_rect = ui.available_rect_before_wrap();
            let (rect_3d, rect_2d) = if self.show_2d_uv {
                let split_x = total_rect.left() + total_rect.width() * 0.56;
                let left = egui::Rect::from_min_max(
                    total_rect.min,
                    egui::pos2(split_x - 3.0, total_rect.max.y),
                );
                let right = egui::Rect::from_min_max(
                    egui::pos2(split_x + 3.0, total_rect.min.y),
                    total_rect.max,
                );
                (left, Some(right))
            } else {
                (total_rect, None)
            };

            // 1. 3D Hardware wgpu Viewport
            let resp_3d = ui.allocate_rect(rect_3d, egui::Sense::click_and_drag());
            let aspect = (rect_3d.width().max(1.0)) / (rect_3d.height().max(1.0));
            let ppp = ctx.pixels_per_point();

            // Handle 3D camera + 3D painting / decal placement
            if resp_3d.hovered() {
                let scroll = ctx.input(|i| i.smooth_scroll_delta.y);
                if scroll.abs() > 0.01 {
                    self.camera.zoom(scroll * 0.002);
                }
            }
            if resp_3d.dragged_by(egui::PointerButton::Secondary)
                || (self.active_tool == ActiveTool::Orbit
                    && resp_3d.dragged_by(egui::PointerButton::Primary))
            {
                let d = resp_3d.drag_delta();
                self.camera.orbit(d.x * 0.007, d.y * 0.007);
            }
            if resp_3d.dragged_by(egui::PointerButton::Middle) {
                let d = resp_3d.drag_delta();
                self.camera.pan(d.x * 0.003, d.y * 0.003);
            }

            if let Some(pos) = resp_3d.interact_pointer_pos() {
                let ndc_x = ((pos.x - rect_3d.left()) / rect_3d.width()) * 2.0 - 1.0;
                let ndc_y = 1.0 - ((pos.y - rect_3d.top()) / rect_3d.height()) * 2.0;
                let ray = self.camera.ray(Vec2::new(ndc_x, ndc_y), aspect);

                if self.active_tool == ActiveTool::Brush
                    && resp_3d.dragged_by(egui::PointerButton::Primary)
                {
                    if resp_3d.drag_started_by(egui::PointerButton::Primary) {
                        if let Some((slot_idx, _, _, _)) = self.project.pick_3d(ray) {
                            self.project.push_undo_for_slot(slot_idx);
                        }
                    }
                    self.project.paint_3d(ray, self.brush);
                } else if self.active_tool == ActiveTool::DecalStamp
                    && resp_3d.clicked_by(egui::PointerButton::Primary)
                {
                    if let Some(decal) = self.pending_decal.as_ref() {
                        let name = decal.name.clone();
                        let img = decal.image.clone();
                        if self.decal_project_3d {
                            if let Some(slots) = self.project.project_decal_3d(
                                ray,
                                &name,
                                img,
                                self.decal_mirror_x,
                                self.decal_span_all_parts,
                            ) {
                                self.status_line = format!(
                                    "Projected 3D decal `{name}` across {} vehicle part(s)!",
                                    slots.len()
                                );
                            }
                        } else if let Some((slot_idx, _, _, uv)) = self.project.pick_3d(ray) {
                            self.project.push_undo_for_slot(slot_idx);
                            if let Some(slot) = self.project.slots.get_mut(slot_idx) {
                                let layer = SkinLayer::new_decal(
                                    format!("Decal: {name}"),
                                    name.clone(),
                                    img,
                                    [uv.x.rem_euclid(1.0), uv.y.rem_euclid(1.0)],
                                );
                                slot.layers.push(layer);
                                slot.active_layer = Some(slot.layers.len() - 1);
                                slot.recomposite();
                                self.project.active_slot = slot_idx;
                                self.status_line = format!("Stamped UV decal `{name}` in 3D!");
                            }
                        }
                    }
                }
            }

            let cb = self.viewport_sync.build_callback(
                &self.project,
                &self.camera,
                (rect_3d.width() * ppp).round() as u32,
                (rect_3d.height() * ppp).round() as u32,
                self.view_mode,
                self.light_yaw_rad,
                self.exposure,
                self.active_tool == ActiveTool::Brush && self.brush.symmetry_x,
            );
            ui.painter()
                .add(egui_wgpu::Callback::new_paint_callback(rect_3d, cb));

            // Subtle viewport overlay badge
            let badge = if let Some(label) = &self.project.mesh_label {
                format!("3D: {label} — {}", self.view_mode.label())
            } else {
                format!(
                    "3D Preview — {} (import .wtveh / .glb / .obj)",
                    self.view_mode.label()
                )
            };
            ui.painter().text(
                rect_3d.left_top() + egui::vec2(10.0, 10.0),
                egui::Align2::LEFT_TOP,
                badge,
                egui::FontId::proportional(13.0),
                egui::Color32::from_white_alpha(210),
            );

            // 2. Synchronized 2D UV Canvas (preserves non-square 4096x2048 aspect ratios!)
            if let Some(r2d) = rect_2d {
                ui.painter()
                    .rect_filled(r2d, 2.0, egui::Color32::from_rgb(20, 22, 26));
                if let Some((tex_id, [tw, th])) = self.ensure_2d_uv_texture(&ctx) {
                    let tex_aspect = tw as f32 / th.max(1) as f32;
                    let pad = 12.0;
                    let avail_w = (r2d.width() - pad * 2.0).max(16.0);
                    let avail_h = (r2d.height() - pad * 2.0 - 20.0).max(16.0);
                    let (dw, dh) = if avail_w / avail_h > tex_aspect {
                        (avail_h * tex_aspect, avail_h)
                    } else {
                        (avail_w, avail_w / tex_aspect)
                    };
                    let img_rect = egui::Rect::from_center_size(
                        r2d.center() + egui::vec2(0.0, 8.0),
                        egui::vec2(dw, dh),
                    );
                    let uv_resp = ui.allocate_rect(img_rect, egui::Sense::click_and_drag());
                    ui.painter().image(
                        tex_id,
                        img_rect,
                        egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                        egui::Color32::WHITE,
                    );
                    ui.painter().rect_stroke(
                        img_rect,
                        0.0,
                        egui::Stroke::new(1.0, egui::Color32::from_gray(80)),
                        egui::StrokeKind::Outside,
                    );

                    if let Some(pos) = uv_resp.interact_pointer_pos() {
                        let u = ((pos.x - img_rect.left()) / img_rect.width()).clamp(0.0, 1.0);
                        let v = ((pos.y - img_rect.top()) / img_rect.height()).clamp(0.0, 1.0);
                        if self.active_tool == ActiveTool::Brush
                            && uv_resp.dragged_by(egui::PointerButton::Primary)
                        {
                            let active = self.project.active_slot;
                            if uv_resp.drag_started_by(egui::PointerButton::Primary) {
                                self.project.push_undo_for_slot(active);
                            }
                            if let Some(slot) = self.project.slots.get_mut(active) {
                                slot.paint_uv_dab(Vec2::new(u, v), self.brush);
                            }
                        } else if self.active_tool == ActiveTool::DecalStamp
                            && uv_resp.clicked_by(egui::PointerButton::Primary)
                        {
                            if let Some(decal) = self.pending_decal.as_ref() {
                                let active = self.project.active_slot;
                                let dname = decal.name.clone();
                                let dimg = decal.image.clone();
                                self.project.push_undo_for_slot(active);
                                if let Some(slot) = self.project.slots.get_mut(active) {
                                    slot.layers.push(SkinLayer::new_decal(
                                        format!("Decal: {dname}"),
                                        dname.clone(),
                                        dimg,
                                        [u, v],
                                    ));
                                    slot.active_layer = Some(slot.layers.len() - 1);
                                    slot.recomposite();
                                    self.status_line = format!(
                                        "Stamped decal `{dname}` on 2D UV ({u:.2}, {v:.2})"
                                    );
                                }
                            }
                        }
                    }

                    ui.painter().text(
                        r2d.left_top() + egui::vec2(10.0, 6.0),
                        egui::Align2::LEFT_TOP,
                        format!("2D UV Canvas ({tw}x{th})"),
                        egui::FontId::proportional(12.0),
                        egui::Color32::from_gray(190),
                    );
                }
            }
        });
    }
}

impl eframe::App for WtSkinCraftApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.handle_hotkeys(&ctx);
        self.render_top_bar(ui);
        egui::Panel::bottom("wt_status_bar").show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(&self.status_line);
            });
        });
        self.render_left_panel(ui);
        self.render_right_panel(ui);
        self.render_center_workspace(ui);
        self.tick_demo_capture(&ctx);
    }
}

impl WtSkinCraftApp {
    fn tick_demo_capture(&mut self, ctx: &egui::Context) {
        let Some(cap) = self.demo_capture.as_mut() else {
            return;
        };
        let steps: &[(&str, ViewMode, bool)] = &[
            ("studio-pbr-camo.png", ViewMode::FinalPbr, true),
            ("tank-camo-mask.png", ViewMode::CamoMask, true),
            ("channel-normals-pbr.png", ViewMode::Normals, false),
        ];

        if cap.step >= steps.len() {
            if cap.pending_writes.load(Ordering::SeqCst) == 0 {
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            } else {
                ctx.request_repaint();
            }
            return;
        }

        let (filename, mode, camo_enabled) = steps[cap.step];
        if cap.frames_in_step == 0 {
            self.view_mode = mode;
            self.project.camo_preview.enabled = camo_enabled;
            self.uv_preview_cache = None;
        }
        cap.frames_in_step += 1;

        if cap.frames_in_step >= 5 && !cap.in_flight {
            cap.in_flight = true;
            let _ = std::fs::create_dir_all(&cap.out_dir);
            let out_path = cap.out_dir.join(filename);
            let pending = Arc::clone(&cap.pending_writes);
            pending.fetch_add(1, Ordering::SeqCst);
            let ctx_clone = ctx.clone();
            ctx.send_viewport_cmd(egui::ViewportCommand::Screenshot(
                egui::ScreenshotCallback::new(move |img| {
                    let [w, h] = img.size;
                    let mut raw = Vec::with_capacity(w * h * 4);
                    for px in &img.pixels {
                        raw.extend_from_slice(&px.to_srgba_unmultiplied());
                    }
                    if let Some(rgba) = RgbaImage::from_raw(w as u32, h as u32, raw) {
                        let _ = rgba.save_with_format(&out_path, ImageFormat::Png);
                    }
                    pending.fetch_sub(1, Ordering::SeqCst);
                    ctx_clone.request_repaint();
                }),
            ));
        } else if cap.in_flight && cap.pending_writes.load(Ordering::SeqCst) == 0 {
            cap.step += 1;
            cap.frames_in_step = 0;
            cap.in_flight = false;
        }
        ctx.request_repaint();
    }
}

/// Build a 100% original, copyright-safe demo skin project (for README screenshots & quick demos):
/// - Procedurally generated factory panel lines, rivets, roughness & bare-metal bands
/// - 3-Tone Woodland camo + original star-in-roundel squadron decal blocking tank camo alpha
/// - Multi-variant `.blk` showcase entries
fn build_copyright_safe_demo_project() -> SkinProject {
    let mut proj = SkinProject::empty_preview();
    proj.title = "demo_armored_camo_4k".into();
    proj.vehicle_kind = SkinVehicleKind::Tank;
    proj.camo_preview.enabled = true;
    proj.camo_preview.scale = 1.25;
    proj.camo_preview.rotation_deg = 18.0;
    proj.camo_preview.wear = 0.22;

    if let Some(slot) = proj.slots.first_mut() {
        slot.label = "Tank Hull / Body (_c + _n)".into();
        let w = slot.width as usize;
        let h = slot.height as usize;

        // 1. Synthesize realistic factory panel seams, rivets, and metallic edges on base _n
        for y in 0..h {
            for x in 0..w {
                let i = y * w + x;
                let gx = x % 128;
                let gy = y % 128;
                let mut nx = 0.0f32;
                let mut ny = 0.0f32;
                let mut rough = 185u8;
                let mut metal = 12u8;

                // Recessed armor panel seams
                if gx == 0 || gx == 1 {
                    nx = -0.55;
                    rough = 225;
                } else if gx == 2 || gx == 3 {
                    nx = 0.55;
                    rough = 210;
                    metal = 140; // slight metallic edge wear along seam
                }
                if gy == 0 || gy == 1 {
                    ny = -0.55;
                    rough = 225;
                } else if gy == 2 || gy == 3 {
                    ny = 0.55;
                    rough = 210;
                    metal = 140;
                }

                // Rivet domes inset 12px from panel corners/edges
                let rx = ((gx as i32 - 12).rem_euclid(32)) - 16;
                let ry = ((gy as i32 - 12).rem_euclid(32)) - 16;
                if (gx < 22 || gy < 22) && rx * rx + ry * ry < 20 {
                    nx = rx as f32 * 0.14;
                    ny = ry as f32 * 0.14;
                    metal = 210;
                    rough = 95;
                }

                let nz = (1.0 - nx * nx - ny * ny).max(0.01).sqrt();
                slot.base_normal_gl_rgb[i * 3] = ((nx * 0.5 + 0.5) * 255.0).round() as u8;
                slot.base_normal_gl_rgb[i * 3 + 1] = ((ny * 0.5 + 0.5) * 255.0).round() as u8;
                slot.base_normal_gl_rgb[i * 3 + 2] = ((nz * 0.5 + 0.5) * 255.0).round() as u8;
                slot.base_roughness[i] = rough;
                slot.base_metallic[i] = metal;

                // Base olive armor with alpha = 190 (allows tileable camo to blend through outside decals)
                slot.base_albedo_rgba[i * 4] = 88;
                slot.base_albedo_rgba[i * 4 + 1] = 96;
                slot.base_albedo_rgba[i * 4 + 2] = 74;
                slot.base_albedo_rgba[i * 4 + 3] = 190;
            }
        }

        // 2. Add Procedural 3-Tone Camo layer (partially transparent so tank camo alpha shows cleanly)
        let mut camo_layer = SkinLayer::new_procedural_camo(CamoPreset::GermanThreeTone);
        camo_layer.opacity = 0.85;
        if let SkinLayerKind::ProceduralCamo {
            block_tank_camo,
            scale,
            ..
        } = &mut camo_layer.kind
        {
            *block_tank_camo = false;
            *scale = 5.0;
        }
        slot.layers.insert(0, camo_layer);

        // 3. Add an original crisp Squadron Star-in-Roundel decal (blocks tank camo underneath -> alpha = 0!)
        let decal_tex = generate_original_roundel_decal(256);
        let mut decal_layer = SkinLayer::new_decal(
            "Decal: Squadron Roundel",
            "squadron_roundel.png",
            decal_tex,
            [0.52, 0.46],
        );
        if let SkinLayerKind::Decal {
            scale_uv,
            rotation_deg,
            override_roughness,
            ..
        } = &mut decal_layer.kind
        {
            *scale_uv = [0.30, 0.30];
            *rotation_deg = -12.0;
            *override_roughness = Some(75);
        }
        slot.layers.push(decal_layer);

        // 4. Add a bold painted tactical stripe on Paint Layer 1
        slot.active_layer = Some(1);
        let stripe_brush = BrushSettings {
            radius_uv: 0.028,
            hardness: 0.9,
            opacity: 0.95,
            paint_color: true,
            color: [232, 186, 54],
            paint_roughness: true,
            roughness: 110,
            paint_metallic: false,
            metallic: 0,
            paint_camo_mask: true,
            camo_passthrough: 0,
            symmetry_x: false,
        };
        for step in 0..24 {
            let t = step as f32 / 23.0;
            slot.paint_uv_dab(Vec2::new(0.18 + t * 0.64, 0.72), stripe_brush);
        }
        slot.active_layer = Some(slot.layers.len() - 1);
        slot.recomposite();
    }

    // Add realistic multi-variant `.blk` entries for the UI panel
    for (id, prefix) in [
        ("demo_mbt_a", "demo_mbt_a"),
        ("demo_mbt_b", "demo_mbt_b"),
        ("demo_mbt_export", "demo_mbt_export"),
    ] {
        proj.variants.push(VariantTarget {
            variant_id: id.into(),
            skin_name: "user".into(),
            mappings: vec![
                TextureMapping::new(
                    MappingKind::ReplaceTex,
                    format!("{prefix}_body_c*"),
                    "custom_c.dds".into(),
                    None,
                ),
                TextureMapping::new(
                    MappingKind::ReplaceTex,
                    format!("{prefix}_body_n*"),
                    "custom_n.dds".into(),
                    None,
                ),
            ],
        });
    }

    proj
}

/// Generate a crisp 100% original geometric squadron emblem (outer ring + inner disc + 5-point star).
fn generate_original_roundel_decal(size: u32) -> RgbaTexture {
    let mut data = vec![0u8; (size * size * 4) as usize];
    let half = size as f32 * 0.5;
    for y in 0..size {
        for x in 0..size {
            let nx = (x as f32 + 0.5 - half) / half;
            let ny = (y as f32 + 0.5 - half) / half;
            let r = (nx * nx + ny * ny).sqrt();
            let o = ((y * size + x) * 4) as usize;
            if r > 0.96 {
                continue;
            }
            // Outer dark charcoal border, crisp white ring, deep navy disc, sharp 5-point gold star
            let angle =
                (ny.atan2(nx) + std::f32::consts::FRAC_PI_2).rem_euclid(std::f32::consts::TAU);
            let sector_w = std::f32::consts::TAU / 5.0;
            let local = (angle % sector_w) - sector_w * 0.5;
            let t = (local.abs() / (sector_w * 0.5)).clamp(0.0, 1.0);
            let star_r = 0.62 * (1.0 - t) + 0.24 * t;
            let in_star = r < star_r;

            let rgba = if r > 0.88 {
                [26, 30, 36, 255]
            } else if r > 0.72 {
                [238, 240, 242, 255]
            } else if in_star {
                [242, 192, 52, 255]
            } else {
                [28, 58, 108, 255]
            };
            data[o..o + 4].copy_from_slice(&rgba);
        }
    }
    RgbaTexture {
        width: size,
        height: size,
        data,
    }
}

fn main() -> eframe::Result<()> {
    let mut capture_dir: Option<PathBuf> = None;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        if arg == "--capture-demo" {
            if let Some(dir) = args.next() {
                capture_dir = Some(PathBuf::from(dir));
            }
        }
    }

    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("WT-SkinCraft — War Thunder 3D Skin Designer")
            .with_inner_size([1440.0, 880.0])
            .with_min_inner_size([960.0, 600.0]),
        renderer: eframe::Renderer::Wgpu,
        ..Default::default()
    };
    eframe::run_native(
        "WT-SkinCraft",
        options,
        Box::new(move |cc| Ok(Box::new(WtSkinCraftApp::new(cc, capture_dir)))),
    )
}
