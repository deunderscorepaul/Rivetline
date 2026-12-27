//! WT-SkinCraft — Cross-platform (macOS Metal & Windows DX12/Vulkan) 3D War Thunder Skin Studio.
//!
//! Wraps `storytold/texturecraft` (`texturecraft-geom`), `storytold/craft-libs` (`craft`),
//! and `patodois/wt-unpack` (via `wt-model-bridge`) without forking.

mod theme;

use std::path::{Path, PathBuf};
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
    mpsc,
};

use eframe::egui;
use glam::Vec2;
use image::{ImageFormat, RgbaImage};
use texturecraft_geom::OrbitCamera;
use wt_blk::{MappingKind, SkinVehicleKind, TextureMapping};
use wt_dds::{ExportFormat, ExportOptions, RgbaTexture, read_texture};
use wt_project::{
    BrushSettings, CamoPreset, LayerBlendMode, ShapeKind, SkinLayer, SkinLayerKind, SkinProject,
    TextAlign, TextStyle, VariantTarget, WeatheringKind, available_font_presets, render_text_rgba,
};
use wt_viewport::{ViewMode, ViewportRenderer, ViewportSyncState};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ActiveTool {
    Orbit,
    Brush,
    Eraser,
    PaintBucket,
    ColorPicker,
    Line,
    Shape,
    DecalStamp,
    Text,
}

impl ActiveTool {
    fn uses_brush_stroke(self) -> bool {
        matches!(self, Self::Brush | Self::Eraser | Self::Line | Self::Shape)
    }
}

/// Paint.NET-style quick color swatches (tactical War Thunder + high-contrast marking palette).
const QUICK_SWATCHES: [[u8; 3]; 16] = [
    [22, 24, 28],    // Charcoal Black
    [242, 244, 246], // Marking White
    [122, 128, 134], // Neutral Steel
    [220, 60, 50],   // Tactical Red
    [242, 192, 52],  // Invasion Yellow
    [232, 126, 36],  // Signal Orange
    [68, 92, 62],    // Olive Drab
    [94, 114, 72],   // Forest Green
    [164, 148, 112], // Desert Sand
    [110, 80, 56],   // Earth Brown
    [92, 102, 108],  // Wehrmacht Grey
    [104, 138, 166], // RLM Sky Blue
    [36, 82, 148],   // Roundel Navy
    [56, 189, 248],  // Cyan Accent
    [168, 85, 247],  // Violet
    [236, 72, 153],  // Magenta / Anime Pink
];

struct PendingDecal {
    name: String,
    image: RgbaTexture,
}

struct StartupOptions {
    capture_dir: Option<PathBuf>,
    capture_shot: Option<PathBuf>,
    camera_yaw_deg: Option<f32>,
    camera_pitch_deg: Option<f32>,
    camera_zoom: Option<f32>,
    view_mode: Option<ViewMode>,
    tool: Option<ActiveTool>,
    skin_dir: Option<PathBuf>,
    vehicle_path: Option<PathBuf>,
}

struct SingleShotCaptureState {
    out_path: PathBuf,
    camera_yaw_deg: Option<f32>,
    camera_pitch_deg: Option<f32>,
    camera_zoom: Option<f32>,
    view_mode: Option<ViewMode>,
    tool: Option<ActiveTool>,
    configured: bool,
    frames_after_load: u32,
    pending_writes: Arc<AtomicUsize>,
    in_flight: bool,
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
    /// Paint.NET-style Secondary color (right-click painting / `X` to swap with Primary).
    secondary_color: [u8; 3],
    /// Paint Bucket tolerance percentage (`0..=100%`).
    fill_tolerance_pct: f32,
    /// Shape tool geometry (`Rectangle` / `Ellipse`) and fill mode.
    shape_kind: ShapeKind,
    shape_filled: bool,
    /// 2D UV canvas zoom (`1.0` = fit to pane) and pan offset in logical points.
    uv_zoom: f32,
    uv_pan: egui::Vec2,
    /// Last UV point painted during a continuous drag stroke (prevents dotted gaps).
    last_uv_drag: Option<(usize, Vec2)>,
    /// Active rubber-band drag `(start_uv, current_uv, use_secondary)` for Line / Shape tools.
    uv_shape_drag: Option<(Vec2, Vec2, bool)>,
    /// Pending start point `(slot_idx, uv)` for 3D Line tool click-to-click drawing.
    pending_3d_line_start: Option<(usize, Vec2)>,
    pending_decal: Option<PendingDecal>,
    /// Use true 3D frustum projection when clicking the 3D viewport with the Decal tool.
    decal_project_3d: bool,
    decal_mirror_x: bool,
    /// Project 3D decals across all bound vehicle parts (e.g. hull + turret + gun) in lockstep.
    decal_span_all_parts: bool,
    /// Vector text tool styling state.
    text_input: String,
    text_font: String,
    text_size_px: f32,
    text_outline_px: f32,
    text_outline_color: [u8; 3],
    text_spacing_px: f32,
    text_italic_deg: f32,
    /// Last `UserSkins` folder exported to (enables one-click `Cmd/Ctrl+E` quick re-export).
    last_export_dir: Option<PathBuf>,
    /// Cached egui 2D preview texture for the active slot `(slot_idx, revision, view_mode, handle)`.
    uv_preview_cache: Option<(usize, u64, ViewMode, egui::TextureHandle)>,
    /// Text inputs for adding a new sibling `.blk` variant.
    new_variant_id: String,
    new_variant_old_prefix: String,
    new_variant_new_prefix: String,
    status_line: String,
    /// Non-blocking background loader for 4K DDS skin folders & `.wtskin` archives (prevents
    /// macOS "Application Not Responding" hangs on large or iCloud-offloaded `dataless` files).
    pending_project_load: Option<(String, mpsc::Receiver<Result<SkinProject, String>>)>,
    demo_capture: Option<DemoCaptureState>,
    single_shot_capture: Option<SingleShotCaptureState>,
}

impl WtSkinCraftApp {
    fn new(cc: &eframe::CreationContext<'_>, startup: StartupOptions) -> Self {
        if let Some(render_state) = &cc.wgpu_render_state {
            ViewportRenderer::register(render_state);
        }

        // Apply our modern Studio Slate dark design system
        theme::apply_studio_theme(&cc.egui_ctx);

        // Always start instantly in memory — never block the macOS AppKit launch thread reading
        // large 4K DDS files (especially if iCloud Drive offloaded `samples/` as `dataless` stubs).
        let (project, active_tool, mut status_line) = if startup.capture_dir.is_some() {
            (
                build_copyright_safe_demo_project(),
                ActiveTool::Brush,
                "Demo Studio Project — Procedural 3-Tone Camo + Squadron Emblem + Factory Panel Rivets"
                    .to_string(),
            )
        } else {
            (
                build_copyright_safe_demo_project(),
                ActiveTool::Orbit,
                "Ready — File → Open WT Live Skin Folder (or Sample) to load custom skins."
                    .to_string(),
            )
        };

        let mut camera = OrbitCamera::default();
        let (lo, hi) = project.mesh.bounds();
        camera.frame(lo, hi);
        // Frame the front face where UV (0.5, 0.48) sits on the material ball
        camera.set_angles(std::f32::consts::PI + 0.45, 0.28);

        let demo_capture = startup.capture_dir.map(|out_dir| DemoCaptureState {
            out_dir,
            step: 0,
            frames_in_step: 0,
            pending_writes: Arc::new(AtomicUsize::new(0)),
            in_flight: false,
        });

        let single_shot_capture = startup.capture_shot.map(|out_path| SingleShotCaptureState {
            out_path,
            camera_yaw_deg: startup.camera_yaw_deg,
            camera_pitch_deg: startup.camera_pitch_deg,
            camera_zoom: startup.camera_zoom,
            view_mode: startup.view_mode,
            tool: startup.tool,
            configured: false,
            frames_after_load: 0,
            pending_writes: Arc::new(AtomicUsize::new(0)),
            in_flight: false,
        });

        let pending_project_load = if startup.skin_dir.is_some() || startup.vehicle_path.is_some() {
            let label = startup
                .vehicle_path
                .as_ref()
                .or(startup.skin_dir.as_ref())
                .and_then(|p| p.file_name())
                .and_then(|s| s.to_str())
                .unwrap_or("project")
                .to_string();
            status_line = format!("Loading `{label}` in background...");
            let (tx, rx) = mpsc::channel();
            let ctx_clone = cc.egui_ctx.clone();
            let skin_dir = startup.skin_dir;
            let vehicle_path = startup.vehicle_path;
            std::thread::spawn(move || {
                let res = (|| -> anyhow::Result<SkinProject> {
                    let mut proj = if let Some(dir) = skin_dir {
                        SkinProject::open_skin_folder(&dir)?
                    } else {
                        SkinProject::empty_preview()
                    };
                    if let Some(vp) = vehicle_path {
                        let is_wtveh = vp
                            .extension()
                            .and_then(|s| s.to_str())
                            .is_some_and(|e| e.eq_ignore_ascii_case("wtveh"));
                        if is_wtveh {
                            proj.attach_vehicle_pack(&vp)?;
                        } else {
                            proj.attach_external_mesh(&vp)?;
                        }
                    }
                    Ok(proj)
                })()
                .map_err(|e| format!("{e:#}"));
                let _ = tx.send(res);
                ctx_clone.request_repaint();
            });
            Some((label, rx))
        } else {
            None
        };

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
            secondary_color: [242, 244, 246],
            fill_tolerance_pct: 25.0,
            shape_kind: ShapeKind::Rectangle,
            shape_filled: true,
            uv_zoom: 1.0,
            uv_pan: egui::Vec2::ZERO,
            last_uv_drag: None,
            uv_shape_drag: None,
            pending_3d_line_start: None,
            pending_decal: None,
            decal_project_3d: true,
            decal_mirror_x: false,
            decal_span_all_parts: true,
            text_input: "ZERO ULTRA".to_string(),
            text_font: "impact".to_string(),
            text_size_px: 180.0,
            text_outline_px: 14.0,
            text_outline_color: [16, 20, 26],
            text_spacing_px: 4.0,
            text_italic_deg: 0.0,
            last_export_dir: None,
            uv_preview_cache: None,
            new_variant_id: String::new(),
            new_variant_old_prefix: String::new(),
            new_variant_new_prefix: String::new(),
            status_line,
            pending_project_load,
            demo_capture,
            single_shot_capture,
        }
    }

    fn frame_camera(&mut self) {
        let (lo, hi) = self.project.mesh.bounds();
        self.camera.frame(lo, hi);
    }

    fn open_skin_dir(&mut self, dir: &Path, ctx: &egui::Context) {
        let dir_buf = dir.to_path_buf();
        let label = dir
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("skin folder")
            .to_string();
        let (tx, rx) = mpsc::channel();
        let ctx_clone = ctx.clone();
        self.status_line = format!("Loading `{label}` in background...");
        self.pending_project_load = Some((label, rx));
        std::thread::spawn(move || {
            let res = SkinProject::open_skin_folder(&dir_buf).map_err(|e| format!("{e:#}"));
            let _ = tx.send(res);
            ctx_clone.request_repaint();
        });
    }

    fn open_wtskin(&mut self, path: &Path, ctx: &egui::Context) {
        let path_buf = path.to_path_buf();
        let label = path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("project.wtskin")
            .to_string();
        let (tx, rx) = mpsc::channel();
        let ctx_clone = ctx.clone();
        self.status_line = format!("Loading `{label}` in background...");
        self.pending_project_load = Some((label, rx));
        std::thread::spawn(move || {
            let res = SkinProject::load_wtskin(&path_buf).map_err(|e| format!("{e:#}"));
            let _ = tx.send(res);
            ctx_clone.request_repaint();
        });
    }

    fn poll_background_load(&mut self) {
        let finished = match &self.pending_project_load {
            Some((_, rx)) => match rx.try_recv() {
                Ok(res) => Some(res),
                Err(mpsc::TryRecvError::Empty) => None,
                Err(mpsc::TryRecvError::Disconnected) => {
                    Some(Err("Background loader disconnected".into()))
                }
            },
            None => None,
        };
        let Some(result) = finished else {
            return;
        };
        let label = self
            .pending_project_load
            .take()
            .map(|(l, _)| l)
            .unwrap_or_default();

        match result {
            Ok(mut proj) => {
                // Re-attach current 3D `.wtveh` or `.glb`/`.obj` model if user already loaded one
                let prev_pack = self.project.vehicle_pack.clone();
                let prev_label = self.project.mesh_label.clone();
                if proj.mesh_label.is_none() && prev_label.is_some() {
                    if let Some(pack) = prev_pack {
                        let _ = proj.attach_loaded_vehicle_pack(pack);
                    } else {
                        let mesh = self.project.mesh.clone();
                        proj.bvh = texturecraft_geom::Bvh::new(&mesh);
                        let mat_count = mesh.materials.len().max(1);
                        proj.material_to_slot = vec![Some(proj.active_slot); mat_count];
                        proj.mesh = mesh;
                        proj.mesh_label = prev_label;
                        proj.mesh_revision = proj.mesh_revision.wrapping_add(1);
                    }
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
                self.reset_uv_view();
                self.frame_camera();
            }
            Err(e) => {
                self.status_line = format!("Failed loading `{label}`: {e}");
            }
        }
    }

    fn attach_wtveh(&mut self, path: &Path) {
        if self.project.source_dir.is_none() && self.project.title == "demo_armored_camo_4k" {
            self.project.variants.clear();
        }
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

    fn brush_for_secondary(&self, use_secondary: bool) -> BrushSettings {
        let mut b = self.brush;
        if use_secondary {
            b.color = self.secondary_color;
        }
        b
    }

    fn reset_uv_view(&mut self) {
        self.uv_zoom = 1.0;
        self.uv_pan = egui::Vec2::ZERO;
    }

    fn handle_hotkeys(&mut self, ctx: &egui::Context) {
        if ctx.egui_wants_keyboard_input() {
            return;
        }
        let mut do_undo = false;
        let mut do_redo = false;
        let mut do_quick_export = false;
        let mut do_dup_layer = false;
        let mut do_merge_down = false;
        let mut do_fit_all = false;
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
            } else if cmd && i.modifiers.shift && i.key_pressed(egui::Key::D) {
                do_dup_layer = true;
            } else if cmd && i.key_pressed(egui::Key::M) {
                do_merge_down = true;
            } else if cmd && i.key_pressed(egui::Key::Num0) {
                do_fit_all = true;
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
                    self.reset_uv_view();
                } else if i.key_pressed(egui::Key::V) || i.key_pressed(egui::Key::H) {
                    self.active_tool = ActiveTool::Orbit;
                } else if i.key_pressed(egui::Key::B) {
                    self.active_tool = ActiveTool::Brush;
                } else if i.key_pressed(egui::Key::E) {
                    self.active_tool = ActiveTool::Eraser;
                } else if i.key_pressed(egui::Key::G) {
                    self.active_tool = ActiveTool::PaintBucket;
                } else if i.key_pressed(egui::Key::K) {
                    self.active_tool = ActiveTool::ColorPicker;
                } else if i.key_pressed(egui::Key::O) {
                    self.active_tool = ActiveTool::Line;
                    self.pending_3d_line_start = None;
                } else if i.key_pressed(egui::Key::S) {
                    self.active_tool = ActiveTool::Shape;
                } else if i.key_pressed(egui::Key::D) {
                    self.active_tool = ActiveTool::DecalStamp;
                } else if i.key_pressed(egui::Key::T) {
                    self.active_tool = ActiveTool::Text;
                } else if i.key_pressed(egui::Key::X) {
                    std::mem::swap(&mut self.brush.color, &mut self.secondary_color);
                    self.status_line = "Swapped Primary & Secondary colors".into();
                } else if i.key_pressed(egui::Key::OpenBracket) {
                    self.brush.radius_uv = (self.brush.radius_uv * 0.82).clamp(0.002, 0.18);
                } else if i.key_pressed(egui::Key::CloseBracket) {
                    self.brush.radius_uv = (self.brush.radius_uv * 1.22).clamp(0.002, 0.18);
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
        if do_fit_all {
            self.frame_camera();
            self.reset_uv_view();
        }
        if do_dup_layer {
            let slot_idx = self.project.active_slot;
            if let Some(layer_idx) = self
                .project
                .slots
                .get(slot_idx)
                .and_then(|s| s.active_layer)
                && self.project.duplicate_layer(slot_idx, layer_idx)
            {
                self.status_line = "Duplicated active layer".into();
            }
        }
        if do_merge_down {
            let slot_idx = self.project.active_slot;
            if let Some(layer_idx) = self
                .project
                .slots
                .get(slot_idx)
                .and_then(|s| s.active_layer)
                && self.project.merge_layer_down(slot_idx, layer_idx)
            {
                self.status_line = "Merged active layer down".into();
            }
        }
    }

    fn render_top_bar(&mut self, ui: &mut egui::Ui) {
        let top_frame = egui::Frame::new()
            .fill(theme::colors::PANEL_BG)
            .stroke(egui::Stroke::new(1.0, theme::colors::CARD_BORDER))
            .inner_margin(egui::Margin::symmetric(12, 7));

        egui::Panel::top("wt_top_bar")
            .frame(top_frame)
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;

                    // Brand chip
                    egui::Frame::new()
                        .fill(theme::colors::ACCENT_FILL)
                        .stroke(egui::Stroke::new(1.0, theme::colors::ACCENT))
                        .corner_radius(egui::CornerRadius::same(6))
                        .inner_margin(egui::Margin::symmetric(8, 3))
                        .show(ui, |ui| {
                            ui.label(
                                egui::RichText::new("WT-SkinCraft")
                                    .size(12.0)
                                    .strong()
                                    .color(theme::colors::ACCENT_TEXT),
                            );
                        });

                    ui.menu_button("File", |ui| {
                        ui.set_min_width(250.0);
                        if ui.button("Open WT Live Skin Folder...").clicked() {
                            let ctx = ui.ctx().clone();
                            ui.close();
                            if let Some(dir) = rfd::FileDialog::new()
                                .set_title("Open War Thunder Skin Folder")
                                .pick_folder()
                            {
                                self.open_skin_dir(&dir, &ctx);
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
                            let ctx = ui.ctx().clone();
                            ui.close();
                            self.open_skin_dir(Path::new("samples/JAS39A&C_Koharu_BA"), &ctx);
                        }
                        if Path::new("samples/Leopard 2A4 HK416 GFL 4K DDS").is_dir()
                            && ui.button("Sample: Leopard 2A6 HK416 (Tank)").clicked()
                        {
                            let ctx = ui.ctx().clone();
                            ui.close();
                            self.open_skin_dir(
                                Path::new("samples/Leopard 2A4 HK416 GFL 4K DDS"),
                                &ctx,
                            );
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
                                    Ok(()) => {
                                        self.status_line = format!("Saved {}", path.display())
                                    }
                                    Err(e) => self.status_line = format!("Save failed: {e:#}"),
                                }
                            }
                        }
                        if ui.button("Open Project (.wtskin)...").clicked() {
                            let ctx = ui.ctx().clone();
                            ui.close();
                            if let Some(path) = rfd::FileDialog::new()
                                .add_filter("WT SkinCraft Project", &["wtskin"])
                                .pick_file()
                            {
                                self.open_wtskin(&path, &ctx);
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

                    if ui
                        .add_enabled(self.project.can_undo(), egui::Button::new("Undo"))
                        .on_hover_text("Undo (Cmd/Ctrl+Z)")
                        .clicked()
                    {
                        self.project.undo();
                    }
                    if ui
                        .add_enabled(self.project.can_redo(), egui::Button::new("Redo"))
                        .on_hover_text("Redo (Cmd/Ctrl+Shift+Z)")
                        .clicked()
                    {
                        self.project.redo();
                    }

                    ui.separator();
                    ui.label(
                        egui::RichText::new(&self.project.title)
                            .size(12.5)
                            .strong()
                            .color(theme::colors::TEXT_PRIMARY),
                    );
                    let (kind_txt, kind_col) = match self.project.vehicle_kind {
                        SkinVehicleKind::Tank => ("TANK", theme::colors::WARNING),
                        SkinVehicleKind::Aircraft => ("AIRCRAFT", theme::colors::ACCENT),
                        SkinVehicleKind::Unknown => ("CUSTOM", theme::colors::TEXT_SECONDARY),
                    };
                    theme::badge_pill(ui, kind_txt, kind_col);

                    ui.separator();
                    // Segmented one-click channel selector pills
                    const MODE_SHORT: [(ViewMode, &str); 7] = [
                        (ViewMode::FinalPbr, "PBR"),
                        (ViewMode::Albedo, "Albedo"),
                        (ViewMode::CamoMask, "Mask"),
                        (ViewMode::Roughness, "Rough"),
                        (ViewMode::Metallic, "Metal"),
                        (ViewMode::Normals, "Normal"),
                        (ViewMode::UvChecker, "UV"),
                    ];
                    for (mode, short_label) in MODE_SHORT {
                        if theme::pill_toggle(ui, self.view_mode == mode, short_label).clicked() {
                            self.view_mode = mode;
                        }
                    }

                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.menu_button("Light", |ui| {
                            ui.set_min_width(210.0);
                            ui.label(
                                egui::RichText::new("HANGAR LIGHTING")
                                    .size(10.5)
                                    .strong()
                                    .color(theme::colors::TEXT_SECONDARY),
                            );
                            ui.add_space(4.0);
                            ui.add(
                                egui::Slider::new(
                                    &mut self.light_yaw_rad,
                                    -std::f32::consts::PI..=std::f32::consts::PI,
                                )
                                .text("Sun Yaw"),
                            );
                            ui.add(
                                egui::Slider::new(&mut self.exposure, 0.4..=2.0)
                                    .max_decimals(2)
                                    .text("Exposure"),
                            );
                        });
                        if ui
                            .button("Frame")
                            .on_hover_text("Frame vehicle (F)")
                            .clicked()
                        {
                            self.frame_camera();
                        }
                        if theme::pill_toggle(ui, self.show_2d_uv, "2D UV").clicked() {
                            self.show_2d_uv = !self.show_2d_uv;
                        }
                    });
                });
            });
    }

    fn render_left_panel(&mut self, ui: &mut egui::Ui) {
        let side_frame = egui::Frame::new()
            .fill(theme::colors::PANEL_BG)
            .stroke(egui::Stroke::new(1.0, theme::colors::CARD_BORDER))
            .inner_margin(egui::Margin::symmetric(10, 10));

        egui::Panel::left("wt_left_panel_v2")
            .default_size(272.0)
            .min_size(235.0)
            .max_size(360.0)
            .frame(side_frame)
            .show(ui, |ui| {
                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        // 1. Paint.NET-Style Tools Card (3x3 quick tool palette)
                        theme::section_card(ui, "Tools", |ui| {
                            let btn_w = ((ui.available_width() - 10.0) / 3.0).max(56.0);
                            const TOOLS: [(ActiveTool, &str, &str); 9] = [
                                (ActiveTool::Orbit, "Orbit", "Orbit / Hand Pan (V / H / Space)"),
                                (ActiveTool::Brush, "Brush", "Paintbrush (B)  ·  [ / ] size"),
                                (ActiveTool::Eraser, "Erase", "Eraser (E)  ·  [ / ] size"),
                                (ActiveTool::PaintBucket, "Fill", "Paint Bucket Flood Fill (G)"),
                                (ActiveTool::ColorPicker, "Pick", "Color Picker / Eyedropper (K)"),
                                (ActiveTool::Line, "Line", "Straight Line / Stripe (O)"),
                                (ActiveTool::Shape, "Shape", "Rectangle / Ellipse (S)"),
                                (ActiveTool::DecalStamp, "Decal", "2D / 3D Image Decal (D)"),
                                (ActiveTool::Text, "Text", "Sharp Vector Text Stamp (T)"),
                            ];
                            egui::Grid::new("paintnet_tool_grid")
                                .num_columns(3)
                                .spacing([5.0, 5.0])
                                .show(ui, |ui| {
                                    for (i, (tool, label, tip)) in TOOLS.iter().copied().enumerate()
                                    {
                                        let selected = self.active_tool == tool;
                                        let fill = if selected {
                                            theme::colors::ACCENT_FILL
                                        } else {
                                            theme::colors::WIDGET_BG
                                        };
                                        let stroke = if selected {
                                            egui::Stroke::new(1.0, theme::colors::ACCENT)
                                        } else {
                                            egui::Stroke::new(1.0, theme::colors::CARD_BORDER)
                                        };
                                        let txt = if selected {
                                            theme::colors::ACCENT_TEXT
                                        } else {
                                            theme::colors::TEXT_SECONDARY
                                        };
                                        if ui
                                            .add_sized(
                                                [btn_w, 26.0],
                                                egui::Button::new(
                                                    egui::RichText::new(label)
                                                        .size(11.5)
                                                        .strong()
                                                        .color(txt),
                                                )
                                                .fill(fill)
                                                .stroke(stroke)
                                                .corner_radius(egui::CornerRadius::same(6)),
                                            )
                                            .on_hover_text(tip)
                                            .clicked()
                                        {
                                            self.active_tool = tool;
                                            self.pending_3d_line_start = None;
                                        }
                                        if i % 3 == 2 {
                                            ui.end_row();
                                        }
                                    }
                                });

                            ui.add_space(6.0);
                            match self.active_tool {
                                ActiveTool::Orbit => {
                                    egui::Grid::new("orbit_tips_grid")
                                        .num_columns(2)
                                        .spacing([10.0, 4.0])
                                        .show(ui, |ui| {
                                            for (key, desc) in [
                                                ("Left Drag", "Orbit 3D / Pan 2D"),
                                                ("Right Drag", "Orbit 3D / Secondary"),
                                                ("Scroll", "Zoom 3D & 2D UV"),
                                                ("Hold Space", "Temp Orbit / Pan"),
                                                ("X  ·  [ / ]", "Swap Color · Size"),
                                                ("Keys 1–7", "Solo PBR channels"),
                                            ] {
                                                ui.label(
                                                    egui::RichText::new(key)
                                                        .size(10.5)
                                                        .monospace()
                                                        .color(theme::colors::ACCENT_TEXT),
                                                );
                                                ui.label(
                                                    egui::RichText::new(desc)
                                                        .size(11.0)
                                                        .color(theme::colors::TEXT_SECONDARY),
                                                );
                                                ui.end_row();
                                            }
                                        });
                                }
                                ActiveTool::Brush | ActiveTool::Eraser | ActiveTool::Line => {
                                    egui::Grid::new("brush_props_grid")
                                        .num_columns(2)
                                        .spacing([8.0, 5.0])
                                        .show(ui, |ui| {
                                            ui.label(if self.active_tool == ActiveTool::Line {
                                                "Width"
                                            } else {
                                                "Radius"
                                            });
                                            ui.add(
                                                egui::Slider::new(
                                                    &mut self.brush.radius_uv,
                                                    0.002..=0.18,
                                                )
                                                .max_decimals(3),
                                            );
                                            ui.end_row();

                                            ui.label("Hardness");
                                            ui.add(egui::Slider::new(
                                                &mut self.brush.hardness,
                                                0.0..=1.0,
                                            ));
                                            ui.end_row();

                                            ui.label("Opacity");
                                            ui.add(egui::Slider::new(
                                                &mut self.brush.opacity,
                                                0.05..=1.0,
                                            ));
                                            ui.end_row();
                                        });
                                    ui.add_space(4.0);
                                    if self.active_tool != ActiveTool::Line {
                                        ui.checkbox(
                                            &mut self.brush.symmetry_x,
                                            "Mirror Symmetry (X = 0)",
                                        );
                                    } else {
                                        ui.label(
                                            egui::RichText::new(
                                                "2D: Drag to draw line · 3D: Click start then end.",
                                            )
                                            .size(10.5)
                                            .color(theme::colors::TEXT_SECONDARY),
                                        );
                                    }
                                    ui.label(
                                        egui::RichText::new(
                                            "[ / ] size · Right-drag 2D = Secondary · Space = Pan",
                                        )
                                        .size(10.0)
                                        .color(theme::colors::TEXT_MUTED),
                                    );
                                }
                                ActiveTool::PaintBucket => {
                                    egui::Grid::new("fill_props_grid")
                                        .num_columns(2)
                                        .spacing([8.0, 5.0])
                                        .show(ui, |ui| {
                                            ui.label("Tolerance");
                                            ui.add(
                                                egui::Slider::new(
                                                    &mut self.fill_tolerance_pct,
                                                    0.0..=100.0,
                                                )
                                                .suffix("%")
                                                .max_decimals(0),
                                            );
                                            ui.end_row();
                                            ui.label("Opacity");
                                            ui.add(egui::Slider::new(
                                                &mut self.brush.opacity,
                                                0.05..=1.0,
                                            ));
                                            ui.end_row();
                                        });
                                    ui.add_space(4.0);
                                    ui.checkbox(
                                        &mut self.brush.symmetry_x,
                                        "Mirror Symmetry (X = 0)",
                                    );
                                    ui.label(
                                        egui::RichText::new(
                                            "Click 3D model or 2D UV to flood-fill matching area.",
                                        )
                                        .size(10.5)
                                        .color(theme::colors::TEXT_SECONDARY),
                                    );
                                }
                                ActiveTool::ColorPicker => {
                                    ui.label(
                                        egui::RichText::new(
                                            "Click any point on the 3D vehicle or 2D UV canvas to sample color.\nLeft-click → Primary  ·  Right-click → Secondary",
                                        )
                                        .size(11.0)
                                        .color(theme::colors::TEXT_SECONDARY),
                                    );
                                }
                                ActiveTool::Shape => {
                                    ui.horizontal(|ui| {
                                        if theme::pill_toggle(
                                            ui,
                                            self.shape_kind == ShapeKind::Rectangle,
                                            "Rectangle",
                                        )
                                        .clicked()
                                        {
                                            self.shape_kind = ShapeKind::Rectangle;
                                        }
                                        if theme::pill_toggle(
                                            ui,
                                            self.shape_kind == ShapeKind::Ellipse,
                                            "Ellipse",
                                        )
                                        .clicked()
                                        {
                                            self.shape_kind = ShapeKind::Ellipse;
                                        }
                                    });
                                    ui.add_space(4.0);
                                    ui.checkbox(&mut self.shape_filled, "Filled Shape");
                                    egui::Grid::new("shape_props_grid")
                                        .num_columns(2)
                                        .spacing([8.0, 5.0])
                                        .show(ui, |ui| {
                                            if !self.shape_filled {
                                                ui.label("Outline");
                                                ui.add(
                                                    egui::Slider::new(
                                                        &mut self.brush.radius_uv,
                                                        0.002..=0.12,
                                                    )
                                                    .max_decimals(3),
                                                );
                                                ui.end_row();
                                            }
                                            ui.label("Opacity");
                                            ui.add(egui::Slider::new(
                                                &mut self.brush.opacity,
                                                0.05..=1.0,
                                            ));
                                            ui.end_row();
                                        });
                                    ui.label(
                                        egui::RichText::new(
                                            "Drag on 2D UV canvas (Right-drag = Secondary color).",
                                        )
                                        .size(10.5)
                                        .color(theme::colors::TEXT_SECONDARY),
                                    );
                                }
                                ActiveTool::DecalStamp => {
                                    ui.checkbox(
                                        &mut self.decal_project_3d,
                                        "3D Frustum Projection (Seam-Free)",
                                    );
                                    if self.decal_project_3d {
                                        ui.checkbox(
                                            &mut self.decal_mirror_x,
                                            "Mirror Across X = 0",
                                        );
                                        ui.checkbox(
                                            &mut self.decal_span_all_parts,
                                            "Span All Parts (Hull + Turret)",
                                        );
                                    }
                                    ui.add_space(4.0);
                                    let load_clicked = ui
                                        .add_sized(
                                            [ui.available_width(), 28.0],
                                            egui::Button::new(
                                                egui::RichText::new(
                                                    "Load Decal Image (PNG/WEBP)...",
                                                )
                                                .size(12.0)
                                                .strong()
                                                .color(egui::Color32::WHITE),
                                            )
                                            .fill(theme::colors::ACCENT)
                                            .stroke(egui::Stroke::new(
                                                1.0,
                                                egui::Color32::from_rgb(96, 165, 250),
                                            ))
                                            .corner_radius(egui::CornerRadius::same(6)),
                                        )
                                        .clicked();
                                    if load_clicked
                                        && let Some(path) = rfd::FileDialog::new()
                                            .add_filter(
                                                "Images",
                                                &["png", "webp", "tga", "jpg", "jpeg"],
                                            )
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
                                                self.pending_decal =
                                                    Some(PendingDecal { name, image: img });
                                            }
                                            Err(e) => {
                                                self.status_line =
                                                    format!("Failed loading decal: {e:#}");
                                            }
                                        }
                                    }
                                    ui.add_space(3.0);
                                    if let Some(d) = &self.pending_decal {
                                        ui.horizontal(|ui| {
                                            theme::badge_pill(ui, "READY", theme::colors::SUCCESS);
                                            ui.label(
                                                egui::RichText::new(format!(
                                                    "{} ({}×{})",
                                                    d.name, d.image.width, d.image.height
                                                ))
                                                .size(11.5),
                                            );
                                        });
                                        ui.label(
                                            egui::RichText::new(
                                                "Click on 3D mesh or 2D UV to place decal.",
                                            )
                                            .size(11.0)
                                            .color(theme::colors::TEXT_SECONDARY),
                                        );
                                    } else {
                                        ui.label(
                                            egui::RichText::new(
                                                "Load a PNG/WEBP emblem, roundel, or artwork to project onto the vehicle.",
                                            )
                                            .size(11.0)
                                            .color(theme::colors::TEXT_SECONDARY),
                                        );
                                    }
                                }
                                ActiveTool::Text => {
                                    ui.checkbox(
                                        &mut self.decal_project_3d,
                                        "3D Frustum Projection (Seam-Free)",
                                    );
                                    if self.decal_project_3d {
                                        ui.checkbox(
                                            &mut self.decal_mirror_x,
                                            "Mirror Across X = 0",
                                        );
                                        ui.checkbox(
                                            &mut self.decal_span_all_parts,
                                            "Span All Parts",
                                        );
                                    }
                                    ui.add_space(4.0);
                                    ui.add(
                                        egui::TextEdit::singleline(&mut self.text_input)
                                            .hint_text("Enter crisp stencil text...")
                                            .desired_width(f32::INFINITY),
                                    );
                                    ui.add_space(4.0);
                                    egui::Grid::new("text_tool_grid")
                                        .num_columns(2)
                                        .spacing([8.0, 4.0])
                                        .show(ui, |ui| {
                                            ui.label("Font");
                                            egui::ComboBox::from_id_salt("text_font_combo")
                                                .selected_text(&self.text_font)
                                                .width(ui.available_width())
                                                .show_ui(ui, |ui| {
                                                    for preset in available_font_presets() {
                                                        ui.selectable_value(
                                                            &mut self.text_font,
                                                            (*preset).to_string(),
                                                            *preset,
                                                        );
                                                    }
                                                });
                                            ui.end_row();

                                            ui.label("Size px");
                                            ui.add(egui::Slider::new(
                                                &mut self.text_size_px,
                                                32.0..=420.0,
                                            ));
                                            ui.end_row();

                                            ui.label("Outline");
                                            ui.add(egui::Slider::new(
                                                &mut self.text_outline_px,
                                                0.0..=48.0,
                                            ));
                                            ui.end_row();

                                            ui.label("Outline #");
                                            ui.color_edit_button_srgb(&mut self.text_outline_color);
                                            ui.end_row();

                                            ui.label("Spacing");
                                            ui.add(egui::Slider::new(
                                                &mut self.text_spacing_px,
                                                -10.0..=60.0,
                                            ));
                                            ui.end_row();

                                            ui.label("Italic °");
                                            ui.add(egui::Slider::new(
                                                &mut self.text_italic_deg,
                                                -25.0..=25.0,
                                            ));
                                            ui.end_row();
                                        });
                                    ui.label(
                                        egui::RichText::new(
                                            "Uses Primary color for fill. Click 3D model or 2D UV to stamp sharp vector text.",
                                        )
                                        .size(10.5)
                                        .color(theme::colors::TEXT_SECONDARY),
                                    );
                                }
                            }
                        });

                        // 2. Paint.NET Colors & PBR Channels Card
                        theme::section_card(ui, "Colors & PBR Channels", |ui| {
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = 6.0;
                                ui.label(
                                    egui::RichText::new("Pri")
                                        .size(11.0)
                                        .color(theme::colors::TEXT_SECONDARY),
                                );
                                ui.color_edit_button_srgb(&mut self.brush.color);
                                ui.label(
                                    egui::RichText::new("Sec")
                                        .size(11.0)
                                        .color(theme::colors::TEXT_SECONDARY),
                                );
                                ui.color_edit_button_srgb(&mut self.secondary_color);
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        if ui
                                            .small_button("B/W")
                                            .on_hover_text("Reset Primary=Black, Secondary=White")
                                            .clicked()
                                        {
                                            self.brush.color = [22, 24, 28];
                                            self.secondary_color = [242, 244, 246];
                                        }
                                        if ui
                                            .small_button("Swap")
                                            .on_hover_text("Swap Primary & Secondary (X)")
                                            .clicked()
                                        {
                                            std::mem::swap(
                                                &mut self.brush.color,
                                                &mut self.secondary_color,
                                            );
                                        }
                                    },
                                );
                            });

                            ui.add_space(5.0);
                            // 8x2 Quick Swatch Grid (Left-click = Primary, Right-click = Secondary)
                            let sw_size = ((ui.available_width() - 28.0) / 8.0).clamp(16.0, 26.0);
                            egui::Grid::new("paintnet_swatches_grid")
                                .num_columns(8)
                                .spacing([4.0, 4.0])
                                .show(ui, |ui| {
                                    for (i, rgb) in QUICK_SWATCHES.iter().copied().enumerate() {
                                        let col = egui::Color32::from_rgb(rgb[0], rgb[1], rgb[2]);
                                        let is_pri = self.brush.color == rgb;
                                        let is_sec = self.secondary_color == rgb;
                                        let (rect, resp) = ui.allocate_exact_size(
                                            egui::vec2(sw_size, 18.0),
                                            egui::Sense::click(),
                                        );
                                        let border = if is_pri {
                                            egui::Stroke::new(2.0, egui::Color32::WHITE)
                                        } else if is_sec {
                                            egui::Stroke::new(1.5, theme::colors::ACCENT)
                                        } else {
                                            egui::Stroke::new(1.0, theme::colors::CARD_BORDER)
                                        };
                                        ui.painter().rect(
                                            rect,
                                            egui::CornerRadius::same(4),
                                            col,
                                            border,
                                            egui::StrokeKind::Inside,
                                        );
                                        if resp.clicked_by(egui::PointerButton::Primary) {
                                            self.brush.color = rgb;
                                        } else if resp.clicked_by(egui::PointerButton::Secondary) {
                                            self.secondary_color = rgb;
                                        }
                                        resp.on_hover_text(format!(
                                            "RGB({}, {}, {}) · L-click: Primary · R-click: Secondary",
                                            rgb[0], rgb[1], rgb[2]
                                        ));
                                        if i % 8 == 7 {
                                            ui.end_row();
                                        }
                                    }
                                });

                            ui.add_space(4.0);
                            ui.separator();
                            ui.horizontal_wrapped(|ui| {
                                ui.checkbox(&mut self.brush.paint_color, "Albedo");
                                ui.checkbox(&mut self.brush.paint_roughness, "Rough");
                                ui.checkbox(&mut self.brush.paint_metallic, "Metal");
                                ui.checkbox(&mut self.brush.paint_camo_mask, "Camo Mask");
                            });
                            if self.brush.paint_roughness {
                                ui.add(
                                    egui::Slider::new(&mut self.brush.roughness, 0..=255)
                                        .text("Roughness"),
                                );
                            }
                            if self.brush.paint_metallic {
                                ui.add(
                                    egui::Slider::new(&mut self.brush.metallic, 0..=255)
                                        .text("Metallic"),
                                );
                            }
                            if self.brush.paint_camo_mask {
                                ui.add(
                                    egui::Slider::new(&mut self.brush.camo_passthrough, 0..=255)
                                        .text("Camo Pass"),
                                );
                            }
                        });

                        // 2. Texture Slots Card
                        theme::section_card(ui, "Texture Slots", |ui| {
                            let mut chosen = self.project.active_slot;
                            let mut stock_accessory_count = 0usize;
                            for (idx, slot) in self.project.slots.iter().enumerate() {
                                if slot.is_stock_accessory {
                                    stock_accessory_count += 1;
                                    continue;
                                }
                                let selected = idx == chosen;
                                let row_fill = if selected {
                                    theme::colors::ACCENT_FILL
                                } else {
                                    theme::colors::WIDGET_BG
                                };
                                let row_stroke = if selected {
                                    egui::Stroke::new(1.0, theme::colors::ACCENT)
                                } else {
                                    egui::Stroke::new(1.0, theme::colors::CARD_BORDER)
                                };
                                egui::Frame::new()
                                    .fill(row_fill)
                                    .stroke(row_stroke)
                                    .corner_radius(egui::CornerRadius::same(6))
                                    .inner_margin(egui::Margin::symmetric(8, 5))
                                    .show(ui, |ui| {
                                        ui.set_width(ui.available_width());
                                        ui.horizontal(|ui| {
                                            let label_color = if selected {
                                                theme::colors::ACCENT_TEXT
                                            } else {
                                                theme::colors::TEXT_PRIMARY
                                            };
                                            let resp = ui.add(
                                                egui::Button::new(
                                                    egui::RichText::new(&slot.label)
                                                        .size(12.0)
                                                        .color(label_color),
                                                )
                                                .frame(false),
                                            );
                                            if resp.clicked() {
                                                chosen = idx;
                                            }
                                            ui.with_layout(
                                                egui::Layout::right_to_left(egui::Align::Center),
                                                |ui| {
                                                    ui.label(
                                                        egui::RichText::new(format!(
                                                            "{}×{}",
                                                            slot.width, slot.height
                                                        ))
                                                        .size(10.5)
                                                        .monospace()
                                                        .color(theme::colors::TEXT_MUTED),
                                                    );
                                                },
                                            );
                                        });
                                    });
                                ui.add_space(3.0);
                            }

                            if stock_accessory_count > 0 {
                                ui.label(
                                    egui::RichText::new(format!(
                                        "+ {stock_accessory_count} stock vehicle part(s)"
                                    ))
                                    .size(10.5)
                                    .color(theme::colors::TEXT_MUTED),
                                );
                            }

                            if chosen != self.project.active_slot {
                                self.project.active_slot = chosen;
                                // When using the preview orb (no `.wtveh` / external mesh), remap orb material to the selected slot!
                                if self.project.mesh_label.is_none() {
                                    self.project.material_to_slot.fill(Some(chosen));
                                    self.project.mesh_revision =
                                        self.project.mesh_revision.wrapping_add(1);
                                }
                                self.uv_preview_cache = None;
                            }

                            if let Some(slot) =
                                self.project.slots.get_mut(self.project.active_slot)
                            {
                                ui.add_space(3.0);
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
                            if self.project.mesh_label.is_some()
                                && !self.project.mesh.materials.is_empty()
                            {
                                ui.add_space(4.0);
                                let mat_names: Vec<String> = self.project.mesh.materials.clone();
                                let slot_labels: Vec<String> = self
                                    .project
                                    .slots
                                    .iter()
                                    .map(|s| s.label.clone())
                                    .collect();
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
                                            ui.label(
                                                egui::RichText::new(format!(
                                                    "[{mat_idx}] {mat_name}"
                                                ))
                                                .size(11.0)
                                                .color(theme::colors::TEXT_SECONDARY),
                                            );
                                            let mut next = current;
                                            egui::ComboBox::from_id_salt(("mat_bind", mat_idx))
                                                .width(ui.available_width() - 4.0)
                                                .selected_text(current_label)
                                                .show_ui(ui, |ui| {
                                                    ui.selectable_value(
                                                        &mut next,
                                                        None,
                                                        "(Unbound)",
                                                    );
                                                    for (s_idx, s_label) in
                                                        slot_labels.iter().enumerate()
                                                    {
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
                                    self.status_line =
                                        format!("Rebound mesh material [{mat_idx}]");
                                }
                            }
                        });

                        // 3. Procedural Camo Card (2-column compact preset grid)
                        theme::section_card(ui, "Procedural Camo", |ui| {
                            let col_w = ((ui.available_width() - 6.0) / 2.0).max(80.0);
                            egui::Grid::new("camo_presets_grid")
                                .num_columns(2)
                                .spacing([6.0, 5.0])
                                .show(ui, |ui| {
                                    for (i, preset) in CamoPreset::ALL.iter().copied().enumerate() {
                                        if ui
                                            .add_sized(
                                                [col_w, 26.0],
                                                egui::Button::new(
                                                    egui::RichText::new(format!(
                                                        "+ {}",
                                                        preset.label()
                                                    ))
                                                    .size(11.5),
                                                ),
                                            )
                                            .clicked()
                                        {
                                            let active = self.project.active_slot;
                                            self.project.push_undo_for_slot(active);
                                            if let Some(slot) = self.project.slots.get_mut(active) {
                                                slot.layers
                                                    .push(SkinLayer::new_procedural_camo(preset));
                                                slot.active_layer = Some(slot.layers.len() - 1);
                                                slot.recomposite();
                                            }
                                        }
                                        if i % 2 == 1 {
                                            ui.end_row();
                                        }
                                    }
                                });
                        });

                        // 4. Smart Weathering Card
                        theme::section_card(ui, "Smart Weathering", |ui| {
                            let is_baked = self
                                .project
                                .slots
                                .get(self.project.active_slot)
                                .is_some_and(|s| s.baked_maps.is_some());

                            ui.horizontal(|ui| {
                                if theme::accent_button(ui, "Bake Mesh Maps").clicked() {
                                    let n = self.project.bake_all_slot_maps(1024, 12);
                                    self.status_line = format!(
                                        "Baked AO, Curvature, Height & World-Space maps for {n} slot(s)."
                                    );
                                }
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        if is_baked {
                                            theme::badge_pill(
                                                ui,
                                                "BAKED",
                                                theme::colors::SUCCESS,
                                            );
                                        } else {
                                            theme::badge_pill(
                                                ui,
                                                "UNBAKED",
                                                theme::colors::TEXT_MUTED,
                                            );
                                        }
                                    },
                                );
                            });

                            ui.add_space(6.0);
                            let col_w = ((ui.available_width() - 6.0) / 2.0).max(80.0);
                            egui::Grid::new("weathering_presets_grid")
                                .num_columns(2)
                                .spacing([6.0, 5.0])
                                .show(ui, |ui| {
                                    for (i, wkind) in
                                        WeatheringKind::ALL.iter().copied().enumerate()
                                    {
                                        if ui
                                            .add_sized(
                                                [col_w, 26.0],
                                                egui::Button::new(
                                                    egui::RichText::new(format!(
                                                        "+ {}",
                                                        wkind.label()
                                                    ))
                                                    .size(11.5),
                                                ),
                                            )
                                            .clicked()
                                        {
                                            let active = self.project.active_slot;
                                            if self
                                                .project
                                                .slots
                                                .get(active)
                                                .is_some_and(|s| s.baked_maps.is_none())
                                            {
                                                self.project.bake_all_slot_maps(1024, 12);
                                            }
                                            self.project.push_undo_for_slot(active);
                                            if let Some(slot) = self.project.slots.get_mut(active) {
                                                slot.layers
                                                    .push(SkinLayer::new_smart_weathering(wkind));
                                                slot.active_layer = Some(slot.layers.len() - 1);
                                                slot.recomposite();
                                            }
                                        }
                                        if i % 2 == 1 {
                                            ui.end_row();
                                        }
                                    }
                                });
                        });
                    });
            });
    }

    fn render_right_panel(&mut self, ui: &mut egui::Ui) {
        let side_frame = egui::Frame::new()
            .fill(theme::colors::PANEL_BG)
            .stroke(egui::Stroke::new(1.0, theme::colors::CARD_BORDER))
            .inner_margin(egui::Margin::symmetric(10, 10));

        egui::Panel::right("wt_right_panel")
            .default_size(300.0)
            .min_size(255.0)
            .frame(side_frame)
            .show(ui, |ui| {
                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        // 1. Tank Camo Preview Card
                        theme::section_card(ui, "Tank Camo Preview", |ui| {
                            ui.checkbox(
                                &mut self.project.camo_preview.enabled,
                                "Live Tank Camo Compositor",
                            );
                            if self.project.camo_preview.enabled {
                                ui.add_space(4.0);
                                egui::Grid::new("camo_preview_grid")
                                    .num_columns(2)
                                    .spacing([8.0, 5.0])
                                    .show(ui, |ui| {
                                        ui.label("Scale");
                                        ui.add(egui::Slider::new(
                                            &mut self.project.camo_preview.scale,
                                            0.4..=2.5,
                                        ));
                                        ui.end_row();
                                        ui.label("Rotation °");
                                        ui.add(egui::Slider::new(
                                            &mut self.project.camo_preview.rotation_deg,
                                            -180.0..=180.0,
                                        ));
                                        ui.end_row();
                                        ui.label("Wear");
                                        ui.add(egui::Slider::new(
                                            &mut self.project.camo_preview.wear,
                                            0.0..=1.0,
                                        ));
                                        ui.end_row();
                                    });
                            }
                        });

                        // 2. Paint.NET-Style Layers Card
                        let active_slot = self.project.active_slot;
                        let mut remove_idx: Option<usize> = None;
                        let mut sync_layer_idx: Option<usize> = None;
                        let mut layer_action: Option<(&'static str, usize)> = None;

                        theme::section_card(ui, "Layer Stack", |ui| {
                            if let Some(slot) = self.project.slots.get_mut(active_slot) {
                                let cur_active = slot.active_layer;
                                let layer_count = slot.layers.len();
                                let can_up = cur_active.is_some_and(|i| i + 1 < layer_count);
                                let can_dn = cur_active.is_some_and(|i| i > 0);
                                let can_dup = cur_active.is_some();
                                let can_merge = cur_active.is_some_and(|i| {
                                    i > 0
                                        && matches!(
                                            slot.layers[i].kind,
                                            SkinLayerKind::Paint { .. }
                                        )
                                        && matches!(
                                            slot.layers[i - 1].kind,
                                            SkinLayerKind::Paint { .. }
                                        )
                                });

                                ui.horizontal(|ui| {
                                    ui.spacing_mut().item_spacing.x = 4.0;
                                    if ui
                                        .small_button("+ New")
                                        .on_hover_text("Add new Paint layer")
                                        .clicked()
                                    {
                                        let name = format!("Paint Layer {}", slot.layers.len() + 1);
                                        slot.layers.push(SkinLayer::new_paint(
                                            name,
                                            slot.width,
                                            slot.height,
                                        ));
                                        slot.active_layer = Some(slot.layers.len() - 1);
                                    }
                                    if ui
                                        .add_enabled(can_dup, egui::Button::new("Dup").small())
                                        .on_hover_text("Duplicate layer (Cmd/Ctrl+Shift+D)")
                                        .clicked()
                                        && let Some(i) = cur_active
                                    {
                                        layer_action = Some(("dup", i));
                                    }
                                    if ui
                                        .add_enabled(can_merge, egui::Button::new("Merge").small())
                                        .on_hover_text("Merge Paint layer down (Cmd/Ctrl+M)")
                                        .clicked()
                                        && let Some(i) = cur_active
                                    {
                                        layer_action = Some(("merge", i));
                                    }
                                    if ui
                                        .add_enabled(can_up, egui::Button::new("Up").small())
                                        .on_hover_text("Move layer up")
                                        .clicked()
                                        && let Some(i) = cur_active
                                    {
                                        layer_action = Some(("up", i));
                                    }
                                    if ui
                                        .add_enabled(can_dn, egui::Button::new("Dn").small())
                                        .on_hover_text("Move layer down")
                                        .clicked()
                                        && let Some(i) = cur_active
                                    {
                                        layer_action = Some(("dn", i));
                                    }
                                });
                                ui.add_space(4.0);

                                let mut dirty = false;
                                for idx in (0..slot.layers.len()).rev() {
                                    let is_active = slot.active_layer == Some(idx);
                                    let (tag, tag_col) = match &slot.layers[idx].kind {
                                        SkinLayerKind::Paint { .. } => {
                                            ("PAINT", theme::colors::ACCENT)
                                        }
                                        SkinLayerKind::Decal { .. } => {
                                            ("DECAL", theme::colors::PURPLE)
                                        }
                                        SkinLayerKind::ProjectedDecal3D { .. } => {
                                            ("3D", theme::colors::TEAL)
                                        }
                                        SkinLayerKind::ProceduralCamo { .. } => {
                                            ("CAMO", theme::colors::SUCCESS)
                                        }
                                        SkinLayerKind::SmartWeathering { .. } => {
                                            ("WEAR", theme::colors::WARNING)
                                        }
                                    };
                                    let row_fill = if is_active {
                                        theme::colors::ACCENT_FILL
                                    } else {
                                        theme::colors::WIDGET_BG
                                    };
                                    let row_stroke = if is_active {
                                        egui::Stroke::new(1.0, theme::colors::ACCENT)
                                    } else {
                                        egui::Stroke::new(1.0, theme::colors::CARD_BORDER)
                                    };
                                    egui::Frame::new()
                                        .fill(row_fill)
                                        .stroke(row_stroke)
                                        .corner_radius(egui::CornerRadius::same(6))
                                        .inner_margin(egui::Margin::symmetric(7, 4))
                                        .show(ui, |ui| {
                                            ui.set_width(ui.available_width());
                                            ui.horizontal(|ui| {
                                                ui.spacing_mut().item_spacing.x = 6.0;
                                                if ui
                                                    .checkbox(&mut slot.layers[idx].visible, "")
                                                    .changed()
                                                {
                                                    dirty = true;
                                                    sync_layer_idx = Some(idx);
                                                }
                                                theme::badge_pill(ui, tag, tag_col);
                                                let name_w =
                                                    (ui.available_width() - 26.0).max(40.0);
                                                let name_clicked = ui
                                                    .allocate_ui_with_layout(
                                                        egui::vec2(name_w, 18.0),
                                                        egui::Layout::left_to_right(
                                                            egui::Align::Center,
                                                        ),
                                                        |ui| {
                                                            ui.add(
                                                                egui::Label::new(
                                                                    egui::RichText::new(
                                                                        &slot.layers[idx].name,
                                                                    )
                                                                    .size(11.5)
                                                                    .color(if is_active {
                                                                        theme::colors::ACCENT_TEXT
                                                                    } else {
                                                                        theme::colors::TEXT_PRIMARY
                                                                    }),
                                                                )
                                                                .truncate()
                                                                .sense(egui::Sense::click()),
                                                            )
                                                            .clicked()
                                                        },
                                                    )
                                                    .inner;
                                                if name_clicked {
                                                    slot.active_layer = Some(idx);
                                                }
                                                ui.with_layout(
                                                    egui::Layout::right_to_left(
                                                        egui::Align::Center,
                                                    ),
                                                    |ui| {
                                                        if ui
                                                            .small_button("×")
                                                            .on_hover_text("Delete layer")
                                                            .clicked()
                                                        {
                                                            remove_idx = Some(idx);
                                                        }
                                                    },
                                                );
                                            });
                                        });
                                }

                                if let Some(active_idx) = slot.active_layer
                                    && let Some(layer) = slot.layers.get_mut(active_idx)
                                {
                                    ui.add_space(8.0);
                                    ui.separator();
                                    ui.add_space(4.0);
                                    ui.label(
                                        egui::RichText::new(&layer.name)
                                            .size(12.0)
                                            .strong()
                                            .color(theme::colors::TEXT_PRIMARY),
                                    );
                                    ui.add_space(4.0);
                                    let mut edited_active = false;
                                    egui::Grid::new("layer_opacity_grid")
                                        .num_columns(2)
                                        .spacing([8.0, 4.0])
                                        .min_col_width(64.0)
                                        .show(ui, |ui| {
                                            ui.label("Blend");
                                            egui::ComboBox::from_id_salt("layer_blend_combo")
                                                .width(128.0)
                                                .selected_text(layer.blend_mode.label())
                                                .show_ui(ui, |ui| {
                                                    for mode in LayerBlendMode::ALL {
                                                        if ui
                                                            .selectable_value(
                                                                &mut layer.blend_mode,
                                                                mode,
                                                                mode.label(),
                                                            )
                                                            .changed()
                                                        {
                                                            dirty = true;
                                                            edited_active = true;
                                                        }
                                                    }
                                                });
                                            ui.end_row();
                                            ui.label("Opacity");
                                            if ui
                                                .add(egui::Slider::new(
                                                    &mut layer.opacity,
                                                    0.0..=1.0,
                                                ))
                                                .changed()
                                            {
                                                dirty = true;
                                                edited_active = true;
                                            }
                                            ui.end_row();
                                        });
                                    match &mut layer.kind {
                                        SkinLayerKind::Decal {
                                            center_uv,
                                            scale_uv,
                                            rotation_deg,
                                            block_tank_camo,
                                            ..
                                        } => {
                                            egui::Grid::new("decal_uv_grid")
                                                .num_columns(2)
                                                .spacing([8.0, 4.0])
                                                .min_col_width(64.0)
                                                .show(ui, |ui| {
                                                    ui.label("Center U");
                                                    dirty |= ui
                                                        .add(egui::Slider::new(
                                                            &mut center_uv[0],
                                                            0.0..=1.0,
                                                        ))
                                                        .changed();
                                                    ui.end_row();
                                                    ui.label("Center V");
                                                    dirty |= ui
                                                        .add(egui::Slider::new(
                                                            &mut center_uv[1],
                                                            0.0..=1.0,
                                                        ))
                                                        .changed();
                                                    ui.end_row();
                                                    ui.label("Scale W");
                                                    dirty |= ui
                                                        .add(egui::Slider::new(
                                                            &mut scale_uv[0],
                                                            0.02..=1.5,
                                                        ))
                                                        .changed();
                                                    ui.end_row();
                                                    ui.label("Scale H");
                                                    dirty |= ui
                                                        .add(egui::Slider::new(
                                                            &mut scale_uv[1],
                                                            0.02..=1.5,
                                                        ))
                                                        .changed();
                                                    ui.end_row();
                                                    ui.label("Rotation °");
                                                    dirty |= ui
                                                        .add(egui::Slider::new(
                                                            rotation_deg,
                                                            -180.0..=180.0,
                                                        ))
                                                        .changed();
                                                    ui.end_row();
                                                });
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
                                            egui::Grid::new("decal_3d_grid")
                                                .num_columns(2)
                                                .spacing([8.0, 4.0])
                                                .show(ui, |ui| {
                                                    ui.label("Size W");
                                                    ch |= ui
                                                        .add(egui::Slider::new(
                                                            &mut size_m[0],
                                                            0.05..=6.0,
                                                        ))
                                                        .changed();
                                                    ui.end_row();
                                                    ui.label("Size H");
                                                    ch |= ui
                                                        .add(egui::Slider::new(
                                                            &mut size_m[1],
                                                            0.05..=6.0,
                                                        ))
                                                        .changed();
                                                    ui.end_row();
                                                    ui.label("Depth");
                                                    ch |= ui
                                                        .add(egui::Slider::new(depth_m, 0.05..=3.0))
                                                        .changed();
                                                    ui.end_row();
                                                    ui.label("Angle °");
                                                    ch |= ui
                                                        .add(egui::Slider::new(
                                                            angle_cutoff_deg,
                                                            15.0..=90.0,
                                                        ))
                                                        .changed();
                                                    ui.end_row();
                                                    ui.label("Rotation °");
                                                    ch |= ui
                                                        .add(egui::Slider::new(
                                                            rotation_deg,
                                                            -180.0..=180.0,
                                                        ))
                                                        .changed();
                                                    ui.end_row();
                                                });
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
                                            egui::Grid::new("camo_layer_grid")
                                                .num_columns(2)
                                                .spacing([8.0, 4.0])
                                                .show(ui, |ui| {
                                                    ui.label("Scale");
                                                    dirty |= ui
                                                        .add(egui::Slider::new(scale, 1.0..=24.0))
                                                        .changed();
                                                    ui.end_row();
                                                    ui.label("Seed");
                                                    dirty |= ui
                                                        .add(egui::Slider::new(seed, 0..=9999))
                                                        .changed();
                                                    ui.end_row();
                                                });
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
                                            egui::Grid::new("weather_grid")
                                                .num_columns(2)
                                                .spacing([8.0, 4.0])
                                                .show(ui, |ui| {
                                                    ui.label("Intensity");
                                                    dirty |= ui
                                                        .add(egui::Slider::new(
                                                            intensity,
                                                            0.0..=2.0,
                                                        ))
                                                        .changed();
                                                    ui.end_row();
                                                    ui.label("Threshold");
                                                    dirty |= ui
                                                        .add(egui::Slider::new(
                                                            threshold,
                                                            0.05..=0.95,
                                                        ))
                                                        .changed();
                                                    ui.end_row();
                                                    ui.label("Tint");
                                                    dirty |=
                                                        ui.color_edit_button_srgb(color).changed();
                                                    ui.end_row();
                                                });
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

                                if dirty {
                                    slot.recomposite();
                                }
                            }
                        });

                        if let Some(layer_idx) = sync_layer_idx {
                            self.project.sync_linked_decal_group(active_slot, layer_idx);
                        }
                        if let Some((act, idx)) = layer_action {
                            match act {
                                "up" => {
                                    self.project.move_layer_up(active_slot, idx);
                                }
                                "dn" => {
                                    self.project.move_layer_down(active_slot, idx);
                                }
                                "dup" => {
                                    self.project.duplicate_layer(active_slot, idx);
                                }
                                "merge" => {
                                    self.project.merge_layer_down(active_slot, idx);
                                }
                                _ => {}
                            }
                        }
                        if let Some(idx) = remove_idx {
                            self.project.remove_layer_at(active_slot, idx);
                        }

                        // 3. Multi-Variant `.blk` Card
                        theme::section_card(
                            ui,
                            &format!("BLK Variants ({})", self.project.variants.len()),
                            |ui| {
                                let mut remove_v = None;
                                for (i, v) in self.project.variants.iter().enumerate() {
                                    egui::Frame::new()
                                        .fill(theme::colors::WIDGET_BG)
                                        .stroke(egui::Stroke::new(1.0, theme::colors::CARD_BORDER))
                                        .corner_radius(egui::CornerRadius::same(5))
                                        .inner_margin(egui::Margin::symmetric(7, 3))
                                        .show(ui, |ui| {
                                            ui.horizontal(|ui| {
                                                ui.label(
                                                    egui::RichText::new(format!(
                                                        "{}.blk",
                                                        v.variant_id
                                                    ))
                                                    .size(11.5),
                                                );
                                                ui.with_layout(
                                                    egui::Layout::right_to_left(
                                                        egui::Align::Center,
                                                    ),
                                                    |ui| {
                                                        if ui.small_button("×").clicked() {
                                                            remove_v = Some(i);
                                                        }
                                                        ui.label(
                                                            egui::RichText::new(format!(
                                                                "{} maps",
                                                                v.mappings.len()
                                                            ))
                                                            .size(10.5)
                                                            .color(theme::colors::TEXT_MUTED),
                                                        );
                                                    },
                                                );
                                            });
                                        });
                                }
                                if let Some(i) = remove_v {
                                    self.project.variants.remove(i);
                                }

                                ui.add_space(4.0);
                                ui.collapsing("+ Add Sibling Variant (.blk)", |ui| {
                                    egui::Grid::new("blk_add_grid")
                                        .num_columns(2)
                                        .spacing([6.0, 4.0])
                                        .show(ui, |ui| {
                                            ui.label("ID");
                                            ui.text_edit_singleline(&mut self.new_variant_id);
                                            ui.end_row();
                                            ui.label("Old prefix");
                                            ui.text_edit_singleline(
                                                &mut self.new_variant_old_prefix,
                                            );
                                            ui.end_row();
                                            ui.label("New prefix");
                                            ui.text_edit_singleline(
                                                &mut self.new_variant_new_prefix,
                                            );
                                            ui.end_row();
                                        });
                                    if ui.button("Clone Primary Variant").clicked()
                                        && !self.new_variant_id.trim().is_empty()
                                        && let Some(base) = self.project.variants.first().cloned()
                                    {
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
                                });
                            },
                        );
                    });
            });
    }

    fn render_center_workspace(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        let canvas_frame = egui::Frame::new()
            .fill(theme::colors::CANVAS_BG)
            .inner_margin(egui::Margin::ZERO);
        egui::CentralPanel::default()
            .frame(canvas_frame)
            .show(ui, |ui| {
                let total_rect = ui.available_rect_before_wrap();
                let (rect_3d, rect_2d) = if self.show_2d_uv {
                    let split_x = total_rect.left() + total_rect.width() * 0.56;
                    let left = egui::Rect::from_min_max(
                        total_rect.min,
                        egui::pos2(split_x - 1.0, total_rect.max.y),
                    );
                    let right = egui::Rect::from_min_max(
                        egui::pos2(split_x + 1.0, total_rect.min.y),
                        total_rect.max,
                    );
                    // Crisp subtle divider between 3D and 2D panes
                    ui.painter().line_segment(
                        [
                            egui::pos2(split_x, total_rect.top()),
                            egui::pos2(split_x, total_rect.bottom()),
                        ],
                        egui::Stroke::new(1.0, theme::colors::CARD_BORDER),
                    );
                    (left, Some(right))
                } else {
                    (total_rect, None)
                };

                let space_held = ctx.input(|i| i.key_down(egui::Key::Space));

                // 1. 3D Hardware wgpu Viewport
                let resp_3d = ui.allocate_rect(rect_3d, egui::Sense::click_and_drag());
                let aspect = (rect_3d.width().max(1.0)) / (rect_3d.height().max(1.0));
                let ppp = ctx.pixels_per_point();

                // Handle 3D camera + Paint.NET-style 3D tools
                if resp_3d.hovered() {
                    let scroll = ctx.input(|i| i.smooth_scroll_delta.y);
                    if scroll.abs() > 0.01 {
                        self.camera.zoom(scroll * 0.002);
                    }
                }
                let orbiting_3d = resp_3d.dragged_by(egui::PointerButton::Secondary)
                    || ((self.active_tool == ActiveTool::Orbit || space_held)
                        && resp_3d.dragged_by(egui::PointerButton::Primary));
                if orbiting_3d {
                    let d = resp_3d.drag_delta();
                    self.camera.orbit(d.x * 0.007, d.y * 0.007);
                }
                if resp_3d.dragged_by(egui::PointerButton::Middle) {
                    let d = resp_3d.drag_delta();
                    self.camera.pan(d.x * 0.003, d.y * 0.003);
                }

                if !space_held
                    && let Some(pos) = resp_3d.interact_pointer_pos()
                {
                    let ndc_x = ((pos.x - rect_3d.left()) / rect_3d.width()) * 2.0 - 1.0;
                    let ndc_y = 1.0 - ((pos.y - rect_3d.top()) / rect_3d.height()) * 2.0;
                    let ray = self.camera.ray(Vec2::new(ndc_x, ndc_y), aspect);

                    match self.active_tool {
                        ActiveTool::Brush if resp_3d.dragged_by(egui::PointerButton::Primary) => {
                            if resp_3d.drag_started_by(egui::PointerButton::Primary)
                                && let Some((slot_idx, _, _, _)) = self.project.pick_3d(ray)
                            {
                                self.project.push_undo_for_slot(slot_idx);
                            }
                            self.project.paint_3d(ray, self.brush);
                        }
                        ActiveTool::Eraser if resp_3d.dragged_by(egui::PointerButton::Primary) => {
                            if resp_3d.drag_started_by(egui::PointerButton::Primary)
                                && let Some((slot_idx, _, _, _)) = self.project.pick_3d(ray)
                            {
                                self.project.push_undo_for_slot(slot_idx);
                            }
                            self.project.erase_3d(ray, self.brush);
                        }
                        ActiveTool::PaintBucket
                            if resp_3d.clicked_by(egui::PointerButton::Primary) =>
                        {
                            if self
                                .project
                                .flood_fill_3d(ray, self.brush, self.fill_tolerance_pct)
                            {
                                self.status_line = format!(
                                    "Flood-filled 3D region (tolerance {:.0}%)",
                                    self.fill_tolerance_pct
                                );
                            }
                        }
                        ActiveTool::ColorPicker
                            if resp_3d.clicked_by(egui::PointerButton::Primary)
                                || resp_3d.clicked_by(egui::PointerButton::Secondary) =>
                        {
                            if let Some(rgb) = self.project.pick_color_3d(ray) {
                                if resp_3d.clicked_by(egui::PointerButton::Secondary) {
                                    self.secondary_color = rgb;
                                    self.status_line = format!(
                                        "Picked Secondary RGB({}, {}, {}) from 3D surface",
                                        rgb[0], rgb[1], rgb[2]
                                    );
                                } else {
                                    self.brush.color = rgb;
                                    self.status_line = format!(
                                        "Picked Primary RGB({}, {}, {}) from 3D surface",
                                        rgb[0], rgb[1], rgb[2]
                                    );
                                }
                            }
                        }
                        ActiveTool::Line if resp_3d.clicked_by(egui::PointerButton::Primary) => {
                            if let Some((slot_idx, _, _, uv)) = self.project.pick_3d(ray) {
                                let uv_wrap = Vec2::new(uv.x.rem_euclid(1.0), uv.y.rem_euclid(1.0));
                                if let Some((start_slot, start_uv)) =
                                    self.pending_3d_line_start.take()
                                    && start_slot == slot_idx
                                {
                                    self.project.push_undo_for_slot(slot_idx);
                                    if let Some(slot) = self.project.slots.get_mut(slot_idx) {
                                        slot.paint_uv_line(start_uv, uv_wrap, self.brush, false);
                                    }
                                    self.status_line = "Drew straight 3D line".into();
                                } else {
                                    self.pending_3d_line_start = Some((slot_idx, uv_wrap));
                                    self.status_line =
                                        "Line start set — click end point on 3D model".into();
                                }
                            }
                        }
                        ActiveTool::DecalStamp
                            if resp_3d.clicked_by(egui::PointerButton::Primary) =>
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
                                } else if let Some((slot_idx, _, _, uv)) =
                                    self.project.pick_3d(ray)
                                {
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
                                        self.status_line =
                                            format!("Stamped UV decal `{name}` in 3D!");
                                    }
                                }
                            }
                        }
                        ActiveTool::Text if resp_3d.clicked_by(egui::PointerButton::Primary) => {
                            let label = self.text_input.trim().to_string();
                            if !label.is_empty() {
                                let style = TextStyle {
                                    font: self.text_font.clone(),
                                    font_size_px: self.text_size_px,
                                    fill_color: [
                                        self.brush.color[0],
                                        self.brush.color[1],
                                        self.brush.color[2],
                                        255,
                                    ],
                                    outline_color: [
                                        self.text_outline_color[0],
                                        self.text_outline_color[1],
                                        self.text_outline_color[2],
                                        255,
                                    ],
                                    outline_width_px: self.text_outline_px,
                                    letter_spacing_px: self.text_spacing_px,
                                    italic_deg: self.text_italic_deg,
                                    align: TextAlign::Center,
                                    ..Default::default()
                                };
                                match render_text_rgba(&label, &style) {
                                    Ok(img) => {
                                        if self.decal_project_3d {
                                            if let Some(slots) = self.project.project_decal_3d(
                                                ray,
                                                &label,
                                                img,
                                                self.decal_mirror_x,
                                                self.decal_span_all_parts,
                                            ) {
                                                self.status_line = format!(
                                                    "Projected vector text `{label}` onto {} part(s)!",
                                                    slots.len()
                                                );
                                            }
                                        } else if let Some((slot_idx, _, _, uv)) =
                                            self.project.pick_3d(ray)
                                        {
                                            self.project.push_undo_for_slot(slot_idx);
                                            if let Some(slot) = self.project.slots.get_mut(slot_idx)
                                            {
                                                slot.layers.push(SkinLayer::new_decal(
                                                    format!("Text: {label}"),
                                                    label.clone(),
                                                    img,
                                                    [uv.x.rem_euclid(1.0), uv.y.rem_euclid(1.0)],
                                                ));
                                                slot.active_layer = Some(slot.layers.len() - 1);
                                                slot.recomposite();
                                                self.project.active_slot = slot_idx;
                                                self.status_line =
                                                    format!("Stamped vector text `{label}` in 3D!");
                                            }
                                        }
                                    }
                                    Err(e) => {
                                        self.status_line = format!("Text render failed: {e:#}");
                                    }
                                }
                            }
                        }
                        _ => {}
                    }
                }

                let show_sym = matches!(
                    self.active_tool,
                    ActiveTool::Brush | ActiveTool::Eraser | ActiveTool::PaintBucket
                ) && self.brush.symmetry_x;

                let cb = self.viewport_sync.build_callback(
                    &self.project,
                    &self.camera,
                    (rect_3d.width() * ppp).round() as u32,
                    (rect_3d.height() * ppp).round() as u32,
                    self.view_mode,
                    self.light_yaw_rad,
                    self.exposure,
                    show_sym,
                );
                ui.painter()
                    .add(egui_wgpu::Callback::new_paint_callback(rect_3d, cb));

                // Floating translucent glass HUD pill
                let (badge, dot) = if let Some(label) = &self.project.mesh_label {
                    (
                        format!("{label}  ·  {}", self.view_mode.label()),
                        theme::colors::SUCCESS,
                    )
                } else {
                    (
                        format!("3D Preview  ·  {}", self.view_mode.label()),
                        theme::colors::ACCENT,
                    )
                };
                theme::draw_hud_pill(
                    ui.painter(),
                    rect_3d.left_top() + egui::vec2(12.0, 12.0),
                    egui::Align2::LEFT_TOP,
                    &badge,
                    Some(dot),
                );
                theme::draw_hud_pill(
                    ui.painter(),
                    egui::pos2(rect_3d.center().x, rect_3d.bottom() - 12.0),
                    egui::Align2::CENTER_BOTTOM,
                    "Right-drag / Space: Orbit  ·  [ / ]: Size  ·  X: Swap Color",
                    None,
                );

                // 2. Synchronized Paint.NET-Style 2D UV Canvas (Zoom, Pan, Smooth Brush, Fill, Picker, Line, Shapes)
                if let Some(r2d) = rect_2d {
                    let p2d = ui.painter().with_clip_rect(r2d);
                    p2d.rect_filled(r2d, 0.0, theme::colors::CANVAS_BG);
                    let pane_resp = ui.allocate_rect(r2d, egui::Sense::click_and_drag());

                    if let Some((tex_id, [tw, th])) = self.ensure_2d_uv_texture(&ctx) {
                        let tex_aspect = tw as f32 / th.max(1) as f32;
                        let pad = 20.0;
                        let avail_w = (r2d.width() - pad * 2.0).max(16.0);
                        let avail_h = (r2d.height() - pad * 2.0 - 36.0).max(16.0);
                        let (base_w, base_h) = if avail_w / avail_h > tex_aspect {
                            (avail_h * tex_aspect, avail_h)
                        } else {
                            (avail_w, avail_w / tex_aspect)
                        };

                        // Paint.NET-style zoom around pointer via scroll wheel
                        if pane_resp.hovered() {
                            let scroll = ctx.input(|i| i.smooth_scroll_delta.y);
                            if scroll.abs() > 0.01 {
                                let factor = (1.0 + scroll * 0.0025).clamp(0.75, 1.35);
                                let old_zoom = self.uv_zoom;
                                let new_zoom = (old_zoom * factor).clamp(0.25, 16.0);
                                if let Some(ptr) = ctx.input(|i| i.pointer.hover_pos()) {
                                    let base_center = r2d.center() + egui::vec2(0.0, 12.0);
                                    let rel = ptr - (base_center + self.uv_pan);
                                    self.uv_pan -= rel * (new_zoom / old_zoom - 1.0);
                                }
                                self.uv_zoom = new_zoom;
                            }
                        }

                        // Pan 2D UV via Middle-drag, Space+Left-drag, or Orbit tool Left-drag
                        let panning_2d = pane_resp.dragged_by(egui::PointerButton::Middle)
                            || ((self.active_tool == ActiveTool::Orbit || space_held)
                                && pane_resp.dragged_by(egui::PointerButton::Primary));
                        if panning_2d {
                            self.uv_pan += pane_resp.drag_delta();
                        }

                        let dw = base_w * self.uv_zoom;
                        let dh = base_h * self.uv_zoom;
                        let img_rect = egui::Rect::from_center_size(
                            r2d.center() + egui::vec2(0.0, 12.0) + self.uv_pan,
                            egui::vec2(dw, dh),
                        );

                        p2d.image(
                            tex_id,
                            img_rect,
                            egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                            egui::Color32::WHITE,
                        );
                        p2d.rect_stroke(
                            img_rect,
                            egui::CornerRadius::same(4),
                            egui::Stroke::new(1.0, theme::colors::CARD_BORDER),
                            egui::StrokeKind::Outside,
                        );

                        let pos_to_uv = |pos: egui::Pos2| -> Vec2 {
                            Vec2::new(
                                ((pos.x - img_rect.left()) / img_rect.width()).clamp(0.0, 1.0),
                                ((pos.y - img_rect.top()) / img_rect.height()).clamp(0.0, 1.0),
                            )
                        };
                        let uv_to_pos = |uv: Vec2| -> egui::Pos2 {
                            egui::pos2(
                                img_rect.left() + uv.x * img_rect.width(),
                                img_rect.top() + uv.y * img_rect.height(),
                            )
                        };

                        if !panning_2d && !space_held {
                            let pri_down = pane_resp.dragged_by(egui::PointerButton::Primary);
                            let sec_down = pane_resp.dragged_by(egui::PointerButton::Secondary);
                            let pri_start = pane_resp.drag_started_by(egui::PointerButton::Primary);
                            let sec_start =
                                pane_resp.drag_started_by(egui::PointerButton::Secondary);
                            let pri_click = pane_resp.clicked_by(egui::PointerButton::Primary);
                            let sec_click = pane_resp.clicked_by(egui::PointerButton::Secondary);
                            let active = self.project.active_slot;

                            if let Some(pos) = pane_resp.interact_pointer_pos() {
                                let uv = pos_to_uv(pos);
                                match self.active_tool {
                                    ActiveTool::Brush | ActiveTool::Eraser
                                        if pri_down || sec_down || pri_click || sec_click =>
                                    {
                                        let erase = self.active_tool == ActiveTool::Eraser;
                                        let use_sec = sec_down || sec_click;
                                        if pri_start || sec_start || pri_click || sec_click {
                                            self.project.push_undo_for_slot(active);
                                            self.last_uv_drag = None;
                                        }
                                        let b = self.brush_for_secondary(use_sec);
                                        let prev = self
                                            .last_uv_drag
                                            .filter(|(s, _)| *s == active)
                                            .map(|(_, p)| p)
                                            .unwrap_or(uv);
                                        if let Some(slot) = self.project.slots.get_mut(active) {
                                            slot.paint_uv_line(prev, uv, b, erase);
                                        }
                                        self.last_uv_drag = Some((active, uv));
                                    }
                                    ActiveTool::PaintBucket if pri_click || sec_click => {
                                        let b = self.brush_for_secondary(sec_click);
                                        self.project.push_undo_for_slot(active);
                                        if let Some(slot) = self.project.slots.get_mut(active)
                                            && slot.flood_fill_uv(uv, b, self.fill_tolerance_pct)
                                        {
                                            self.status_line = format!(
                                                "Flood-filled 2D UV region (tolerance {:.0}%)",
                                                self.fill_tolerance_pct
                                            );
                                        }
                                    }
                                    ActiveTool::ColorPicker if pri_click || sec_click => {
                                        if let Some(slot) = self.project.slots.get(active) {
                                            let rgb = slot.sample_composited_rgb(uv);
                                            if sec_click {
                                                self.secondary_color = rgb;
                                                self.status_line = format!(
                                                    "Picked Secondary RGB({}, {}, {})",
                                                    rgb[0], rgb[1], rgb[2]
                                                );
                                            } else {
                                                self.brush.color = rgb;
                                                self.status_line = format!(
                                                    "Picked Primary RGB({}, {}, {})",
                                                    rgb[0], rgb[1], rgb[2]
                                                );
                                            }
                                        }
                                    }
                                    ActiveTool::Line | ActiveTool::Shape
                                        if pri_down || sec_down =>
                                    {
                                        if pri_start || sec_start || self.uv_shape_drag.is_none() {
                                            self.uv_shape_drag = Some((uv, uv, sec_down));
                                        } else if let Some((start, _, use_sec)) =
                                            self.uv_shape_drag
                                        {
                                            self.uv_shape_drag = Some((start, uv, use_sec));
                                        }
                                    }
                                    ActiveTool::DecalStamp if pri_click => {
                                        if let Some(decal) = self.pending_decal.as_ref() {
                                            let dname = decal.name.clone();
                                            let dimg = decal.image.clone();
                                            self.project.push_undo_for_slot(active);
                                            if let Some(slot) = self.project.slots.get_mut(active) {
                                                slot.layers.push(SkinLayer::new_decal(
                                                    format!("Decal: {dname}"),
                                                    dname.clone(),
                                                    dimg,
                                                    [uv.x, uv.y],
                                                ));
                                                slot.active_layer = Some(slot.layers.len() - 1);
                                                slot.recomposite();
                                                self.status_line = format!(
                                                    "Stamped decal `{dname}` on 2D UV ({:.2}, {:.2})",
                                                    uv.x, uv.y
                                                );
                                            }
                                        }
                                    }
                                    ActiveTool::Text if pri_click => {
                                        let label = self.text_input.trim().to_string();
                                        if !label.is_empty() {
                                            let style = TextStyle {
                                                font: self.text_font.clone(),
                                                font_size_px: self.text_size_px,
                                                fill_color: [
                                                    self.brush.color[0],
                                                    self.brush.color[1],
                                                    self.brush.color[2],
                                                    255,
                                                ],
                                                outline_color: [
                                                    self.text_outline_color[0],
                                                    self.text_outline_color[1],
                                                    self.text_outline_color[2],
                                                    255,
                                                ],
                                                outline_width_px: self.text_outline_px,
                                                letter_spacing_px: self.text_spacing_px,
                                                italic_deg: self.text_italic_deg,
                                                align: TextAlign::Center,
                                                ..Default::default()
                                            };
                                            match render_text_rgba(&label, &style) {
                                                Ok(img) => {
                                                    self.project.push_undo_for_slot(active);
                                                    if let Some(slot) =
                                                        self.project.slots.get_mut(active)
                                                    {
                                                        slot.layers.push(SkinLayer::new_decal(
                                                            format!("Text: {label}"),
                                                            label.clone(),
                                                            img,
                                                            [uv.x, uv.y],
                                                        ));
                                                        slot.active_layer =
                                                            Some(slot.layers.len() - 1);
                                                        slot.recomposite();
                                                        self.status_line = format!(
                                                            "Stamped vector text `{label}` on 2D UV ({:.2}, {:.2})",
                                                            uv.x, uv.y
                                                        );
                                                    }
                                                }
                                                Err(e) => {
                                                    self.status_line =
                                                        format!("Text render failed: {e:#}");
                                                }
                                            }
                                        }
                                    }
                                    _ => {}
                                }
                            }

                            // Commit Line / Shape rubber-band on mouse release
                            if pane_resp.drag_stopped() {
                                self.last_uv_drag = None;
                                if let Some((start_uv, end_uv, use_sec)) = self.uv_shape_drag.take()
                                {
                                    let b = self.brush_for_secondary(use_sec);
                                    self.project.push_undo_for_slot(active);
                                    if let Some(slot) = self.project.slots.get_mut(active) {
                                        match self.active_tool {
                                            ActiveTool::Line => {
                                                slot.paint_uv_line(start_uv, end_uv, b, false);
                                                self.status_line = "Drew straight 2D line".into();
                                            }
                                            ActiveTool::Shape => {
                                                slot.draw_uv_shape(
                                                    start_uv,
                                                    end_uv,
                                                    self.shape_kind,
                                                    self.shape_filled,
                                                    b,
                                                );
                                                self.status_line = format!(
                                                    "Drew {} {}",
                                                    if self.shape_filled {
                                                        "filled"
                                                    } else {
                                                        "outlined"
                                                    },
                                                    self.shape_kind.label()
                                                );
                                            }
                                            _ => {}
                                        }
                                    }
                                }
                            }
                        }

                        // Live rubber-band preview for Line & Shape tools
                        if let Some((start_uv, end_uv, use_sec)) = self.uv_shape_drag {
                            let rgb = if use_sec {
                                self.secondary_color
                            } else {
                                self.brush.color
                            };
                            let preview_col = egui::Color32::from_rgb(rgb[0], rgb[1], rgb[2]);
                            let p0 = uv_to_pos(start_uv);
                            let p1 = uv_to_pos(end_uv);
                            match self.active_tool {
                                ActiveTool::Line => {
                                    let w_px = (self.brush.radius_uv * img_rect.width() * 2.0)
                                        .max(1.5);
                                    p2d.line_segment(
                                        [p0, p1],
                                        egui::Stroke::new(w_px, preview_col),
                                    );
                                }
                                ActiveTool::Shape => {
                                    let r = egui::Rect::from_two_pos(p0, p1);
                                    let stroke = egui::Stroke::new(2.0, preview_col);
                                    let fill = if self.shape_filled {
                                        egui::Color32::from_rgba_unmultiplied(
                                            rgb[0], rgb[1], rgb[2], 120,
                                        )
                                    } else {
                                        egui::Color32::TRANSPARENT
                                    };
                                    match self.shape_kind {
                                        ShapeKind::Rectangle => {
                                            p2d.rect(
                                                r,
                                                0.0,
                                                fill,
                                                stroke,
                                                egui::StrokeKind::Inside,
                                            );
                                        }
                                        ShapeKind::Ellipse => {
                                            p2d.add(egui::Shape::Ellipse(
                                                egui::epaint::EllipseShape {
                                                    center: r.center(),
                                                    radius: r.size() * 0.5,
                                                    fill,
                                                    stroke,
                                                    angle: 0.0,
                                                },
                                            ));
                                        }
                                    }
                                }
                                _ => {}
                            }
                        }

                        // Live Paint.NET brush/eraser cursor ring on 2D UV hover
                        if self.active_tool.uses_brush_stroke()
                            && !space_held
                            && let Some(ptr) = pane_resp.hover_pos()
                            && img_rect.contains(ptr)
                        {
                            let r_px = (self.brush.radius_uv * img_rect.width()).max(2.0);
                            p2d.circle_stroke(
                                ptr,
                                r_px,
                                egui::Stroke::new(
                                    1.2,
                                    egui::Color32::from_rgba_unmultiplied(255, 255, 255, 210),
                                ),
                            );
                            p2d.circle_stroke(
                                ptr,
                                r_px + 1.0,
                                egui::Stroke::new(
                                    1.0,
                                    egui::Color32::from_rgba_unmultiplied(15, 18, 24, 180),
                                ),
                            );
                        }

                        let zoom_pct = (self.uv_zoom * 100.0).round() as i32;
                        theme::draw_hud_pill(
                            ui.painter(),
                            r2d.left_top() + egui::vec2(12.0, 12.0),
                            egui::Align2::LEFT_TOP,
                            &format!("2D UV Canvas  ·  {tw}×{th}  ·  {zoom_pct}%"),
                            Some(theme::colors::PURPLE),
                        );

                        if (self.uv_zoom - 1.0).abs() > 0.02 || self.uv_pan.length() > 1.0 {
                            let fit_rect = egui::Rect::from_min_size(
                                egui::pos2(r2d.right() - 56.0, r2d.top() + 12.0),
                                egui::vec2(44.0, 24.0),
                            );
                            let mut fit_ui = ui.new_child(
                                egui::UiBuilder::new().max_rect(fit_rect),
                            );
                            if fit_ui
                                .small_button("Fit")
                                .on_hover_text("Reset 2D zoom & pan (Ctrl+0)")
                                .clicked()
                            {
                                self.reset_uv_view();
                            }
                        }
                    }
                }
            });
    }
}

impl eframe::App for WtSkinCraftApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.poll_background_load();
        self.handle_hotkeys(&ctx);
        self.render_top_bar(ui);
        let status_frame = egui::Frame::new()
            .fill(theme::colors::PANEL_BG)
            .stroke(egui::Stroke::new(1.0, theme::colors::CARD_BORDER))
            .inner_margin(egui::Margin::symmetric(12, 5));
        egui::Panel::bottom("wt_status_bar")
            .frame(status_frame)
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    let (dot_rect, _) =
                        ui.allocate_exact_size(egui::vec2(8.0, 14.0), egui::Sense::hover());
                    let dot_col = if self.pending_project_load.is_some() {
                        theme::colors::WARNING
                    } else {
                        theme::colors::SUCCESS
                    };
                    ui.painter().circle_filled(dot_rect.center(), 3.5, dot_col);
                    ui.label(
                        egui::RichText::new(&self.status_line)
                            .size(11.5)
                            .color(theme::colors::TEXT_SECONDARY),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let tris = self.project.mesh.triangle_count();
                        ui.label(
                            egui::RichText::new(format!("{tris} tris  ·  wgpu  ·  MCP ready"))
                                .size(11.0)
                                .color(theme::colors::TEXT_MUTED),
                        );
                    });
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
        if let Some(cap) = self.single_shot_capture.as_mut() {
            if self.pending_project_load.is_some() {
                ctx.request_repaint();
                return;
            }
            if !cap.configured {
                cap.configured = true;
                if let Some(mode) = cap.view_mode {
                    self.view_mode = mode;
                    self.uv_preview_cache = None;
                }
                if let Some(tool) = cap.tool {
                    self.active_tool = tool;
                }
                if cap.camera_yaw_deg.is_some() || cap.camera_pitch_deg.is_some() {
                    let yaw = cap.camera_yaw_deg.unwrap_or(40.0).to_radians();
                    let pitch = cap.camera_pitch_deg.unwrap_or(24.0).to_radians();
                    self.camera.set_angles(yaw, pitch);
                }
                if let Some(z) = cap.camera_zoom {
                    self.camera.zoom(z);
                }
            }
            if cap.in_flight {
                if cap.pending_writes.load(Ordering::SeqCst) == 0 {
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                } else {
                    ctx.request_repaint();
                }
                return;
            }
            cap.frames_after_load += 1;
            if cap.frames_after_load >= 10 {
                cap.in_flight = true;
                if let Some(parent) = cap.out_path.parent() {
                    let _ = std::fs::create_dir_all(parent);
                }
                let out_path = cap.out_path.clone();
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
            }
            ctx.request_repaint();
            return;
        }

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
    let mut startup = StartupOptions {
        capture_dir: None,
        capture_shot: None,
        camera_yaw_deg: None,
        camera_pitch_deg: None,
        camera_zoom: None,
        view_mode: None,
        tool: None,
        skin_dir: None,
        vehicle_path: None,
    };
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        if arg == "--capture-demo"
            && let Some(dir) = args.next()
        {
            startup.capture_dir = Some(PathBuf::from(dir));
        } else if arg == "--capture-screenshot"
            && let Some(path) = args.next()
        {
            startup.capture_shot = Some(PathBuf::from(path));
        } else if arg == "--camera-yaw"
            && let Some(val) = args.next()
        {
            startup.camera_yaw_deg = val.parse::<f32>().ok();
        } else if arg == "--camera-pitch"
            && let Some(val) = args.next()
        {
            startup.camera_pitch_deg = val.parse::<f32>().ok();
        } else if arg == "--camera-zoom"
            && let Some(val) = args.next()
        {
            startup.camera_zoom = val.parse::<f32>().ok();
        } else if arg == "--view-mode"
            && let Some(val) = args.next()
        {
            startup.view_mode = match val.to_ascii_lowercase().as_str() {
                "pbr" | "final" => Some(ViewMode::FinalPbr),
                "albedo" => Some(ViewMode::Albedo),
                "mask" | "camo" => Some(ViewMode::CamoMask),
                "rough" | "roughness" => Some(ViewMode::Roughness),
                "metal" | "metallic" => Some(ViewMode::Metallic),
                "normal" | "normals" => Some(ViewMode::Normals),
                "uv" => Some(ViewMode::UvChecker),
                _ => None,
            };
        } else if arg == "--tool"
            && let Some(val) = args.next()
        {
            startup.tool = match val.to_ascii_lowercase().as_str() {
                "orbit" => Some(ActiveTool::Orbit),
                "brush" => Some(ActiveTool::Brush),
                "erase" | "eraser" => Some(ActiveTool::Eraser),
                "fill" => Some(ActiveTool::PaintBucket),
                "pick" => Some(ActiveTool::ColorPicker),
                "line" => Some(ActiveTool::Line),
                "shape" => Some(ActiveTool::Shape),
                "decal" => Some(ActiveTool::DecalStamp),
                "text" => Some(ActiveTool::Text),
                _ => None,
            };
        } else if arg == "--skin"
            && let Some(dir) = args.next()
        {
            startup.skin_dir = Some(PathBuf::from(dir));
        } else if arg == "--vehicle"
            && let Some(path) = args.next()
        {
            startup.vehicle_path = Some(PathBuf::from(path));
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
        Box::new(move |cc| Ok(Box::new(WtSkinCraftApp::new(cc, startup)))),
    )
}
