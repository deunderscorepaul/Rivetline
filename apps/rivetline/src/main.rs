//! Rivetline — Cross-platform (macOS Metal & Windows DX12/Vulkan) 3D War Thunder Skin Studio.
//!
//! Wraps `storytold/texturecraft` (`texturecraft-geom`), `storytold/craft-libs` (`craft`),
//! and `patodois/wt-unpack` (via `wt-model-bridge`) without forking.

mod explorer;
mod external_watch;
mod theme;
mod updater_ui;

use explorer::{ExplorerOutcome, WtVehicleExplorer};
use updater_ui::{UpdateUiAction, UpdaterUi};

use std::path::{Path, PathBuf};
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
    mpsc,
};

use eframe::egui;
use glam::{Vec2, Vec3};
use image::{ImageFormat, RgbaImage};
use std::time::{Duration, Instant};
use texturecraft_geom::OrbitCamera;
use wt_blk::{MappingKind, SkinVehicleKind, TextureMapping};
use wt_dds::{ExportFormat, ExportOptions, RgbaTexture, read_texture};
use wt_project::{
    BrushSettings, CamoPreset, LayerBlendMode, ShapeBorderJoin, ShapeFillKind, ShapeImageFit,
    SkinLayer, SkinLayerKind, SkinProject, TextAlign, TextStyle, VariantTarget, VectorShapeKind,
    VectorShapeSpec, WeatheringKind, available_font_presets, render_shape_spec_rgba,
    render_text_rgba,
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
        matches!(self, Self::Brush | Self::Eraser)
    }

    fn shows_transform_gizmo(self) -> bool {
        matches!(
            self,
            Self::Orbit | Self::DecalStamp | Self::Shape | Self::Text | Self::Line
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum GizmoHandle {
    Move,
    Corner(usize),
    Edge(usize),
    Rotate,
}

struct ActiveGizmoDrag {
    is_3d: bool,
    slot_idx: usize,
    layer_idx: usize,
    handle: GizmoHandle,
    start_size: [f32; 2],
    start_center_uv: [f32; 2],
    start_rotation_deg: f32,
    start_angle_rad: f32,
    start_dist: f32,
    start_axis_u: f32,
    start_axis_v: f32,
    center_screen: egui::Pos2,
    axis_r_screen: egui::Vec2,
    axis_u_screen: egui::Vec2,
    last_recomposite: Instant,
    dirty: bool,
}

fn project_world_to_screen(
    view_proj: glam::Mat4,
    rect: egui::Rect,
    world: Vec3,
) -> Option<egui::Pos2> {
    let clip = view_proj * world.extend(1.0);
    if clip.w <= 1e-4 {
        return None;
    }
    let ndc = clip.truncate() / clip.w;
    Some(egui::pos2(
        rect.left() + (ndc.x * 0.5 + 0.5) * rect.width(),
        rect.top() + (0.5 - ndc.y * 0.5) * rect.height(),
    ))
}

fn point_in_quad(pt: egui::Pos2, q: [egui::Pos2; 4]) -> bool {
    let mut pos_c = 0u32;
    let mut neg_c = 0u32;
    for i in 0..4 {
        let a = q[i];
        let b = q[(i + 1) % 4];
        let cross = (b.x - a.x) * (pt.y - a.y) - (b.y - a.y) * (pt.x - a.x);
        if cross > 0.0 {
            pos_c += 1;
        } else if cross < 0.0 {
            neg_c += 1;
        }
    }
    pos_c == 0 || neg_c == 0
}

fn hit_test_gizmo(
    pt: egui::Pos2,
    corners: [egui::Pos2; 4],
    edges: [egui::Pos2; 4],
    rot_handle: egui::Pos2,
) -> Option<GizmoHandle> {
    if pt.distance(rot_handle) <= 13.0 {
        return Some(GizmoHandle::Rotate);
    }
    for (i, &c) in corners.iter().enumerate() {
        if pt.distance(c) <= 12.0 {
            return Some(GizmoHandle::Corner(i));
        }
    }
    for (i, &e) in edges.iter().enumerate() {
        if pt.distance(e) <= 10.0 {
            return Some(GizmoHandle::Edge(i));
        }
    }
    if point_in_quad(pt, corners) {
        return Some(GizmoHandle::Move);
    }
    None
}

fn gizmo_cursor(handle: GizmoHandle, dragging: bool) -> egui::CursorIcon {
    match handle {
        GizmoHandle::Move => {
            if dragging {
                egui::CursorIcon::Grabbing
            } else {
                egui::CursorIcon::Grab
            }
        }
        GizmoHandle::Rotate => egui::CursorIcon::Alias,
        GizmoHandle::Corner(0 | 2) => egui::CursorIcon::ResizeNwSe,
        GizmoHandle::Corner(_) => egui::CursorIcon::ResizeNeSw,
        GizmoHandle::Edge(0 | 2) => egui::CursorIcon::ResizeVertical,
        GizmoHandle::Edge(_) => egui::CursorIcon::ResizeHorizontal,
    }
}

fn draw_transform_gizmo(
    painter: &egui::Painter,
    corners: [egui::Pos2; 4],
    edges: [egui::Pos2; 4],
    center: egui::Pos2,
    rot_handle: egui::Pos2,
    active: Option<GizmoHandle>,
) {
    let accent = egui::Color32::from_rgb(56, 189, 248);
    let accent_hi = egui::Color32::from_rgb(250, 204, 21);
    let shadow = egui::Color32::from_rgba_unmultiplied(0, 0, 0, 180);

    // Outer dark halo + crisp cyan quad frame
    for i in 0..4 {
        let seg = [corners[i], corners[(i + 1) % 4]];
        painter.line_segment(seg, egui::Stroke::new(3.2, shadow));
        painter.line_segment(seg, egui::Stroke::new(1.6, accent));
    }

    // Rotation stem (from top edge midpoint edges[0])
    painter.line_segment([edges[0], rot_handle], egui::Stroke::new(3.0, shadow));
    painter.line_segment([edges[0], rot_handle], egui::Stroke::new(1.6, accent));

    // Subtle center crosshair
    painter.line_segment(
        [center - egui::vec2(6.0, 0.0), center + egui::vec2(6.0, 0.0)],
        egui::Stroke::new(1.4, accent),
    );
    painter.line_segment(
        [center - egui::vec2(0.0, 6.0), center + egui::vec2(0.0, 6.0)],
        egui::Stroke::new(1.4, accent),
    );

    // 4 edge resize handles
    for (i, &ep) in edges.iter().enumerate() {
        let r = egui::Rect::from_center_size(ep, egui::vec2(7.0, 7.0));
        let col = if active == Some(GizmoHandle::Edge(i)) {
            accent_hi
        } else {
            accent
        };
        painter.rect_filled(r, 1.5, egui::Color32::WHITE);
        painter.rect_stroke(
            r,
            1.5,
            egui::Stroke::new(1.5, col),
            egui::StrokeKind::Outside,
        );
    }

    // 4 corner resize handles
    for (i, &cp) in corners.iter().enumerate() {
        let r = egui::Rect::from_center_size(cp, egui::vec2(9.0, 9.0));
        let col = if active == Some(GizmoHandle::Corner(i)) {
            accent_hi
        } else {
            accent
        };
        painter.rect_filled(r, 2.0, egui::Color32::WHITE);
        painter.rect_stroke(
            r,
            2.0,
            egui::Stroke::new(1.8, col),
            egui::StrokeKind::Outside,
        );
    }

    // Top circular rotation handle
    let rcol = if active == Some(GizmoHandle::Rotate) {
        accent_hi
    } else {
        accent
    };
    painter.circle_filled(rot_handle, 6.5, egui::Color32::WHITE);
    painter.circle_stroke(rot_handle, 6.5, egui::Stroke::new(2.0, rcol));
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WorkspaceView {
    View3D,
    Split,
    Pixel2D,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mirror2DMode {
    Off,
    Vehicle3D,
    UvHorizontal,
    UvVertical,
}

impl Mirror2DMode {
    const ALL: [Self; 4] = [
        Self::Off,
        Self::Vehicle3D,
        Self::UvHorizontal,
        Self::UvVertical,
    ];

    fn label(self) -> &'static str {
        match self {
            Self::Off => "Off",
            Self::Vehicle3D => "3D Vehicle",
            Self::UvHorizontal => "UV H",
            Self::UvVertical => "UV V",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ShapeFillModeUi {
    Solid,
    Image,
    Camo,
    None,
}

impl ShapeFillModeUi {
    const ALL: [Self; 4] = [Self::Solid, Self::Image, Self::Camo, Self::None];

    fn label(self) -> &'static str {
        match self {
            Self::Solid => "Solid",
            Self::Image => "Image",
            Self::Camo => "Camo",
            Self::None => "None",
        }
    }
}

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
    workspace_view: Option<WorkspaceView>,
    uv_zoom: Option<f32>,
    tool: Option<ActiveTool>,
    skin_dir: Option<PathBuf>,
    vehicle_path: Option<PathBuf>,
    force_explorer: bool,
}

struct SingleShotCaptureState {
    out_path: PathBuf,
    camera_yaw_deg: Option<f32>,
    camera_pitch_deg: Option<f32>,
    camera_zoom: Option<f32>,
    view_mode: Option<ViewMode>,
    workspace_view: Option<WorkspaceView>,
    uv_zoom: Option<f32>,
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

type Brush3dDragState = (egui::Pos2, Option<(usize, Vec2)>, Option<(usize, Vec2)>);

struct RivetlineApp {
    project: SkinProject,
    camera: OrbitCamera,
    viewport_sync: ViewportSyncState,
    view_mode: ViewMode,
    light_yaw_rad: f32,
    exposure: f32,
    workspace_view: WorkspaceView,
    active_tool: ActiveTool,
    brush: BrushSettings,
    /// Paint.NET-style Secondary color (right-click painting / `X` to swap with Primary).
    secondary_color: [u8; 3],
    /// Paint Bucket tolerance percentage (`0..=100%`).
    fill_tolerance_pct: f32,
    /// Shape tool geometry (placed as a non-destructive decal layer).
    vector_shape_kind: VectorShapeKind,
    shape_fill_mode: ShapeFillModeUi,
    shape_fill_image: Option<PendingDecal>,
    shape_image_fit: ShapeImageFit,
    shape_image_scale: f32,
    shape_image_offset: [f32; 2],
    shape_image_rotation: f32,
    shape_camo_preset: CamoPreset,
    shape_camo_scale: f32,
    shape_camo_seed: u32,
    shape_outline_px: f32,
    shape_outline_color: [u8; 3],
    shape_border_join: ShapeBorderJoin,
    shape_corner_radius: f32,
    /// Line tool 3D stripe thickness (meters) and end cap style.
    line_thickness_m: f32,
    line_round_caps: bool,
    /// 2D UV canvas zoom (`1.0` = fit to pane) and pan offset in logical points.
    uv_zoom: f32,
    uv_pan: egui::Vec2,
    /// Last UV point painted during a continuous drag stroke (prevents dotted gaps).
    last_uv_drag: Option<(usize, Vec2)>,
    /// Paint.NET-style 2D Pixel Editor settings and drag state.
    pixel_brush_size_px: u32,
    pixel_snap: bool,
    pixel_show_grid: bool,
    mirror_2d: Mirror2DMode,
    last_pixel_drag: Option<(usize, [i32; 2], Option<(usize, [i32; 2])>)>,
    /// Last 3D brush drag sample `(screen_pos, prev_primary_hit, prev_mirror_hit)`.
    last_3d_brush_drag: Option<Brush3dDragState>,
    /// Active rubber-band drag `(start_uv, current_uv, use_secondary)` for 2D Line / Shape tools.
    uv_shape_drag: Option<(Vec2, Vec2, bool)>,
    /// Active 3D rubber-band Line drag `(start_screen, cur_screen, start_slot, start_pos, start_nrm)`.
    line_3d_drag: Option<(egui::Pos2, egui::Pos2, usize, Vec3, Vec3)>,
    /// Active interactive Move/Resize/Rotate transform gizmo drag.
    active_gizmo_drag: Option<ActiveGizmoDrag>,
    /// Show the interactive transform gizmo on the active Decal/Shape/Text/Line layer.
    show_transform_gizmo: bool,
    /// In-app War Thunder Model Explorer pre-step modal.
    explorer: WtVehicleExplorer,
    updater_ui: UpdaterUi,
    external_watcher: Option<external_watch::ExternalFileWatcher>,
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
    uv_preview_cache: Option<(usize, u64, ViewMode, bool, u64, egui::TextureHandle)>,
    pixel_crop_cache: Option<(
        usize,
        u64,
        ViewMode,
        bool,
        u64,
        [u32; 4],
        egui::TextureHandle,
    )>,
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

impl RivetlineApp {
    fn new(
        cc: &eframe::CreationContext<'_>,
        startup: StartupOptions,
        startup_update_note: Option<String>,
    ) -> Self {
        wt_updater::confirm_update();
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
            workspace_view: startup.workspace_view,
            uv_zoom: startup.uv_zoom,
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

        let open_explorer_on_launch = startup.force_explorer
            || (pending_project_load.is_none()
                && demo_capture.is_none()
                && single_shot_capture.is_none());

        if let Some(note) = &startup_update_note {
            status_line = format!("Previous update failed: {note}");
        }

        Self {
            project,
            camera,
            viewport_sync: ViewportSyncState::default(),
            view_mode: ViewMode::FinalPbr,
            light_yaw_rad: 0.75,
            exposure: 1.05,
            workspace_view: WorkspaceView::Split,
            active_tool,
            brush: BrushSettings::default(),
            secondary_color: [242, 244, 246],
            fill_tolerance_pct: 25.0,
            vector_shape_kind: VectorShapeKind::Rectangle,
            shape_fill_mode: ShapeFillModeUi::Solid,
            shape_fill_image: None,
            shape_image_fit: ShapeImageFit::Cover,
            shape_image_scale: 1.0,
            shape_image_offset: [0.0, 0.0],
            shape_image_rotation: 0.0,
            shape_camo_preset: CamoPreset::Splinter,
            shape_camo_scale: 6.0,
            shape_camo_seed: 42,
            shape_outline_px: 16.0,
            shape_outline_color: [16, 20, 26],
            shape_border_join: ShapeBorderJoin::Auto,
            shape_corner_radius: 0.18,
            line_thickness_m: 0.12,
            line_round_caps: true,
            uv_zoom: 1.0,
            uv_pan: egui::Vec2::ZERO,
            last_uv_drag: None,
            pixel_brush_size_px: 1,
            pixel_snap: true,
            pixel_show_grid: true,
            mirror_2d: Mirror2DMode::Vehicle3D,
            last_pixel_drag: None,
            last_3d_brush_drag: None,
            uv_shape_drag: None,
            line_3d_drag: None,
            active_gizmo_drag: None,
            show_transform_gizmo: true,
            explorer: WtVehicleExplorer::new(open_explorer_on_launch),
            updater_ui: UpdaterUi::new(startup_update_note),
            external_watcher: None,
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
            pixel_crop_cache: None,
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
        self.external_watcher = None;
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
        self.external_watcher = None;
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

    fn start_external_edit_slot(&mut self, ctx: &egui::Context) {
        let slot_idx = self.project.active_slot;
        let Some(slot) = self.project.slots.get(slot_idx) else {
            return;
        };
        let tex = match slot.export_color_texture() {
            Ok(t) => t,
            Err(e) => {
                self.status_line = format!("External edit export failed: {e:#}");
                return;
            }
        };
        let stem = format!("{}_{}", self.project.title, slot.id);
        let path = match external_watch::stage_temp_png(&stem, &tex) {
            Ok(p) => p,
            Err(e) => {
                self.status_line = format!("Could not stage temp PNG: {e:#}");
                return;
            }
        };
        let open_err = external_watch::open_in_default_editor(&path).err();
        let watcher = external_watch::ExternalFileWatcher::start(
            path.clone(),
            external_watch::WatchTarget::SlotPaintLayer {
                slot_idx,
                layer_name: "External Edit (Live)".into(),
            },
            ctx.clone(),
        );
        self.external_watcher = Some(watcher);
        self.status_line = match open_err {
            None => format!(
                "Watching {} — save in your editor to reload live",
                path.display()
            ),
            Some(e) => format!(
                "Watching {} (could not auto-open editor: {e})",
                path.display()
            ),
        };
    }

    fn start_external_edit_decal(&mut self, ctx: &egui::Context) {
        let slot_idx = self.project.active_slot;
        let Some(slot) = self.project.slots.get(slot_idx) else {
            return;
        };
        let Some(layer_idx) = slot.active_layer else {
            self.status_line = "Select a decal/shape layer first".into();
            return;
        };
        let Some(layer) = slot.layers.get(layer_idx) else {
            return;
        };
        let (img, label) = match &layer.kind {
            SkinLayerKind::Decal { image, .. } | SkinLayerKind::ProjectedDecal3D { image, .. } => {
                (Arc::clone(image), layer.name.clone())
            }
            _ => {
                self.status_line = "Active layer is not a decal or shape layer".into();
                return;
            }
        };
        let stem = format!("{}_{}_decal", self.project.title, label);
        let path = match external_watch::stage_temp_png(&stem, &img) {
            Ok(p) => p,
            Err(e) => {
                self.status_line = format!("Could not stage decal PNG: {e:#}");
                return;
            }
        };
        let open_err = external_watch::open_in_default_editor(&path).err();
        let watcher = external_watch::ExternalFileWatcher::start(
            path.clone(),
            external_watch::WatchTarget::DecalLayer {
                slot_idx,
                layer_idx,
            },
            ctx.clone(),
        );
        self.external_watcher = Some(watcher);
        self.status_line = match open_err {
            None => format!(
                "Watching decal {} — save in your editor to reload live",
                path.display()
            ),
            Some(e) => format!(
                "Watching {} (could not auto-open editor: {e})",
                path.display()
            ),
        };
    }

    fn start_watch_existing_file(&mut self, path: PathBuf, ctx: &egui::Context) {
        let slot_idx = self.project.active_slot;
        let tex = match wt_dds::read_texture(&path) {
            Ok(t) => t,
            Err(e) => {
                self.status_line = format!("Failed reading {}: {e:#}", path.display());
                return;
            }
        };
        self.project.push_undo_for_slot(slot_idx);
        if let Some(slot) = self.project.slots.get_mut(slot_idx) {
            slot.apply_external_rgba("External Edit (Live)", &tex);
            self.project.refresh_active_damage_previews();
            self.invalidate_2d_caches();
        }
        let watcher = external_watch::ExternalFileWatcher::start(
            path.clone(),
            external_watch::WatchTarget::SlotPaintLayer {
                slot_idx,
                layer_name: "External Edit (Live)".into(),
            },
            ctx.clone(),
        );
        self.external_watcher = Some(watcher);
        self.status_line = format!("Live-watching {} (auto-reloads on save)", path.display());
    }

    fn apply_watch_reload(
        &mut self,
        target: external_watch::WatchTarget,
        path: &Path,
        tex: wt_dds::RgbaTexture,
    ) {
        match target {
            external_watch::WatchTarget::SlotPaintLayer {
                slot_idx,
                layer_name,
            } => {
                if slot_idx < self.project.slots.len() {
                    self.project.push_undo_for_slot(slot_idx);
                    self.project.slots[slot_idx].apply_external_rgba(&layer_name, &tex);
                    self.project.refresh_active_damage_previews();
                    self.invalidate_2d_caches();
                    self.status_line = format!(
                        "Live-reloaded {} ({}x{})",
                        path.file_name()
                            .and_then(|s| s.to_str())
                            .unwrap_or("texture"),
                        tex.width,
                        tex.height
                    );
                }
            }
            external_watch::WatchTarget::DecalLayer {
                slot_idx,
                layer_idx,
            } => {
                if slot_idx < self.project.slots.len() {
                    self.project.push_undo_for_slot(slot_idx);
                    if self.project.slots[slot_idx].replace_decal_image(layer_idx, tex) {
                        self.project.refresh_active_damage_previews();
                        self.invalidate_2d_caches();
                        self.status_line = format!(
                            "Live-reloaded decal {}",
                            path.file_name().and_then(|s| s.to_str()).unwrap_or("decal")
                        );
                    }
                }
            }
        }
    }

    fn poll_external_watch(&mut self) {
        let events = match self.external_watcher.as_mut() {
            Some(w) => w.poll(),
            None => return,
        };
        for ev in events {
            match ev {
                external_watch::WatchEvent::Reloaded {
                    target,
                    path,
                    texture,
                } => self.apply_watch_reload(target, &path, texture),
                external_watch::WatchEvent::Error { path, message } => {
                    self.status_line = format!(
                        "Watch decode error ({}): {message}",
                        path.file_name().and_then(|s| s.to_str()).unwrap_or("file")
                    );
                }
            }
        }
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
                self.invalidate_2d_caches();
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
                self.invalidate_2d_caches();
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
                self.invalidate_2d_caches();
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

    fn current_shape_spec(&self, fill_rgb: [u8; 3]) -> VectorShapeSpec {
        let fill = match self.shape_fill_mode {
            ShapeFillModeUi::Solid => {
                ShapeFillKind::Solid([fill_rgb[0], fill_rgb[1], fill_rgb[2], 255])
            }
            ShapeFillModeUi::Image => {
                if let Some(ref img) = self.shape_fill_image {
                    ShapeFillKind::Image {
                        source_name: img.name.clone(),
                        image: Arc::new(img.image.clone()),
                        fit: self.shape_image_fit,
                        scale: self.shape_image_scale,
                        offset: self.shape_image_offset,
                        rotation_deg: self.shape_image_rotation,
                    }
                } else {
                    ShapeFillKind::Solid([fill_rgb[0], fill_rgb[1], fill_rgb[2], 255])
                }
            }
            ShapeFillModeUi::Camo => ShapeFillKind::ProceduralCamo {
                preset: self.shape_camo_preset,
                scale: self.shape_camo_scale,
                seed: self.shape_camo_seed,
                opacity: 1.0,
            },
            ShapeFillModeUi::None => ShapeFillKind::None,
        };
        VectorShapeSpec {
            kind: self.vector_shape_kind,
            fill,
            outline_color: [
                self.shape_outline_color[0],
                self.shape_outline_color[1],
                self.shape_outline_color[2],
                255,
            ],
            outline_width_px: self.shape_outline_px,
            border_join: self.shape_border_join,
            corner_radius_frac: self.shape_corner_radius,
            opacity: self.brush.opacity.clamp(0.05, 1.0),
        }
    }

    fn apply_decal_mirror_to_active(&mut self) {
        let active_slot = self.project.active_slot;
        let Some(active_layer) = self
            .project
            .slots
            .get(active_slot)
            .and_then(|s| s.active_layer)
        else {
            return;
        };
        let linked_gid = self
            .project
            .slots
            .get(active_slot)
            .and_then(|s| s.layers.get(active_layer))
            .and_then(|l| match &l.kind {
                SkinLayerKind::ProjectedDecal3D { group_id, .. } => Some(*group_id),
                _ => None,
            });
        let Some(linked_gid) = linked_gid else {
            return;
        };
        let undo_slots: Vec<usize> = if let Some(gid) = linked_gid {
            self.project
                .slots
                .iter()
                .enumerate()
                .filter_map(|(i, s)| {
                    if i == active_slot
                        || s.layers.iter().any(|l| {
                            matches!(
                                &l.kind,
                                SkinLayerKind::ProjectedDecal3D {
                                    group_id: Some(other),
                                    ..
                                } if *other == gid
                            )
                        })
                    {
                        Some(i)
                    } else {
                        None
                    }
                })
                .collect()
        } else {
            vec![active_slot]
        };
        self.project.push_undo_for_slots(&undo_slots);
        let mirror = self.decal_mirror_x;
        let axis_z = self.project.vehicle_pack.is_some();
        if let Some(slot) = self.project.slots.get_mut(active_slot)
            && let Some(layer) = slot.layers.get_mut(active_layer)
            && let SkinLayerKind::ProjectedDecal3D {
                mirror_x,
                mirror_axis_z,
                ..
            } = &mut layer.kind
        {
            *mirror_x = mirror;
            *mirror_axis_z = axis_z;
            slot.recomposite();
        }
        self.project
            .sync_linked_decal_group(active_slot, active_layer);
        self.status_line = if mirror {
            "Enabled Left/Right Mirror on active 3D decal".into()
        } else {
            "Disabled Left/Right Mirror on active 3D decal".into()
        };
    }

    fn apply_shape_tool_to_active(&mut self) {
        let active_slot = self.project.active_slot;
        let Some(active_layer) = self
            .project
            .slots
            .get(active_slot)
            .and_then(|s| s.active_layer)
        else {
            return;
        };
        let is_shape = self
            .project
            .slots
            .get(active_slot)
            .and_then(|s| s.layers.get(active_layer))
            .is_some_and(|l| {
                matches!(
                    &l.kind,
                    SkinLayerKind::Decal {
                        shape_spec: Some(_),
                        ..
                    } | SkinLayerKind::ProjectedDecal3D {
                        shape_spec: Some(_),
                        ..
                    }
                )
            });
        if !is_shape {
            return;
        }
        let new_spec = self.current_shape_spec(self.brush.color);
        if let Some(slot) = self.project.slots.get_mut(active_slot)
            && let Some(layer) = slot.layers.get_mut(active_layer)
        {
            match &mut layer.kind {
                SkinLayerKind::Decal { shape_spec, .. }
                | SkinLayerKind::ProjectedDecal3D { shape_spec, .. } => {
                    *shape_spec = Some(new_spec);
                }
                _ => return,
            }
        }
        self.project
            .rerasterize_shape_layer(active_slot, active_layer);
    }

    fn ensure_2d_uv_texture(&mut self, ctx: &egui::Context) -> Option<(egui::TextureId, [u32; 2])> {
        self.project.refresh_active_damage_previews();
        let slot_idx = self.project.active_slot;
        let slot = self.project.slots.get(slot_idx)?;
        let sw = slot.width as usize;
        let sh = slot.height as usize;
        let max_dim = 1024u32;
        let scale = (slot.width.max(slot.height) as f32 / max_dim as f32).max(1.0);
        let pw = ((slot.width as f32 / scale).round() as usize).max(1);
        let ph = ((slot.height as f32 / scale).round() as usize).max(1);

        let use_damaged = self.project.preview_damaged
            && slot.damage_settings.enabled
            && slot.damage_preview.is_some();
        let dmg_rev = if use_damaged { slot.damage_revision } else { 0 };
        let (albedo_buf, mr_buf, nrm_buf) =
            if use_damaged && let Some(ref dmg) = slot.damage_preview {
                (&dmg.albedo_rgba, &dmg.mr_rgba, &dmg.normal_gl_rgba)
            } else {
                (
                    &slot.composited_albedo_rgba,
                    &slot.composited_mr_rgba,
                    &slot.composited_normal_gl_rgba,
                )
            };

        let sample_px = |sx: usize, sy: usize| -> egui::Color32 {
            let i = (sy * sw + sx) * 4;
            match self.view_mode {
                ViewMode::FinalPbr | ViewMode::Albedo | ViewMode::UvChecker => {
                    let p = &albedo_buf[i..i + 4];
                    if use_damaged && p[3] < 30 {
                        let checker = ((sx / 16) + (sy / 16)) & 1 == 0;
                        if checker {
                            egui::Color32::from_rgb(36, 40, 48)
                        } else {
                            egui::Color32::from_rgb(20, 22, 28)
                        }
                    } else {
                        egui::Color32::from_rgb(p[0], p[1], p[2])
                    }
                }
                ViewMode::CamoMask => {
                    let a = albedo_buf[i + 3];
                    egui::Color32::from_rgb(a, a, a)
                }
                ViewMode::Roughness => {
                    let r = mr_buf[i + 1];
                    egui::Color32::from_rgb(r, r, r)
                }
                ViewMode::Metallic => {
                    let m = mr_buf[i + 2];
                    egui::Color32::from_rgb(m, m, m)
                }
                ViewMode::Normals => {
                    let n = &nrm_buf[i..i + 4];
                    egui::Color32::from_rgb(n[0], n[1], n[2])
                }
            }
        };

        let mut updated_partial = false;
        if let Some((cached_idx, cached_rev, cached_mode, cached_dmg, cached_dmg_rev, handle)) =
            self.uv_preview_cache.as_mut()
            && *cached_idx == slot_idx
            && *cached_mode == self.view_mode
            && *cached_dmg == use_damaged
            && *cached_dmg_rev == dmg_rev
        {
            if *cached_rev == slot.revision {
                return Some((handle.id(), [slot.width, slot.height]));
            }
            if !use_damaged && let Some(dirty) = slot.dirty_rect_since(*cached_rev) {
                let px0 = ((dirty.x0 as f32 / scale).floor() as usize).min(pw.saturating_sub(1));
                let py0 = ((dirty.y0 as f32 / scale).floor() as usize).min(ph.saturating_sub(1));
                let px1 = ((dirty.x1 as f32 / scale).ceil() as usize + 1).clamp(px0 + 1, pw);
                let py1 = ((dirty.y1 as f32 / scale).ceil() as usize + 1).clamp(py0 + 1, ph);
                let rw = px1 - px0;
                let rh = py1 - py0;
                let mut pixels = Vec::with_capacity(rw * rh);
                for y in py0..py1 {
                    let sy = (y * sh / ph).min(sh - 1);
                    for x in px0..px1 {
                        let sx = (x * sw / pw).min(sw - 1);
                        pixels.push(sample_px(sx, sy));
                    }
                }
                let sub = egui::ColorImage {
                    size: [rw, rh],
                    source_size: egui::Vec2::new(rw as f32, rh as f32),
                    pixels,
                };
                handle.set_partial([px0, py0], sub, egui::TextureOptions::LINEAR);
                *cached_rev = slot.revision;
                updated_partial = true;
            }
        }

        if !updated_partial {
            let mut pixels = Vec::with_capacity(pw * ph);
            for y in 0..ph {
                let sy = (y * sh / ph).min(sh - 1);
                for x in 0..pw {
                    let sx = (x * sw / pw).min(sw - 1);
                    pixels.push(sample_px(sx, sy));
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
            self.uv_preview_cache = Some((
                slot_idx,
                slot.revision,
                self.view_mode,
                use_damaged,
                dmg_rev,
                handle,
            ));
        }

        self.uv_preview_cache
            .as_ref()
            .map(|(_, _, _, _, _, h)| (h.id(), [slot.width, slot.height]))
    }

    fn invalidate_2d_caches(&mut self) {
        self.uv_preview_cache = None;
        self.pixel_crop_cache = None;
    }

    /// Build a crisp NEAREST-filtered 1:1 native-pixel crop texture for the Paint.NET-style
    /// `2D Pixel` Editor view covering visible texel rectangle `[vx0..vx1, vy0..vy1]`.
    fn ensure_2d_pixel_crop_texture(
        &mut self,
        ctx: &egui::Context,
        vis: [u32; 4],
    ) -> Option<(egui::TextureId, [u32; 4], [u32; 2])> {
        self.project.refresh_active_damage_previews();
        let slot_idx = self.project.active_slot;
        let slot = self.project.slots.get(slot_idx)?;
        let sw = slot.width.max(1);
        let sh = slot.height.max(1);
        let vx0 = vis[0].min(sw - 1);
        let vy0 = vis[1].min(sh - 1);
        let vx1 = vis[2].clamp(vx0 + 1, sw);
        let vy1 = vis[3].clamp(vy0 + 1, sh);
        let vis_clamped = [vx0, vy0, vx1, vy1];

        let use_damaged = self.project.preview_damaged
            && slot.damage_settings.enabled
            && slot.damage_preview.is_some();
        let dmg_rev = if use_damaged { slot.damage_revision } else { 0 };

        if let Some((c_slot, c_rev, c_mode, c_dmg, c_dmg_rev, c_vis, ref handle)) =
            self.pixel_crop_cache
            && c_slot == slot_idx
            && c_rev == slot.revision
            && c_mode == self.view_mode
            && c_dmg == use_damaged
            && c_dmg_rev == dmg_rev
            && c_vis == vis_clamped
        {
            return Some((handle.id(), vis_clamped, [sw, sh]));
        }

        let (albedo_buf, mr_buf, nrm_buf) =
            if use_damaged && let Some(ref dmg) = slot.damage_preview {
                (&dmg.albedo_rgba, &dmg.mr_rgba, &dmg.normal_gl_rgba)
            } else {
                (
                    &slot.composited_albedo_rgba,
                    &slot.composited_mr_rgba,
                    &slot.composited_normal_gl_rgba,
                )
            };

        let crop_w = vx1 - vx0;
        let crop_h = vy1 - vy0;
        let max_dim = 1024u32;
        let scale = (crop_w.max(crop_h) as f32 / max_dim as f32).max(1.0);
        let out_w = ((crop_w as f32 / scale).round() as usize).max(1);
        let out_h = ((crop_h as f32 / scale).round() as usize).max(1);
        let sw_u = sw as usize;

        let mut pixels = Vec::with_capacity(out_w * out_h);
        for oy in 0..out_h {
            let sy = (vy0 as usize + oy * crop_h as usize / out_h).min(sh as usize - 1);
            for ox in 0..out_w {
                let sx = (vx0 as usize + ox * crop_w as usize / out_w).min(sw_u - 1);
                let i = (sy * sw_u + sx) * 4;
                let col = match self.view_mode {
                    ViewMode::FinalPbr | ViewMode::Albedo | ViewMode::UvChecker => {
                        let p = &albedo_buf[i..i + 4];
                        if use_damaged && p[3] < 30 {
                            let checker = ((sx / 16) + (sy / 16)) & 1 == 0;
                            if checker {
                                egui::Color32::from_rgb(36, 40, 48)
                            } else {
                                egui::Color32::from_rgb(20, 22, 28)
                            }
                        } else {
                            egui::Color32::from_rgb(p[0], p[1], p[2])
                        }
                    }
                    ViewMode::CamoMask => {
                        let a = albedo_buf[i + 3];
                        egui::Color32::from_rgb(a, a, a)
                    }
                    ViewMode::Roughness => {
                        let r = mr_buf[i + 1];
                        egui::Color32::from_rgb(r, r, r)
                    }
                    ViewMode::Metallic => {
                        let m = mr_buf[i + 2];
                        egui::Color32::from_rgb(m, m, m)
                    }
                    ViewMode::Normals => {
                        let n = &nrm_buf[i..i + 4];
                        egui::Color32::from_rgb(n[0], n[1], n[2])
                    }
                };
                pixels.push(col);
            }
        }

        let color_img = egui::ColorImage {
            size: [out_w, out_h],
            source_size: egui::Vec2::new(out_w as f32, out_h as f32),
            pixels,
        };
        let handle = ctx.load_texture(
            format!("wt_pixel_crop_{slot_idx}"),
            color_img,
            egui::TextureOptions::NEAREST,
        );
        let tex_id = handle.id();
        self.pixel_crop_cache = Some((
            slot_idx,
            slot.revision,
            self.view_mode,
            use_damaged,
            dmg_rev,
            vis_clamped,
            handle,
        ));
        Some((tex_id, vis_clamped, [sw, sh]))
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
        if self.explorer.open || ctx.egui_wants_keyboard_input() {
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
                    self.line_3d_drag = None;
                } else if i.key_pressed(egui::Key::S) {
                    self.active_tool = ActiveTool::Shape;
                } else if i.key_pressed(egui::Key::D) {
                    self.active_tool = ActiveTool::DecalStamp;
                } else if i.key_pressed(egui::Key::T) {
                    self.active_tool = ActiveTool::Text;
                } else if i.key_pressed(egui::Key::Escape) || i.key_pressed(egui::Key::Enter) {
                    self.show_transform_gizmo = false;
                    self.active_gizmo_drag = None;
                    self.line_3d_drag = None;
                } else if i.key_pressed(egui::Key::Delete) || i.key_pressed(egui::Key::Backspace) {
                    let sidx = self.project.active_slot;
                    if let Some(slot) = self.project.slots.get(sidx)
                        && let Some(lidx) = slot.active_layer
                        && let Some(layer) = slot.layers.get(lidx)
                        && matches!(
                            layer.kind,
                            SkinLayerKind::Decal { .. } | SkinLayerKind::ProjectedDecal3D { .. }
                        )
                    {
                        self.project.remove_layer_at(sidx, lidx);
                        self.active_gizmo_drag = None;
                        self.status_line = "Deleted active decal/shape layer".into();
                    }
                } else if i.key_pressed(egui::Key::X) {
                    std::mem::swap(&mut self.brush.color, &mut self.secondary_color);
                    self.status_line = "Swapped Primary & Secondary colors".into();
                } else if i.key_pressed(egui::Key::OpenBracket) {
                    if self.workspace_view == WorkspaceView::Pixel2D && self.pixel_snap {
                        let cur = self.pixel_brush_size_px as f32;
                        let next = (cur * 0.80).floor().min(cur - 1.0);
                        self.pixel_brush_size_px = (next as i32).clamp(1, 512) as u32;
                    } else {
                        self.brush.radius_uv = (self.brush.radius_uv * 0.82).clamp(0.00025, 0.50);
                    }
                } else if i.key_pressed(egui::Key::CloseBracket) {
                    if self.workspace_view == WorkspaceView::Pixel2D && self.pixel_snap {
                        let cur = self.pixel_brush_size_px as f32;
                        let next = (cur * 1.25).ceil().max(cur + 1.0);
                        self.pixel_brush_size_px = (next as i32).clamp(1, 512) as u32;
                    } else {
                        self.brush.radius_uv = (self.brush.radius_uv * 1.22).clamp(0.00025, 0.50);
                    }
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
                                egui::RichText::new("Rivetline")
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
                        if ui.button("Browse War Thunder Models...").clicked() {
                            let ctx = ui.ctx().clone();
                            ui.close();
                            self.explorer.open_explorer(&ctx);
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
                        if ui.button("Watch External Texture (Live)...").clicked() {
                            let ctx = ui.ctx().clone();
                            ui.close();
                            if let Some(path) = rfd::FileDialog::new()
                                .add_filter("Textures", &["png", "tga", "dds"])
                                .pick_file()
                            {
                                self.start_watch_existing_file(path, &ctx);
                            }
                        }
                        ui.separator();
                        if ui.button("Save Project (.wtskin)...").clicked() {
                            ui.close();
                            if let Some(path) = rfd::FileDialog::new()
                                .add_filter("Rivetline Project", &["wtskin"])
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
                                .add_filter("Rivetline Project", &["wtskin"])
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

                    ui.menu_button("Help", |ui| {
                        ui.set_min_width(210.0);
                        if ui.button("Check for Updates...").clicked() {
                            ui.close();
                            self.updater_ui.open_dialog(true);
                        }
                        if ui.button("Releases Page").clicked() {
                            ui.close();
                            let url = self.updater_ui.release_page_url();
                            if let Err(e) = wt_updater::open_release_page(&url) {
                                self.status_line = format!("Could not open releases page: {e}");
                            }
                        }
                        ui.separator();
                        ui.label(
                            egui::RichText::new(format!(
                                "Rivetline v{}",
                                env!("CARGO_PKG_VERSION")
                            ))
                            .size(11.0)
                            .color(theme::colors::TEXT_MUTED),
                        );
                    });

                    if let Some(ver) = self.updater_ui.available_badge().map(str::to_string)
                        && theme::accent_button(ui, &format!("Update v{ver}")).clicked()
                    {
                        self.updater_ui.open_dialog(false);
                    }

                    if ui
                        .button(
                            egui::RichText::new("WT Models")
                                .size(11.5)
                                .color(theme::colors::ACCENT_TEXT),
                        )
                        .on_hover_text(
                            "Browse & extract vehicles directly from your War Thunder install",
                        )
                        .clicked()
                    {
                        self.explorer.open_explorer(ui.ctx());
                    }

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

                    let show_dmg_toggle = self.project.vehicle_kind == SkinVehicleKind::Aircraft
                        || self
                            .project
                            .slots
                            .get(self.project.active_slot)
                            .is_some_and(|s| s.damage_settings.enabled || s.has_factory_damage());
                    if show_dmg_toggle {
                        ui.separator();
                        let dmg_btn =
                            theme::pill_toggle(ui, self.project.preview_damaged, "Damaged")
                                .on_hover_text(
                                    "Toggle aircraft battle-damage preview (_c_dmg / _n_dmg)",
                                );
                        if dmg_btn.clicked() {
                            self.project.preview_damaged = !self.project.preview_damaged;
                            if self.project.preview_damaged {
                                if let Some(slot) =
                                    self.project.slots.get_mut(self.project.active_slot)
                                {
                                    slot.damage_settings.enabled = true;
                                }
                                self.project.refresh_active_damage_previews();
                            }
                            self.invalidate_2d_caches();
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
                        if theme::pill_toggle(
                            ui,
                            self.workspace_view == WorkspaceView::Pixel2D,
                            "2D Pixel",
                        )
                        .on_hover_text(
                            "Full Paint.NET-style 2D pixel-by-pixel editor with live mirroring",
                        )
                        .clicked()
                        {
                            self.workspace_view = WorkspaceView::Pixel2D;
                            self.pixel_crop_cache = None;
                            if self.mirror_2d == Mirror2DMode::Vehicle3D {
                                self.project
                                    .ensure_slot_baked_maps(self.project.active_slot);
                            }
                        }
                        if theme::pill_toggle(
                            ui,
                            self.workspace_view == WorkspaceView::Split,
                            "Split",
                        )
                        .on_hover_text("Side-by-side 3D viewport + 2D UV canvas")
                        .clicked()
                        {
                            self.workspace_view = WorkspaceView::Split;
                        }
                        if theme::pill_toggle(
                            ui,
                            self.workspace_view == WorkspaceView::View3D,
                            "3D",
                        )
                        .on_hover_text("Full-width 3D PBR viewport")
                        .clicked()
                        {
                            self.workspace_view = WorkspaceView::View3D;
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
                                            self.line_3d_drag = None;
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
                                            if self.workspace_view == WorkspaceView::Pixel2D
                                                && self.pixel_snap
                                            {
                                                ui.label("Size (px)");
                                                ui.add(
                                                    egui::Slider::new(
                                                        &mut self.pixel_brush_size_px,
                                                        1..=512,
                                                    )
                                                    .logarithmic(true)
                                                    .suffix(" px"),
                                                );
                                            } else {
                                                ui.label(if self.active_tool == ActiveTool::Line {
                                                    "Width"
                                                } else {
                                                    "Radius"
                                                });
                                                ui.add(
                                                    egui::Slider::new(
                                                        &mut self.brush.radius_uv,
                                                        0.00025..=0.50,
                                                    )
                                                    .logarithmic(true)
                                                    .max_decimals(4),
                                                );
                                            }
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
                                            "Mirror Left / Right (Symmetry)",
                                        );
                                    } else {
                                        ui.checkbox(
                                            &mut self.decal_project_3d,
                                            "3D Stripe Projection (Seam-Free)",
                                        );
                                        if self.decal_project_3d {
                                            if ui
                                                .checkbox(
                                                    &mut self.decal_mirror_x,
                                                    "Mirror Left / Right (Symmetry)",
                                                )
                                                .changed()
                                            {
                                                self.apply_decal_mirror_to_active();
                                            }
                                            ui.checkbox(
                                                &mut self.decal_span_all_parts,
                                                "Span All Parts",
                                            );
                                            ui.checkbox(&mut self.line_round_caps, "Round Caps");
                                            ui.horizontal(|ui| {
                                                ui.label("3D Width (m)");
                                                let w_changed = ui
                                                    .add(
                                                        egui::Slider::new(
                                                            &mut self.line_thickness_m,
                                                            0.002..=0.80,
                                                        )
                                                        .logarithmic(true)
                                                        .max_decimals(3),
                                                    )
                                                    .changed();
                                                if w_changed {
                                                    let active_slot = self.project.active_slot;
                                                    if let Some(active_layer) = self
                                                        .project
                                                        .slots
                                                        .get(active_slot)
                                                        .and_then(|s| s.active_layer)
                                                        && let Some(slot) =
                                                            self.project.slots.get_mut(active_slot)
                                                        && let Some(layer) =
                                                            slot.layers.get_mut(active_layer)
                                                        && layer.name.starts_with("3D Line")
                                                        && let SkinLayerKind::ProjectedDecal3D {
                                                            size_m,
                                                            image,
                                                            ..
                                                        } = &mut layer.kind
                                                    {
                                                        let h = image.height.max(17) as f32;
                                                        let ratio = h / (h - 16.0);
                                                        size_m[1] =
                                                            self.line_thickness_m.clamp(0.002, 2.0)
                                                                * ratio;
                                                        slot.recomposite();
                                                        self.project.sync_linked_decal_group(
                                                            active_slot,
                                                            active_layer,
                                                        );
                                                    }
                                                }
                                            });
                                        }
                                        ui.label(
                                            egui::RichText::new(
                                                "Click & drag on 3D model or 2D UV to draw a crisp straight line. Drag handles afterward to move, resize, or rotate.",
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
                                        "Mirror Left / Right (Symmetry)",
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
                                    ui.checkbox(
                                        &mut self.decal_project_3d,
                                        "3D Frustum Projection (Seam-Free)",
                                    );
                                    if self.decal_project_3d {
                                        if ui
                                            .checkbox(
                                                &mut self.decal_mirror_x,
                                                "Mirror Left / Right (Symmetry)",
                                            )
                                            .changed()
                                        {
                                            self.apply_decal_mirror_to_active();
                                        }
                                        ui.checkbox(
                                            &mut self.decal_span_all_parts,
                                            "Span All Parts",
                                        );
                                    }
                                    ui.add_space(4.0);
                                    let mut shape_tool_changed = false;
                                    let col_w = ((ui.available_width() - 6.0) / 2.0).max(70.0);
                                    egui::Grid::new("vector_shape_grid")
                                        .num_columns(2)
                                        .spacing([6.0, 4.0])
                                        .show(ui, |ui| {
                                            for (i, kind) in
                                                VectorShapeKind::ALL.iter().copied().enumerate()
                                            {
                                                let sel = self.vector_shape_kind == kind;
                                                let fill = if sel {
                                                    theme::colors::ACCENT_FILL
                                                } else {
                                                    theme::colors::WIDGET_BG
                                                };
                                                let stroke = if sel {
                                                    egui::Stroke::new(1.0, theme::colors::ACCENT)
                                                } else {
                                                    egui::Stroke::new(
                                                        1.0,
                                                        theme::colors::CARD_BORDER,
                                                    )
                                                };
                                                let txt = if sel {
                                                    theme::colors::ACCENT_TEXT
                                                } else {
                                                    theme::colors::TEXT_SECONDARY
                                                };
                                                if ui
                                                    .add_sized(
                                                        [col_w, 23.0],
                                                        egui::Button::new(
                                                            egui::RichText::new(kind.label())
                                                                .size(11.0)
                                                                .color(txt),
                                                        )
                                                        .fill(fill)
                                                        .stroke(stroke)
                                                        .corner_radius(egui::CornerRadius::same(5)),
                                                    )
                                                    .clicked()
                                                {
                                                    self.vector_shape_kind = kind;
                                                    shape_tool_changed = true;
                                                }
                                                if i % 2 == 1 {
                                                    ui.end_row();
                                                }
                                            }
                                        });
                                    ui.add_space(4.0);
                                    ui.label(
                                        egui::RichText::new("Fill Mode")
                                            .size(10.5)
                                            .color(theme::colors::TEXT_SECONDARY),
                                    );
                                    ui.horizontal(|ui| {
                                        ui.spacing_mut().item_spacing.x = 4.0;
                                        for fm in ShapeFillModeUi::ALL {
                                            if theme::pill_toggle(
                                                ui,
                                                self.shape_fill_mode == fm,
                                                fm.label(),
                                            )
                                            .clicked()
                                            {
                                                if fm == ShapeFillModeUi::Image
                                                    && self.shape_fill_image.is_none()
                                                {
                                                    if let Some(d) = self.pending_decal.as_ref() {
                                                        self.shape_fill_image =
                                                            Some(PendingDecal {
                                                                name: d.name.clone(),
                                                                image: d.image.clone(),
                                                            });
                                                    } else if let Some(path) = rfd::FileDialog::new()
                                                        .add_filter(
                                                            "Images",
                                                            &["png", "webp", "tga", "jpg", "jpeg"],
                                                        )
                                                        .pick_file()
                                                        && let Ok(img) = read_texture(&path)
                                                    {
                                                        let name = path
                                                            .file_name()
                                                            .and_then(|s| s.to_str())
                                                            .unwrap_or("fill.png")
                                                            .to_string();
                                                        self.shape_fill_image =
                                                            Some(PendingDecal { name, image: img });
                                                    }
                                                }
                                                self.shape_fill_mode = fm;
                                                shape_tool_changed = true;
                                            }
                                        }
                                    });
                                    match self.shape_fill_mode {
                                        ShapeFillModeUi::Solid => {
                                            ui.label(
                                                egui::RichText::new("Uses Primary color as fill.")
                                                    .size(10.0)
                                                    .color(theme::colors::TEXT_MUTED),
                                            );
                                        }
                                        ShapeFillModeUi::Image => {
                                            ui.horizontal(|ui| {
                                                if ui.small_button("Load Fill Image...").clicked()
                                                    && let Some(path) = rfd::FileDialog::new()
                                                        .add_filter(
                                                            "Images",
                                                            &["png", "webp", "tga", "jpg", "jpeg"],
                                                        )
                                                        .pick_file()
                                                    && let Ok(img) = read_texture(&path)
                                                {
                                                    let name = path
                                                        .file_name()
                                                        .and_then(|s| s.to_str())
                                                        .unwrap_or("fill.png")
                                                        .to_string();
                                                    self.shape_fill_image =
                                                        Some(PendingDecal { name, image: img });
                                                    shape_tool_changed = true;
                                                }
                                                if let Some(d) = self.pending_decal.as_ref()
                                                    && ui.small_button("Use Decal Image").clicked()
                                                {
                                                    self.shape_fill_image = Some(PendingDecal {
                                                        name: d.name.clone(),
                                                        image: d.image.clone(),
                                                    });
                                                    shape_tool_changed = true;
                                                }
                                            });
                                            if let Some(ref fi) = self.shape_fill_image {
                                                ui.label(
                                                    egui::RichText::new(format!(
                                                        "Image: {} ({}×{})",
                                                        fi.name, fi.image.width, fi.image.height
                                                    ))
                                                    .size(10.0)
                                                    .color(theme::colors::SUCCESS),
                                                );
                                            } else {
                                                ui.label(
                                                    egui::RichText::new("No fill image loaded (falls back to Primary color).")
                                                        .size(10.0)
                                                        .color(theme::colors::TEXT_MUTED),
                                                );
                                            }
                                            egui::Grid::new("shape_img_fill_grid")
                                                .num_columns(2)
                                                .spacing([8.0, 3.0])
                                                .show(ui, |ui| {
                                                    ui.label("Fit");
                                                    egui::ComboBox::from_id_salt("shape_img_fit")
                                                        .selected_text(self.shape_image_fit.label())
                                                        .show_ui(ui, |ui| {
                                                            for f in ShapeImageFit::ALL {
                                                                if ui
                                                                    .selectable_value(
                                                                        &mut self.shape_image_fit,
                                                                        f,
                                                                        f.label(),
                                                                    )
                                                                    .changed()
                                                                {
                                                                    shape_tool_changed = true;
                                                                }
                                                            }
                                                        });
                                                    ui.end_row();
                                                    ui.label("Scale");
                                                    shape_tool_changed |= ui
                                                        .add(egui::Slider::new(
                                                            &mut self.shape_image_scale,
                                                            0.2..=4.0,
                                                        ))
                                                        .changed();
                                                    ui.end_row();
                                                    ui.label("Rotate °");
                                                    shape_tool_changed |= ui
                                                        .add(egui::Slider::new(
                                                            &mut self.shape_image_rotation,
                                                            -180.0..=180.0,
                                                        ))
                                                        .changed();
                                                    ui.end_row();
                                                    ui.label("Offset X");
                                                    shape_tool_changed |= ui
                                                        .add(egui::Slider::new(
                                                            &mut self.shape_image_offset[0],
                                                            -1.0..=1.0,
                                                        ))
                                                        .changed();
                                                    ui.end_row();
                                                    ui.label("Offset Y");
                                                    shape_tool_changed |= ui
                                                        .add(egui::Slider::new(
                                                            &mut self.shape_image_offset[1],
                                                            -1.0..=1.0,
                                                        ))
                                                        .changed();
                                                    ui.end_row();
                                                });
                                        }
                                        ShapeFillModeUi::Camo => {
                                            egui::Grid::new("shape_camo_fill_grid")
                                                .num_columns(2)
                                                .spacing([8.0, 3.0])
                                                .show(ui, |ui| {
                                                    ui.label("Preset");
                                                    egui::ComboBox::from_id_salt(
                                                        "shape_camo_preset",
                                                    )
                                                    .selected_text(self.shape_camo_preset.label())
                                                    .show_ui(ui, |ui| {
                                                        for p in CamoPreset::ALL {
                                                            if ui
                                                                .selectable_value(
                                                                    &mut self.shape_camo_preset,
                                                                    p,
                                                                    p.label(),
                                                                )
                                                                .changed()
                                                            {
                                                                shape_tool_changed = true;
                                                            }
                                                        }
                                                    });
                                                    ui.end_row();
                                                    ui.label("Scale");
                                                    shape_tool_changed |= ui
                                                        .add(egui::Slider::new(
                                                            &mut self.shape_camo_scale,
                                                            1.0..=24.0,
                                                        ))
                                                        .changed();
                                                    ui.end_row();
                                                    ui.label("Seed");
                                                    shape_tool_changed |= ui
                                                        .add(egui::Slider::new(
                                                            &mut self.shape_camo_seed,
                                                            0..=9999,
                                                        ))
                                                        .changed();
                                                    ui.end_row();
                                                });
                                        }
                                        ShapeFillModeUi::None => {}
                                    }
                                    ui.add_space(4.0);
                                    egui::Grid::new("shape_props_grid")
                                        .num_columns(2)
                                        .spacing([8.0, 4.0])
                                        .show(ui, |ui| {
                                            ui.label("Border px");
                                            shape_tool_changed |= ui
                                                .add(egui::Slider::new(
                                                    &mut self.shape_outline_px,
                                                    0.0..=64.0,
                                                ))
                                                .changed();
                                            ui.end_row();

                                            ui.label("Border #");
                                            shape_tool_changed |= ui
                                                .color_edit_button_srgb(
                                                    &mut self.shape_outline_color,
                                                )
                                                .changed();
                                            ui.end_row();

                                            ui.label("Corners");
                                            egui::ComboBox::from_id_salt("shape_border_join")
                                                .selected_text(self.shape_border_join.label())
                                                .show_ui(ui, |ui| {
                                                    for j in ShapeBorderJoin::ALL {
                                                        if ui
                                                            .selectable_value(
                                                                &mut self.shape_border_join,
                                                                j,
                                                                j.label(),
                                                            )
                                                            .changed()
                                                        {
                                                            shape_tool_changed = true;
                                                        }
                                                    }
                                                });
                                            ui.end_row();

                                            if self.vector_shape_kind == VectorShapeKind::RoundedRect
                                            {
                                                ui.label("Radius");
                                                shape_tool_changed |= ui
                                                    .add(egui::Slider::new(
                                                        &mut self.shape_corner_radius,
                                                        0.04..=0.8,
                                                    ))
                                                    .changed();
                                                ui.end_row();
                                            }

                                            ui.label("Opacity");
                                            shape_tool_changed |= ui
                                                .add(egui::Slider::new(
                                                    &mut self.brush.opacity,
                                                    0.05..=1.0,
                                                ))
                                                .changed();
                                            ui.end_row();
                                        });
                                    if shape_tool_changed {
                                        self.apply_shape_tool_to_active();
                                    }
                                    ui.label(
                                        egui::RichText::new(
                                            "Click 3D model or drag on 2D UV to insert a shape. Changes above update the selected shape live.",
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
                                        if ui
                                            .checkbox(
                                                &mut self.decal_mirror_x,
                                                "Mirror Left / Right (Symmetry)",
                                            )
                                            .changed()
                                        {
                                            self.apply_decal_mirror_to_active();
                                        }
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
                                                "Click on 3D mesh or 2D UV to place. Drag box/handles to move, resize, or rotate · Del to remove.",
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
                                        if ui
                                            .checkbox(
                                                &mut self.decal_mirror_x,
                                                "Mirror Left / Right (Symmetry)",
                                            )
                                            .changed()
                                        {
                                            self.apply_decal_mirror_to_active();
                                        }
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
                        let prev_pri_color = self.brush.color;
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
                            if self.brush.color != prev_pri_color
                                && self.active_tool == ActiveTool::Shape
                                && self.shape_fill_mode == ShapeFillModeUi::Solid
                            {
                                self.apply_shape_tool_to_active();
                            }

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
                                self.invalidate_2d_caches();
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
                        // 1. Aircraft Battle-Damage Card OR Tank Camo Preview Card
                        if self.project.vehicle_kind == SkinVehicleKind::Aircraft {
                            let active_slot = self.project.active_slot;
                            let mut dmg_changed = false;
                            theme::section_card(ui, "Aircraft Damage (_c_dmg / _n_dmg)", |ui| {
                                if let Some(slot) = self.project.slots.get_mut(active_slot) {
                                    let has_factory = slot.has_factory_damage();
                                    ui.horizontal(|ui| {
                                        if has_factory {
                                            theme::badge_pill(
                                                ui,
                                                "Factory _dmg Mask",
                                                theme::colors::SUCCESS,
                                            );
                                        } else {
                                            theme::badge_pill(
                                                ui,
                                                "Procedural Damage",
                                                theme::colors::ACCENT,
                                            );
                                        }
                                    });
                                    ui.add_space(4.0);
                                    if ui
                                        .checkbox(
                                            &mut slot.damage_settings.enabled,
                                            "Auto-Generate _c_dmg / _n_dmg on Export",
                                        )
                                        .changed()
                                    {
                                        dmg_changed = true;
                                    }
                                    ui.add_space(4.0);
                                    ui.horizontal(|ui| {
                                        if theme::pill_toggle(
                                            ui,
                                            !self.project.preview_damaged,
                                            "Intact",
                                        )
                                        .clicked()
                                        {
                                            self.project.preview_damaged = false;
                                            dmg_changed = true;
                                        }
                                        if theme::pill_toggle(
                                            ui,
                                            self.project.preview_damaged,
                                            "Damaged",
                                        )
                                        .clicked()
                                        {
                                            self.project.preview_damaged = true;
                                            slot.damage_settings.enabled = true;
                                            dmg_changed = true;
                                        }
                                    });
                                    if slot.damage_settings.enabled {
                                        ui.add_space(4.0);
                                        egui::Grid::new("aircraft_dmg_grid")
                                            .num_columns(2)
                                            .spacing([8.0, 5.0])
                                            .show(ui, |ui| {
                                                ui.label("Intensity");
                                                dmg_changed |= ui
                                                    .add(egui::Slider::new(
                                                        &mut slot.damage_settings.intensity,
                                                        0.0..=1.5,
                                                    ))
                                                    .changed();
                                                ui.end_row();
                                                ui.label("Scorch");
                                                dmg_changed |= ui
                                                    .add(egui::Slider::new(
                                                        &mut slot.damage_settings.scorch,
                                                        0.0..=1.5,
                                                    ))
                                                    .changed();
                                                ui.end_row();
                                                if !has_factory {
                                                    ui.label("Hole Density");
                                                    dmg_changed |= ui
                                                        .add(egui::Slider::new(
                                                            &mut slot.damage_settings.hole_density,
                                                            0.0..=1.0,
                                                        ))
                                                        .changed();
                                                    ui.end_row();
                                                    ui.label("Seed");
                                                    ui.horizontal(|ui| {
                                                        dmg_changed |= ui
                                                            .add(
                                                                egui::DragValue::new(
                                                                    &mut slot.damage_settings.seed,
                                                                )
                                                                .speed(1),
                                                            )
                                                            .changed();
                                                        if ui.small_button("Randomize").clicked() {
                                                            slot.damage_settings.seed = slot
                                                                .damage_settings
                                                                .seed
                                                                .wrapping_mul(1_664_525)
                                                                .wrapping_add(1_013_904_223);
                                                            dmg_changed = true;
                                                        }
                                                    });
                                                    ui.end_row();
                                                }
                                            });
                                    }
                                }
                            });
                            if dmg_changed {
                                self.project.refresh_active_damage_previews();
                                self.invalidate_2d_caches();
                            }
                        } else {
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
                        }

                        // 2. Paint.NET-Style Layers Card
                        let active_slot = self.project.active_slot;
                        let is_wtveh = self.project.vehicle_pack.is_some();
                        let mut remove_idx: Option<usize> = None;
                        let mut sync_layer_idx: Option<usize> = None;
                        let mut synced_mirror: Option<bool> = None;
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
                                                    self.show_transform_gizmo = true;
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
                                                        .add(
                                                            egui::Slider::new(
                                                                &mut scale_uv[0],
                                                                0.001..=1.5,
                                                            )
                                                            .logarithmic(true)
                                                            .max_decimals(4),
                                                        )
                                                        .changed();
                                                    ui.end_row();
                                                    ui.label("Scale H");
                                                    dirty |= ui
                                                        .add(
                                                            egui::Slider::new(
                                                                &mut scale_uv[1],
                                                                0.001..=1.5,
                                                            )
                                                            .logarithmic(true)
                                                            .max_decimals(4),
                                                        )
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
                                            mirror_axis_z,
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
                                                        .add(
                                                            egui::Slider::new(
                                                                &mut size_m[0],
                                                                0.002..=6.0,
                                                            )
                                                            .logarithmic(true)
                                                            .max_decimals(3),
                                                        )
                                                        .changed();
                                                    ui.end_row();
                                                    ui.label("Size H");
                                                    ch |= ui
                                                        .add(
                                                            egui::Slider::new(
                                                                &mut size_m[1],
                                                                0.002..=6.0,
                                                            )
                                                            .logarithmic(true)
                                                            .max_decimals(3),
                                                        )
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
                                            if ui
                                                .checkbox(
                                                    mirror_x,
                                                    "Mirror Left / Right (Symmetry)",
                                                )
                                                .changed()
                                            {
                                                *mirror_axis_z = is_wtveh;
                                                synced_mirror = Some(*mirror_x);
                                                ch = true;
                                            }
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

                        if let Some(m) = synced_mirror {
                            self.decal_mirror_x = m;
                        }
                        if let Some(layer_idx) = sync_layer_idx {
                            self.project.sync_linked_decal_group(active_slot, layer_idx);
                        }

                        // Live Vector Shape Fill & Border Editor in Layer Inspector
                        let mut rerasterize_shape = false;
                        if let Some(slot) = self.project.slots.get_mut(active_slot)
                            && let Some(active_idx) = slot.active_layer
                            && let Some(layer) = slot.layers.get_mut(active_idx)
                            && let Some(spec) = match &mut layer.kind {
                                SkinLayerKind::Decal { shape_spec, .. }
                                | SkinLayerKind::ProjectedDecal3D { shape_spec, .. } => {
                                    shape_spec.as_mut()
                                }
                                _ => None,
                            }
                        {
                            ui.add_space(6.0);
                            ui.separator();
                            ui.label(
                                egui::RichText::new("SHAPE FILL & BORDER")
                                    .size(10.5)
                                    .strong()
                                    .color(theme::colors::TEXT_SECONDARY),
                            );
                            egui::Grid::new("inspector_shape_grid")
                                .num_columns(2)
                                .spacing([8.0, 4.0])
                                .show(ui, |ui| {
                                    ui.label("Shape");
                                    egui::ComboBox::from_id_salt("insp_shape_kind")
                                        .selected_text(spec.kind.label())
                                        .show_ui(ui, |ui| {
                                            for k in VectorShapeKind::ALL {
                                                if ui
                                                    .selectable_value(&mut spec.kind, k, k.label())
                                                    .changed()
                                                {
                                                    rerasterize_shape = true;
                                                }
                                            }
                                        });
                                    ui.end_row();
                                    ui.label("Border px");
                                    rerasterize_shape |= ui
                                        .add(egui::Slider::new(
                                            &mut spec.outline_width_px,
                                            0.0..=64.0,
                                        ))
                                        .changed();
                                    ui.end_row();
                                    ui.label("Border #");
                                    let mut brgb = [
                                        spec.outline_color[0],
                                        spec.outline_color[1],
                                        spec.outline_color[2],
                                    ];
                                    if ui.color_edit_button_srgb(&mut brgb).changed() {
                                        spec.outline_color = [brgb[0], brgb[1], brgb[2], 255];
                                        rerasterize_shape = true;
                                    }
                                    ui.end_row();
                                    ui.label("Corners");
                                    egui::ComboBox::from_id_salt("insp_border_join")
                                        .selected_text(spec.border_join.label())
                                        .show_ui(ui, |ui| {
                                            for j in ShapeBorderJoin::ALL {
                                                if ui
                                                    .selectable_value(
                                                        &mut spec.border_join,
                                                        j,
                                                        j.label(),
                                                    )
                                                    .changed()
                                                {
                                                    rerasterize_shape = true;
                                                }
                                            }
                                        });
                                    ui.end_row();
                                });
                            let cur_fm = match spec.fill {
                                ShapeFillKind::Solid(_) => ShapeFillModeUi::Solid,
                                ShapeFillKind::Image { .. } => ShapeFillModeUi::Image,
                                ShapeFillKind::ProceduralCamo { .. } => ShapeFillModeUi::Camo,
                                ShapeFillKind::None => ShapeFillModeUi::None,
                            };
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = 4.0;
                                for fm in ShapeFillModeUi::ALL {
                                    if theme::pill_toggle(ui, cur_fm == fm, fm.label()).clicked()
                                        && fm != cur_fm
                                    {
                                        spec.fill = match fm {
                                            ShapeFillModeUi::Solid => ShapeFillKind::Solid([
                                                self.brush.color[0],
                                                self.brush.color[1],
                                                self.brush.color[2],
                                                255,
                                            ]),
                                            ShapeFillModeUi::Image => {
                                                let picked = if let Some(ref fi) =
                                                    self.shape_fill_image
                                                {
                                                    Some((
                                                        fi.name.clone(),
                                                        Arc::new(fi.image.clone()),
                                                    ))
                                                } else if let Some(ref d) = self.pending_decal {
                                                    self.shape_fill_image = Some(PendingDecal {
                                                        name: d.name.clone(),
                                                        image: d.image.clone(),
                                                    });
                                                    Some((
                                                        d.name.clone(),
                                                        Arc::new(d.image.clone()),
                                                    ))
                                                } else if let Some(path) = rfd::FileDialog::new()
                                                    .add_filter(
                                                        "Images",
                                                        &["png", "webp", "tga", "jpg", "jpeg"],
                                                    )
                                                    .pick_file()
                                                    && let Ok(img) = read_texture(&path)
                                                {
                                                    let name = path
                                                        .file_name()
                                                        .and_then(|s| s.to_str())
                                                        .unwrap_or("fill.png")
                                                        .to_string();
                                                    let arc = Arc::new(img.clone());
                                                    self.shape_fill_image = Some(PendingDecal {
                                                        name: name.clone(),
                                                        image: img,
                                                    });
                                                    Some((name, arc))
                                                } else {
                                                    None
                                                };
                                                if let Some((source_name, image)) = picked {
                                                    ShapeFillKind::Image {
                                                        source_name,
                                                        image,
                                                        fit: self.shape_image_fit,
                                                        scale: self.shape_image_scale,
                                                        offset: self.shape_image_offset,
                                                        rotation_deg: self.shape_image_rotation,
                                                    }
                                                } else {
                                                    // User canceled file picker — keep current fill unchanged
                                                    continue;
                                                }
                                            }
                                            ShapeFillModeUi::Camo => {
                                                ShapeFillKind::ProceduralCamo {
                                                    preset: self.shape_camo_preset,
                                                    scale: self.shape_camo_scale,
                                                    seed: self.shape_camo_seed,
                                                    opacity: 1.0,
                                                }
                                            }
                                            ShapeFillModeUi::None => ShapeFillKind::None,
                                        };
                                        rerasterize_shape = true;
                                    }
                                }
                            });
                            match &mut spec.fill {
                                ShapeFillKind::Solid(col) => {
                                    let mut rgb = [col[0], col[1], col[2]];
                                    if ui.color_edit_button_srgb(&mut rgb).changed() {
                                        *col = [rgb[0], rgb[1], rgb[2], 255];
                                        rerasterize_shape = true;
                                    }
                                }
                                ShapeFillKind::Image {
                                    source_name,
                                    image,
                                    fit,
                                    scale,
                                    offset,
                                    rotation_deg,
                                } => {
                                    if ui.small_button("Load Fill Image...").clicked()
                                        && let Some(path) = rfd::FileDialog::new()
                                            .add_filter(
                                                "Images",
                                                &["png", "webp", "tga", "jpg", "jpeg"],
                                            )
                                            .pick_file()
                                        && let Ok(img) = read_texture(&path)
                                    {
                                        *source_name = path
                                            .file_name()
                                            .and_then(|s| s.to_str())
                                            .unwrap_or("fill.png")
                                            .to_string();
                                        *image = Arc::new(img);
                                        rerasterize_shape = true;
                                    }
                                    egui::Grid::new("insp_img_fill_grid")
                                        .num_columns(2)
                                        .spacing([8.0, 3.0])
                                        .show(ui, |ui| {
                                            ui.label("Fit");
                                            egui::ComboBox::from_id_salt("insp_img_fit")
                                                .selected_text(fit.label())
                                                .show_ui(ui, |ui| {
                                                    for f in ShapeImageFit::ALL {
                                                        if ui
                                                            .selectable_value(fit, f, f.label())
                                                            .changed()
                                                        {
                                                            rerasterize_shape = true;
                                                        }
                                                    }
                                                });
                                            ui.end_row();
                                            ui.label("Scale");
                                            rerasterize_shape |= ui
                                                .add(egui::Slider::new(scale, 0.2..=4.0))
                                                .changed();
                                            ui.end_row();
                                            ui.label("Rotate °");
                                            rerasterize_shape |= ui
                                                .add(egui::Slider::new(
                                                    rotation_deg,
                                                    -180.0..=180.0,
                                                ))
                                                .changed();
                                            ui.end_row();
                                            ui.label("Offset X");
                                            rerasterize_shape |= ui
                                                .add(egui::Slider::new(&mut offset[0], -1.0..=1.0))
                                                .changed();
                                            ui.end_row();
                                            ui.label("Offset Y");
                                            rerasterize_shape |= ui
                                                .add(egui::Slider::new(&mut offset[1], -1.0..=1.0))
                                                .changed();
                                            ui.end_row();
                                        });
                                }
                                ShapeFillKind::ProceduralCamo {
                                    preset,
                                    scale,
                                    seed,
                                    ..
                                } => {
                                    egui::Grid::new("insp_camo_fill_grid")
                                        .num_columns(2)
                                        .spacing([8.0, 3.0])
                                        .show(ui, |ui| {
                                            ui.label("Preset");
                                            egui::ComboBox::from_id_salt("insp_camo_preset")
                                                .selected_text(preset.label())
                                                .show_ui(ui, |ui| {
                                                    for p in CamoPreset::ALL {
                                                        if ui
                                                            .selectable_value(preset, p, p.label())
                                                            .changed()
                                                        {
                                                            rerasterize_shape = true;
                                                        }
                                                    }
                                                });
                                            ui.end_row();
                                            ui.label("Scale");
                                            rerasterize_shape |= ui
                                                .add(egui::Slider::new(scale, 1.0..=24.0))
                                                .changed();
                                            ui.end_row();
                                            ui.label("Seed");
                                            rerasterize_shape |=
                                                ui.add(egui::Slider::new(seed, 0..=9999)).changed();
                                            ui.end_row();
                                        });
                                }
                                ShapeFillKind::None => {}
                            }
                        }
                        if rerasterize_shape
                            && let Some(active_idx) = self
                                .project
                                .slots
                                .get(active_slot)
                                .and_then(|s| s.active_layer)
                        {
                            self.project
                                .rerasterize_shape_layer(active_slot, active_idx);
                            let synced_spec = self
                                .project
                                .slots
                                .get(active_slot)
                                .and_then(|s| s.layers.get(active_idx))
                                .and_then(|l| match &l.kind {
                                    SkinLayerKind::Decal { shape_spec, .. }
                                    | SkinLayerKind::ProjectedDecal3D { shape_spec, .. } => {
                                        shape_spec.clone()
                                    }
                                    _ => None,
                                });
                            if let Some(spec) = synced_spec {
                                self.vector_shape_kind = spec.kind;
                                self.shape_outline_px = spec.outline_width_px;
                                self.shape_outline_color = [
                                    spec.outline_color[0],
                                    spec.outline_color[1],
                                    spec.outline_color[2],
                                ];
                                self.shape_border_join = spec.border_join;
                                self.shape_corner_radius = spec.corner_radius_frac;
                                match spec.fill {
                                    ShapeFillKind::Solid(_) => {
                                        self.shape_fill_mode = ShapeFillModeUi::Solid;
                                    }
                                    ShapeFillKind::Image {
                                        fit,
                                        scale,
                                        offset,
                                        rotation_deg,
                                        ..
                                    } => {
                                        self.shape_fill_mode = ShapeFillModeUi::Image;
                                        self.shape_image_fit = fit;
                                        self.shape_image_scale = scale;
                                        self.shape_image_offset = offset;
                                        self.shape_image_rotation = rotation_deg;
                                    }
                                    ShapeFillKind::ProceduralCamo {
                                        preset,
                                        scale,
                                        seed,
                                        ..
                                    } => {
                                        self.shape_fill_mode = ShapeFillModeUi::Camo;
                                        self.shape_camo_preset = preset;
                                        self.shape_camo_scale = scale;
                                        self.shape_camo_seed = seed;
                                    }
                                    ShapeFillKind::None => {
                                        self.shape_fill_mode = ShapeFillModeUi::None;
                                    }
                                }
                            }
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

                        // 2b. External Editor Live File-Watch Round-Trip
                        let mut ext_action: Option<&'static str> = None;
                        let active_is_decal = self
                            .project
                            .slots
                            .get(active_slot)
                            .and_then(|s| s.active_layer.and_then(|i| s.layers.get(i)))
                            .is_some_and(|l| {
                                matches!(
                                    l.kind,
                                    SkinLayerKind::Decal { .. }
                                        | SkinLayerKind::ProjectedDecal3D { .. }
                                )
                            });
                        theme::section_card(ui, "External Editor (Live Watch)", |ui| {
                            if let Some(ref w) = self.external_watcher {
                                let fname = w
                                    .path
                                    .file_name()
                                    .and_then(|s| s.to_str())
                                    .unwrap_or("file");
                                ui.horizontal(|ui| {
                                    theme::badge_pill(
                                        ui,
                                        "LIVE WATCHING",
                                        theme::colors::SUCCESS,
                                    );
                                    ui.label(
                                        egui::RichText::new(format!("{} reload(s)", w.reload_count))
                                            .size(11.0)
                                            .color(theme::colors::TEXT_MUTED),
                                    );
                                });
                                ui.add(
                                    egui::Label::new(
                                        egui::RichText::new(fname)
                                            .size(11.5)
                                            .monospace()
                                            .color(theme::colors::TEXT_PRIMARY),
                                    )
                                    .truncate(),
                                );
                                if let Some(ref err) = w.last_error {
                                    ui.label(
                                        egui::RichText::new(err)
                                            .size(10.5)
                                            .color(theme::colors::WARNING),
                                    );
                                }
                                ui.add_space(4.0);
                                ui.horizontal(|ui| {
                                    if ui.small_button("Open").clicked() {
                                        ext_action = Some("open");
                                    }
                                    if ui.small_button("Reload").clicked() {
                                        ext_action = Some("reload");
                                    }
                                    if ui.small_button("Stop").clicked() {
                                        ext_action = Some("stop");
                                    }
                                });
                            } else {
                                ui.horizontal_wrapped(|ui| {
                                    if ui
                                        .small_button("Edit Slot in Editor")
                                        .on_hover_text(
                                            "Export active slot PNG, open in default editor, and auto-reload on save",
                                        )
                                        .clicked()
                                    {
                                        ext_action = Some("edit_slot");
                                    }
                                    if ui
                                        .add_enabled(
                                            active_is_decal,
                                            egui::Button::new("Edit Active Decal").small(),
                                        )
                                        .on_hover_text(
                                            "Export selected decal/shape PNG and auto-reload on save",
                                        )
                                        .clicked()
                                    {
                                        ext_action = Some("edit_decal");
                                    }
                                    if ui
                                        .small_button("Watch File...")
                                        .on_hover_text(
                                            "Watch any existing PNG/TGA/DDS file and live-apply changes",
                                        )
                                        .clicked()
                                    {
                                        ext_action = Some("watch_file");
                                    }
                                });
                            }
                        });
                        if let Some(action) = ext_action {
                            let ctx = ui.ctx().clone();
                            match action {
                                "edit_slot" => self.start_external_edit_slot(&ctx),
                                "edit_decal" => self.start_external_edit_decal(&ctx),
                                "watch_file" => {
                                    if let Some(path) = rfd::FileDialog::new()
                                        .add_filter("Textures", &["png", "tga", "dds"])
                                        .pick_file()
                                    {
                                        self.start_watch_existing_file(path, &ctx);
                                    }
                                }
                                "open" => {
                                    if let Some(ref w) = self.external_watcher
                                        && let Err(e) = external_watch::open_in_default_editor(&w.path)
                                    {
                                        self.status_line = format!("Failed opening editor: {e}");
                                    }
                                }
                                "reload" => {
                                    let reloaded = self.external_watcher.as_mut().map(|w| {
                                        (
                                            w.target.clone(),
                                            w.path.clone(),
                                            w.reload_now(),
                                        )
                                    });
                                    if let Some((target, path, res)) = reloaded {
                                        match res {
                                            Ok(tex) => self.apply_watch_reload(target, &path, tex),
                                            Err(e) => {
                                                self.status_line =
                                                    format!("Reload failed: {e:#}");
                                            }
                                        }
                                    }
                                }
                                "stop" => {
                                    self.external_watcher = None;
                                    self.status_line = "Stopped external file watch".into();
                                }
                                _ => {}
                            }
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
                let (rect_3d, rect_2d) = match self.workspace_view {
                    WorkspaceView::View3D => (Some(total_rect), None),
                    WorkspaceView::Split => {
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
                        (Some(left), Some(right))
                    }
                    WorkspaceView::Pixel2D => (None, Some(total_rect)),
                };

                let space_held = ctx.input(|i| i.key_down(egui::Key::Space));
                let ppp = ctx.pixels_per_point();

                // 1. 3D Hardware wgpu Viewport
                if let Some(rect_3d) = rect_3d {
                let resp_3d = ui.allocate_rect(rect_3d, egui::Sense::click_and_drag());
                let aspect = (rect_3d.width().max(1.0)) / (rect_3d.height().max(1.0));

                // Handle 3D camera + interactive transform gizmo + Paint.NET-style 3D tools
                if resp_3d.hovered() {
                    let scroll = ctx.input(|i| i.smooth_scroll_delta.y);
                    if scroll.abs() > 0.01 {
                        self.camera.zoom(scroll * 0.002);
                    }
                }
                let view_proj_3d = self.camera.view_proj(aspect);

                // Compute projected screen-space 3D gizmo for active ProjectedDecal3D layer
                let gizmo_3d_geo = if self.show_transform_gizmo
                    && self.active_tool.shows_transform_gizmo()
                    && let Some(slot) = self.project.slots.get(self.project.active_slot)
                    && let Some(lidx) = slot.active_layer
                    && let Some(layer) = slot.layers.get(lidx)
                    && let SkinLayerKind::ProjectedDecal3D {
                        origin,
                        right,
                        up,
                        size_m,
                        rotation_deg,
                        ..
                    } = &layer.kind
                {
                    let orig = Vec3::from_array(*origin);
                    let r_ax = Vec3::from_array(*right).normalize_or(Vec3::X);
                    let u_ax = Vec3::from_array(*up).normalize_or(Vec3::Y);
                    let (sin_r, cos_r) = rotation_deg.to_radians().sin_cos();
                    let r_rot = r_ax * cos_r + u_ax * sin_r;
                    let u_rot = -r_ax * sin_r + u_ax * cos_r;
                    let hw = size_m[0] * 0.5;
                    let hh = size_m[1] * 0.5;
                    let p_tl = orig - r_rot * hw + u_rot * hh;
                    let p_tr = orig + r_rot * hw + u_rot * hh;
                    let p_br = orig + r_rot * hw - u_rot * hh;
                    let p_bl = orig - r_rot * hw - u_rot * hh;
                    let p_top = orig + u_rot * hh;
                    let p_right = orig + r_rot * hw;
                    let p_bot = orig - u_rot * hh;
                    let p_left = orig - r_rot * hw;
                    if let (
                        Some(sc_tl),
                        Some(sc_tr),
                        Some(sc_br),
                        Some(sc_bl),
                        Some(sc_top),
                        Some(sc_right),
                        Some(sc_bot),
                        Some(sc_left),
                        Some(sc_c),
                    ) = (
                        project_world_to_screen(view_proj_3d, rect_3d, p_tl),
                        project_world_to_screen(view_proj_3d, rect_3d, p_tr),
                        project_world_to_screen(view_proj_3d, rect_3d, p_br),
                        project_world_to_screen(view_proj_3d, rect_3d, p_bl),
                        project_world_to_screen(view_proj_3d, rect_3d, p_top),
                        project_world_to_screen(view_proj_3d, rect_3d, p_right),
                        project_world_to_screen(view_proj_3d, rect_3d, p_bot),
                        project_world_to_screen(view_proj_3d, rect_3d, p_left),
                        project_world_to_screen(view_proj_3d, rect_3d, orig),
                    ) {
                        let up_dir = (sc_top - sc_c).normalized();
                        let rot_sc = if up_dir.length_sq() > 0.1 {
                            sc_top + up_dir * 26.0
                        } else {
                            sc_top - egui::vec2(0.0, 26.0)
                        };
                        let right_dir = (sc_right - sc_c).normalized();
                        Some((
                            self.project.active_slot,
                            lidx,
                            [sc_tl, sc_tr, sc_br, sc_bl],
                            [sc_top, sc_right, sc_bot, sc_left],
                            sc_c,
                            rot_sc,
                            right_dir,
                            up_dir,
                            *size_m,
                            *rotation_deg,
                        ))
                    } else {
                        None
                    }
                } else {
                    None
                };

                let mut gizmo_consumed_3d = false;
                if !space_held
                    && !resp_3d.dragged_by(egui::PointerButton::Secondary)
                    && !resp_3d.dragged_by(egui::PointerButton::Middle)
                {
                    let shift_held = ctx.input(|i| i.modifiers.shift);
                    if let Some((
                        g_slot,
                        g_layer,
                        corners,
                        edges,
                        center_sc,
                        rot_sc,
                        r_dir,
                        u_dir,
                        cur_size,
                        cur_rot,
                    )) = gizmo_3d_geo
                    {
                        if let Some(hover) = resp_3d.hover_pos()
                            && self.active_gizmo_drag.is_none()
                            && let Some(h) = hit_test_gizmo(hover, corners, edges, rot_sc)
                        {
                            ctx.set_cursor_icon(gizmo_cursor(h, false));
                        }

                        if resp_3d.drag_started_by(egui::PointerButton::Primary)
                            && let Some(ptr) = resp_3d.interact_pointer_pos()
                            && let Some(handle) = hit_test_gizmo(ptr, corners, edges, rot_sc)
                        {
                            let linked_gid = self
                                .project
                                .slots
                                .get(g_slot)
                                .and_then(|s| s.layers.get(g_layer))
                                .and_then(|l| match &l.kind {
                                    SkinLayerKind::ProjectedDecal3D { group_id, .. } => *group_id,
                                    _ => None,
                                });
                            let undo_slots: Vec<usize> = if let Some(gid) = linked_gid {
                                self.project
                                    .slots
                                    .iter()
                                    .enumerate()
                                    .filter_map(|(i, s)| {
                                        if i == g_slot
                                            || s.layers.iter().any(|l| {
                                                matches!(
                                                    &l.kind,
                                                    SkinLayerKind::ProjectedDecal3D {
                                                        group_id: Some(og),
                                                        ..
                                                    } if *og == gid
                                                )
                                            })
                                        {
                                            Some(i)
                                        } else {
                                            None
                                        }
                                    })
                                    .collect()
                            } else {
                                vec![g_slot]
                            };
                            self.project.push_undo_for_slots(&undo_slots);
                            let rel = ptr - center_sc;
                            self.active_gizmo_drag = Some(ActiveGizmoDrag {
                                is_3d: true,
                                slot_idx: g_slot,
                                layer_idx: g_layer,
                                handle,
                                start_size: cur_size,
                                start_center_uv: [0.0, 0.0],
                                start_rotation_deg: cur_rot,
                                start_angle_rad: rel.y.atan2(rel.x),
                                start_dist: rel.length().max(12.0),
                                start_axis_u: rel.dot(r_dir).abs().max(8.0),
                                start_axis_v: rel.dot(u_dir).abs().max(8.0),
                                center_screen: center_sc,
                                axis_r_screen: r_dir,
                                axis_u_screen: u_dir,
                                last_recomposite: Instant::now(),
                                dirty: false,
                            });
                        }
                    }

                    if let Some(drag) = self.active_gizmo_drag.as_mut()
                        && drag.is_3d
                    {
                        gizmo_consumed_3d = true;
                        ctx.set_cursor_icon(gizmo_cursor(drag.handle, true));
                        if resp_3d.dragged_by(egui::PointerButton::Primary)
                            && let Some(ptr) = resp_3d.interact_pointer_pos()
                        {
                            let mut changed = false;
                            match drag.handle {
                                GizmoHandle::Move => {
                                    let ndc_x =
                                        ((ptr.x - rect_3d.left()) / rect_3d.width()) * 2.0 - 1.0;
                                    let ndc_y =
                                        1.0 - ((ptr.y - rect_3d.top()) / rect_3d.height()) * 2.0;
                                    let ray = self.camera.ray(Vec2::new(ndc_x, ndc_y), aspect);
                                    if let Some((_, wp, wn, _)) = self.project.pick_3d(ray) {
                                        let (new_r, new_u) = SkinProject::recompute_decal_basis(wn);
                                        if let Some(layer) = self
                                            .project
                                            .slots
                                            .get_mut(drag.slot_idx)
                                            .and_then(|s| s.layers.get_mut(drag.layer_idx))
                                            && let SkinLayerKind::ProjectedDecal3D {
                                                origin,
                                                normal,
                                                right,
                                                up,
                                                ..
                                            } = &mut layer.kind
                                        {
                                            *origin = wp.to_array();
                                            *normal = wn.to_array();
                                            *right = new_r;
                                            *up = new_u;
                                            changed = true;
                                        }
                                    }
                                }
                                GizmoHandle::Rotate => {
                                    let rel = ptr - drag.center_screen;
                                    let ang = rel.y.atan2(rel.x);
                                    let delta_deg = (ang - drag.start_angle_rad).to_degrees();
                                    if let Some(layer) = self
                                        .project
                                        .slots
                                        .get_mut(drag.slot_idx)
                                        .and_then(|s| s.layers.get_mut(drag.layer_idx))
                                        && let SkinLayerKind::ProjectedDecal3D {
                                            rotation_deg, ..
                                        } = &mut layer.kind
                                    {
                                        *rotation_deg =
                                            (drag.start_rotation_deg - delta_deg).rem_euclid(360.0);
                                        if *rotation_deg > 180.0 {
                                            *rotation_deg -= 360.0;
                                        }
                                        changed = true;
                                    }
                                }
                                GizmoHandle::Corner(_) => {
                                    let rel = ptr - drag.center_screen;
                                    if let Some(layer) = self
                                        .project
                                        .slots
                                        .get_mut(drag.slot_idx)
                                        .and_then(|s| s.layers.get_mut(drag.layer_idx))
                                        && let SkinLayerKind::ProjectedDecal3D { size_m, .. } =
                                            &mut layer.kind
                                    {
                                        if shift_held {
                                            let sx = (rel.dot(drag.axis_r_screen).abs()
                                                / drag.start_axis_u)
                                                .clamp(0.01, 10.0);
                                            let sy = (rel.dot(drag.axis_u_screen).abs()
                                                / drag.start_axis_v)
                                                .clamp(0.01, 10.0);
                                            size_m[0] = (drag.start_size[0] * sx).clamp(0.002, 24.0);
                                            size_m[1] = (drag.start_size[1] * sy).clamp(0.002, 24.0);
                                        } else {
                                            let scale = (rel.length() / drag.start_dist)
                                                .clamp(0.01, 12.0);
                                            size_m[0] =
                                                (drag.start_size[0] * scale).clamp(0.002, 24.0);
                                            size_m[1] =
                                                (drag.start_size[1] * scale).clamp(0.002, 24.0);
                                        }
                                        changed = true;
                                    }
                                }
                                GizmoHandle::Edge(edge_idx) => {
                                    let rel = ptr - drag.center_screen;
                                    if let Some(layer) = self
                                        .project
                                        .slots
                                        .get_mut(drag.slot_idx)
                                        .and_then(|s| s.layers.get_mut(drag.layer_idx))
                                        && let SkinLayerKind::ProjectedDecal3D { size_m, .. } =
                                            &mut layer.kind
                                    {
                                        if edge_idx == 1 || edge_idx == 3 {
                                            let sx = (rel.dot(drag.axis_r_screen).abs()
                                                / drag.start_axis_u)
                                                .clamp(0.01, 10.0);
                                            size_m[0] = (drag.start_size[0] * sx).clamp(0.002, 24.0);
                                        } else {
                                            let sy = (rel.dot(drag.axis_u_screen).abs()
                                                / drag.start_axis_v)
                                                .clamp(0.01, 10.0);
                                            size_m[1] = (drag.start_size[1] * sy).clamp(0.002, 24.0);
                                        }
                                        changed = true;
                                    }
                                }
                            }
                            if changed {
                                drag.dirty = true;
                                if drag.last_recomposite.elapsed() >= Duration::from_millis(50) {
                                    let sidx = drag.slot_idx;
                                    let lidx = drag.layer_idx;
                                    if let Some(slot) = self.project.slots.get_mut(sidx) {
                                        slot.recomposite();
                                    }
                                    self.project.sync_linked_decal_group(sidx, lidx);
                                    drag.last_recomposite = Instant::now();
                                    drag.dirty = false;
                                }
                            }
                        }
                        if resp_3d.drag_stopped()
                            && let Some(done) = self.active_gizmo_drag.take()
                        {
                            let rerasterized = matches!(
                                done.handle,
                                GizmoHandle::Edge(_) | GizmoHandle::Corner(_)
                            ) && self
                                .project
                                .rerasterize_shape_layer(done.slot_idx, done.layer_idx);
                            if !rerasterized && done.dirty {
                                if let Some(slot) = self.project.slots.get_mut(done.slot_idx) {
                                    slot.recomposite();
                                }
                                self.project
                                    .sync_linked_decal_group(done.slot_idx, done.layer_idx);
                            }
                        }
                    }
                }

                let orbiting_3d = !gizmo_consumed_3d
                    && (resp_3d.dragged_by(egui::PointerButton::Secondary)
                        || ((self.active_tool == ActiveTool::Orbit || space_held)
                            && resp_3d.dragged_by(egui::PointerButton::Primary)));
                if orbiting_3d {
                    let d = resp_3d.drag_delta();
                    self.camera.orbit(d.x * 0.007, d.y * 0.007);
                }
                if resp_3d.dragged_by(egui::PointerButton::Middle) {
                    let d = resp_3d.drag_delta();
                    self.camera.pan(d.x * 0.003, d.y * 0.003);
                }

                if !space_held
                    && !gizmo_consumed_3d
                    && let Some(pos) = resp_3d.interact_pointer_pos()
                {
                    let ndc_x = ((pos.x - rect_3d.left()) / rect_3d.width()) * 2.0 - 1.0;
                    let ndc_y = 1.0 - ((pos.y - rect_3d.top()) / rect_3d.height()) * 2.0;
                    let ray = self.camera.ray(Vec2::new(ndc_x, ndc_y), aspect);

                    match self.active_tool {
                        ActiveTool::Brush | ActiveTool::Eraser
                            if resp_3d.dragged_by(egui::PointerButton::Primary)
                                || resp_3d.clicked_by(egui::PointerButton::Primary) =>
                        {
                            let erase = self.active_tool == ActiveTool::Eraser;
                            if resp_3d.drag_started_by(egui::PointerButton::Primary)
                                || resp_3d.clicked_by(egui::PointerButton::Primary)
                            {
                                if let Some((slot_idx, _, _, _)) = self.project.pick_3d(ray) {
                                    self.project.push_undo_for_slot(slot_idx);
                                }
                                self.last_3d_brush_drag = None;
                            }
                            let (from_ray, prev_pri, prev_mir) =
                                if let Some((prev_pos, pp, pm)) = self.last_3d_brush_drag {
                                    let pnx =
                                        ((prev_pos.x - rect_3d.left()) / rect_3d.width()) * 2.0
                                            - 1.0;
                                    let pny = 1.0
                                        - ((prev_pos.y - rect_3d.top()) / rect_3d.height()) * 2.0;
                                    (
                                        Some(self.camera.ray(Vec2::new(pnx, pny), aspect)),
                                        pp,
                                        pm,
                                    )
                                } else {
                                    (None, None, None)
                                };
                            let (_, next_pri, next_mir) = self.project.paint_3d_stroke(
                                from_ray, ray, prev_pri, prev_mir, self.brush, erase,
                            );
                            if next_pri.is_some() {
                                self.last_3d_brush_drag = Some((pos, next_pri, next_mir));
                            }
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
                        ActiveTool::Line => {
                            if resp_3d.drag_started_by(egui::PointerButton::Primary)
                                && let Some((slot_idx, wp, wn, _)) = self.project.pick_3d(ray)
                            {
                                self.line_3d_drag = Some((pos, pos, slot_idx, wp, wn));
                            } else if resp_3d.dragged_by(egui::PointerButton::Primary)
                                && let Some(ld) = self.line_3d_drag.as_mut()
                            {
                                ld.1 = pos;
                            } else if resp_3d.drag_stopped()
                                && let Some((_, _, s_slot, sp, sn)) = self.line_3d_drag.take()
                                && let Some((e_slot, ep, en, _)) = self.project.pick_3d(ray)
                            {
                                let col = [
                                    self.brush.color[0],
                                    self.brush.color[1],
                                    self.brush.color[2],
                                    (self.brush.opacity.clamp(0.05, 1.0) * 255.0).round() as u8,
                                ];
                                if let Some(slots) = self.project.project_line_3d(
                                    (s_slot, sp, sn),
                                    (e_slot, ep, en),
                                    self.line_thickness_m,
                                    col,
                                    [0, 0, 0, 0],
                                    0.0,
                                    self.line_round_caps,
                                    self.decal_mirror_x,
                                    self.decal_span_all_parts,
                                ) {
                                    self.show_transform_gizmo = true;
                                    self.status_line = format!(
                                        "Projected 3D line across {} part(s) — drag handles to adjust!",
                                        slots.len()
                                    );
                                }
                            }
                        }
                        ActiveTool::Shape if resp_3d.clicked_by(egui::PointerButton::Primary) => {
                            let spec = self.current_shape_spec(self.brush.color);
                            let label = spec.kind.label();
                            match render_shape_spec_rgba(&spec, 1.0, 1024) {
                                Ok(img) => {
                                    if self.decal_project_3d {
                                        if let Some(slots) = self.project.project_decal_3d_deferred(
                                            ray,
                                            label,
                                            img,
                                            self.decal_mirror_x,
                                            self.decal_span_all_parts,
                                        ) {
                                            for &sidx in &slots {
                                                if let Some(slot) =
                                                    self.project.slots.get_mut(sidx)
                                                    && let Some(lidx) = slot.active_layer
                                                    && let Some(layer) = slot.layers.get_mut(lidx)
                                                    && let SkinLayerKind::ProjectedDecal3D {
                                                        shape_spec,
                                                        ..
                                                    } = &mut layer.kind
                                                {
                                                    *shape_spec = Some(spec.clone());
                                                }
                                                if let Some(slot) = self.project.slots.get_mut(sidx)
                                                {
                                                    slot.recomposite();
                                                }
                                            }
                                            self.show_transform_gizmo = true;
                                            self.status_line = format!(
                                                "Inserted 3D shape `{label}` on {} part(s) — drag handles or edit Fill/Border!",
                                                slots.len()
                                            );
                                        }
                                    } else if let Some((slot_idx, _, _, uv)) =
                                        self.project.pick_3d(ray)
                                    {
                                        self.project.push_undo_for_slot(slot_idx);
                                        if let Some(slot) = self.project.slots.get_mut(slot_idx) {
                                            let mut layer = SkinLayer::new_decal(
                                                format!("Shape: {label}"),
                                                label,
                                                img,
                                                [uv.x.rem_euclid(1.0), uv.y.rem_euclid(1.0)],
                                            );
                                            if let SkinLayerKind::Decal { shape_spec, .. } =
                                                &mut layer.kind
                                            {
                                                *shape_spec = Some(spec);
                                            }
                                            slot.layers.push(layer);
                                            slot.active_layer = Some(slot.layers.len() - 1);
                                            slot.recomposite();
                                            self.project.active_slot = slot_idx;
                                            self.show_transform_gizmo = true;
                                            self.status_line =
                                                format!("Inserted shape `{label}` as decal layer!");
                                        }
                                    }
                                }
                                Err(e) => {
                                    self.status_line = format!("Shape render failed: {e:#}");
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
                                        self.show_transform_gizmo = true;
                                        self.status_line = format!(
                                            "Projected 3D decal `{name}` across {} part(s) — drag handles to move/resize!",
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
                                        self.show_transform_gizmo = true;
                                        self.status_line = format!(
                                            "Stamped UV decal `{name}` — drag handles to adjust!"
                                        );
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
                                                self.show_transform_gizmo = true;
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

                if resp_3d.drag_stopped() || !resp_3d.dragged_by(egui::PointerButton::Primary) {
                    self.last_3d_brush_drag = None;
                }

                let show_sym = matches!(
                    self.active_tool,
                    ActiveTool::Brush | ActiveTool::Eraser | ActiveTool::PaintBucket
                ) && self.brush.symmetry_x;

                self.project.refresh_active_damage_previews();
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

                // Draw live 3D rubber-band Line preview & interactive Transform Gizmo overlay
                let p3d = ui.painter().with_clip_rect(rect_3d);
                if let Some((p0, p1, _, _, _)) = self.line_3d_drag {
                    let col = egui::Color32::from_rgb(
                        self.brush.color[0],
                        self.brush.color[1],
                        self.brush.color[2],
                    );
                    p3d.line_segment(
                        [p0, p1],
                        egui::Stroke::new(6.0, egui::Color32::from_rgba_unmultiplied(0, 0, 0, 170)),
                    );
                    p3d.line_segment([p0, p1], egui::Stroke::new(3.2, col));
                    p3d.circle_filled(p0, 5.0, egui::Color32::WHITE);
                    p3d.circle_filled(p1, 5.0, col);
                }
                if let Some((_, _, corners, edges, center_sc, rot_sc, _, _, _, _)) = gizmo_3d_geo {
                    let active_h = self
                        .active_gizmo_drag
                        .as_ref()
                        .filter(|d| d.is_3d)
                        .map(|d| d.handle);
                    draw_transform_gizmo(&p3d, corners, edges, center_sc, rot_sc, active_h);
                }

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
                }

                // 2. Synchronized Paint.NET-Style 2D UV / Pixel Editor Canvas
                if let Some(r2d) = rect_2d {
                    let is_pixel_mode = self.workspace_view == WorkspaceView::Pixel2D;
                    let (toolbar_rect, canvas_rect) = if is_pixel_mode {
                        let tb = egui::Rect::from_min_max(
                            r2d.left_top() + egui::vec2(10.0, 6.0),
                            egui::pos2(r2d.right() - 10.0, r2d.top() + 38.0),
                        );
                        let cv = egui::Rect::from_min_max(
                            egui::pos2(r2d.left(), r2d.top() + 44.0),
                            r2d.max,
                        );
                        (Some(tb), cv)
                    } else {
                        (None, r2d)
                    };
                    ui.painter().rect_filled(r2d, 0.0, theme::colors::CANVAS_BG);
                    let p2d = ui.painter().with_clip_rect(canvas_rect);
                    let pane_resp = ui.allocate_rect(canvas_rect, egui::Sense::click_and_drag());

                    let slot_dims = self
                        .project
                        .slots
                        .get(self.project.active_slot)
                        .map(|s| [s.width.max(1), s.height.max(1)]);

                    if let Some([tw, th]) = slot_dims {
                        let tex_aspect = tw as f32 / th.max(1) as f32;
                        let pad = if is_pixel_mode { 14.0 } else { 20.0 };
                        let top_bar_h = if is_pixel_mode { 0.0 } else { 36.0 };
                        let avail_w = (canvas_rect.width() - pad * 2.0).max(16.0);
                        let avail_h = (canvas_rect.height() - pad * 2.0 - top_bar_h).max(16.0);
                        let (base_w, base_h) = if avail_w / avail_h > tex_aspect {
                            (avail_h * tex_aspect, avail_h)
                        } else {
                            (avail_w, avail_w / tex_aspect)
                        };
                        let y_off = if is_pixel_mode { 0.0 } else { 12.0 };
                        let max_zoom = if is_pixel_mode { 64.0 } else { 16.0 };

                        // Paint.NET-style zoom around pointer via scroll wheel
                        if pane_resp.hovered() {
                            let scroll = ctx.input(|i| i.smooth_scroll_delta.y);
                            if scroll.abs() > 0.01 {
                                let factor = (1.0 + scroll * 0.0025).clamp(0.75, 1.35);
                                let old_zoom = self.uv_zoom;
                                let new_zoom = (old_zoom * factor).clamp(0.25, max_zoom);
                                if let Some(ptr) = ctx.input(|i| i.pointer.hover_pos()) {
                                    let base_center = canvas_rect.center() + egui::vec2(0.0, y_off);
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
                            canvas_rect.center() + egui::vec2(0.0, y_off) + self.uv_pan,
                            egui::vec2(dw, dh),
                        );
                        let px_to_sc_w = img_rect.width() / tw as f32;
                        let px_to_sc_h = img_rect.height() / th as f32;

                        if is_pixel_mode {
                            // Compute visible texel crop for crisp 1:1 NEAREST rendering
                            let vx0 = ((canvas_rect.left() - img_rect.left()) / px_to_sc_w)
                                .floor()
                                .clamp(0.0, (tw - 1) as f32) as u32;
                            let vy0 = ((canvas_rect.top() - img_rect.top()) / px_to_sc_h)
                                .floor()
                                .clamp(0.0, (th - 1) as f32) as u32;
                            let vx1 = ((canvas_rect.right() - img_rect.left()) / px_to_sc_w)
                                .ceil()
                                .clamp((vx0 + 1) as f32, tw as f32) as u32;
                            let vy1 = ((canvas_rect.bottom() - img_rect.top()) / px_to_sc_h)
                                .ceil()
                                .clamp((vy0 + 1) as f32, th as f32) as u32;

                            if let Some((tex_id, [cx0, cy0, cx1, cy1], _)) =
                                self.ensure_2d_pixel_crop_texture(&ctx, [vx0, vy0, vx1, vy1])
                            {
                                let sub_rect = egui::Rect::from_min_max(
                                    egui::pos2(
                                        img_rect.left() + cx0 as f32 * px_to_sc_w,
                                        img_rect.top() + cy0 as f32 * px_to_sc_h,
                                    ),
                                    egui::pos2(
                                        img_rect.left() + cx1 as f32 * px_to_sc_w,
                                        img_rect.top() + cy1 as f32 * px_to_sc_h,
                                    ),
                                );
                                p2d.image(
                                    tex_id,
                                    sub_rect,
                                    egui::Rect::from_min_max(
                                        egui::pos2(0.0, 0.0),
                                        egui::pos2(1.0, 1.0),
                                    ),
                                    egui::Color32::WHITE,
                                );

                                // Paint.NET pixel grid when zoomed in >= 6 pts per texel
                                if self.pixel_show_grid && px_to_sc_w >= 6.0 && px_to_sc_h >= 6.0 {
                                    let grid_stroke = egui::Stroke::new(
                                        0.75,
                                        egui::Color32::from_rgba_unmultiplied(255, 255, 255, 34),
                                    );
                                    for x in cx0..=cx1 {
                                        let sx = img_rect.left() + x as f32 * px_to_sc_w;
                                        p2d.line_segment(
                                            [
                                                egui::pos2(sx, sub_rect.top()),
                                                egui::pos2(sx, sub_rect.bottom()),
                                            ],
                                            grid_stroke,
                                        );
                                    }
                                    for y in cy0..=cy1 {
                                        let sy = img_rect.top() + y as f32 * px_to_sc_h;
                                        p2d.line_segment(
                                            [
                                                egui::pos2(sub_rect.left(), sy),
                                                egui::pos2(sub_rect.right(), sy),
                                            ],
                                            grid_stroke,
                                        );
                                    }
                                }
                            }
                        } else if let Some((tex_id, _)) = self.ensure_2d_uv_texture(&ctx) {
                            p2d.image(
                                tex_id,
                                img_rect,
                                egui::Rect::from_min_max(
                                    egui::pos2(0.0, 0.0),
                                    egui::pos2(1.0, 1.0),
                                ),
                                egui::Color32::WHITE,
                            );
                        }

                        p2d.rect_stroke(
                            img_rect,
                            egui::CornerRadius::same(if is_pixel_mode { 0 } else { 4 }),
                            egui::Stroke::new(1.0, theme::colors::CARD_BORDER),
                            egui::StrokeKind::Outside,
                        );

                        // Dashed cyan symmetry guide line for UV Horizontal / UV Vertical mirroring
                        let sym_stroke = egui::Stroke::new(
                            1.5,
                            egui::Color32::from_rgba_unmultiplied(34, 211, 238, 195),
                        );
                        match self.mirror_2d {
                            Mirror2DMode::UvHorizontal => {
                                let mx = img_rect.center().x;
                                let mut y = img_rect.top().max(r2d.top());
                                let y_end = img_rect.bottom().min(r2d.bottom());
                                while y < y_end {
                                    p2d.line_segment(
                                        [
                                            egui::pos2(mx, y),
                                            egui::pos2(mx, (y + 8.0).min(y_end)),
                                        ],
                                        sym_stroke,
                                    );
                                    y += 14.0;
                                }
                            }
                            Mirror2DMode::UvVertical => {
                                let my = img_rect.center().y;
                                let mut x = img_rect.left().max(r2d.left());
                                let x_end = img_rect.right().min(r2d.right());
                                while x < x_end {
                                    p2d.line_segment(
                                        [
                                            egui::pos2(x, my),
                                            egui::pos2((x + 8.0).min(x_end), my),
                                        ],
                                        sym_stroke,
                                    );
                                    x += 14.0;
                                }
                            }
                            Mirror2DMode::Off | Mirror2DMode::Vehicle3D => {}
                        }

                        let pos_to_uv = |pos: egui::Pos2| -> Vec2 {
                            Vec2::new(
                                ((pos.x - img_rect.left()) / img_rect.width()).clamp(0.0, 1.0),
                                ((pos.y - img_rect.top()) / img_rect.height()).clamp(0.0, 1.0),
                            )
                        };
                        let pos_to_px = |pos: egui::Pos2| -> [i32; 2] {
                            let fx = ((pos.x - img_rect.left()) / px_to_sc_w).floor() as i32;
                            let fy = ((pos.y - img_rect.top()) / px_to_sc_h).floor() as i32;
                            [fx.clamp(0, tw as i32 - 1), fy.clamp(0, th as i32 - 1)]
                        };
                        let uv_to_pos = |uv: Vec2| -> egui::Pos2 {
                            egui::pos2(
                                img_rect.left() + uv.x * img_rect.width(),
                                img_rect.top() + uv.y * img_rect.height(),
                            )
                        };

                        // Compute 2D UV interactive Transform Gizmo for active Decal layer
                        let gizmo_2d_geo = if self.show_transform_gizmo
                            && self.active_tool.shows_transform_gizmo()
                            && let Some(slot) = self.project.slots.get(self.project.active_slot)
                            && let Some(lidx) = slot.active_layer
                            && let Some(layer) = slot.layers.get(lidx)
                            && let SkinLayerKind::Decal {
                                center_uv,
                                scale_uv,
                                rotation_deg,
                                ..
                            } = &layer.kind
                        {
                            let c_sc = uv_to_pos(Vec2::from_array(*center_uv));
                            let (sin_r, cos_r) = rotation_deg.to_radians().sin_cos();
                            let r_dir = egui::vec2(cos_r, sin_r);
                            let u_dir = egui::vec2(-sin_r, cos_r);
                            let hw = scale_uv[0] * 0.5 * img_rect.width();
                            let hh = scale_uv[1] * 0.5 * img_rect.height();
                            let tl = c_sc - r_dir * hw - u_dir * hh;
                            let tr = c_sc + r_dir * hw - u_dir * hh;
                            let br = c_sc + r_dir * hw + u_dir * hh;
                            let bl = c_sc - r_dir * hw + u_dir * hh;
                            let top = c_sc - u_dir * hh;
                            let right = c_sc + r_dir * hw;
                            let bot = c_sc + u_dir * hh;
                            let left = c_sc - r_dir * hw;
                            let rot_sc = top - u_dir * 26.0;
                            Some((
                                self.project.active_slot,
                                lidx,
                                [tl, tr, br, bl],
                                [top, right, bot, left],
                                c_sc,
                                rot_sc,
                                r_dir,
                                u_dir,
                                *center_uv,
                                *scale_uv,
                                *rotation_deg,
                            ))
                        } else {
                            None
                        };

                        let mut gizmo_consumed_2d = false;
                        if !panning_2d && !space_held {
                            let shift_held = ctx.input(|i| i.modifiers.shift);
                            if let Some((
                                g_slot,
                                g_layer,
                                corners,
                                edges,
                                center_sc,
                                rot_sc,
                                r_dir,
                                u_dir,
                                cur_c,
                                cur_scale,
                                cur_rot,
                            )) = gizmo_2d_geo
                            {
                                if let Some(hover) = pane_resp.hover_pos()
                                    && self.active_gizmo_drag.is_none()
                                    && let Some(h) = hit_test_gizmo(hover, corners, edges, rot_sc)
                                {
                                    ctx.set_cursor_icon(gizmo_cursor(h, false));
                                }

                                if pane_resp.drag_started_by(egui::PointerButton::Primary)
                                    && let Some(ptr) = pane_resp.interact_pointer_pos()
                                    && let Some(handle) =
                                        hit_test_gizmo(ptr, corners, edges, rot_sc)
                                {
                                    self.project.push_undo_for_slot(g_slot);
                                    let rel = ptr - center_sc;
                                    self.active_gizmo_drag = Some(ActiveGizmoDrag {
                                        is_3d: false,
                                        slot_idx: g_slot,
                                        layer_idx: g_layer,
                                        handle,
                                        start_size: cur_scale,
                                        start_center_uv: cur_c,
                                        start_rotation_deg: cur_rot,
                                        start_angle_rad: rel.y.atan2(rel.x),
                                        start_dist: rel.length().max(10.0),
                                        start_axis_u: rel.dot(r_dir).abs().max(8.0),
                                        start_axis_v: rel.dot(u_dir).abs().max(8.0),
                                        center_screen: center_sc,
                                        axis_r_screen: r_dir,
                                        axis_u_screen: u_dir,
                                        last_recomposite: Instant::now(),
                                        dirty: false,
                                    });
                                }
                            }

                            if let Some(drag) = self.active_gizmo_drag.as_mut()
                                && !drag.is_3d
                            {
                                gizmo_consumed_2d = true;
                                ctx.set_cursor_icon(gizmo_cursor(drag.handle, true));
                                if pane_resp.dragged_by(egui::PointerButton::Primary)
                                    && let Some(ptr) = pane_resp.interact_pointer_pos()
                                {
                                    let mut changed = false;
                                    match drag.handle {
                                        GizmoHandle::Move => {
                                            let rel = ptr - drag.center_screen;
                                            if let Some(layer) = self
                                                .project
                                                .slots
                                                .get_mut(drag.slot_idx)
                                                .and_then(|s| s.layers.get_mut(drag.layer_idx))
                                                && let SkinLayerKind::Decal { center_uv, .. } =
                                                    &mut layer.kind
                                            {
                                                center_uv[0] = (drag.start_center_uv[0]
                                                    + rel.x / img_rect.width())
                                                .clamp(0.0, 1.0);
                                                center_uv[1] = (drag.start_center_uv[1]
                                                    + rel.y / img_rect.height())
                                                .clamp(0.0, 1.0);
                                                changed = true;
                                            }
                                        }
                                        GizmoHandle::Rotate => {
                                            let rel = ptr - drag.center_screen;
                                            let ang = rel.y.atan2(rel.x);
                                            let delta_deg = (ang - drag.start_angle_rad).to_degrees();
                                            if let Some(layer) = self
                                                .project
                                                .slots
                                                .get_mut(drag.slot_idx)
                                                .and_then(|s| s.layers.get_mut(drag.layer_idx))
                                                && let SkinLayerKind::Decal {
                                                    rotation_deg, ..
                                                } = &mut layer.kind
                                            {
                                                *rotation_deg =
                                                    (drag.start_rotation_deg + delta_deg)
                                                        .rem_euclid(360.0);
                                                if *rotation_deg > 180.0 {
                                                    *rotation_deg -= 360.0;
                                                }
                                                changed = true;
                                            }
                                        }
                                        GizmoHandle::Corner(_) => {
                                            let rel = ptr - drag.center_screen;
                                            if let Some(layer) = self
                                                .project
                                                .slots
                                                .get_mut(drag.slot_idx)
                                                .and_then(|s| s.layers.get_mut(drag.layer_idx))
                                                && let SkinLayerKind::Decal { scale_uv, .. } =
                                                    &mut layer.kind
                                            {
                                                if shift_held {
                                                    let sx = (rel.dot(drag.axis_r_screen).abs()
                                                        / drag.start_axis_u)
                                                        .clamp(0.01, 8.0);
                                                    let sy = (rel.dot(drag.axis_u_screen).abs()
                                                        / drag.start_axis_v)
                                                        .clamp(0.01, 8.0);
                                                    scale_uv[0] =
                                                        (drag.start_size[0] * sx).clamp(0.001, 2.0);
                                                    scale_uv[1] =
                                                        (drag.start_size[1] * sy).clamp(0.001, 2.0);
                                                } else {
                                                    let sc = (rel.length() / drag.start_dist)
                                                        .clamp(0.01, 8.0);
                                                    scale_uv[0] =
                                                        (drag.start_size[0] * sc).clamp(0.001, 2.0);
                                                    scale_uv[1] =
                                                        (drag.start_size[1] * sc).clamp(0.001, 2.0);
                                                }
                                                changed = true;
                                            }
                                        }
                                        GizmoHandle::Edge(edge_idx) => {
                                            let rel = ptr - drag.center_screen;
                                            if let Some(layer) = self
                                                .project
                                                .slots
                                                .get_mut(drag.slot_idx)
                                                .and_then(|s| s.layers.get_mut(drag.layer_idx))
                                                && let SkinLayerKind::Decal { scale_uv, .. } =
                                                    &mut layer.kind
                                            {
                                                if edge_idx == 1 || edge_idx == 3 {
                                                    let sx = (rel.dot(drag.axis_r_screen).abs()
                                                        / drag.start_axis_u)
                                                        .clamp(0.01, 8.0);
                                                    scale_uv[0] =
                                                        (drag.start_size[0] * sx).clamp(0.001, 2.0);
                                                } else {
                                                    let sy = (rel.dot(drag.axis_u_screen).abs()
                                                        / drag.start_axis_v)
                                                        .clamp(0.01, 8.0);
                                                    scale_uv[1] =
                                                        (drag.start_size[1] * sy).clamp(0.001, 2.0);
                                                }
                                                changed = true;
                                            }
                                        }
                                    }
                                    if changed {
                                        drag.dirty = true;
                                        if drag.last_recomposite.elapsed()
                                            >= Duration::from_millis(50)
                                        {
                                            if let Some(slot) =
                                                self.project.slots.get_mut(drag.slot_idx)
                                            {
                                                slot.recomposite();
                                            }
                                            drag.last_recomposite = Instant::now();
                                            drag.dirty = false;
                                        }
                                    }
                                }
                                if pane_resp.drag_stopped()
                                    && let Some(done) = self.active_gizmo_drag.take()
                                {
                                    let rerasterized = matches!(
                                        done.handle,
                                        GizmoHandle::Edge(_) | GizmoHandle::Corner(_)
                                    ) && self
                                        .project
                                        .rerasterize_shape_layer(done.slot_idx, done.layer_idx);
                                    if !rerasterized
                                        && done.dirty
                                        && let Some(slot) =
                                            self.project.slots.get_mut(done.slot_idx)
                                    {
                                        slot.recomposite();
                                    }
                                }
                            }
                        }

                        if !panning_2d && !space_held && !gizmo_consumed_2d {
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
                                let px = pos_to_px(pos);
                                let resolve_mirror_uv = |proj: &mut SkinProject, slot_idx: usize, uv_in: Vec2| -> Option<(usize, Vec2)> {
                                    match self.mirror_2d {
                                        Mirror2DMode::Off => None,
                                        Mirror2DMode::Vehicle3D => proj.mirror_uv_3d(slot_idx, uv_in),
                                        Mirror2DMode::UvHorizontal => {
                                            Some((slot_idx, Vec2::new(1.0 - uv_in.x, uv_in.y)))
                                        }
                                        Mirror2DMode::UvVertical => {
                                            Some((slot_idx, Vec2::new(uv_in.x, 1.0 - uv_in.y)))
                                        }
                                    }
                                };
                                let resolve_mirror_px = |proj: &mut SkinProject, slot_idx: usize, px_in: [i32; 2], uv_in: Vec2| -> Option<(usize, [i32; 2])> {
                                    match self.mirror_2d {
                                        Mirror2DMode::Off => None,
                                        Mirror2DMode::UvHorizontal => {
                                            Some((slot_idx, [(tw as i32 - 1 - px_in[0]).max(0), px_in[1]]))
                                        }
                                        Mirror2DMode::UvVertical => {
                                            Some((slot_idx, [px_in[0], (th as i32 - 1 - px_in[1]).max(0)]))
                                        }
                                        Mirror2DMode::Vehicle3D => {
                                            let (ms, muv) = proj.mirror_uv_3d(slot_idx, uv_in)?;
                                            let mslot = proj.slots.get(ms)?;
                                            let mw = mslot.width.max(1) as i32;
                                            let mh = mslot.height.max(1) as i32;
                                            let mx = ((muv.x * mw as f32).floor() as i32).clamp(0, mw - 1);
                                            let my = ((muv.y * mh as f32).floor() as i32).clamp(0, mh - 1);
                                            Some((ms, [mx, my]))
                                        }
                                    }
                                };

                                match self.active_tool {
                                    ActiveTool::Brush | ActiveTool::Eraser
                                        if pri_down || sec_down || pri_click || sec_click =>
                                    {
                                        let erase = self.active_tool == ActiveTool::Eraser;
                                        let use_sec = sec_down || sec_click;
                                        if pri_start || sec_start || pri_click || sec_click {
                                            self.project.push_undo_for_slot(active);
                                            self.last_uv_drag = None;
                                            self.last_pixel_drag = None;
                                        }
                                        let b = self.brush_for_secondary(use_sec);
                                        if is_pixel_mode && self.pixel_snap {
                                            let mirror_pt = resolve_mirror_px(
                                                &mut self.project,
                                                active,
                                                px,
                                                uv,
                                            );
                                            let (prev_px, prev_mirror) = self
                                                .last_pixel_drag
                                                .filter(|(s, _, _)| *s == active)
                                                .map(|(_, p, m)| (p, m))
                                                .unwrap_or((px, None));
                                            if let Some(slot) = self.project.slots.get_mut(active) {
                                                slot.paint_pixel_line(
                                                    prev_px,
                                                    px,
                                                    self.pixel_brush_size_px,
                                                    b,
                                                    erase,
                                                );
                                            }
                                            if let Some((ms, mp)) = mirror_pt {
                                                let mp0 = match prev_mirror {
                                                    Some((pms, pmp))
                                                        if pms == ms
                                                            && (mp[0] - pmp[0]).abs() <= 16
                                                            && (mp[1] - pmp[1]).abs() <= 16 =>
                                                    {
                                                        pmp
                                                    }
                                                    _ => mp,
                                                };
                                                if ms != active
                                                    && (pri_start
                                                        || sec_start
                                                        || pri_click
                                                        || sec_click)
                                                {
                                                    self.project.push_undo_for_slot(ms);
                                                }
                                                if let Some(mslot) = self.project.slots.get_mut(ms)
                                                {
                                                    mslot.paint_pixel_line(
                                                        mp0,
                                                        mp,
                                                        self.pixel_brush_size_px,
                                                        b,
                                                        erase,
                                                    );
                                                }
                                            }
                                            self.last_pixel_drag = Some((active, px, mirror_pt));
                                        } else {
                                            let prev = self
                                                .last_uv_drag
                                                .filter(|(s, _)| *s == active)
                                                .map(|(_, p)| p)
                                                .unwrap_or(uv);
                                            let m_prev = resolve_mirror_uv(
                                                &mut self.project,
                                                active,
                                                prev,
                                            );
                                            let m_cur = resolve_mirror_uv(
                                                &mut self.project,
                                                active,
                                                uv,
                                            );
                                            if let Some(slot) = self.project.slots.get_mut(active) {
                                                slot.paint_uv_line(prev, uv, b, erase);
                                            }
                                            if let Some((ms, muv)) = m_cur {
                                                let m0 = match m_prev {
                                                    Some((pms, pmuv))
                                                        if pms == ms
                                                            && pmuv.distance(muv) < 0.14 =>
                                                    {
                                                        pmuv
                                                    }
                                                    _ => muv,
                                                };
                                                if let Some(mslot) = self.project.slots.get_mut(ms)
                                                {
                                                    mslot.paint_uv_line(m0, muv, b, erase);
                                                }
                                            }
                                            self.last_uv_drag = Some((active, uv));
                                        }
                                    }
                                    ActiveTool::PaintBucket if pri_click || sec_click => {
                                        let b = self.brush_for_secondary(sec_click);
                                        let m_uv = resolve_mirror_uv(&mut self.project, active, uv);
                                        self.project.push_undo_for_slot(active);
                                        let mut filled = false;
                                        if let Some(slot) = self.project.slots.get_mut(active) {
                                            filled |=
                                                slot.flood_fill_uv(uv, b, self.fill_tolerance_pct);
                                        }
                                        if let Some((ms, muv)) = m_uv {
                                            if ms != active {
                                                self.project.push_undo_for_slot(ms);
                                            }
                                            if let Some(mslot) = self.project.slots.get_mut(ms) {
                                                filled |= mslot.flood_fill_uv(
                                                    muv,
                                                    b,
                                                    self.fill_tolerance_pct,
                                                );
                                            }
                                        }
                                        if filled {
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
                                                self.show_transform_gizmo = true;
                                                self.status_line = format!(
                                                    "Stamped decal `{dname}` — drag handles to move, resize, or rotate!"
                                                );
                                            }
                                        }
                                    }
                                    ActiveTool::Shape if pri_click => {
                                        let spec = self.current_shape_spec(self.brush.color);
                                        let label = spec.kind.label();
                                        if let Ok(img) = render_shape_spec_rgba(&spec, 1.0, 1024) {
                                            self.project.push_undo_for_slot(active);
                                            if let Some(slot) = self.project.slots.get_mut(active) {
                                                let mut layer = SkinLayer::new_decal(
                                                    format!("Shape: {label}"),
                                                    label,
                                                    img,
                                                    [uv.x, uv.y],
                                                );
                                                if let SkinLayerKind::Decal { shape_spec, .. } =
                                                    &mut layer.kind
                                                {
                                                    *shape_spec = Some(spec);
                                                }
                                                slot.layers.push(layer);
                                                slot.active_layer = Some(slot.layers.len() - 1);
                                                slot.recomposite();
                                                self.show_transform_gizmo = true;
                                                self.status_line = format!(
                                                    "Inserted shape `{label}` — drag handles or edit Fill/Border!"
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
                                                        self.show_transform_gizmo = true;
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
                                self.last_pixel_drag = None;
                                if let Some((start_uv, end_uv, use_sec)) = self.uv_shape_drag.take()
                                {
                                    let b = self.brush_for_secondary(use_sec);
                                    let shape_spec = if self.active_tool == ActiveTool::Shape {
                                        Some(self.current_shape_spec(b.color))
                                    } else {
                                        None
                                    };
                                    self.project.push_undo_for_slot(active);
                                    match self.active_tool {
                                        ActiveTool::Line => {
                                            let uv_to_px = |u: Vec2| -> [i32; 2] {
                                                [
                                                    ((u.x * tw as f32).floor() as i32)
                                                        .clamp(0, tw as i32 - 1),
                                                    ((u.y * th as f32).floor() as i32)
                                                        .clamp(0, th as i32 - 1),
                                                ]
                                            };
                                            let m0 = match self.mirror_2d {
                                                Mirror2DMode::Off => None,
                                                Mirror2DMode::Vehicle3D => {
                                                    self.project.mirror_uv_3d(active, start_uv)
                                                }
                                                Mirror2DMode::UvHorizontal => Some((
                                                    active,
                                                    Vec2::new(1.0 - start_uv.x, start_uv.y),
                                                )),
                                                Mirror2DMode::UvVertical => Some((
                                                    active,
                                                    Vec2::new(start_uv.x, 1.0 - start_uv.y),
                                                )),
                                            };
                                            let m1 = match self.mirror_2d {
                                                Mirror2DMode::Off => None,
                                                Mirror2DMode::Vehicle3D => {
                                                    self.project.mirror_uv_3d(active, end_uv)
                                                }
                                                Mirror2DMode::UvHorizontal => Some((
                                                    active,
                                                    Vec2::new(1.0 - end_uv.x, end_uv.y),
                                                )),
                                                Mirror2DMode::UvVertical => Some((
                                                    active,
                                                    Vec2::new(end_uv.x, 1.0 - end_uv.y),
                                                )),
                                            };
                                            if is_pixel_mode && self.pixel_snap {
                                                let p0 = uv_to_px(start_uv);
                                                let p1 = uv_to_px(end_uv);
                                                if let Some(slot) =
                                                    self.project.slots.get_mut(active)
                                                {
                                                    slot.paint_pixel_line(
                                                        p0,
                                                        p1,
                                                        self.pixel_brush_size_px,
                                                        b,
                                                        false,
                                                    );
                                                }
                                                if let (Some((ms0, mu0)), Some((ms1, mu1))) =
                                                    (m0, m1)
                                                    && ms0 == ms1
                                                {
                                                    if ms0 != active {
                                                        self.project.push_undo_for_slot(ms0);
                                                    }
                                                    if let Some(mslot) =
                                                        self.project.slots.get_mut(ms0)
                                                    {
                                                        let mw = mslot.width.max(1) as i32;
                                                        let mh = mslot.height.max(1) as i32;
                                                        let mp0 = [
                                                            ((mu0.x * mw as f32).floor() as i32)
                                                                .clamp(0, mw - 1),
                                                            ((mu0.y * mh as f32).floor() as i32)
                                                                .clamp(0, mh - 1),
                                                        ];
                                                        let mp1 = [
                                                            ((mu1.x * mw as f32).floor() as i32)
                                                                .clamp(0, mw - 1),
                                                            ((mu1.y * mh as f32).floor() as i32)
                                                                .clamp(0, mh - 1),
                                                        ];
                                                        mslot.paint_pixel_line(
                                                            mp0,
                                                            mp1,
                                                            self.pixel_brush_size_px,
                                                            b,
                                                            false,
                                                        );
                                                    }
                                                }
                                                self.status_line = format!(
                                                    "Drew {}px pixel line",
                                                    self.pixel_brush_size_px
                                                );
                                            } else {
                                                if let Some(slot) =
                                                    self.project.slots.get_mut(active)
                                                {
                                                    slot.paint_uv_line(start_uv, end_uv, b, false);
                                                }
                                                if let (Some((ms0, mu0)), Some((ms1, mu1))) =
                                                    (m0, m1)
                                                    && ms0 == ms1
                                                    && let Some(mslot) =
                                                        self.project.slots.get_mut(ms0)
                                                {
                                                    mslot.paint_uv_line(mu0, mu1, b, false);
                                                }
                                                self.status_line = "Drew straight 2D line".into();
                                            }
                                        }
                                        ActiveTool::Shape => {
                                            if let Some(slot) = self.project.slots.get_mut(active) {
                                                let w = (end_uv.x - start_uv.x).abs().max(0.002);
                                                let h = (end_uv.y - start_uv.y).abs().max(0.002);
                                                let cx = (start_uv.x + end_uv.x) * 0.5;
                                                let cy = (start_uv.y + end_uv.y) * 0.5;
                                                let spec = shape_spec.unwrap();
                                                let label = spec.kind.label();
                                                let aspect = (w / h).clamp(0.15, 6.5);
                                                if let Ok(img) =
                                                    render_shape_spec_rgba(&spec, aspect, 1024)
                                                {
                                                    let mut layer = SkinLayer::new_decal(
                                                        format!("Shape: {label}"),
                                                        label,
                                                        img,
                                                        [cx, cy],
                                                    );
                                                    if let SkinLayerKind::Decal {
                                                        scale_uv,
                                                        shape_spec,
                                                        ..
                                                    } = &mut layer.kind
                                                    {
                                                        *scale_uv = [w, h];
                                                        *shape_spec = Some(spec);
                                                    }
                                                    slot.layers.push(layer);
                                                    slot.active_layer = Some(slot.layers.len() - 1);
                                                    slot.recomposite();
                                                    self.show_transform_gizmo = true;
                                                    self.status_line = format!(
                                                        "Inserted `{label}` decal layer — drag handles or edit Fill/Border!"
                                                    );
                                                }
                                            }
                                        }
                                        _ => {}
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
                                        .max(1.0);
                                    p2d.line_segment(
                                        [p0, p1],
                                        egui::Stroke::new(w_px, preview_col),
                                    );
                                }
                                ActiveTool::Shape => {
                                    let r = egui::Rect::from_two_pos(p0, p1);
                                    let stroke = egui::Stroke::new(2.0, preview_col);
                                    let fill = if self.shape_fill_mode != ShapeFillModeUi::None {
                                        egui::Color32::from_rgba_unmultiplied(
                                            rgb[0], rgb[1], rgb[2], 120,
                                        )
                                    } else {
                                        egui::Color32::TRANSPARENT
                                    };
                                    match self.vector_shape_kind {
                                        VectorShapeKind::Ellipse => {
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
                                        _ => {
                                            p2d.rect(
                                                r,
                                                if self.vector_shape_kind
                                                    == VectorShapeKind::RoundedRect
                                                {
                                                    8.0
                                                } else {
                                                    0.0
                                                },
                                                fill,
                                                stroke,
                                                egui::StrokeKind::Inside,
                                            );
                                        }
                                    }
                                }
                                _ => {}
                            }
                        }

                        // Draw interactive 2D UV Transform Gizmo overlay
                        if let Some((_, _, corners, edges, center_sc, rot_sc, _, _, _, _, _)) =
                            gizmo_2d_geo
                        {
                            let active_h = self
                                .active_gizmo_drag
                                .as_ref()
                                .filter(|d| !d.is_3d)
                                .map(|d| d.handle);
                            draw_transform_gizmo(
                                &p2d, corners, edges, center_sc, rot_sc, active_h,
                            );
                        }

                        // Live Paint.NET pixel box / brush ring cursor on 2D hover
                        let hovered_px = pane_resp
                            .hover_pos()
                            .filter(|ptr| img_rect.contains(*ptr))
                            .map(|ptr| (ptr, pos_to_px(ptr), pos_to_uv(ptr)));
                        if let Some((ptr, [hpx, hpy], huv)) = hovered_px
                            && !space_held
                        {
                            if is_pixel_mode
                                && self.pixel_snap
                                && matches!(
                                    self.active_tool,
                                    ActiveTool::Brush | ActiveTool::Eraser | ActiveTool::Line
                                )
                            {
                                let sz = self.pixel_brush_size_px.clamp(1, 512) as i32;
                                let (bx0, bx1, by0, by1) = if sz == 1 {
                                    (hpx, hpx + 1, hpy, hpy + 1)
                                } else if sz == 2 {
                                    (hpx, hpx + 2, hpy, hpy + 2)
                                } else {
                                    let half = sz / 2;
                                    (
                                        hpx - half,
                                        hpx + (sz - half),
                                        hpy - half,
                                        hpy + (sz - half),
                                    )
                                };
                                let box_r = egui::Rect::from_min_max(
                                    egui::pos2(
                                        img_rect.left() + bx0 as f32 * px_to_sc_w,
                                        img_rect.top() + by0 as f32 * px_to_sc_h,
                                    ),
                                    egui::pos2(
                                        img_rect.left() + bx1 as f32 * px_to_sc_w,
                                        img_rect.top() + by1 as f32 * px_to_sc_h,
                                    ),
                                );
                                p2d.rect_stroke(
                                    box_r,
                                    0.0,
                                    egui::Stroke::new(1.5, egui::Color32::WHITE),
                                    egui::StrokeKind::Outside,
                                );
                                p2d.rect_stroke(
                                    box_r.expand(1.0),
                                    0.0,
                                    egui::Stroke::new(
                                        1.0,
                                        egui::Color32::from_rgba_unmultiplied(15, 18, 24, 210),
                                    ),
                                    egui::StrokeKind::Outside,
                                );
                                // Mirrored cyan pixel cursor box (same slot)
                                let m_same_slot = match self.mirror_2d {
                                    Mirror2DMode::Off => None,
                                    Mirror2DMode::UvHorizontal => {
                                        Some([(tw as i32 - 1 - hpx).max(0), hpy])
                                    }
                                    Mirror2DMode::UvVertical => {
                                        Some([hpx, (th as i32 - 1 - hpy).max(0)])
                                    }
                                    Mirror2DMode::Vehicle3D => self
                                        .project
                                        .mirror_uv_3d_readonly(self.project.active_slot, huv)
                                        .filter(|(ms, _)| *ms == self.project.active_slot)
                                        .map(|(_, muv)| {
                                            [
                                                ((muv.x * tw as f32).floor() as i32)
                                                    .clamp(0, tw as i32 - 1),
                                                ((muv.y * th as f32).floor() as i32)
                                                    .clamp(0, th as i32 - 1),
                                            ]
                                        }),
                                };
                                if let Some([mx, my]) = m_same_slot {
                                    let (mbx0, mbx1, mby0, mby1) = if sz == 1 {
                                        (mx, mx + 1, my, my + 1)
                                    } else if sz == 2 {
                                        (mx, mx + 2, my, my + 2)
                                    } else {
                                        let half = sz / 2;
                                        (
                                            mx - half,
                                            mx + (sz - half),
                                            my - half,
                                            my + (sz - half),
                                        )
                                    };
                                    let m_rect = egui::Rect::from_min_max(
                                        egui::pos2(
                                            img_rect.left() + mbx0 as f32 * px_to_sc_w,
                                            img_rect.top() + mby0 as f32 * px_to_sc_h,
                                        ),
                                        egui::pos2(
                                            img_rect.left() + mbx1 as f32 * px_to_sc_w,
                                            img_rect.top() + mby1 as f32 * px_to_sc_h,
                                        ),
                                    );
                                    p2d.rect_stroke(
                                        m_rect,
                                        0.0,
                                        egui::Stroke::new(
                                            1.5,
                                            egui::Color32::from_rgb(34, 211, 238),
                                        ),
                                        egui::StrokeKind::Outside,
                                    );
                                }
                            } else if self.active_tool.uses_brush_stroke() {
                                let r_px = (self.brush.radius_uv * img_rect.width()).max(1.0);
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
                        }

                        let zoom_pct = (self.uv_zoom * 100.0).round() as i32;
                        if let Some(bar_rect) = toolbar_rect {
                            // Non-overlapping Paint.NET-style 2D Pixel Editor toolbar strip
                            ui.painter().rect(
                                bar_rect,
                                egui::CornerRadius::same(7),
                                egui::Color32::from_rgba_unmultiplied(19, 23, 30, 235),
                                egui::Stroke::new(1.0, theme::colors::CARD_BORDER),
                                egui::StrokeKind::Inside,
                            );
                            let mut bar_ui = ui.new_child(
                                egui::UiBuilder::new().max_rect(bar_rect.shrink2(egui::vec2(8.0, 3.0))),
                            );
                            bar_ui.horizontal_centered(|ui| {
                                ui.spacing_mut().item_spacing.x = 5.0;
                                if theme::pill_toggle(ui, self.pixel_snap, "Pixel Snap")
                                    .on_hover_text("Hard-edge integer pixel drawing (zero AA bleed)")
                                    .clicked()
                                {
                                    self.pixel_snap = !self.pixel_snap;
                                }
                                ui.separator();
                                ui.label(
                                    egui::RichText::new("Px:")
                                        .size(11.0)
                                        .color(theme::colors::TEXT_SECONDARY),
                                );
                                ui.add(
                                    egui::DragValue::new(&mut self.pixel_brush_size_px)
                                        .range(1..=512)
                                        .speed(1.0)
                                        .suffix("px"),
                                );
                                for sz in [1u32, 4, 16, 64, 128] {
                                    if theme::pill_toggle(
                                        ui,
                                        self.pixel_brush_size_px == sz,
                                        &format!("{sz}"),
                                    )
                                    .clicked()
                                    {
                                        self.pixel_brush_size_px = sz;
                                    }
                                }
                                ui.separator();
                                ui.label(
                                    egui::RichText::new("Mirror:")
                                        .size(11.0)
                                        .color(theme::colors::TEXT_SECONDARY),
                                );
                                for mode in Mirror2DMode::ALL {
                                    if theme::pill_toggle(
                                        ui,
                                        self.mirror_2d == mode,
                                        mode.label(),
                                    )
                                    .clicked()
                                    {
                                        self.mirror_2d = mode;
                                        if mode == Mirror2DMode::Vehicle3D {
                                            self.project.ensure_slot_baked_maps(
                                                self.project.active_slot,
                                            );
                                        }
                                    }
                                }
                                ui.separator();
                                if theme::pill_toggle(ui, self.pixel_show_grid, "Grid")
                                    .on_hover_text("Show 1px grid when zoomed in")
                                    .clicked()
                                {
                                    self.pixel_show_grid = !self.pixel_show_grid;
                                }

                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        if ui
                                            .small_button("Fit")
                                            .on_hover_text("Reset 2D zoom & pan (Ctrl+0)")
                                            .clicked()
                                        {
                                            self.reset_uv_view();
                                        }
                                        let coord = hovered_px
                                            .map(|(_, [x, y], _)| format!("({x}, {y})  ·  "))
                                            .unwrap_or_default();
                                        ui.label(
                                            egui::RichText::new(format!(
                                                "{coord}{tw}×{th}  ·  {zoom_pct}%"
                                            ))
                                            .size(11.0)
                                            .monospace()
                                            .color(theme::colors::TEXT_SECONDARY),
                                        );
                                    },
                                );
                            });
                        } else {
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
                }
            });
    }
}

impl eframe::App for RivetlineApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.poll_background_load();
        self.poll_external_watch();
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
        if let Some(outcome) = self.explorer.show(&ctx) {
            match outcome {
                ExplorerOutcome::LoadNewProject {
                    model_name,
                    wtveh_path,
                } => {
                    let mut proj = SkinProject::empty_preview();
                    match proj.attach_vehicle_pack(&wtveh_path) {
                        Ok(()) => {
                            self.project = proj;
                            self.external_watcher = None;
                            self.viewport_sync.invalidate_all();
                            self.invalidate_2d_caches();
                            self.frame_camera();
                            self.reset_uv_view();
                            self.status_line = format!(
                                "Started new skin project on `{model_name}` ({} tris)",
                                self.project.mesh.triangle_count()
                            );
                        }
                        Err(e) => {
                            self.status_line = format!("Failed loading `{model_name}`: {e:#}");
                        }
                    }
                }
                ExplorerOutcome::AttachToCurrent {
                    model_name,
                    wtveh_path,
                } => {
                    self.attach_wtveh(&wtveh_path);
                    self.status_line =
                        format!("Attached `{model_name}` to `{}`", self.project.title);
                }
                ExplorerOutcome::Status(msg) => {
                    self.status_line = msg;
                }
            }
        }
        let allow_startup_check = self.demo_capture.is_none() && self.single_shot_capture.is_none();
        if let Some(msg) = self.updater_ui.poll(&ctx, allow_startup_check) {
            self.status_line = msg;
        }
        if let Some(action) = self.updater_ui.show_modal(&ctx, self.project.can_undo()) {
            match action {
                UpdateUiAction::Status(msg) => self.status_line = msg,
                UpdateUiAction::QuitForInstall(msg) => {
                    self.status_line = msg;
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }
            }
        }
        self.tick_demo_capture(&ctx);
    }
}

impl RivetlineApp {
    fn tick_demo_capture(&mut self, ctx: &egui::Context) {
        if let Some(cap) = self.single_shot_capture.as_mut() {
            if self.pending_project_load.is_some() || self.explorer.is_loading() {
                ctx.request_repaint();
                return;
            }
            if !cap.configured {
                cap.configured = true;
                if let Some(mode) = cap.view_mode {
                    self.view_mode = mode;
                    self.uv_preview_cache = None;
                    self.pixel_crop_cache = None;
                }
                if let Some(wv) = cap.workspace_view {
                    self.workspace_view = wv;
                    self.pixel_crop_cache = None;
                    if wv == WorkspaceView::Pixel2D && self.mirror_2d == Mirror2DMode::Vehicle3D {
                        self.project
                            .ensure_slot_baked_maps(self.project.active_slot);
                    }
                }
                if let Some(z) = cap.uv_zoom {
                    self.uv_zoom = z.clamp(0.25, 64.0);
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
            self.pixel_crop_cache = None;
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

fn load_app_icon() -> Option<Arc<egui::IconData>> {
    const ICON_BYTES: &[u8] = include_bytes!("../../../assets/icon/rivetline-256.png");
    let img = image::load_from_memory_with_format(ICON_BYTES, ImageFormat::Png)
        .ok()?
        .to_rgba8();
    let (width, height) = img.dimensions();
    Some(Arc::new(egui::IconData {
        rgba: img.into_raw(),
        width,
        height,
    }))
}

fn main() -> eframe::Result<()> {
    if wt_updater::on_start() == wt_updater::Start::Exit {
        return Ok(());
    }
    let startup_update_note = wt_updater::clean_up_after_update(&wt_updater::default_stage_dir());

    let mut startup = StartupOptions {
        capture_dir: None,
        capture_shot: None,
        camera_yaw_deg: None,
        camera_pitch_deg: None,
        camera_zoom: None,
        view_mode: None,
        workspace_view: None,
        uv_zoom: None,
        tool: None,
        skin_dir: None,
        vehicle_path: None,
        force_explorer: false,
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
        } else if arg == "--workspace-view"
            && let Some(val) = args.next()
        {
            startup.workspace_view = match val.to_ascii_lowercase().as_str() {
                "3d" | "view3d" => Some(WorkspaceView::View3D),
                "split" => Some(WorkspaceView::Split),
                "pixel2d" | "pixel" | "2d" => Some(WorkspaceView::Pixel2D),
                _ => None,
            };
        } else if arg == "--uv-zoom"
            && let Some(val) = args.next()
        {
            startup.uv_zoom = val.parse::<f32>().ok();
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
        } else if arg == "--explorer" {
            startup.force_explorer = true;
        }
    }

    let mut viewport = egui::ViewportBuilder::default()
        .with_title("Rivetline — War Thunder 3D Skin Designer")
        .with_inner_size([1440.0, 880.0])
        .with_min_inner_size([960.0, 600.0]);
    if let Some(icon) = load_app_icon() {
        viewport = viewport.with_icon(icon);
    }

    let options = eframe::NativeOptions {
        viewport,
        renderer: eframe::Renderer::Wgpu,
        ..Default::default()
    };
    eframe::run_native(
        "Rivetline",
        options,
        Box::new(move |cc| {
            Ok(Box::new(RivetlineApp::new(
                cc,
                startup,
                startup_update_note,
            )))
        }),
    )
}
